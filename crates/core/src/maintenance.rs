use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::Utc;
use futures::future::BoxFuture;
use reqwest::Client;
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

use crate::auth::Tokens;
use crate::db::Db;
use crate::error::{Error, Result};
use crate::galaxy::GogContent;
use crate::install::{Install, Platform};
use crate::installer::{
    self, DlcSelection, Download, InstallJob, InstallRecord, Keeper, Progress, Seen, linux,
    no_longer_offered,
};
use crate::paths::Dirs;
use crate::session;
use crate::stored::Access;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UninstallReport {
    pub removed_files: usize,
    /// Files that slatty did not install (saves, mods, configs), or that were changed since it
    /// did, left in place.
    pub kept: Vec<PathBuf>,
    pub folder_removed: bool,
    pub prefix_backup: Option<PathBuf>,
    pub prefix_removed: bool,
    /// Where a game added by hand, which its installer put in the prefix deleted, was copied.
    pub game_backup: Option<PathBuf>,
}

pub(crate) fn installed_by_slatty(
    db: &Db,
    dirs: &Dirs,
    game_id: &str,
) -> Result<(Install, InstallRecord)> {
    let install = Install::get(db, game_id)?
        .ok_or_else(|| Error::NotFound(format!("{game_id} is not installed")))?;
    let record = InstallRecord::load(dirs, game_id)?.ok_or_else(|| {
        Error::Refused(if crate::store::from_no_store(game_id) {
            format!(
                "{} was added by hand: `slatty remove {game_id}` takes it out of the library",
                install.title
            )
        } else {
            format!(
                "{} was not installed by Slatty; use `forget` to drop it without touching \
                 its files",
                install.title
            )
        })
    })?;
    if record.path.as_ref().is_some_and(|p| p != &install.path) {
        return Err(Error::Refused(
            "the install record points to another folder".into(),
        ));
    }
    if session::unfinished(db)?
        .iter()
        .any(|s| s.game_id == game_id)
    {
        return Err(Error::Refused(format!("{} is running", install.title)));
    }
    Ok((install, record))
}

/// Refuses a game whose folder is gone, or empty: on a network share not mounted or a drive
/// unplugged, the whole game would be downloaded again onto the mount point left behind.
pub(crate) fn folder_present(install: &Install) -> Result<()> {
    let empty = |dir: &Path| std::fs::read_dir(dir).is_ok_and(|mut d| d.next().is_none());
    if install.path.is_dir() && !empty(&install.path) {
        return Ok(());
    }
    Err(Error::NotFound(format!(
        "{} is missing or empty: is its drive mounted?",
        install.path.display()
    )))
}

/// Copies what holds saves in a prefix about to be deleted to the backups, on the disk before
/// anything is deleted: its `users` folder, where most saves live, then beside it (`<time>-prefix`)
/// Wine's registry files, where Unity games keep their progress, and `C:\ProgramData`, where some
/// games save. Where the `users` folder went, else the rest, when there was any.
pub(crate) fn back_up_prefix(dirs: &Dirs, game_id: &str, prefix: &Path) -> Result<Option<PathBuf>> {
    let users = prefix.join("drive_c/users");
    let program_data = prefix.join("drive_c/ProgramData");
    // A game writes its prefix: a link there would have the backup copy where it leads.
    for folder in [&users, &program_data] {
        if folder.exists() && !installer::leads_inside(prefix, folder) {
            return Err(Error::Refused(format!(
                "{} leads out of the prefix through a link; nothing was deleted",
                folder.display()
            )));
        }
    }
    let stamp = Utc::now().format("%Y%m%d-%H%M%S").to_string();
    let root = dirs.data.join("backups/prefixes").join(game_id);
    let mut saved = None;
    if users.is_dir() {
        let backup = root.join(&stamp);
        copy_dir(&users, &backup)?;
        saved = Some(backup);
    }
    let rest = root.join(format!("{stamp}-prefix"));
    for name in ["user.reg", "system.reg", "userdef.reg"] {
        let from = prefix.join(name);
        // Its own files only, never one a link leads to.
        if std::fs::symlink_metadata(&from).is_ok_and(|m| m.is_file()) {
            crate::paths::ensure_dir(&rest)?;
            std::fs::copy(&from, rest.join(name))
                .map_err(|e| Error::io(format!("copy {}", from.display()), e))?;
        }
    }
    if program_data.is_dir() {
        copy_dir(&program_data, &rest.join("ProgramData"))?;
    }
    if rest.exists() {
        saved.get_or_insert(rest);
    }
    // On the disk before anything is deleted: a power cut must not leave neither.
    if let Some(backup) = &saved {
        crate::fsutil::sync_filesystem(backup)?;
    }
    Ok(saved)
}

/// Deletes `files` (relative, checked safe) from `root`, each while it is still in the state
/// given, never through a link that leads out of it, then the folders they leave empty, and `root`
/// itself once nothing else is left in it.
pub(crate) fn delete_listed(
    root: &Path,
    files: &[(PathBuf, Seen)],
    report: &mut UninstallReport,
) -> Result<()> {
    for (rel, as_left) in files {
        let path = root.join(rel);
        installer::refuse_outside(root, &path)?;
        if Seen::of(&path) == Some(*as_left) {
            crate::platform::make_replaceable(&path)
                .and_then(|()| crate::platform::remove_file_or_link(&path))
                .map_err(|e| Error::io(format!("delete {}", path.display()), e))?;
            report.removed_files += 1;
        }
    }
    if root.is_dir() {
        remove_empty_dirs(root)?;
        report.kept = leftovers(root, root);
        if report.kept.is_empty() {
            // The emptied folder can stay (a mount point, a parent that cannot be written): the
            // game's files are gone all the same, and the game is uninstalled.
            report.folder_removed = if std::fs::symlink_metadata(root).is_ok_and(|m| m.is_symlink())
            {
                // A folder moved elsewhere and linked back: the folder it leads to, now empty,
                // then the link.
                let real = root
                    .canonicalize()
                    .is_ok_and(|real| std::fs::remove_dir(real).is_ok());
                crate::platform::remove_file_or_link(root).is_ok() && real
            } else {
                std::fs::remove_dir(root).is_ok()
            };
        }
    } else {
        report.folder_removed = true;
    }
    Ok(())
}

/// Removes the files slatty installed and keeps everything else, those changed since included
/// (ADR-0046). Refused when nothing tells which were, for a game an older Slatty installed, until
/// a whole Verify, repair or update has looked at its files. The Wine prefix (where most saves
/// live) is deleted only on request, after its `users` folder is copied to the backups.
pub fn uninstall(
    db: &Db,
    dirs: &Dirs,
    game_id: &str,
    delete_prefix: bool,
) -> Result<UninstallReport> {
    let _busy = crate::lock::game(dirs, game_id)?;
    installer::check_writable(dirs, game_id)?;
    let (install, record) = installed_by_slatty(db, dirs, game_id)?;
    let prefix = install.runner.prefix().filter(|_| delete_prefix);
    // Exactly the prefix made for this game: a path below the prefixes folder can also name the
    // folder of every prefix, another game's, or climb out with `..`.
    if let Some(p) = prefix
        && p != dirs.data.join("prefixes").join(game_id)
    {
        return Err(Error::Refused(format!(
            "{} is not the prefix slatty made for this game; nothing was deleted",
            p.display()
        )));
    }
    let files = record
        .files
        .iter()
        .map(|f| installer::safe_relative(&f.path))
        .collect::<Result<Vec<_>>>()?;

    let mut report = UninstallReport::default();
    let root = &install.path;
    // Validate the whole list before deleting anything: a refused uninstall stays intact.
    for rel in &files {
        installer::refuse_outside(root, &root.join(rel))?;
    }
    if !record.examined && files.iter().any(|rel| Seen::of(&root.join(rel)).is_some()) {
        return Err(Error::Refused(format!(
            "an older version of Slatty installed {} without noting its files, so those you \
             changed cannot be told: verify or update the game first, then uninstall it",
            install.title
        )));
    }
    let as_left: Vec<(PathBuf, Seen)> = files
        .into_iter()
        .zip(&record.files)
        .filter_map(|(rel, f)| Some((rel, f.seen()?)))
        .collect();
    // The saves in the prefix are copied first too: a backup that fails deletes nothing.
    if let Some(prefix) = prefix {
        report.prefix_backup = back_up_prefix(dirs, game_id, prefix)?;
    }
    // Its install's mark, when the install could not delete it, is Slatty's own file too.
    let _ = std::fs::remove_file(root.join(installer::STAGED_MARK));
    delete_listed(root, &as_left, &mut report)?;

    if let Some(prefix) = prefix
        && prefix.exists()
    {
        std::fs::remove_dir_all(prefix)
            .map_err(|e| Error::io(format!("delete {}", prefix.display()), e))?;
        report.prefix_removed = true;
    }

    Install::remove(db, game_id)?;
    InstallJob::delete(db, game_id)?;
    crate::settings::set_held_back(db, game_id, false)?;
    let _ = std::fs::remove_file(InstallRecord::file(dirs, game_id));
    let _ = std::fs::remove_dir_all(installer::support_dir(dirs, game_id));
    crate::epic::install::EpicInstall::remove(dirs, game_id);
    crate::logs::remove_game(dirs, game_id)?;
    Ok(report)
}

/// Stops managing a game, leaving its folder and prefix as they are. What Slatty kept of
/// it (its install record, GOG's support files, an unfinished update) goes too: a game imported
/// later under its id is not taken for the one it installed. A game added by hand goes with
/// `added::remove` instead, and an emulated one with `emulated::remove`.
pub fn forget(db: &Db, dirs: &Dirs, game_id: &str) -> Result<Install> {
    if crate::store::is_emulated(game_id) {
        return Err(Error::Refused(format!(
            "{game_id} is emulated: `slatty remove {game_id}` takes it out of the library"
        )));
    }
    let _busy = crate::lock::game(dirs, game_id)?;
    installer::check_writable(dirs, game_id)?;
    let install = Install::get(db, game_id)?
        .ok_or_else(|| Error::NotFound(format!("{game_id} is not installed")))?;
    Install::remove(db, game_id)?;
    InstallJob::delete(db, game_id)?;
    let _ = std::fs::remove_file(InstallRecord::file(dirs, game_id));
    let _ = std::fs::remove_dir_all(installer::support_dir(dirs, game_id));
    crate::epic::install::EpicInstall::remove(dirs, game_id);
    Ok(install)
}

/// Verifies an installed game against the build it was installed from; with `repair`,
/// bad or missing files are downloaded again, those the person changed copied to the backups
/// first. Returns the files that were not right. The files found right are noted in the install
/// record, unless a newer Slatty wrote it: that one is verified all the same, not repaired.
#[allow(clippy::too_many_arguments)]
pub async fn check(
    db: &Db,
    dirs: &Dirs,
    http: &Client,
    tokens: &Tokens,
    game_id: &str,
    repair: bool,
    progress: &(dyn Fn(Progress) + Send + Sync),
    cancel: CancellationToken,
) -> Result<installer::Checked> {
    let _busy = crate::lock::game(dirs, game_id)?;
    if repair {
        installer::check_writable(dirs, game_id)?;
    }
    let (install, record) = installed_by_slatty(db, dirs, game_id)?;
    folder_present(&install)?;
    if update_pending(db, game_id)?.is_some() {
        return Err(Error::Refused(
            "an update is unfinished; run the update again first".into(),
        ));
    }
    let plan = installed_plan(http, tokens, &install, &record)
        .await
        .map_err(installed_build_gone)?;
    let keeper = Keeper::new(dirs, game_id, &install.path, &record.files)?;
    let checked = if plan.platform == Platform::Linux {
        let source = linux_source(http, tokens, dirs, &plan);
        let set = linux::LinuxSet::new(&plan.linux)?;
        linux::LinuxDownload {
            source: &source,
            cancel,
            progress,
            free_space: &installer::free_space,
        }
        .check_game(&set, &install.path, repair, Some(&keeper))
        .await
    } else {
        let source = GogContent::new(http.clone(), tokens.clone(), dirs);
        let set = installer::collect_files(&source, &plan.depots).await?;
        Download {
            source: &source,
            cancel,
            progress,
            free_space: &installer::free_space,
        }
        .check_game(&set, &install.path, repair, Some(&keeper))
        .await
    };
    note_files(dirs, game_id, &keeper, checked.is_ok());
    keeper.telling(checked)
}

/// What GOG offers of the build a game is installed from.
async fn installed_plan(
    http: &Client,
    tokens: &Tokens,
    install: &Install,
    record: &InstallRecord,
) -> Result<installer::InstallPlan> {
    installer::plan_for(
        http,
        tokens,
        &install.game_id,
        install.platform,
        Some(&record.language),
        Some(&record.build_id),
        &DlcSelection::Only(record.dlcs.clone()),
    )
    .await
}

/// Writes in the install record what `keeper` noted, after a check, `whole` when it looked at every
/// file, or an operation that stopped half-way. Not over a newer Slatty's; a failure is only
/// logged, as a file not noted is taken as one the person may have changed.
pub(crate) fn note_files(dirs: &Dirs, game_id: &str, keeper: &Keeper, whole: bool) {
    let saved = || -> Result<()> {
        if installer::access(dirs, game_id)? == Access::Write
            && let Some(record) = InstallRecord::load(dirs, game_id)?
        {
            let mut noted = keeper.progressed(&record);
            noted.examined |= whole;
            if noted != record {
                noted.save(dirs, game_id)?;
            }
        }
        Ok(())
    };
    if let Err(e) = saved() {
        tracing::warn!("the state of {game_id}'s files was not noted: {e}");
    }
}

/// Leaves an update that stopped on `error` to be resumed: what it wrote is noted, and that it was
/// paused when it was on request. Returns the error to give, which tells of the copies made.
pub(crate) fn stopped(db: &Db, dirs: &Dirs, game_id: &str, keeper: &Keeper, error: Error) -> Error {
    note_files(dirs, game_id, keeper, false);
    let paused = || -> Result<()> {
        // No job when it stopped before any file changed: the game is as it was.
        if let Some(mut job) = InstallJob::load(db, game_id)?.filter(InstallJob::is_update) {
            job.state = UPDATE_PAUSED.into();
            job.save(db)?;
        }
        Ok(())
    };
    let error = match error {
        Error::Cancelled => paused().err().unwrap_or(Error::Cancelled),
        error => error,
    };
    keeper.telling::<()>(Err(error)).unwrap_err()
}

fn linux_source(
    http: &Client,
    tokens: &Tokens,
    dirs: &Dirs,
    plan: &installer::InstallPlan,
) -> linux::GogInstallers {
    linux::GogInstallers::new(
        http.clone(),
        tokens.clone(),
        Some(dirs),
        plan.linux
            .iter()
            .map(|p| p.installer.downlink.clone())
            .collect(),
    )
}

pub(crate) const UPDATING: &str = "updating";
/// An unfinished change paused on request: the game still waits for it, but it is not resumed
/// by itself.
pub(crate) const UPDATE_PAUSED: &str = "updating-paused";

/// Takes a change paused for a game, not on request, as cut off: it is resumed by itself, at the
/// next start too.
pub fn resume_later(db: &Db, dirs: &Dirs, game_id: &str) -> Result<()> {
    let _busy = crate::lock::game(dirs, game_id)?;
    if let Some(job) = InstallJob::load(db, game_id)?.filter(|j| j.state == UPDATE_PAUSED) {
        InstallJob {
            state: UPDATING.into(),
            ..job
        }
        .save(db)?;
    }
    Ok(())
}

/// Build id of an update, language or DLC change that started but did not finish.
pub fn update_pending(db: &Db, game_id: &str) -> Result<Option<String>> {
    Ok(InstallJob::load(db, game_id)?
        .filter(InstallJob::is_update)
        .map(|j| j.build_id))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCheck {
    pub installed_version: String,
    pub available_version: String,
    pub available_build: String,
}

/// The newest public build for the installed language and DLC, or `None` when up to date.
pub async fn check_update(
    db: &Db,
    dirs: &Dirs,
    http: &Client,
    tokens: &Tokens,
    game_id: &str,
) -> Result<Option<UpdateCheck>> {
    let (install, record) = installed_by_slatty(db, dirs, game_id)?;
    // A Linux build's version is in GOG's list of installers: no need to read their files.
    if install.platform == Platform::Linux {
        let offer = linux::offer(http, tokens, game_id).await?;
        let version = linux::pick(&offer.installers, &record.language)
            .map(|i| i.version.clone())
            .ok_or_else(|| Error::Unsupported("GOG no longer offers a Linux build".into()))?;
        let build_id = format!("{}{version}", linux::BUILD_PREFIX);
        return Ok((build_id != record.build_id).then(|| UpdateCheck {
            installed_version: record.version.clone(),
            available_version: version,
            available_build: build_id,
        }));
    }
    // The list of builds is enough to tell, in one request: games are checked by the dozen.
    let builds = crate::galaxy::builds(http, tokens, game_id).await?;
    let newest = installer::newest_public(&builds)
        .ok_or_else(|| Error::Unsupported("GOG no longer offers a Windows build".into()))?;
    Ok((newest.build_id != record.build_id).then(|| UpdateCheck {
        installed_version: record.version.clone(),
        available_version: newest.version_name.clone(),
        available_build: newest.build_id.clone(),
    }))
}

/// Whether a game is held back from updates once `change` is made to a build that is (`newest`)
/// or is not GOG's newest; `None` leaves it as it was.
fn held_after(change: &Change, newest: bool) -> Option<bool> {
    match change {
        Change::Update => Some(false),
        Change::Build(_) => Some(!newest),
        Change::Language(_) | Change::Dlcs(_) => None,
    }
}

/// The games to update without asking: installed by slatty, on the build they were given as the
/// newest (not an older one chosen), with automatic updates on.
pub fn auto_update_candidates(db: &Db, dirs: &Dirs) -> Result<Vec<String>> {
    if !crate::settings::auto_update(db)? {
        return Ok(Vec::new());
    }
    let mut ids = Vec::new();
    for install in Install::list(db)? {
        // A record that cannot be read, or that a newer Slatty wrote, leaves that game out; its
        // update would fail anyway.
        if matches!(InstallRecord::load(dirs, &install.game_id), Ok(Some(_)))
            && matches!(installer::access(dirs, &install.game_id), Ok(Access::Write))
            && !crate::settings::held_back(db, &install.game_id)?
        {
            ids.push(install.game_id);
        }
    }
    Ok(ids)
}

/// Languages and DLC that can be chosen for an installed game, on its installed build.
pub async fn content_options(
    db: &Db,
    dirs: &Dirs,
    http: &Client,
    tokens: &Tokens,
    game_id: &str,
) -> Result<installer::InstallPlan> {
    let (install, record) = installed_by_slatty(db, dirs, game_id)?;
    installed_plan(http, tokens, &install, &record)
        .await
        .map_err(installed_build_gone)
}

fn installed_build_gone(e: Error) -> Error {
    if no_longer_offered(&e) {
        Error::Refused("the installed build is no longer offered; update the game first".into())
    } else {
        e
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Update,
    /// Another build GOG offers, older or newer, with the installed language and DLC.
    Build(String),
    Language(String),
    Dlcs(Vec<String>),
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct UpdateReport {
    pub from_version: String,
    pub to_version: String,
    pub downloaded: Vec<PathBuf>,
    /// Bytes of changed files copied from their installed version instead of downloaded.
    pub reused_bytes: u64,
    /// Files rebuilt from GOG's binary patches, and the size of those patches.
    pub patched: Vec<PathBuf>,
    pub patch_bytes: u64,
    pub removed: Vec<PathBuf>,
    /// The files the person had changed, copied before they were replaced or removed.
    pub copies: Option<installer::Copies>,
    /// An earlier unfinished change was completed instead of the requested one.
    pub resumed: bool,
}

/// Changes an installed game in place (newer build, other language, other DLC): files that are
/// missing or differ are downloaded and atomically replaced, files slatty installed that are no
/// longer needed are removed, and nothing else in the folder is touched. What the person changed
/// of them is copied to the backups first (ADR-0046). An unfinished change is
/// always completed first, with the build, language and DLC it started with.
#[allow(clippy::too_many_arguments)]
pub async fn reconfigure(
    db: &Db,
    dirs: &Dirs,
    http: &Client,
    tokens: &Tokens,
    game_id: &str,
    change: Change,
    progress: &(dyn Fn(Progress) + Send + Sync),
    cancel: CancellationToken,
) -> Result<UpdateReport> {
    let _busy = crate::lock::game(dirs, game_id)?;
    installer::check_writable(dirs, game_id)?;
    let (install, record) = installed_by_slatty(db, dirs, game_id)?;
    folder_present(&install)?;
    let pending = InstallJob::load(db, game_id)?.filter(InstallJob::is_update);
    let (build, language, dlcs) = match (&pending, &change) {
        (Some(j), _) => (Some(j.build_id.clone()), j.language.clone(), j.dlcs.clone()),
        (None, Change::Update) => (None, record.language.clone(), record.dlcs.clone()),
        (None, Change::Build(b)) => (
            Some(b.clone()),
            record.language.clone(),
            record.dlcs.clone(),
        ),
        (None, Change::Language(l)) => (
            Some(record.build_id.clone()),
            l.clone(),
            record.dlcs.clone(),
        ),
        (None, Change::Dlcs(d)) => (
            Some(record.build_id.clone()),
            record.language.clone(),
            d.clone(),
        ),
    };
    let (selection, language) = (&DlcSelection::Only(dlcs), language.as_str());
    let plan_on = |build: Option<String>| async move {
        installer::plan_for(
            http,
            tokens,
            game_id,
            install.platform,
            Some(language),
            build.as_deref(),
            selection,
        )
        .await
    };
    let plan = match plan_on(build).await {
        // An unfinished change whose build GOG no longer offers (it lists one Linux installer at
        // a time) is finished on the newest build: it brings every file to it, whatever their
        // state. Otherwise the game could be neither played, repaired nor updated.
        Err(e) if pending.is_some() && no_longer_offered(&e) => plan_on(None).await,
        planned => planned,
    }
    .map_err(installed_build_gone)?;
    let mut selected = plan.selected_dlcs();
    selected.sort();
    let mut current = record.dlcs.clone();
    current.sort();
    if pending.is_none()
        && plan.build.build_id == record.build_id
        && plan.language.eq_ignore_ascii_case(&record.language)
        && selected == current
    {
        return Err(Error::Refused(match change {
            Change::Update => format!("{} is already up to date", install.title),
            _ => "nothing to change".into(),
        }));
    }
    let job = InstallJob {
        game_id: game_id.to_string(),
        build_id: plan.build.build_id.clone(),
        language: plan.language.clone(),
        root: install
            .path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default(),
        directory: install
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        state: UPDATING.into(),
        dlcs: selected.clone(),
        proton: None,
    };
    // Noted just before the first file changes: a change refused or paused before (not enough
    // space, GOG not answering, a pause while the installed files are checked) leaves the game as
    // it was, playable. Held back is noted then too, so a change cut off and finished later keeps
    // it: an older build chosen is not updated without asking; the newest is. A language or DLC
    // change leaves it.
    let begin = || {
        if pending.is_none()
            && let Some(held) = held_after(&change, plan.is_newest())
        {
            crate::settings::set_held_back(db, game_id, held)?;
        }
        job.save(db)
    };
    let keeper = Keeper::new(dirs, game_id, &install.path, &record.files)?;
    let (applied, files) = if plan.platform == Platform::Linux {
        let source = linux_source(http, tokens, dirs, &plan);
        let set = linux::LinuxSet::new(&plan.linux)?;
        let dl = linux::LinuxDownload {
            source: &source,
            cancel,
            progress,
            free_space: &installer::free_space,
        };
        let applied = async {
            dl.check_space(&set, &install.path)?;
            let unknown = unknown_files(&keeper, &record, set.paths())?;
            if !unknown.is_empty() {
                let installed =
                    match offered(installed_plan(http, tokens, &install, &record).await)? {
                        Some(plan) => offered(linux::LinuxSet::new(&plan.linux))?,
                        None => None,
                    };
                let by_path = |set: &linux::LinuxSet| {
                    let files = set.files.iter();
                    files.map(|f| (f.path.clone(), f.entry.clone())).collect()
                };
                let builds = installed.iter().chain([&set]).map(by_path).collect();
                keeper
                    .settle(unknown, builds, linux::verify_file, &dl.cancel, progress)
                    .await?;
                note_files(dirs, game_id, &keeper, false);
            }
            apply_linux_update(&dl, &set, &record, &install.path, &keeper, &begin).await
        }
        .await;
        (applied, set.recorded_files())
    } else {
        windows_reconfigure(
            dirs, http, tokens, &plan, &record, &install, &selected, &keeper, progress, cancel,
            &begin,
        )
        .await?
    };
    let report = match applied {
        Ok(report) => report,
        Err(e) => return Err(stopped(db, dirs, game_id, &keeper, e)),
    };
    let updated = InstallRecord {
        build_id: plan.build.build_id.clone(),
        version: plan.build.version_name.clone(),
        language: plan.language.clone(),
        path: Some(install.path.clone()),
        dlcs: selected,
        setup_build: None,
        setup_failures: 0,
        examined: true,
        files: keeper.stamped(files),
    };
    let ended = updated.save(dirs, game_id);
    keeper.telling(ended.and_then(|()| InstallJob::delete(db, game_id)))?;
    Ok(UpdateReport {
        from_version: record.version,
        to_version: plan.build.version_name,
        resumed: pending.is_some(),
        ..report
    })
}

/// The Windows part of `reconfigure`: GOG's binary patches, then the files that still differ.
/// Returns what was applied (or why not) and the files the game now has.
#[allow(clippy::too_many_arguments)]
async fn windows_reconfigure(
    dirs: &Dirs,
    http: &Client,
    tokens: &Tokens,
    plan: &installer::InstallPlan,
    record: &InstallRecord,
    install: &Install,
    selected: &[String],
    keeper: &Arc<Keeper>,
    progress: &(dyn Fn(Progress) + Send + Sync),
    cancel: CancellationToken,
    begin: &(dyn Fn() -> Result<()> + Sync),
) -> Result<(Result<UpdateReport>, Vec<installer::RecordedFile>)> {
    let game_id = install.game_id.as_str();
    let source = GogContent::new(http.clone(), tokens.clone(), dirs);
    let set = installer::collect_files(&source, &plan.depots).await?;
    let dl = Download {
        source: &source,
        cancel,
        progress,
        free_space: &installer::free_space,
    };
    let applied = async {
        dl.check_space(&set, &install.path)?;
        let new = set.files.iter().map(|(p, _)| p.as_path());
        let unknown = unknown_files(keeper, record, new)?;
        if !unknown.is_empty() {
            let installed = match offered(installed_plan(http, tokens, install, record).await)? {
                Some(plan) => offered(installer::collect_files(&source, &plan.depots).await)?,
                None => None,
            };
            let by_path = |set: &installer::FileSet| set.files.iter().cloned().collect();
            let builds = installed.iter().chain([&set]).map(by_path).collect();
            keeper
                .settle(
                    unknown,
                    builds,
                    installer::verify_file,
                    &dl.cancel,
                    progress,
                )
                .await?;
            note_files(dirs, game_id, keeper, false);
        }
        let patches = if plan.build.build_id == record.build_id {
            Vec::new()
        } else {
            let mut products = vec![game_id.to_string()];
            products.extend(selected.iter().cloned());
            crate::patches::find(
                http,
                tokens,
                game_id,
                &record.build_id,
                &plan.build.build_id,
                &plan.language,
                &products,
            )
            .await
            .unwrap_or_else(|e| {
                tracing::warn!("no binary patch used: {e}");
                None
            })
            .unwrap_or_default()
        };
        let report =
            apply_update(&dl, &set, record, &install.path, &patches, keeper, begin).await?;
        dl.check_installed(
            &set.support_set(),
            &installer::support_dir(dirs, game_id),
            true,
        )
        .await?;
        Ok::<_, Error>(report)
    }
    .await;
    Ok((applied, installer::recorded_files(&set)))
}

/// The files a change from `record` to a build of `new` files may replace or remove that nothing
/// says to be as Slatty left them.
pub(crate) fn unknown_files<'a>(
    keeper: &Keeper,
    record: &InstallRecord,
    new: impl Iterator<Item = &'a Path>,
) -> Result<Vec<PathBuf>> {
    let mut files = record
        .files
        .iter()
        .map(|f| installer::safe_relative(&f.path))
        .collect::<Result<Vec<_>>>()?;
    files.extend(new.map(Path::to_path_buf));
    Ok(keeper.unknown(files))
}

/// `asked`, what GOG says of the installed build, or `None` when it does not offer it any more:
/// the files nothing tells of are then taken as the person's. Not reaching GOG for now is an error,
/// rather than a copy of every file replaced.
fn offered<T>(asked: Result<T>) -> Result<Option<T>> {
    match asked {
        Ok(found) => Ok(Some(found)),
        Err(e) if e.is_temporary() => Err(e),
        Err(e) => {
            tracing::warn!("the installed build cannot be compared with: {e}");
            Ok(None)
        }
    }
}

/// Brings the files under `dir` from `old` to `set`, those the person changed copied by `keeper`
/// right before they go. Refused before anything changes when one of those cannot be copied, or
/// when the disk cannot hold the copies and the new files. `begin` is called once: just before the
/// first file changes, or once every file is checked when none has to.
pub(crate) async fn apply_update<S: crate::galaxy::ContentSource>(
    dl: &Download<'_, S>,
    set: &installer::FileSet,
    old: &InstallRecord,
    dir: &Path,
    patches: &[crate::patches::FilePatch],
    keeper: &Arc<Keeper>,
    begin: &(dyn Fn() -> Result<()> + Sync),
) -> Result<UpdateReport> {
    let at_stake = unknown_files(keeper, old, set.files.iter().map(|(p, _)| p.as_path()))?;
    keeper.ready(at_stake, dl.needed(set, dir), dl.free_space)?;
    let begin = once(begin);
    let patched = crate::patches::apply_all(
        dl.source, patches, set, old, dir, keeper, &dl.cancel, &begin,
    )
    .await?;
    // Windows sees differently cased paths as one file.
    let kept: HashSet<String> = set
        .files
        .iter()
        .map(|(p, _)| p.to_string_lossy().to_lowercase())
        .collect();
    let dropped = obsolete(old, |rel| {
        kept.contains(&rel.to_string_lossy().to_lowercase())
    })?;
    // They go just before the first new file or folder is made (after the patches, which can read
    // them): a file can become a folder, or a folder a file.
    let (removed, tried) = (OnceCell::new(), AtomicBool::new(false));
    let clear = || -> BoxFuture<'_, Result<()>> {
        let remove = remove_obsolete(&dropped, dir, keeper, &dl.cancel, &begin);
        Box::pin(remove_once(&removed, &tried, remove))
    };
    let checked = dl.replace_bad(set, dir, Some(keeper), &clear).await?;
    clear().await?;
    Ok(UpdateReport {
        downloaded: checked.bad,
        reused_bytes: checked.reused_bytes,
        patched: patched.files,
        patch_bytes: patched.delta_bytes,
        removed: removed.into_inner().unwrap_or_default(),
        copies: keeper.copies(),
        ..Default::default()
    })
}

/// `apply_update` for a Linux build, from GOG's offline installers.
pub(crate) async fn apply_linux_update<S: linux::Source>(
    dl: &linux::LinuxDownload<'_, S>,
    set: &linux::LinuxSet,
    old: &InstallRecord,
    dir: &Path,
    keeper: &Arc<Keeper>,
    begin: &(dyn Fn() -> Result<()> + Sync),
) -> Result<UpdateReport> {
    let at_stake = unknown_files(keeper, old, set.paths())?;
    keeper.ready(at_stake, dl.needed(set, dir), dl.free_space)?;
    let kept: HashSet<&Path> = set.paths().collect();
    let dropped = obsolete(old, |rel| kept.contains(rel))?;
    // As in `apply_update`, before the first new file, folder or link is made.
    let (removed, tried) = (OnceCell::new(), AtomicBool::new(false));
    let clear = || -> BoxFuture<'_, Result<()>> {
        let remove = remove_obsolete(&dropped, dir, keeper, &dl.cancel, begin);
        Box::pin(remove_once(&removed, &tried, remove))
    };
    let checked = dl.replace_bad(set, dir, Some(keeper), &clear).await?;
    clear().await?;
    Ok(UpdateReport {
        downloaded: checked.bad,
        removed: removed.into_inner().unwrap_or_default(),
        copies: keeper.copies(),
        ..Default::default()
    })
}

/// Fills `removed` with what `remove` gives, for the first caller; the others wait for it. When it
/// fails it is not tried again by those that waited, one for each file of the build: the update has
/// stopped, on the error the first caller got.
async fn remove_once(
    removed: &OnceCell<Vec<PathBuf>>,
    tried: &AtomicBool,
    remove: impl Future<Output = Result<Vec<PathBuf>>>,
) -> Result<()> {
    let once = || async {
        if tried.swap(true, Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        remove.await
    };
    removed.get_or_try_init(once).await.map(drop)
}

/// `begin`, run by the first call only, or by the next ones until it succeeds.
fn once(begin: &(dyn Fn() -> Result<()> + Sync)) -> impl Fn() -> Result<()> + Sync + '_ {
    let begun = std::sync::Mutex::new(false);
    move || {
        let mut begun = begun.lock().unwrap();
        if !*begun {
            begin()?;
            *begun = true;
        }
        Ok(())
    }
}

/// The files `old` lists that are not `kept`: those the game no longer has.
pub(crate) fn obsolete(old: &InstallRecord, kept: impl Fn(&Path) -> bool) -> Result<Vec<PathBuf>> {
    let mut files = old
        .files
        .iter()
        .map(|f| installer::safe_relative(&f.path))
        .collect::<Result<Vec<_>>>()?;
    files.retain(|rel| !kept(rel));
    Ok(files)
}

/// Deletes `files`, which the game no longer has (`obsolete`), and the folders they leave empty,
/// each that the person changed copied by `keeper` right before. `begin` is called before the
/// first. Stops between two files when `cancel` is.
pub(crate) async fn remove_obsolete(
    files: &[PathBuf],
    dir: &Path,
    keeper: &Arc<Keeper>,
    cancel: &CancellationToken,
    begin: &(dyn Fn() -> Result<()> + Sync),
) -> Result<Vec<PathBuf>> {
    for rel in files {
        installer::refuse_outside(dir, &dir.join(rel))?;
    }
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    begin()?;
    let (files, dir) = (files.to_vec(), dir.to_path_buf());
    let (keeper, cancel) = (keeper.clone(), cancel.clone());
    crate::fsutil::in_background(move || {
        let mut removed = Vec::new();
        for rel in files {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let path = dir.join(&rel);
            installer::refuse_outside(&dir, &path)?;
            keeper.keep(&rel)?;
            if Seen::of(&path).is_some() {
                crate::platform::make_replaceable(&path)
                    .and_then(|()| crate::platform::remove_file_or_link(&path))
                    .map_err(|e| Error::io(format!("delete {}", path.display()), e))?;
                removed.push(rel);
                let mut parent = path.parent();
                while let Some(p) = parent.filter(|p| *p != dir) {
                    if std::fs::remove_dir(p).is_err() {
                        break;
                    }
                    parent = p.parent();
                }
            }
        }
        Ok(removed)
    })
    .await
}

fn remove_empty_dirs(dir: &Path) -> Result<bool> {
    let mut empty = true;
    for entry in
        std::fs::read_dir(dir).map_err(|e| Error::io(format!("list {}", dir.display()), e))?
    {
        let entry = entry.map_err(|e| Error::io(format!("list {}", dir.display()), e))?;
        let ft = entry.file_type().map_err(|e| Error::io("stat", e))?;
        if ft.is_dir() && remove_empty_dirs(&entry.path())? {
            std::fs::remove_dir(entry.path())
                .map_err(|e| Error::io(format!("delete {}", entry.path().display()), e))?;
        } else {
            empty = false;
        }
    }
    Ok(empty)
}

fn leftovers(root: &Path, dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            out.extend(leftovers(root, &path));
        } else {
            out.push(path.strip_prefix(root).unwrap_or(&path).to_path_buf());
        }
    }
    out.sort();
    out
}

pub(crate) fn copy_dir(src: &Path, dst: &Path) -> Result<()> {
    crate::paths::ensure_dir(dst)?;
    for entry in
        std::fs::read_dir(src).map_err(|e| Error::io(format!("list {}", src.display()), e))?
    {
        let entry = entry.map_err(|e| Error::io(format!("list {}", src.display()), e))?;
        let ft = entry.file_type().map_err(|e| Error::io("stat", e))?;
        let to = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else if ft.is_file() {
            std::fs::copy(entry.path(), &to)
                .map_err(|e| Error::io(format!("copy {}", entry.path().display()), e))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::Platform;
    use crate::installer::RecordedFile;
    use crate::runner::Runner;

    struct Env {
        root: PathBuf,
        dirs: Dirs,
        db: Db,
    }

    impl Env {
        fn new(name: &str, record: bool) -> Env {
            let root =
                std::env::temp_dir().join(format!("slatty-maint-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let dirs = Dirs::under(&root.join("app"));
            let db = Db::in_memory().unwrap();
            let game = root.join("games/Game");
            std::fs::create_dir_all(game.join("data")).unwrap();
            std::fs::create_dir_all(game.join("saves")).unwrap();
            std::fs::write(game.join("Game.exe"), b"exe").unwrap();
            std::fs::write(game.join("data/a.pak"), b"pak").unwrap();
            std::fs::write(game.join("saves/slot1.sav"), b"my progress").unwrap();
            let prefix = dirs.data.join("prefixes/1");
            std::fs::create_dir_all(prefix.join("drive_c/users/steamuser/Documents")).unwrap();
            std::fs::write(
                prefix.join("drive_c/users/steamuser/Documents/save.dat"),
                b"prefix save",
            )
            .unwrap();
            Install {
                umu_id: None,
                isolated: false,
                game_id: "1".into(),
                title: "[FAKE] Game".into(),
                platform: Platform::Windows,
                path: game.clone(),
                client_id: None,
                runner: Runner::Umu {
                    proton: "/p".into(),
                    prefix,
                },
            }
            .save(&db)
            .unwrap();
            if record {
                InstallRecord {
                    build_id: "b".into(),
                    version: "1".into(),
                    language: "en-US".into(),
                    path: Some(game),
                    dlcs: vec![],
                    setup_build: None,
                    setup_failures: 0,
                    examined: true,
                    files: ["Game.exe", "data/a.pak"]
                        .iter()
                        .map(|p| RecordedFile {
                            path: p.to_string(),
                            size: 3,
                            modified: Seen::of(&root.join("games/Game").join(p))
                                .map(|s| s.modified),
                        })
                        .collect(),
                }
                .save(&dirs, "1")
                .unwrap();
            }
            Env { root, dirs, db }
        }

        fn game(&self) -> PathBuf {
            self.root.join("games/Game")
        }
    }

    /// A folder of the game replaced with a link out of it (a junction on Windows).
    #[test]
    fn uninstall_refuses_an_escaping_parent_before_deleting_any_file() {
        let env = Env::new("escaping-uninstall", true);
        let outside = env.root.join("outside");
        std::fs::rename(env.game().join("data"), &outside).unwrap();
        crate::platform::link_folder(&outside, &env.game().join("data"));
        let result = uninstall(&env.db, &env.dirs, "1", false);
        assert!(matches!(result, Err(Error::Refused(_))));
        assert!(env.game().join("Game.exe").exists());
        assert_eq!(std::fs::read(outside.join("a.pak")).unwrap(), b"pak");
        assert!(Install::get(&env.db, "1").unwrap().is_some());
    }

    /// A file of the game left read-only (by the game or its setup) is uninstalled all the same,
    /// on Windows too, which refuses to delete a read-only file: never a folder half deleted
    /// with the game still installed.
    #[test]
    fn a_read_only_file_of_the_game_is_uninstalled() {
        let env = Env::new("read-only-file", true);
        std::fs::remove_dir_all(env.game().join("saves")).unwrap();
        let exe = env.game().join("Game.exe");
        let mut permissions = std::fs::metadata(&exe).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&exe, permissions).unwrap();
        let r = uninstall(&env.db, &env.dirs, "1", false).unwrap();
        assert_eq!(r.removed_files, 2);
        assert!(!exe.exists());
        assert!(Install::get(&env.db, "1").unwrap().is_none());
    }

    /// A file the game installed, replaced with a link to a folder out of it (a junction on
    /// Windows): the person's change, which uninstalling leaves, as what it leads to.
    #[test]
    fn a_link_in_place_of_an_installed_file_stays_and_is_not_followed() {
        let env = Env::new("linked-file", true);
        let outside = env.root.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("kept"), b"kept").unwrap();
        std::fs::remove_file(env.game().join("Game.exe")).unwrap();
        crate::platform::link_folder(&outside, &env.game().join("Game.exe"));
        let r = uninstall(&env.db, &env.dirs, "1", false).unwrap();
        assert_eq!(r.removed_files, 1, "a.pak");
        assert!(std::fs::symlink_metadata(env.game().join("Game.exe")).is_ok());
        assert_eq!(std::fs::read(outside.join("kept")).unwrap(), b"kept");
        assert!(Install::get(&env.db, "1").unwrap().is_none());
    }

    #[tokio::test]
    async fn obsolete_files_cannot_be_deleted_through_an_escaping_parent() {
        let env = Env::new("escaping-obsolete", true);
        let outside = env.root.join("outside");
        std::fs::rename(env.game().join("data"), &outside).unwrap();
        crate::platform::link_folder(&outside, &env.game().join("data"));
        let record = InstallRecord::load(&env.dirs, "1").unwrap().unwrap();
        let keeper = Keeper::new(&env.dirs, "1", &env.game(), &record.files).unwrap();
        let files = obsolete(&record, |_| false).unwrap();
        let cancel = CancellationToken::new();
        let removed = remove_obsolete(&files, &env.game(), &keeper, &cancel, &|| Ok(())).await;
        assert!(matches!(removed, Err(Error::Refused(_))), "{removed:?}");
        assert!(env.game().join("Game.exe").exists());
        assert_eq!(std::fs::read(outside.join("a.pak")).unwrap(), b"pak");
    }

    impl Drop for Env {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn removes_installed_files_but_keeps_saves_in_the_game_folder() {
        let env = Env::new("keep", true);
        let r = uninstall(&env.db, &env.dirs, "1", false).unwrap();
        assert_eq!(r.removed_files, 2);
        assert_eq!(r.kept, vec![PathBuf::from("saves/slot1.sav")]);
        assert!(!r.folder_removed);
        assert_eq!(
            std::fs::read(env.game().join("saves/slot1.sav")).unwrap(),
            b"my progress"
        );
        assert!(!env.game().join("data").exists());
        assert!(
            env.dirs.data.join("prefixes/1/drive_c").exists(),
            "prefix kept by default"
        );
        assert!(Install::get(&env.db, "1").unwrap().is_none());
    }

    /// A file the person changed since Slatty wrote it (a mod's) stays when the game is
    /// uninstalled, listed with those kept: Slatty deletes a file only as it left it.
    #[test]
    fn uninstall_keeps_a_file_the_person_changed() {
        let env = Env::new("changed-uninstall", true);
        std::fs::write(env.game().join("data/a.pak"), b"[FAKE] mod").unwrap();
        let r = uninstall(&env.db, &env.dirs, "1", false).unwrap();
        assert_eq!(r.removed_files, 1);
        assert_eq!(r.kept, ["data/a.pak", "saves/slot1.sav"].map(PathBuf::from));
        assert_eq!(
            std::fs::read(env.game().join("data/a.pak")).unwrap(),
            b"[FAKE] mod"
        );
        assert!(!env.game().join("Game.exe").exists());
        assert!(Install::get(&env.db, "1").unwrap().is_none());
    }

    /// A file changed after the uninstall listed it (while the prefix was being copied) stays: its
    /// state is compared right before it is deleted.
    #[test]
    fn a_file_changed_once_listed_is_not_deleted() {
        let env = Env::new("changed-late", true);
        let as_left = ["Game.exe", "data/a.pak"].map(|p| {
            let seen = Seen::of(&env.game().join(p)).unwrap();
            (PathBuf::from(p), seen)
        });
        std::fs::write(env.game().join("data/a.pak"), b"[FAKE] mod").unwrap();
        let mut report = UninstallReport::default();
        delete_listed(&env.game(), &as_left, &mut report).unwrap();
        assert_eq!(report.removed_files, 1);
        assert_eq!(
            std::fs::read(env.game().join("data/a.pak")).unwrap(),
            b"[FAKE] mod"
        );
    }

    /// Nothing in the record says how the files were (0.2.0 wrote it): any of them may be the
    /// person's, so uninstalling is refused until a whole check has looked at them, then deletes
    /// those found right and keeps the others. One cut short leaves it refused: it would delete a
    /// few files and leave the game. With nothing of them left on the disk, nothing is at stake.
    #[test]
    fn a_game_whose_files_were_never_noted_is_not_uninstalled_before_a_check() {
        let env = Env::new("never-noted", true);
        let file = InstallRecord::file(&env.dirs, "1");
        std::fs::write(
            &file,
            r#"{"build_id": "b", "version": "1", "language": "en-US", "files":
                [{"path": "Game.exe", "size": 3}, {"path": "data/a.pak", "size": 3}]}"#,
        )
        .unwrap();
        let refused = || {
            let refused = uninstall(&env.db, &env.dirs, "1", false).unwrap_err();
            let told = "verify or update the game first";
            assert!(refused.to_string().contains(told), "{refused}");
            assert!(env.game().join("Game.exe").exists());
            assert!(Install::get(&env.db, "1").unwrap().is_some());
        };
        refused();

        // What a check does with the files it finds right: a.pak is the person's.
        let record = InstallRecord::load(&env.dirs, "1").unwrap().unwrap();
        let keeper = Keeper::new(&env.dirs, "1", &env.game(), &record.files).unwrap();
        keeper.note_written(Path::new("Game.exe"));
        note_files(&env.dirs, "1", &keeper, false);
        refused();
        note_files(&env.dirs, "1", &keeper, true);
        let r = uninstall(&env.db, &env.dirs, "1", false).unwrap();
        assert_eq!(r.removed_files, 1);
        assert!(!env.game().join("Game.exe").exists());
        assert!(env.game().join("data/a.pak").exists());

        let gone = Env::new("never-noted-gone", true);
        let mut record = InstallRecord::load(&gone.dirs, "1").unwrap().unwrap();
        record.examined = false;
        for f in &mut record.files {
            f.modified = None;
        }
        record.save(&gone.dirs, "1").unwrap();
        std::fs::remove_dir_all(gone.game()).unwrap();
        assert!(uninstall(&gone.db, &gone.dirs, "1", false).is_ok());
    }

    /// Gives the file at `path` a format no build knows yet, readable from `readable_from`, and a
    /// field of its own.
    fn made_newer(path: &Path, readable_from: u32) -> Vec<u8> {
        let mut json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        json["format"] = 1000.into();
        json["readable_from"] = readable_from.into();
        json["new_field"] = "[FAKE]".into();
        let raw = serde_json::to_vec(&json).unwrap();
        std::fs::write(path, &raw).unwrap();
        raw
    }

    /// Everything that would rewrite or delete what is kept of game `id`, each refused.
    async fn refuses_every_change(env: &Env, id: &str) {
        let newer = |e: Error| {
            assert!(
                matches!(&e, Error::Unsupported(m) if m.contains("newer")),
                "{e}"
            );
        };
        let http = Client::new();
        let tokens = Tokens {
            user_id: "1".into(),
            access_token: crate::secret::Secret::new("[FAKE]"),
            refresh_token: crate::secret::Secret::new("[FAKE]"),
            expires_at: i64::MAX,
        };
        let (db, dirs, cancel) = (&env.db, &env.dirs, CancellationToken::new());
        newer(uninstall(db, dirs, id, false).unwrap_err());
        newer(forget(db, dirs, id).unwrap_err());
        if crate::store::epic_app(id).is_some() {
            use crate::epic::install;
            let repaired = install::check(db, dirs, &http, id, true, &|_| {}, cancel.clone()).await;
            newer(repaired.unwrap_err());
            newer(
                install::update(db, dirs, &http, id, &|_| {}, cancel)
                    .await
                    .unwrap_err(),
            );
        } else {
            let repaired = check(db, dirs, &http, &tokens, id, true, &|_| {}, cancel.clone()).await;
            newer(repaired.unwrap_err());
            for change in [
                Change::Update,
                Change::Build("2".into()),
                Change::Language("fr-FR".into()),
                Change::Dlcs(vec!["2".into()]),
            ] {
                let changed = reconfigure(
                    db,
                    dirs,
                    &http,
                    &tokens,
                    id,
                    change,
                    &|_| {},
                    cancel.clone(),
                )
                .await;
                newer(changed.unwrap_err());
            }
            let install = Install::get(db, id).unwrap().unwrap();
            let supervisor = Path::new("/unused");
            let setup =
                crate::setup::run(dirs, &http, &tokens, &install, supervisor, true, &|_| {}).await;
            newer(setup.map(|_| ()).unwrap_err());
        }
        assert!(auto_update_candidates(db, dirs).unwrap().is_empty());
    }

    /// A record a newer Slatty wrote, saying this one may read it: read, never rewritten nor
    /// deleted, with everything that would refused before anything changes.
    #[tokio::test]
    async fn a_newer_record_is_read_and_never_rewritten() {
        let env = Env::new("newer-record", true);
        let file = InstallRecord::file(&env.dirs, "1");
        let raw = made_newer(&file, 1);
        let record = InstallRecord::load(&env.dirs, "1").unwrap().unwrap();
        assert_eq!(record.files.len(), 2);
        refuses_every_change(&env, "1").await;
        assert!(record.save(&env.dirs, "1").is_err());
        // Verifying reads the game all the same, and notes nothing over it.
        let keeper = Keeper::new(&env.dirs, "1", &env.game(), &[]).unwrap();
        keeper.note_written(Path::new("Game.exe"));
        note_files(&env.dirs, "1", &keeper, true);
        assert_eq!(std::fs::read(&file).unwrap(), raw);
        assert!(env.game().join("Game.exe").exists());
        assert!(Install::get(&env.db, "1").unwrap().is_some());
    }

    /// One that does not let this build read it is not read, and kept.
    #[tokio::test]
    async fn a_newer_record_that_cannot_be_read_is_refused_and_kept() {
        let env = Env::new("unreadable-record", true);
        let file = InstallRecord::file(&env.dirs, "1");
        let raw = made_newer(&file, 1000);
        let refused = InstallRecord::load(&env.dirs, "1").unwrap_err();
        assert!(matches!(refused, Error::Unsupported(_)), "{refused}");
        refuses_every_change(&env, "1").await;
        assert_eq!(std::fs::read(&file).unwrap(), raw);
    }

    /// An Epic game has two files: the stricter decides, whichever it is.
    #[tokio::test]
    async fn an_epic_game_takes_the_stricter_of_its_two_files() {
        for newer_record in [true, false] {
            let env = Env::new(&format!("epic-newer-{newer_record}"), true);
            let install = Install {
                game_id: "epic-Fake".into(),
                ..Install::get(&env.db, "1").unwrap().unwrap()
            };
            install.save(&env.db).unwrap();
            Install::remove(&env.db, "1").unwrap();
            let record = InstallRecord::load(&env.dirs, "1").unwrap().unwrap();
            record.save(&env.dirs, "epic-Fake").unwrap();
            let kept = env.dirs.data.join("epic/epic-Fake.json");
            std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
            std::fs::write(
                &kept,
                r#"{"app_name": "Fake", "namespace": "n", "catalog_item_id": "c",
                    "build_version": "1", "launch_exe": "Game.exe", "launch_command": ""}"#,
            )
            .unwrap();
            let access = || installer::access(&env.dirs, "epic-Fake");
            assert_eq!(access().unwrap(), Access::Write);
            let file = match newer_record {
                true => InstallRecord::file(&env.dirs, "epic-Fake"),
                false => kept,
            };
            let raw = made_newer(&file, 1);
            assert_eq!(access().unwrap(), Access::ReadOnly);
            refuses_every_change(&env, "epic-Fake").await;
            assert_eq!(std::fs::read(&file).unwrap(), raw);
            made_newer(&file, 1000);
            assert!(matches!(access(), Err(Error::Unsupported(_))));
        }
    }

    /// A game folder moved to another disk and linked back (a junction on Windows): uninstalling
    /// it deletes its files there, then the folder emptied and the link, instead of failing on the
    /// link for good with the game still registered.
    #[test]
    fn a_game_folder_linked_from_elsewhere_is_uninstalled() {
        let env = Env::new("linked-folder", true);
        std::fs::remove_dir_all(env.game().join("saves")).unwrap();
        let elsewhere = env.root.join("elsewhere");
        std::fs::rename(env.game(), &elsewhere).unwrap();
        crate::platform::link_folder(&elsewhere, &env.game());
        let r = uninstall(&env.db, &env.dirs, "1", false).unwrap();
        assert_eq!(r.removed_files, 2);
        assert!(r.folder_removed);
        assert!(!elsewhere.exists());
        assert!(std::fs::symlink_metadata(env.game()).is_err());
        assert!(Install::get(&env.db, "1").unwrap().is_none());
    }

    /// A game's folder emptied of its files but that cannot be removed (a mount point, a parent
    /// that cannot be written) stays: the game is uninstalled all the same, rather than left
    /// installed without its files, every attempt failing the same way.
    #[cfg(unix)]
    #[test]
    fn a_game_whose_emptied_folder_cannot_be_removed_is_uninstalled() {
        use std::os::unix::fs::PermissionsExt;
        let env = Env::new("folder-stays", true);
        std::fs::remove_dir_all(env.game().join("saves")).unwrap();
        let parent = env.game().parent().unwrap().to_path_buf();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o555)).unwrap();
        let r = uninstall(&env.db, &env.dirs, "1", false);
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
        let r = r.unwrap();
        assert_eq!(r.removed_files, 2);
        assert!(!r.folder_removed, "the empty folder stays");
        assert!(env.game().is_dir());
        assert!(Install::get(&env.db, "1").unwrap().is_none());
    }

    #[test]
    fn deleting_the_prefix_backs_up_its_user_folder_first() {
        let env = Env::new("prefix", true);
        std::fs::remove_dir_all(env.game().join("saves")).unwrap();
        // Left by an install that could not delete it: Slatty's own file.
        std::fs::write(env.game().join(installer::STAGED_MARK), "").unwrap();
        let r = uninstall(&env.db, &env.dirs, "1", true).unwrap();
        assert!(r.folder_removed && r.prefix_removed);
        let backup = r.prefix_backup.unwrap();
        assert_eq!(
            std::fs::read(backup.join("steamuser/Documents/save.dat")).unwrap(),
            b"prefix save"
        );
        assert!(!env.dirs.data.join("prefixes/1").exists());
    }

    /// Saves outside the user folder go with the prefix too: a Unity game's progress in Wine's
    /// registry (`user.reg`), a game saving in `C:\ProgramData`. They are copied first as well.
    #[test]
    fn deleting_the_prefix_backs_up_its_registry_and_program_data() {
        let env = Env::new("prefix-registry", true);
        let prefix = env.dirs.data.join("prefixes/1");
        std::fs::write(prefix.join("user.reg"), b"[FAKE] progress").unwrap();
        std::fs::create_dir_all(prefix.join("drive_c/ProgramData/[FAKE]")).unwrap();
        std::fs::write(
            prefix.join("drive_c/ProgramData/[FAKE]/save.dat"),
            b"[FAKE] slot",
        )
        .unwrap();
        uninstall(&env.db, &env.dirs, "1", true).unwrap();
        let backups = env.dirs.data.join("backups/prefixes/1");
        let found = |rel: &str| {
            std::fs::read_dir(&backups)
                .unwrap()
                .flatten()
                .find_map(|e| std::fs::read(e.path().join(rel)).ok())
        };
        assert_eq!(found("user.reg").as_deref(), Some(&b"[FAKE] progress"[..]));
        assert_eq!(
            found("ProgramData/[FAKE]/save.dat").as_deref(),
            Some(&b"[FAKE] slot"[..])
        );
    }

    /// The prefix's user folder is a link out of the prefix (a game writes its prefix): the
    /// backup would copy where it leads, and the uninstall stops before deleting anything.
    #[cfg(unix)]
    #[test]
    fn a_prefix_whose_user_folder_leads_out_of_it_is_not_backed_up_nor_deleted() {
        let env = Env::new("prefix-link", true);
        let prefix = env.dirs.data.join("prefixes/1");
        let outside = env.root.join("outside");
        std::fs::rename(prefix.join("drive_c/users"), &outside).unwrap();
        std::os::unix::fs::symlink(&outside, prefix.join("drive_c/users")).unwrap();
        let result = uninstall(&env.db, &env.dirs, "1", true);
        assert!(matches!(result, Err(Error::Refused(_))), "{result:?}");
        assert!(!env.dirs.data.join("backups").exists());
        assert!(env.game().join("Game.exe").exists());
        assert!(prefix.join("drive_c").exists());
        assert!(Install::get(&env.db, "1").unwrap().is_some());
    }

    /// A game folder gone (its network share not mounted, its drive unplugged) is not filled
    /// again where it was: verify, repair, an update or a content change would download the whole
    /// game onto the empty mount point, or leave it marked mid-update. Nothing is asked of GOG
    /// either (here, an address that cannot answer).
    #[tokio::test]
    async fn a_game_whose_folder_is_gone_is_neither_checked_nor_updated() {
        let env = Env::new("gone", true);
        std::fs::remove_dir_all(env.game()).unwrap();
        let http = Client::builder()
            .proxy(reqwest::Proxy::all("http://127.0.0.1:9").unwrap())
            .build()
            .unwrap();
        let tokens = Tokens {
            user_id: "1".into(),
            access_token: crate::secret::Secret::new("[FAKE]"),
            refresh_token: crate::secret::Secret::new("[FAKE]"),
            expires_at: i64::MAX,
        };
        let missing = |e: &Error| matches!(e, Error::NotFound(m) if m.contains("mounted"));
        // Gone, then an empty folder: a mount point left behind by a drive not mounted.
        for empty in [false, true] {
            if empty {
                std::fs::create_dir_all(env.game()).unwrap();
            }
            for repair in [false, true] {
                let checked = check(
                    &env.db,
                    &env.dirs,
                    &http,
                    &tokens,
                    "1",
                    repair,
                    &|_| {},
                    CancellationToken::new(),
                )
                .await;
                assert!(checked.as_ref().is_err_and(missing), "{:?}", checked.err());
            }
            for change in [Change::Update, Change::Language("fr-FR".into())] {
                let updated = reconfigure(
                    &env.db,
                    &env.dirs,
                    &http,
                    &tokens,
                    "1",
                    change,
                    &|_| {},
                    CancellationToken::new(),
                )
                .await;
                assert!(updated.as_ref().is_err_and(missing), "{:?}", updated.err());
            }
        }
        assert_eq!(std::fs::read_dir(env.game()).unwrap().count(), 0);
        assert!(InstallJob::load(&env.db, "1").unwrap().is_none());
    }

    /// Only the game's own prefix is ever deleted: a runner naming the folder of every prefix,
    /// another game's prefix or a path climbing out of one (a game imported with such a
    /// `--prefix`) is refused before anything is deleted.
    #[test]
    fn only_the_games_own_prefix_is_deleted() {
        let env = Env::new("other-prefix", true);
        let other = env.dirs.data.join("prefixes/2/drive_c/users/steamuser");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("save.dat"), b"other save").unwrap();
        for prefix in ["prefixes", "prefixes/2", "prefixes/1/.."] {
            let mut install = Install::get(&env.db, "1").unwrap().unwrap();
            install.runner = Runner::Umu {
                proton: "/p".into(),
                prefix: env.dirs.data.join(prefix),
            };
            install.save(&env.db).unwrap();
            let result = uninstall(&env.db, &env.dirs, "1", true);
            assert!(
                matches!(result, Err(Error::Refused(_))),
                "{prefix}: {result:?}"
            );
            assert_eq!(
                std::fs::read(other.join("save.dat")).unwrap(),
                b"other save",
                "{prefix}"
            );
            assert!(env.game().join("Game.exe").exists(), "{prefix}");
        }
    }

    #[test]
    fn games_on_their_newest_build_are_updated_without_asking_not_older_ones_chosen() {
        let env = Env::new("auto", true);
        // Not installed by slatty (no record): never.
        Install {
            game_id: "2".into(),
            title: "[FAKE] Imported".into(),
            ..Install::get(&env.db, "1").unwrap().unwrap()
        }
        .save(&env.db)
        .unwrap();
        // A record that cannot be read leaves that game out, not every game.
        Install {
            game_id: "3".into(),
            title: "[FAKE] Damaged record".into(),
            ..Install::get(&env.db, "1").unwrap().unwrap()
        }
        .save(&env.db)
        .unwrap();
        std::fs::write(InstallRecord::file(&env.dirs, "3"), b"{").unwrap();
        // An Epic game's are looked for at Epic (`epic::install::check_update`).
        Install {
            game_id: "epic-Fake".into(),
            ..Install::get(&env.db, "1").unwrap().unwrap()
        }
        .save(&env.db)
        .unwrap();
        InstallRecord::load(&env.dirs, "1")
            .unwrap()
            .unwrap()
            .save(&env.dirs, "epic-Fake")
            .unwrap();
        let mut ids = auto_update_candidates(&env.db, &env.dirs).unwrap();
        ids.sort();
        assert_eq!(ids, ["1", "epic-Fake"]);
        crate::settings::set_held_back(&env.db, "1", true).unwrap();
        assert_eq!(
            auto_update_candidates(&env.db, &env.dirs).unwrap(),
            ["epic-Fake"]
        );
        crate::settings::set_held_back(&env.db, "1", false).unwrap();
        crate::settings::set_auto_update(&env.db, false).unwrap();
        assert!(
            auto_update_candidates(&env.db, &env.dirs)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn choosing_an_older_build_holds_a_game_back_and_updating_releases_it() {
        assert_eq!(held_after(&Change::Build("old".into()), false), Some(true));
        assert_eq!(held_after(&Change::Build("new".into()), true), Some(false));
        assert_eq!(held_after(&Change::Update, true), Some(false));
        // A language or DLC change on the build installed leaves the choice as it was, even
        // when GOG has a newer build by then.
        assert_eq!(held_after(&Change::Language("fr".into()), false), None);
        assert_eq!(held_after(&Change::Dlcs(vec![]), false), None);
    }

    #[test]
    fn an_uninstalled_game_is_no_longer_held_back() {
        let env = Env::new("held", true);
        crate::settings::set_held_back(&env.db, "1", true).unwrap();
        uninstall(&env.db, &env.dirs, "1", false).unwrap();
        assert!(!crate::settings::held_back(&env.db, "1").unwrap());
    }

    /// A game's logs hold what it printed: they go with it.
    #[test]
    fn an_uninstalled_game_leaves_no_log() {
        let env = Env::new("logs", true);
        std::fs::create_dir_all(env.dirs.logs()).unwrap();
        let log = crate::logs::of_game(&env.dirs, "game", "1");
        std::fs::write(&log, b"[FAKE] ticket").unwrap();
        crate::logs::start_run(&log);
        std::fs::write(crate::logs::of_game(&env.dirs, "setup", "1"), b"setup").unwrap();
        uninstall(&env.db, &env.dirs, "1", false).unwrap();
        assert_eq!(std::fs::read_dir(env.dirs.logs()).unwrap().count(), 0);
    }

    #[test]
    fn the_home_folder_of_an_isolated_game_outlives_its_uninstall() {
        let env = Env::new("home", true);
        let home = crate::runner::isolated_home(&env.dirs, "1").unwrap();
        std::fs::create_dir_all(home.join(".local/share/Game")).unwrap();
        std::fs::write(home.join(".local/share/Game/save"), b"linux save").unwrap();
        uninstall(&env.db, &env.dirs, "1", true).unwrap();
        assert_eq!(
            std::fs::read(home.join(".local/share/Game/save")).unwrap(),
            b"linux save"
        );
    }

    /// The prefix's user folder cannot be backed up (a full disk, here a file in the way): the
    /// uninstall stops before deleting anything, rather than leaving the game half removed.
    #[test]
    fn a_prefix_that_cannot_be_backed_up_leaves_the_game_installed() {
        let env = Env::new("prefix-backup-fails", true);
        std::fs::create_dir_all(env.dirs.data.join("backups")).unwrap();
        std::fs::write(env.dirs.data.join("backups/prefixes"), b"in the way").unwrap();
        assert!(uninstall(&env.db, &env.dirs, "1", true).is_err());
        assert!(env.game().join("Game.exe").exists());
        assert!(env.game().join("data/a.pak").exists());
        assert!(env.dirs.data.join("prefixes/1/drive_c/users").is_dir());
        assert!(Install::get(&env.db, "1").unwrap().is_some());
    }

    /// Forgetting a game leaves its folder and prefix, and takes what Slatty kept of it
    /// (its install record, GOG's support files, an unfinished update): a game imported later under
    /// its id is not taken for the one it installed. Never while another operation runs on it.
    #[test]
    fn forgetting_a_game_drops_what_slatty_kept_of_it_but_never_its_files() {
        let env = Env::new("forget", true);
        let support = installer::support_dir(&env.dirs, "1");
        std::fs::create_dir_all(&support).unwrap();
        std::fs::write(support.join("script.ini"), b"[FAKE]").unwrap();
        InstallJob {
            game_id: "1".into(),
            build_id: "b2".into(),
            language: "en-US".into(),
            root: env.root.join("games"),
            directory: "Game".into(),
            state: UPDATING.into(),
            dlcs: vec![],
            proton: None,
        }
        .save(&env.db)
        .unwrap();
        let busy = crate::lock::game(&env.dirs, "1").unwrap();
        assert!(matches!(
            forget(&env.db, &env.dirs, "1"),
            Err(Error::Refused(_))
        ));
        assert!(Install::get(&env.db, "1").unwrap().is_some());
        drop(busy);

        assert_eq!(
            forget(&env.db, &env.dirs, "1").unwrap().title,
            "[FAKE] Game"
        );
        assert!(Install::get(&env.db, "1").unwrap().is_none());
        assert!(InstallRecord::load(&env.dirs, "1").unwrap().is_none());
        assert!(!support.exists());
        assert!(update_pending(&env.db, "1").unwrap().is_none());
        assert!(env.game().join("Game.exe").exists());
        assert!(env.dirs.data.join("prefixes/1/drive_c/users").is_dir());
    }

    /// A game added by hand has nothing to verify, update or uninstall from GOG: the refusal names
    /// `slatty remove`, which takes it out of the library, not `forget`, which refuses it.
    #[test]
    fn a_game_added_by_hand_is_pointed_to_remove() {
        let env = Env::new("added", false);
        let mut install = Install::get(&env.db, "1").unwrap().unwrap();
        install.game_id = "local-1".into();
        install.save(&env.db).unwrap();
        let refused = uninstall(&env.db, &env.dirs, "local-1", false)
            .unwrap_err()
            .to_string();
        assert!(refused.contains("`slatty remove local-1`"), "{refused}");
        assert!(!refused.contains("forget"), "{refused}");
        assert!(env.game().join("Game.exe").exists());
    }

    #[test]
    fn games_not_installed_by_slatty_are_never_deleted() {
        let env = Env::new("imported", false);
        assert!(matches!(
            uninstall(&env.db, &env.dirs, "1", true),
            Err(Error::Refused(_))
        ));
        assert!(env.game().join("Game.exe").exists());
        assert!(Install::get(&env.db, "1").unwrap().is_some());
    }

    #[test]
    fn running_game_cannot_be_uninstalled() {
        let env = Env::new("running", true);
        session::record_start(&env.db, "1", None).unwrap();
        assert!(matches!(
            uninstall(&env.db, &env.dirs, "1", false),
            Err(Error::Refused(_))
        ));
        assert!(env.game().join("Game.exe").exists());
    }

    #[test]
    fn a_game_busy_with_another_operation_is_left_alone() {
        let env = Env::new("busy", true);
        let busy = crate::lock::game(&env.dirs, "1").unwrap();
        assert!(matches!(
            uninstall(&env.db, &env.dirs, "1", false),
            Err(Error::Refused(_))
        ));
        assert!(env.game().join("Game.exe").exists());
        drop(busy);
        uninstall(&env.db, &env.dirs, "1", false).unwrap();
    }

    #[test]
    fn foreign_prefix_is_kept_even_when_asked() {
        let env = Env::new("foreign", true);
        let mut install = Install::get(&env.db, "1").unwrap().unwrap();
        let foreign = env.root.join("heroic-prefix");
        std::fs::create_dir_all(&foreign).unwrap();
        install.runner = Runner::Umu {
            proton: "/p".into(),
            prefix: foreign.clone(),
        };
        install.save(&env.db).unwrap();
        assert!(uninstall(&env.db, &env.dirs, "1", true).is_err());
        assert!(foreign.exists());
        assert!(
            env.game().join("Game.exe").exists(),
            "a refusal must not leave a half-done uninstall"
        );
    }

    /// An update the interface paused for a game is taken as cut off, resumed by itself (at the
    /// next start too), rather than as paused on request; one paused on request before stays so
    /// only until then.
    #[test]
    fn an_update_paused_for_a_game_resumes_by_itself() {
        let env = Env::new("paused-for-a-game", true);
        let job = |state: &str| InstallJob {
            game_id: "1".into(),
            build_id: "2".into(),
            language: "en-US".into(),
            root: env.root.join("games"),
            directory: "Game".into(),
            state: state.into(),
            dlcs: Vec::new(),
            proton: None,
        };
        job(UPDATE_PAUSED).save(&env.db).unwrap();
        resume_later(&env.db, &env.dirs, "1").unwrap();
        let saved = InstallJob::load(&env.db, "1").unwrap().unwrap();
        assert_eq!(saved.state, UPDATING);
        // Nothing to take up for a game that has no change under way.
        InstallJob::delete(&env.db, "1").unwrap();
        resume_later(&env.db, &env.dirs, "1").unwrap();
        assert!(InstallJob::load(&env.db, "1").unwrap().is_none());
        let _ = std::fs::remove_dir_all(&env.root);
    }
}
