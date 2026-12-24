//! ADR-0046 through Epic's builds, whose whole operations run against the in-memory store: games
//! 0.2.0 installed, operations paused or cut off, files that cannot be copied.

use super::*;
use crate::maintenance::{UPDATE_PAUSED, UPDATING, uninstall, update_pending};

const ID: &str = "epic-Fake";

/// An installed game, its folder removed at the end.
struct Game {
    root: PathBuf,
    dirs: Dirs,
    db: Db,
    install: Install,
}

impl Game {
    async fn installed(name: &str, files: &[(&str, Vec<u8>)]) -> Game {
        let root = root(name);
        let (dirs, db) = (Dirs::under(&root), Db::in_memory().unwrap());
        let (plan, cdn) = plan_of(files, 500, "1.0-[FAKE]");
        let req = request(&root);
        let into = req.root.clone();
        let cancel = CancellationToken::new();
        let install = install_planned(&db, &dirs, &cdn, plan, None, into, req, |_| {}, cancel)
            .await
            .unwrap();
        Game {
            root,
            dirs,
            db,
            install,
        }
    }

    /// As 0.2.0 left its record: no file noted.
    async fn installed_by_0_2_0(name: &str, files: &[(&str, Vec<u8>)]) -> Game {
        let game = Self::installed(name, files).await;
        let mut record = game.record();
        record.examined = false;
        for f in &mut record.files {
            f.modified = None;
        }
        record.save(&game.dirs, ID).unwrap();
        game
    }

    fn record(&self) -> InstallRecord {
        InstallRecord::load(&self.dirs, ID).unwrap().unwrap()
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.install.path.join(rel)
    }

    fn state(&self) -> Option<String> {
        InstallJob::load(&self.db, ID).unwrap().map(|j| j.state)
    }

    fn uninstall(&self) -> Result<maintenance::UninstallReport> {
        uninstall(&self.db, &self.dirs, ID, false)
    }

    async fn update(&self, files: &[(&str, Vec<u8>)]) -> Result<UpdateReport> {
        let (plan, cdn) = plan_of(files, 500, "2.0-[FAKE]");
        update_to(&self.db, &self.dirs, &cdn, plan, CancellationToken::new()).await
    }

    /// `update`, paused once `after` files are told done.
    async fn update_paused(&self, files: &[(&str, Vec<u8>)], after: usize) {
        let (plan, cdn) = plan_of(files, 500, "2.0-[FAKE]");
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let progress = move |p: installer::Progress| {
            if p.files_done >= after {
                stop.cancel();
            }
        };
        let (db, dirs, record) = (&self.db, &self.dirs, self.record());
        let game = request(Path::new("/unused")).game;
        let paused = update_planned(
            db,
            dirs,
            &cdn,
            &self.install,
            &record,
            &game,
            plan,
            &progress,
            cancel,
        )
        .await;
        assert!(matches!(paused, Err(Error::Cancelled)), "{paused:?}");
    }

    async fn check(&self, cdn: &FakeCdn, repair: bool) -> Result<installer::Checked> {
        let kept = EpicInstall::load(&self.dirs, ID).unwrap().unwrap();
        check_files(
            &self.dirs,
            &self.install,
            &self.record(),
            &kept,
            cdn,
            repair,
            &|_| {},
            CancellationToken::new(),
        )
        .await
    }
}

impl Drop for Game {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// `count` small files, `Data/f0000.pak` and on, each holding `content`.
fn small_files(names: &[String], content: &str) -> Vec<(&'static str, Vec<u8>)> {
    names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let name: &'static str = n.clone().leak();
            (name, format!("[FAKE] file {i}, {content}").into_bytes())
        })
        .collect()
}

fn names(count: usize) -> Vec<String> {
    (0..count).map(|i| format!("Data/f{i:04}.pak")).collect()
}

/// The first update of a game 0.2.0 installed, paused while it compares the files, has not looked
/// at them all: uninstalling stays refused, as it would delete a few files and leave the game.
#[tokio::test]
async fn a_first_update_cut_short_does_not_allow_an_uninstall() {
    let names = names(200);
    let game = Game::installed_by_0_2_0("cut-short", &small_files(&names, "one")).await;
    assert!(game.uninstall().is_err());
    game.update_paused(&small_files(&names, "two"), 1).await;
    assert_eq!(update_pending(&game.db, ID).unwrap(), None, "not begun");
    assert!(game.uninstall().is_err());
    assert!(names.iter().all(|n| game.path(n).exists()));
}

/// Verified whole, a game 0.2.0 installed can be uninstalled, whatever was found: also when none
/// of its files is the build's.
#[tokio::test]
async fn a_game_verified_whole_can_be_uninstalled_whatever_was_found() {
    let files = [("Game.exe", content(1, 3000))];
    let game = Game::installed_by_0_2_0("verified-whole", &files).await;
    std::fs::write(game.path("Game.exe"), b"[FAKE] my own build").unwrap();
    let (_, cdn) = plan_of(&files, 500, "1.0-[FAKE]");
    let checked = game.check(&cdn, false).await.unwrap();
    assert_eq!(checked.bad, [PathBuf::from("Game.exe")]);
    let report = game.uninstall().unwrap();
    assert_eq!(report.removed_files, 0);
    assert_eq!(report.kept, [PathBuf::from("Game.exe")]);
}

/// Verifying notes the files found right: the uninstall that follows deletes them.
#[tokio::test]
async fn verifying_notes_the_files_an_uninstall_deletes() {
    let (_, cdn, files) = fake_plan(500);
    let game = Game::installed_by_0_2_0("verify-notes", &files).await;
    assert!(game.check(&cdn, false).await.unwrap().bad.is_empty());
    let report = game.uninstall().unwrap();
    assert_eq!(report.removed_files, 3);
    assert!(report.kept.is_empty(), "{:?}", report.kept);
}

/// The first update of a game 0.2.0 installed compares its files with both builds: only those the
/// person changed are copied, though nothing was noted of any.
#[tokio::test]
async fn a_first_update_copies_only_what_the_person_changed() {
    let (_, _, files) = fake_plan(500);
    let game = Game::installed_by_0_2_0("first-update", &files).await;
    std::fs::write(game.path("Data/a.pak"), b"[FAKE] my mod").unwrap();
    let report = game.update(&v2()).await.unwrap();
    assert_eq!(report.removed, [PathBuf::from("Data/b.pak")]);
    assert_eq!(
        report.copies.unwrap().files,
        [PathBuf::from("Data/a.pak")],
        "not b.pak, the installed build's"
    );
    assert!(game.record().examined);
}

/// An unfinished update paused while it compares the files stays paused: it is not resumed by
/// itself.
#[tokio::test]
async fn an_unfinished_update_paused_while_it_compares_files_stays_paused() {
    let (_, _, files) = fake_plan(500);
    let game = Game::installed("paused-compare", &files).await;
    let (plan, cdn) = plan_of(&v2(), 500, "2.0-[FAKE]");
    let set = plan.manifest.files.iter();
    let c = set.into_iter().find(|f| f.name == "Data/c.pak").unwrap();
    let broken = plan.manifest.chunks[&c.parts[0].guid].path(18);
    cdn.broken.lock().unwrap().insert(broken);
    let on = CancellationToken::new();
    let cut = update_to(&game.db, &game.dirs, &cdn, plan, on).await;
    assert!(cut.is_err());
    assert_eq!(game.state().as_deref(), Some(UPDATING));
    // Written again since, its date is not the one noted: it is compared.
    std::fs::write(game.path("Game.exe"), content(1, 3000)).unwrap();
    game.update_paused(&v2(), 0).await;
    assert_eq!(game.state().as_deref(), Some(UPDATE_PAUSED));
}

/// What an update cut off had written is noted: finished, it copies none of it.
#[tokio::test]
async fn an_update_cut_off_notes_what_it_wrote() {
    let (_, _, files) = fake_plan(500);
    let game = Game::installed("cut-off-notes", &files).await;
    let (plan, cdn) = plan_of(&v2(), 500, "2.0-[FAKE]");
    let c = plan.manifest.files.iter().find(|f| f.name == "Data/c.pak");
    let broken = plan.manifest.chunks[&c.unwrap().parts[0].guid].path(18);
    cdn.broken.lock().unwrap().insert(broken);
    let on = CancellationToken::new();
    let cut = update_to(&game.db, &game.dirs, &cdn, plan, on).await;
    assert!(cut.is_err());
    let record = game.record();
    let a = record.files.iter().find(|f| f.path.ends_with("a.pak"));
    let seen = installer::Seen::of(&game.path("Data/a.pak"));
    assert_eq!(a.unwrap().seen(), seen, "the new a.pak, written before");
}

/// How many files the copies hold under `Data`, whatever the operation.
fn copies_made(backups: &Path) -> usize {
    std::fs::read_dir(backups)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|t| std::fs::read_dir(t.path().join("Data")).ok())
        .map(|d| d.count())
        .sum()
}

/// A pause while the files the build drops are copied waits for the one being copied, not for all;
/// the update is then paused, and finished later without copying again.
#[tokio::test]
async fn copying_the_files_a_build_drops_can_be_paused() {
    let names = names(400);
    let mut files = small_files(&names, "one");
    files.push(("Game.exe", content(1, 3000)));
    let game = Game::installed("drops-paused", &files).await;
    for n in &names {
        std::fs::write(game.path(n), b"[FAKE] my mod").unwrap();
    }
    let backups = game.dirs.data.join("backups/games").join(ID);
    let cancel = CancellationToken::new();
    let done = CancellationToken::new();
    // Paused at the first copies, from another thread.
    let pressed = std::thread::spawn({
        let (cancel, done, backups) = (cancel.clone(), done.clone(), backups.clone());
        move || {
            while !done.is_cancelled() && copies_made(&backups) == 0 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            cancel.cancel();
        }
    });
    let v2 = [("Game.exe", content(2, 3000))];
    let (plan, cdn) = plan_of(&v2, 500, "2.0-[FAKE]");
    let paused = update_to(&game.db, &game.dirs, &cdn, plan, cancel).await;
    done.cancel();
    pressed.join().unwrap();
    let paused = paused.unwrap_err();
    assert!(matches!(paused.cause(), Error::Cancelled), "{paused}");
    let copied = copies_made(&backups);
    assert!(copied < names.len(), "it waited for every copy");
    assert_eq!(paused.copies().unwrap().files.len(), copied, "and is told");
    assert_eq!(game.state().as_deref(), Some(UPDATE_PAUSED));
    // Each file is in the game or in the copies.
    let left = names.iter().filter(|n| game.path(n).exists()).count();
    assert_eq!(left + copied, names.len());

    let report = game.update(&v2).await.unwrap();
    assert_eq!(report.copies.unwrap().files.len(), left);
    assert_eq!(copies_made(&backups), names.len());
}

/// A file the build drops is looked at right before it is deleted: one the person saves while the
/// others are being copied is copied too.
#[tokio::test]
async fn a_dropped_file_changed_while_the_others_are_copied_is_not_lost() {
    let names = names(400);
    let mut files = small_files(&names, "one");
    files.push(("Game.exe", content(1, 3000)));
    let game = Game::installed("drops-late", &files).await;
    // The person changed them all but the last, which they save once a first copy is there.
    let (last, others) = names.split_last().unwrap();
    for n in others {
        std::fs::write(game.path(n), b"[FAKE] my mod").unwrap();
    }
    let backups = game.dirs.data.join("backups/games").join(ID);
    let saved = std::thread::spawn({
        let (backups, last) = (backups.clone(), game.path(last));
        move || {
            // Given up on after a while, for the test to fail rather than wait for ever.
            let started = std::time::Instant::now();
            while copies_made(&backups) == 0 && started.elapsed().as_secs() < 30 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let there = last.exists();
            std::fs::write(&last, b"[FAKE] saved just now").unwrap();
            there
        }
    });
    let v2 = [("Game.exe", content(2, 3000))];
    let report = game.update(&v2).await.unwrap();
    assert!(saved.join().unwrap(), "saved before it was deleted");
    let copy = report.copies.unwrap().folder.join(last);
    assert_eq!(std::fs::read(copy).unwrap(), b"[FAKE] saved just now");
}

/// A file that cannot be read cannot be copied: a repair and an update say so before anything
/// changes. Once the person has deleted it, the repair writes it again. One Slatty knows to be its
/// own is written again at once.
#[cfg(unix)]
#[tokio::test]
async fn an_unreadable_file_is_replaced_only_when_nothing_of_the_persons_can_be_lost() {
    use std::os::unix::fs::PermissionsExt;
    let (_, cdn, files) = fake_plan(500);
    let lock = |path: &Path| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
    };
    let game = Game::installed_by_0_2_0("unreadable", &files).await;
    let a = game.path("Data/a.pak");
    lock(&a);
    let told = "move or delete it";
    let refused = game.check(&cdn, true).await.unwrap_err().to_string();
    assert!(refused.contains(told), "{refused}");
    let refused = game.update(&v2()).await.unwrap_err().to_string();
    assert!(refused.contains(told), "{refused}");
    assert_eq!(game.state(), None, "not begun");
    assert!(game.path("Data/b.pak").exists());
    std::fs::remove_file(&a).unwrap();
    game.check(&cdn, true).await.unwrap();
    assert_eq!(std::fs::read(&a).unwrap(), files[1].1);

    let game = Game::installed("unreadable-noted", &files).await;
    let a = game.path("Data/a.pak");
    lock(&a);
    let checked = game.check(&cdn, true).await.unwrap();
    assert_eq!(checked.bad, [PathBuf::from("Data/a.pak")]);
    assert!(checked.copies.is_none());
    assert_eq!(std::fs::read(&a).unwrap(), files[1].1);
}

/// An update that wrote every file, then cannot save its record (the copies may have filled that
/// disk), still tells of its copies: finished later, it has none left to make.
#[cfg(unix)]
#[tokio::test]
async fn an_update_that_cannot_save_its_record_tells_of_its_copies() {
    use std::os::unix::fs::PermissionsExt;
    let (_, _, files) = fake_plan(500);
    let game = Game::installed("record-unsaved", &files).await;
    std::fs::write(game.path("Data/a.pak"), b"[FAKE] my mod").unwrap();
    let records = InstallRecord::file(&game.dirs, ID);
    let records = records.parent().unwrap();
    let mode = |mode| {
        std::fs::set_permissions(records, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let (plan, cdn) = plan_of(&v2(), 500, "2.0-[FAKE]");
    // Once every file is written: the record made at the start is saved by then.
    let progress = |p: installer::Progress| {
        if p.files_done == p.files_total && p.network_bytes > 0 {
            mode(0o555);
        }
    };
    let (db, dirs, record) = (&game.db, &game.dirs, game.record());
    let (install, on) = (&game.install, CancellationToken::new());
    let of = request(Path::new("/unused")).game;
    let failed = update_planned(db, dirs, &cdn, install, &record, &of, plan, &progress, on).await;
    mode(0o755);
    let failed = failed.unwrap_err();
    assert_eq!(
        failed.copies().unwrap().files,
        [PathBuf::from("Data/a.pak")]
    );
}

/// A repair that fails on one file tells of the copy it made of another before.
#[tokio::test]
async fn a_repair_that_fails_tells_of_the_copies_it_made() {
    let (plan, cdn, files) = fake_plan(500);
    let game = Game::installed("repair-fails", &files).await;
    std::fs::write(game.path("Data/a.pak"), b"[FAKE] my mod").unwrap();
    std::fs::remove_file(game.path("Data/b.pak")).unwrap();
    let set = plan.manifest.files.iter();
    let b = set.into_iter().find(|f| f.name == "Data/b.pak").unwrap();
    let broken = plan.manifest.chunks[&b.parts[0].guid].path(18);
    cdn.broken.lock().unwrap().insert(broken);
    let failed = game.check(&cdn, true).await.unwrap_err();
    assert_eq!(
        failed.copies().unwrap().files,
        [PathBuf::from("Data/a.pak")]
    );
}

/// A file the build drops that cannot be read refuses the update before anything changes, as one
/// it replaces does.
#[cfg(unix)]
#[tokio::test]
async fn an_unreadable_file_the_build_drops_refuses_the_update() {
    use std::os::unix::fs::PermissionsExt;
    let (_, _, files) = fake_plan(500);
    let game = Game::installed("unreadable-dropped", &files).await;
    let b = game.path("Data/b.pak");
    std::fs::write(&b, b"[FAKE] my mod").unwrap();
    std::fs::set_permissions(&b, std::fs::Permissions::from_mode(0o000)).unwrap();
    let refused = game.update(&v2()).await.unwrap_err().to_string();
    assert!(refused.contains("move or delete it"), "{refused}");
    assert_eq!(game.state(), None, "not begun");
    assert_eq!(std::fs::read(game.path("Data/a.pak")).unwrap(), files[1].1);
}

/// An install cut off once its folder was in place, then resumed: a file the person changed there
/// is copied before it is replaced, and the copy told.
#[tokio::test]
async fn a_resumed_install_tells_of_the_copies_it_makes() {
    let (plan, cdn, files) = fake_plan(500);
    let game = Game::installed("resumed-tells", &files).await;
    std::fs::write(game.path("Data/a.pak"), b"[FAKE] my mod").unwrap();
    // As the cut left it: the folder in place and marked, the game not registered.
    Install::remove(&game.db, ID).unwrap();
    let staged = game.root.join("staged");
    installer::mark_staged(&staged, ID, "epic:1.0-[FAKE]").unwrap();
    std::fs::rename(staged.join(STAGED_MARK), game.path(STAGED_MARK)).unwrap();
    let req = request(&game.root);
    let job = InstallJob {
        game_id: ID.into(),
        build_id: "epic:1.0-[FAKE]".into(),
        language: String::new(),
        root: req.root.clone(),
        directory: "Fake Game".into(),
        state: DOWNLOADING.into(),
        dlcs: Vec::new(),
        proton: None,
    };
    let told = std::sync::Mutex::new(Vec::new());
    let emit = |e| {
        if let InstallEvent::Copied(copies) = e {
            told.lock().unwrap().push(copies.files);
        }
    };
    let (db, dirs, into) = (&game.db, &game.dirs, req.root.clone());
    let on = CancellationToken::new();
    install_planned(db, dirs, &cdn, plan, Some(job), into, req, emit, on)
        .await
        .unwrap();
    assert_eq!(*told.lock().unwrap(), [[PathBuf::from("Data/a.pak")]]);
    assert_eq!(std::fs::read(game.path("Data/a.pak")).unwrap(), files[1].1);
}
