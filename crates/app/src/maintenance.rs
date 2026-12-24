//! Verify, repair, update, uninstall, and language or DLC changes of an installed game.

use crate::task::Task;
use slatty_core::installer::{Checked, Copies, DlcChoice, Progress};
use slatty_core::maintenance::{Change, UninstallReport};
use tokio_util::sync::CancellationToken;

use crate::format::human_size;
use crate::notify::Kind;
use crate::work::{Told, progress_stream, stopped, tokens};
use crate::{App, Message, err};

#[derive(Default)]
pub struct MaintenanceView {
    pub busy: bool,
    pub lines: Vec<String>,
    pub confirm_uninstall: bool,
    pub update_available: bool,
    pub content: Option<ContentInfo>,
    /// Progress of a verify, repair or update, which `cancel` stops.
    pub progress: Option<Progress>,
    pub cancel: Option<CancellationToken>,
}

impl MaintenanceView {
    fn start(&mut self, line: &str) -> CancellationToken {
        let cancel = CancellationToken::new();
        self.busy = true;
        self.lines = vec![line.into()];
        self.progress = Some(Progress::default());
        self.cancel = Some(cancel.clone());
        cancel
    }

    fn finish(&mut self, lines: Vec<String>) {
        self.busy = false;
        self.lines = lines;
        self.progress = None;
        self.cancel = None;
    }
}

/// Language and DLC choices of an installed game, being edited.
#[derive(Debug, Clone)]
pub struct ContentInfo {
    /// The installed build, the one chosen, and the versions GOG offers.
    pub build_id: String,
    pub chosen_build: String,
    pub versions: Vec<crate::install::Version>,
    pub language: String,
    pub languages: Vec<String>,
    pub chosen_language: String,
    pub dlcs: Vec<DlcChoice>,
    pub chosen_dlcs: Vec<String>,
}

impl ContentInfo {
    pub fn installed_dlcs(&self) -> Vec<String> {
        self.dlcs
            .iter()
            .filter(|d| d.selected)
            .map(|d| d.id.clone())
            .collect()
    }

    pub fn dlcs_changed(&self) -> bool {
        let mut a = self.installed_dlcs();
        let mut b = self.chosen_dlcs.clone();
        a.sort();
        b.sort();
        a != b
    }
}

#[derive(Debug, Clone)]
pub enum MaintenanceMsg {
    Check(String, bool),
    /// `Err(None)` means stopped by the user.
    Checked(String, bool, Result<Checked, Option<String>>),
    Progress(String, Progress),
    /// Copies were made of files the person may have changed or added, by a repair or an update
    /// that then stopped, or by an install.
    Copied(String, Copies),
    Pause(String),
    AskUninstall(String),
    CancelUninstall(String),
    Uninstall(String, bool),
    Uninstalled(String, Result<UninstallReport, String>),
    CheckUpdate(String),
    UpdateChecked(String, Result<Option<String>, String>),
    Apply(String, Change),
    /// `Err(None)` means paused by the user.
    Updated(String, Result<String, Option<String>>),
    LoadContent(String),
    ContentLoaded(String, Result<ContentInfo, String>),
    ChooseLanguage(String, String),
    ChooseVersion(String, String),
    ToggleContentDlc(String, String),
}

impl App {
    pub fn update_maintenance(&mut self, msg: MaintenanceMsg) -> Task<Message> {
        let Some(core) = self.core.clone() else {
            return Task::none();
        };
        match msg {
            MaintenanceMsg::Check(game_id, repair) => {
                if self
                    .play
                    .as_ref()
                    .is_some_and(|p| p.running && p.game_id == game_id)
                {
                    self.notify_error("The game is running.".into());
                    return Task::none();
                }
                let cancel =
                    self.maintenance
                        .entry(game_id.clone())
                        .or_default()
                        .start(if repair {
                            "Repairing…"
                        } else {
                            "Checking…"
                        });
                let id = game_id.clone();
                return Task::run(
                    progress_stream(
                        async move |throttle| {
                            let result = async {
                                if slatty_core::store::epic_app(&game_id).is_some() {
                                    return slatty_core::epic::install::check(
                                        &core.db,
                                        &core.dirs,
                                        &core.http,
                                        &game_id,
                                        repair,
                                        &|p| throttle.report(Told::Progress(p)),
                                        cancel,
                                    )
                                    .await
                                    .map_err(|e| stopped(&throttle, e));
                                }
                                let tokens = tokens(&core).await.map_err(Some)?;
                                slatty_core::maintenance::check(
                                    &core.db,
                                    &core.dirs,
                                    &core.http,
                                    &tokens,
                                    &game_id,
                                    repair,
                                    &|p| throttle.report(Told::Progress(p)),
                                    cancel,
                                )
                                .await
                                .map_err(|e| stopped(&throttle, e))
                            }
                            .await;
                            Message::Maintenance(MaintenanceMsg::Checked(game_id, repair, result))
                        },
                        move |t| told(&id, t),
                    ),
                    |m| m,
                );
            }
            MaintenanceMsg::Progress(game_id, p) => {
                if let Some(v) = self.maintenance.get_mut(&game_id)
                    && v.busy
                {
                    v.progress = Some(p);
                }
            }
            MaintenanceMsg::Copied(game_id, copies) => {
                let text = format!("{}: {}", self.title_of(&game_id), copies_notice(&copies));
                self.notice = Some(crate::Notice { error: false, text });
            }
            MaintenanceMsg::Pause(game_id) => {
                if let Some(cancel) = self
                    .maintenance
                    .get(&game_id)
                    .and_then(|v| v.cancel.as_ref())
                {
                    cancel.cancel();
                }
            }
            MaintenanceMsg::Checked(game_id, repair, result) => {
                let view = self.maintenance.entry(game_id).or_default();
                view.finish(match result {
                    Ok(c) if c.bad.is_empty() => vec!["All files are intact.".into()],
                    Ok(c) => std::iter::once(format!(
                        "{} file(s) {}:",
                        c.bad.len(),
                        if repair {
                            "repaired"
                        } else {
                            "missing or damaged"
                        }
                    ))
                    .chain(c.bad.iter().take(20).map(|b| format!("  {}", b.display())))
                    .chain(c.copies.as_ref().map(copies_notice))
                    .collect(),
                    Err(None) => vec!["Stopped.".into()],
                    Err(Some(e)) => vec![format!("Error: {e}")],
                });
            }
            MaintenanceMsg::AskUninstall(game_id) => {
                self.maintenance
                    .entry(game_id)
                    .or_default()
                    .confirm_uninstall = true;
            }
            MaintenanceMsg::CancelUninstall(game_id) => {
                self.maintenance
                    .entry(game_id)
                    .or_default()
                    .confirm_uninstall = false;
            }
            MaintenanceMsg::Uninstall(game_id, delete_prefix) => {
                if self
                    .play
                    .as_ref()
                    .is_some_and(|p| p.running && p.game_id == game_id)
                {
                    self.notify_error("The game is running.".into());
                    return Task::none();
                }
                let view = self.maintenance.entry(game_id.clone()).or_default();
                view.busy = true;
                view.confirm_uninstall = false;
                let id = game_id.clone();
                // A game added by hand or emulated leaves the library; its files are the user's.
                let added = slatty_core::store::is_local(&game_id);
                let emulated = slatty_core::store::is_emulated(&game_id);
                return Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || {
                            if emulated {
                                return slatty_core::emulated::remove(&core.db, &core.dirs, &id)
                                    .map(|()| Default::default());
                            }
                            if added {
                                return slatty_core::added::remove(
                                    &core.db,
                                    &core.dirs,
                                    &id,
                                    delete_prefix,
                                );
                            }
                            slatty_core::maintenance::uninstall(
                                &core.db,
                                &core.dirs,
                                &id,
                                delete_prefix,
                            )
                        })
                        .await
                        .map_err(err)?
                        .map_err(err)
                    },
                    move |r| Message::Maintenance(MaintenanceMsg::Uninstalled(game_id, r)),
                );
            }
            MaintenanceMsg::Uninstalled(game_id, Ok(report)) => {
                self.installs.remove(&game_id);
                self.records.remove(&game_id);
                self.updates.waiting.retain(|w| *w != game_id);
                self.panel = None;
                self.cloud.remove(&game_id);
                self.maintenance.remove(&game_id);
                let added = slatty_core::store::from_no_store(&game_id);
                if added {
                    // Gone from the library with what was made of it; back to the library.
                    self.emulated.remove(&game_id);
                    self.customs.remove(&game_id);
                    self.playtime.remove(&game_id);
                    if self.selected.as_deref() == Some(game_id.as_str()) {
                        self.selected = None;
                    }
                    self.merge_steam();
                }
                let text = uninstall_notice(added, &report);
                self.notice = Some(crate::Notice { error: false, text });
            }
            MaintenanceMsg::Uninstalled(game_id, Err(e)) => {
                let view = self.maintenance.entry(game_id).or_default();
                view.busy = false;
                view.lines = vec![format!("Uninstall refused: {e}")];
            }
            MaintenanceMsg::CheckUpdate(game_id) => {
                let view = self.maintenance.entry(game_id.clone()).or_default();
                view.busy = true;
                view.lines = vec!["Checking for updates…".into()];
                let id = game_id.clone();
                return Task::perform(
                    async move {
                        if slatty_core::maintenance::update_pending(&core.db, &id)
                            .map_err(err)?
                            .is_some()
                        {
                            return Ok(Some("an unfinished update".to_string()));
                        }
                        let check = if slatty_core::store::epic_app(&id).is_some() {
                            slatty_core::epic::install::check_update(
                                &core.db, &core.dirs, &core.http, &id,
                            )
                            .await
                        } else {
                            let tokens = tokens(&core).await?;
                            slatty_core::maintenance::check_update(
                                &core.db, &core.dirs, &core.http, &tokens, &id,
                            )
                            .await
                        };
                        check
                            .map(|u| {
                                u.map(|u| {
                                    format!("{} → {}", u.installed_version, u.available_version)
                                })
                            })
                            .map_err(err)
                    },
                    move |r| Message::Maintenance(MaintenanceMsg::UpdateChecked(game_id, r)),
                );
            }
            MaintenanceMsg::UpdateChecked(game_id, result) => {
                let view = self.maintenance.entry(game_id).or_default();
                view.busy = false;
                view.update_available = matches!(result, Ok(Some(_)));
                view.lines = vec![match result {
                    Ok(Some(what)) => format!("Update available: {what}"),
                    Ok(None) => "Up to date.".into(),
                    Err(e) => format!("Error: {e}"),
                }];
            }
            MaintenanceMsg::Apply(game_id, change) => {
                if self
                    .play
                    .as_ref()
                    .is_some_and(|p| p.running && p.game_id == game_id)
                {
                    self.notify_error("The game is running.".into());
                    return Task::none();
                }
                // A change asked for here replaces the automatic update the game was waiting for,
                // or that paused for a game.
                self.updates.waiting.retain(|w| *w != game_id);
                self.updates.held.take_if(|h| *h == game_id);
                let view = self.maintenance.entry(game_id.clone()).or_default();
                view.update_available = false;
                view.content = None;
                let cancel =
                    view.start("Applying… the game cannot be launched until this finishes.");
                let id = game_id.clone();
                return Task::run(
                    progress_stream(
                        async move |throttle| {
                            let result = async {
                                // Epic offers its newest build alone: updating is all that is
                                // asked of it.
                                if slatty_core::store::epic_app(&game_id).is_some() {
                                    return slatty_core::epic::install::update(
                                        &core.db,
                                        &core.dirs,
                                        &core.http,
                                        &game_id,
                                        &|p| throttle.report(Told::Progress(p)),
                                        cancel,
                                    )
                                    .await
                                    .map(|r| update_summary(&r))
                                    .map_err(|e| stopped(&throttle, e));
                                }
                                let tokens = tokens(&core).await.map_err(Some)?;
                                slatty_core::maintenance::reconfigure(
                                    &core.db,
                                    &core.dirs,
                                    &core.http,
                                    &tokens,
                                    &game_id,
                                    change,
                                    &|p| throttle.report(Told::Progress(p)),
                                    cancel,
                                )
                                .await
                                .map(|r| update_summary(&r))
                                .map_err(|e| stopped(&throttle, e))
                            }
                            .await;
                            Message::Maintenance(MaintenanceMsg::Updated(game_id, result))
                        },
                        move |t| told(&id, t),
                    ),
                    |m| m,
                );
            }
            // A game added by hand or emulated has no versions, languages or DLC to choose from
            // GOG.
            MaintenanceMsg::LoadContent(game_id)
                if slatty_core::store::from_no_store(&game_id)
                    || slatty_core::store::epic_app(&game_id).is_some() => {}
            MaintenanceMsg::LoadContent(game_id) => {
                let view = self.maintenance.entry(game_id.clone()).or_default();
                view.busy = true;
                view.lines = vec!["Reading languages and DLC…".into()];
                let id = game_id.clone();
                return Task::perform(
                    async move {
                        let tokens = tokens(&core).await?;
                        let plan = slatty_core::maintenance::content_options(
                            &core.db, &core.dirs, &core.http, &tokens, &id,
                        )
                        .await
                        .map_err(err)?;
                        let chosen_dlcs = plan.selected_dlcs();
                        Ok(ContentInfo {
                            build_id: plan.build.build_id.clone(),
                            chosen_build: plan.build.build_id.clone(),
                            versions: crate::install::versions(&plan.builds),
                            chosen_language: plan.language.clone(),
                            language: plan.language,
                            languages: plan.languages,
                            dlcs: plan.dlcs,
                            chosen_dlcs,
                        })
                    },
                    move |r| Message::Maintenance(MaintenanceMsg::ContentLoaded(game_id, r)),
                );
            }
            MaintenanceMsg::ContentLoaded(game_id, result) => {
                let view = self.maintenance.entry(game_id).or_default();
                view.busy = false;
                match result {
                    Ok(info) => {
                        view.lines.clear();
                        view.content = Some(info);
                    }
                    Err(e) => view.lines = vec![format!("Error: {e}")],
                }
            }
            MaintenanceMsg::ChooseLanguage(game_id, language) => {
                if let Some(c) = self
                    .maintenance
                    .get_mut(&game_id)
                    .and_then(|v| v.content.as_mut())
                {
                    c.chosen_language = language;
                }
            }
            MaintenanceMsg::ChooseVersion(game_id, build) => {
                if let Some(c) = self
                    .maintenance
                    .get_mut(&game_id)
                    .and_then(|v| v.content.as_mut())
                {
                    c.chosen_build = build;
                }
            }
            MaintenanceMsg::ToggleContentDlc(game_id, dlc) => {
                if let Some(c) = self
                    .maintenance
                    .get_mut(&game_id)
                    .and_then(|v| v.content.as_mut())
                    && c.dlcs.iter().any(|d| d.id == dlc && d.owned)
                {
                    match c.chosen_dlcs.iter().position(|d| *d == dlc) {
                        Some(i) => {
                            c.chosen_dlcs.remove(i);
                        }
                        None => c.chosen_dlcs.push(dlc),
                    }
                }
            }
            MaintenanceMsg::Updated(game_id, result) => {
                self.update_ended(&game_id, &result);
                match &result {
                    Ok(_) => self.forget_interrupted(&game_id),
                    Err(_) => self.sync_interrupted(&game_id),
                }
                let title = self.title_of(&game_id);
                let told = match &result {
                    Ok(summary) => self.notify(
                        Kind::Updates,
                        Some(&game_id),
                        format!("{title} updated"),
                        summary.clone(),
                    ),
                    Err(Some(e)) => self.notify(
                        Kind::Updates,
                        Some(&game_id),
                        "Update failed",
                        format!("{title}: {e}"),
                    ),
                    Err(None) => Task::none(),
                };
                let read = Task::batch([self.refresh_record(&game_id), told]);
                let held = self.updates.held.as_deref() == Some(game_id.as_str());
                let view = self.maintenance.entry(game_id).or_default();
                view.finish(vec![match result {
                    Ok(summary) => summary,
                    Err(None) if held => {
                        "Paused while a game runs: it goes on once the game closes.".into()
                    }
                    Err(None) => "Paused. Apply it again to resume.".into(),
                    Err(Some(e)) => format!("Update failed: {e}. Run it again to resume."),
                }]);
                return read;
            }
        }
        Task::none()
    }
}

/// What an uninstall did, or the removal of a game added by hand (`added`), as its report tells.
fn uninstall_notice(added: bool, r: &UninstallReport) -> String {
    let mut lines = vec![if !added {
        format!("Uninstalled. {} file(s) deleted.", r.removed_files)
    } else if r.removed_files > 0 {
        format!(
            "Removed from the library with {} file(s) Slatty unpacked for it.",
            r.removed_files
        )
    } else if r.game_backup.is_none() {
        "Removed from the library; its files are untouched.".into()
    } else {
        "Removed from the library.".into()
    }];
    if !r.kept.is_empty() {
        lines.push(if added {
            format!("{} other file(s) kept in its folder.", r.kept.len())
        } else {
            format!(
                "{} file(s) not installed by Slatty, or changed since, kept in the game folder.",
                r.kept.len()
            )
        });
    }
    if let Some(copy) = &r.game_backup {
        lines.push(format!(
            "The game was in its prefix and went with it; its copy is in {}.",
            copy.display()
        ));
    }
    if let Some(b) = &r.prefix_backup {
        lines.push(format!("Prefix saves backed up to {}", b.display()));
    }
    lines.join(" ")
}

fn update_summary(r: &slatty_core::maintenance::UpdateReport) -> String {
    let mut summary = format!(
        "{}Now at {}: {} file(s) downloaded, {} removed.",
        if r.resumed {
            "An unfinished change was completed first. "
        } else {
            ""
        },
        r.to_version,
        r.downloaded.len(),
        r.removed.len(),
    );
    if !r.patched.is_empty() {
        summary += &format!(
            " {} file(s) rebuilt from GOG patches ({}).",
            r.patched.len(),
            human_size(r.patch_bytes)
        );
    }
    if r.reused_bytes > 0 {
        summary += &format!(
            " {} reused from installed files.",
            human_size(r.reused_bytes)
        );
    }
    if let Some(copies) = &r.copies {
        summary += &format!(" {}", copies_notice(copies));
    }
    summary
}

/// Where the files the person may have changed or added went, before an operation replaced them.
fn copies_notice(copies: &Copies) -> String {
    format!(
        "{} file(s) you may have changed or added were copied first to {}.",
        copies.files.len(),
        copies.folder.display()
    )
}

/// The message for what an operation on the game `game_id` tells while it runs.
fn told(game_id: &str, told: Told) -> Message {
    let id = game_id.to_string();
    Message::Maintenance(match told {
        Told::Progress(p) => MaintenanceMsg::Progress(id, p),
        Told::Copied(copies) => MaintenanceMsg::Copied(id, copies),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The files the person had changed are told of: where a repair's or an update's copies are,
    /// and that an uninstall left them.
    #[test]
    fn what_became_of_changed_files_is_told() {
        let updated = update_summary(&slatty_core::maintenance::UpdateReport {
            to_version: "2.0".into(),
            copies: Some(Copies {
                folder: "/backups/[FAKE]".into(),
                files: vec!["a.pak".into()],
            }),
            ..Default::default()
        });
        assert!(
            updated.contains("1 file(s) you may have changed")
                && updated.contains("/backups/[FAKE]"),
            "{updated}"
        );
        let uninstalled = uninstall_notice(
            false,
            &UninstallReport {
                kept: vec!["a.pak".into()],
                ..Default::default()
            },
        );
        assert!(uninstalled.contains("changed since, kept"), "{uninstalled}");
    }

    /// An operation that stops after it made copies tells of them before its result: paused, it is
    /// still told as paused.
    #[tokio::test]
    async fn an_operation_that_stops_tells_of_its_copies_first() {
        use futures::StreamExt;
        let copies = Copies {
            folder: "/backups/[FAKE]".into(),
            files: vec!["a.pak".into()],
        };
        let error = slatty_core::Error::Copied {
            copies: copies.clone(),
            error: Box::new(slatty_core::Error::Cancelled),
        };
        let messages: Vec<Message> = progress_stream(
            async move |throttle| {
                let result = Err(stopped(&throttle, error));
                Message::Maintenance(MaintenanceMsg::Checked("1".into(), true, result))
            },
            |t| told("1", t),
        )
        .collect()
        .await;
        match messages.as_slice() {
            [
                Message::Maintenance(MaintenanceMsg::Copied(id, told)),
                Message::Maintenance(MaintenanceMsg::Checked(_, true, Err(None))),
            ] => assert!(id == "1" && *told == copies),
            other => panic!("{other:?}"),
        }
    }
}
