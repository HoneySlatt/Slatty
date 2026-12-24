//! Installing a game: a Windows build from GOG's content system, or a Linux build from GOG's
//! offline installer.

mod download;
mod job;
mod keeper;
pub mod linux;
mod plan;
mod record;
pub mod zip;

pub use download::*;
pub use job::*;
pub(crate) use keeper::Keeper;
pub use keeper::{Copies, Seen};
pub use plan::*;
pub use record::*;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::auth::Tokens;
use crate::db::Db;
use crate::error::{Error, Result};
use crate::galaxy;
use crate::install::{Install, Platform};
use crate::paths::Dirs;
use crate::runner::Runner;

/// Where a game's GOG support files (installer scripts) are kept.
pub fn support_dir(dirs: &Dirs, game_id: &str) -> PathBuf {
    dirs.data.join("support").join(game_id)
}

pub struct InstallRequest {
    pub game_id: String,
    pub language: Option<String>,
    /// A build GOG offers for the game; the newest public one when `None`.
    pub build: Option<String>,
    /// An interrupted install resumes on its own platform whatever this says.
    pub platform: Platform,
    pub root: PathBuf,
    /// Unused for a Linux build, and on Windows.
    pub proton: PathBuf,
    pub dlcs: DlcSelection,
    pub restart: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallEvent {
    Planned {
        title: String,
        version: String,
        language: String,
        languages: Vec<String>,
        download_size: u64,
        disk_size: u64,
        target: PathBuf,
        resumed: bool,
    },
    Progress(Progress),
    /// Files the person may have changed or added, copied before a resumed install replaced them
    /// in the folder it had already put in place; told whether the install then ends or not.
    Copied(Copies),
    Finished {
        path: PathBuf,
        support_files: usize,
        skipped_links: usize,
        dependencies: Vec<String>,
    },
}

/// Downloads, verifies and registers a Windows build. An interrupted install is resumed with
/// the same build, language and folder unless `restart` is set.
pub async fn install(
    db: &Db,
    dirs: &Dirs,
    http: &reqwest::Client,
    tokens: &Tokens,
    req: InstallRequest,
    emit: impl Fn(InstallEvent) + Send + Sync,
    cancel: CancellationToken,
) -> Result<Install> {
    let _busy = crate::lock::game(dirs, &req.game_id)?;
    if Install::get(db, &req.game_id)?.is_some() {
        return Err(Error::Refused(format!(
            "{} is already installed",
            req.game_id
        )));
    }
    check_writable(dirs, &req.game_id)?;
    let previous = InstallJob::load(db, &req.game_id)?;
    // Refused before a restart deletes anything.
    let linux_build = match previous.as_ref().filter(|_| !req.restart) {
        Some(j) => linux::is_linux_build(&j.build_id),
        None => req.platform == Platform::Linux,
    };
    if linux_build {
        crate::platform::linux_only("GOG's Linux builds")?;
    }
    if req.restart
        && let Some(job) = &previous
    {
        restart(db, job)?;
    }
    let job = previous.filter(|_| !req.restart);
    let (platform, language, build_id, root, dlcs) = match &job {
        Some(j) => (
            if linux::is_linux_build(&j.build_id) {
                Platform::Linux
            } else {
                Platform::Windows
            },
            Some(j.language.as_str()),
            Some(j.build_id.as_str()),
            j.root.clone(),
            DlcSelection::Only(j.dlcs.clone()),
        ),
        None => (
            req.platform,
            req.language.as_deref(),
            req.build.as_deref(),
            req.root.clone(),
            req.dlcs.clone(),
        ),
    };
    // The folder a started download was going into is gone, its network share not mounted or its
    // drive unplugged: starting again would fill the empty mount point instead.
    if let Some(j) = job.as_ref().filter(|j| !j.is_queued())
        && !root.is_dir()
    {
        InstallJob {
            state: FAILED.into(),
            ..j.clone()
        }
        .save(db)?;
        return Err(Error::NotFound(format!(
            "{} is missing: is its drive mounted?",
            root.display()
        )));
    }
    let plan = plan_install(
        http,
        tokens,
        &req.game_id,
        platform,
        language,
        build_id,
        &dlcs,
    )
    .await?;
    let directory = plan.directory_name()?;
    let target = root.join(&directory);
    let partial = partial_dir(&root, &directory);
    emit(InstallEvent::Planned {
        title: plan.title.clone(),
        version: plan.build.version_name.clone(),
        language: plan.language.clone(),
        languages: plan.languages.clone(),
        download_size: plan.download_size,
        disk_size: plan.disk_size,
        target: target.clone(),
        resumed: job.as_ref().is_some_and(|j| !j.is_queued()),
    });
    // A queued install has not started: a folder already where it goes is not its own.
    let job_resumed = job.as_ref().is_some_and(|j| !j.is_queued());
    drop_replaced(
        &partial,
        &req.game_id,
        build_id.filter(|_| job_resumed),
        &plan.build.build_id,
    )?;
    if let Some(held) = held_on_start(job.as_ref(), &plan) {
        crate::settings::set_held_back(db, &req.game_id, held)?;
    }
    let mut job = InstallJob {
        game_id: req.game_id.clone(),
        build_id: plan.build.build_id.clone(),
        language: plan.language.clone(),
        root: root.clone(),
        directory: directory.clone(),
        state: DOWNLOADING.into(),
        dlcs: plan.selected_dlcs(),
        proton: (plan.platform == Platform::Windows && cfg!(unix)).then(|| req.proton.clone()),
    };
    job.save(db)?;

    let progress = |p| emit(InstallEvent::Progress(p));
    let resumed_published = published_unregistered(job_resumed, &partial, &target, &req.game_id);
    let keeper = Keeper::new(dirs, &req.game_id, &target, &[])?;
    // What was written: the game's files, GOG's support files, links left out.
    let result = async {
        // A folder already where the game goes is refused by the download below, unmarked.
        if !resumed_published && !target.exists() {
            mark_staged(&partial, &req.game_id, &plan.build.build_id)?;
        }
        if plan.platform == Platform::Linux {
            let source = linux::GogInstallers::new(
                http.clone(),
                tokens.clone(),
                Some(dirs),
                plan.linux
                    .iter()
                    .map(|p| p.installer.downlink.clone())
                    .collect(),
            );
            let set = linux::LinuxSet::new(&plan.linux)?;
            let dl = linux::LinuxDownload {
                source: &source,
                cancel,
                progress: &progress,
                free_space: &free_space,
            };
            let skipped = if resumed_published {
                dl.check_game(&set, &target, true, Some(&keeper)).await?;
                0
            } else {
                dl.run(&set, &partial, &target).await?
            };
            let files = keeper.as_written(set.recorded_files());
            return Ok::<_, Error>((files, 0, skipped));
        }
        let source = galaxy::GogContent::new(http.clone(), tokens.clone(), dirs);
        let set = collect_files(&source, &plan.depots).await?;
        let dl = Download {
            source: &source,
            cancel,
            progress: &progress,
            free_space: &free_space,
        };
        let partial = (!resumed_published).then_some(partial.as_path());
        let support = support_dir(dirs, &req.game_id);
        let files = place_windows(&dl, &set, partial, &target, &support, &keeper).await?;
        Ok((files, set.support.len(), set.skipped_links))
    }
    .await;
    if let Some(copies) = keeper.copies() {
        emit(InstallEvent::Copied(copies));
    }
    // Registering fails like downloading does (a full data disk): never left as cut off, which
    // would have it resumed as if GOG had stopped answering.
    let registered = result.and_then(|(files, support_files, skipped_links)| {
        InstallRecord {
            build_id: plan.build.build_id.clone(),
            version: plan.build.version_name.clone(),
            language: plan.language.clone(),
            path: Some(target.clone()),
            dlcs: plan.selected_dlcs(),
            setup_build: None,
            setup_failures: 0,
            examined: true,
            files,
        }
        .save(dirs, &req.game_id)?;

        // On Windows a Windows build runs directly.
        let runner = match plan.platform {
            Platform::Linux => Runner::Native,
            Platform::Windows if cfg!(windows) => Runner::Native,
            Platform::Windows => Runner::Umu {
                proton: req.proton,
                prefix: dirs.data.join("prefixes").join(&req.game_id),
            },
        };
        let install = Install {
            umu_id: None,
            game_id: req.game_id.clone(),
            title: plan.title.clone(),
            platform: plan.platform,
            path: target.clone(),
            client_id: plan.meta.client_id.clone(),
            isolated: crate::install::isolated_when_installed(db, plan.platform, &runner)?,
            runner,
        };
        install.save(db)?;
        InstallJob::delete(db, &req.game_id)?;
        Ok((install, support_files, skipped_links))
    });
    let (install, support_files, skipped_links) = match registered {
        Ok(registered) => registered,
        Err(e) => {
            job.state = state_after(&e).into();
            job.save(db)?;
            return Err(e);
        }
    };
    // Registered: the mark has done its work. One left behind is deleted by the uninstall.
    let _ = std::fs::remove_file(target.join(STAGED_MARK));
    emit(InstallEvent::Finished {
        path: target,
        support_files,
        skipped_links,
        dependencies: plan.meta.dependencies.clone(),
    });
    Ok(install)
}

/// Downloads the files of a Windows build into `partial`, then puts them in place at `target`, or
/// checks them there when an install cut off since had (`partial` is `None`), then downloads GOG's
/// support files. The files as written: their state is taken as soon as they are in place, as the
/// person may change them while the support files download.
async fn place_windows<S: galaxy::ContentSource>(
    dl: &Download<'_, S>,
    set: &FileSet,
    partial: Option<&Path>,
    target: &Path,
    support: &Path,
    keeper: &Arc<Keeper>,
) -> Result<Vec<RecordedFile>> {
    match partial {
        Some(partial) => dl.run(set, partial, target).await?,
        None => drop(dl.check_game(set, target, true, Some(keeper)).await?),
    }
    let files = keeper.as_written(recorded_files(set));
    dl.check_installed(&set.support_set(), support, true)
        .await?;
    Ok(files)
}

/// Forgets an interrupted install to start it again. Its partial folder must go first: left in
/// part, a new install going into the same folder would take its files for its own.
pub(crate) fn restart(db: &Db, job: &InstallJob) -> Result<()> {
    let partial = partial_dir(&job.root, &job.directory);
    match std::fs::remove_dir_all(&partial) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(Error::io(format!("delete {}", partial.display()), e));
        }
        _ => {}
    }
    InstallJob::delete(db, &job.game_id)
}

/// Deletes the partial folder of a download resumed on another build than it started with: a
/// Linux installer GOG has replaced since (`plan_install`). Not all of what it staged is the new
/// installer's, and none of it would be recorded: it starts again, as a discarded one would. The
/// build it started with is the one its mark names, else, for a mark without one, `job_build`,
/// that of the job resumed.
pub(crate) fn drop_replaced(
    partial: &Path,
    game_id: &str,
    job_build: Option<&str>,
    planned: &str,
) -> Result<()> {
    let marked = staged_build(partial, game_id);
    let started = marked.as_deref().or(job_build);
    if started.is_none_or(|b| b == planned) || !partial.is_dir() {
        return Ok(());
    }
    std::fs::remove_dir_all(partial)
        .map_err(|e| Error::io(format!("delete {}", partial.display()), e))
}

/// The partial folder of a resumed install is gone and the game folder it became exists: the
/// download finished and was renamed into place, but the game was not registered yet. A folder
/// already there that Slatty did not publish for this game is never taken for it.
pub(crate) fn published_unregistered(
    resumed: bool,
    partial: &Path,
    target: &Path,
    game_id: &str,
) -> bool {
    resumed && !partial.exists() && staged_here(target, game_id)
}

/// Whether an install holds its game back from automatic updates (an older build chosen), decided
/// when the build is chosen. An install from a job, queued or interrupted, keeps the decision made
/// when the job was made: GOG may have published a newer build since, which the user never saw.
fn held_on_start(job: Option<&InstallJob>, plan: &InstallPlan) -> Option<bool> {
    job.is_none().then(|| !plan.is_newest())
}

/// The state a download that stopped on `e` is left in: paused when asked; cut off, to resume by
/// itself, when GOG could not be reached for now; failed otherwise (a full disk, a refusal), for
/// it would fail the same way again.
pub(crate) fn state_after(e: &Error) -> &'static str {
    match e {
        Error::Cancelled => PAUSED,
        e if e.is_temporary() => DOWNLOADING,
        _ => FAILED,
    }
}

#[cfg(test)]
mod tests;
