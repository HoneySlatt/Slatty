//! ADR-0046 for GOG's Windows builds: what the person changes or adds in a game's folder, before
//! an operation or while it runs, is never lost.

use std::sync::atomic::AtomicBool;

use super::*;
use crate::db::Db;
use crate::maintenance;
use crate::paths::Dirs;

const LEVEL1: &str = "data/level1.pak";
const LEVEL2: &str = "data/level2.pak";

/// The fake store, with something done each time a chunk is asked for.
struct Hooked<'a> {
    inner: &'a MemoryContent,
    hook: Box<dyn Fn() + Send + Sync + 'a>,
}

impl ContentSource for Hooked<'_> {
    async fn depot_manifest(&self, depot: &Depot) -> Result<Vec<DepotItem>> {
        self.inner.depot_manifest(depot).await
    }

    async fn chunk(&self, product_id: &str, compressed_md5: &str) -> Result<Vec<u8>> {
        (self.hook)();
        self.inner.chunk(product_id, compressed_md5).await
    }
}

fn plenty(_: &Path) -> Result<u64> {
    Ok(PLENTY)
}

fn download<S: ContentSource>(source: &S) -> Download<'_, S> {
    Download {
        source,
        cancel: CancellationToken::new(),
        progress: &|_| {},
        free_space: &plenty,
    }
}

fn dirs(game: &Path) -> Dirs {
    Dirs::under(&game.parent().unwrap().join("app"))
}

/// What the game's backups hold, whatever the operation that copied it.
fn copied(game: &Path) -> Vec<Vec<u8>> {
    let mut found: Vec<_> = walkdir(&dirs(game).data.join("backups/games/1"))
        .into_iter()
        .filter(|p| p.is_file())
        .map(|p| std::fs::read(p).unwrap())
        .collect();
    found.sort();
    found
}

fn record_of(game: &Path, files: Vec<RecordedFile>) -> InstallRecord {
    InstallRecord {
        build_id: "b1".into(),
        version: "1.0".into(),
        language: "en-US".into(),
        path: Some(game.to_path_buf()),
        dlcs: vec![],
        setup_build: None,
        setup_failures: 0,
        examined: true,
        files,
    }
}

/// The build named `name`, made of `items`.
async fn build_of(env: &mut Env, name: &str, items: Vec<DepotItem>) -> FileSet {
    env.source.manifests.insert(name.into(), items);
    let depots = vec![Depot {
        manifest: name.into(),
        ..env.depots[0].clone()
    }];
    collect_files(&env.source, &depots).await.unwrap()
}

/// The second build: level1.pak changed, level2.pak new, goggame-1.info gone.
async fn second_build(env: &mut Env) -> FileSet {
    let source = &mut env.source;
    let items = vec![
        source.file("Game.exe", b"[FAKE] executable bytes", &["executable"]),
        source.file("data\\level1.pak", b"0123456789 version two", &[]),
        source.file("data\\level2.pak", b"brand new level", &[]),
        source.file("empty.txt", b"", &[]),
    ];
    build_of(env, "m2", items).await
}

/// The game "1" registered as installed in `game`, for an uninstall.
fn registered(game: &Path) -> Db {
    let db = Db::in_memory().unwrap();
    Install {
        umu_id: None,
        isolated: false,
        game_id: "1".into(),
        title: "[FAKE] Game".into(),
        platform: Platform::Windows,
        path: game.to_path_buf(),
        client_id: None,
        runner: Runner::Native,
    }
    .save(&db)
    .unwrap();
    db
}

/// A file is copied right before it is replaced, not before its new version downloads: what the
/// person saves or adds there meanwhile is copied too.
#[tokio::test]
async fn a_change_made_while_the_file_downloads_is_copied() {
    let mut env = Env::new("changed-meanwhile");
    let (game, _, files) = installed(&env).await;
    let set = second_build(&mut env).await;
    let record = record_of(&game, files);
    // Once: a second time could be while the first are being copied, and copied too.
    let saved = std::sync::Once::new();
    let source = Hooked {
        inner: &env.source,
        hook: Box::new(|| {
            saved.call_once(|| {
                std::fs::write(game.join(LEVEL1), b"[FAKE] my mod").unwrap();
                std::fs::write(game.join(LEVEL2), b"[FAKE] my own level").unwrap();
            });
        }),
    };
    let keeper = keeper_of(&game, &record.files);
    let dl = download(&source);
    let report = maintenance::apply_update(&dl, &set, &record, &game, &[], &keeper, &|| Ok(()))
        .await
        .unwrap();
    let copies = report.copies.unwrap();
    let read = |rel: &str| std::fs::read(copies.folder.join(rel)).unwrap();
    assert_eq!(copies.files, [LEVEL1, LEVEL2].map(PathBuf::from));
    assert_eq!(read(LEVEL1), b"[FAKE] my mod");
    assert_eq!(read(LEVEL2), b"[FAKE] my own level");
    assert_eq!(
        std::fs::read(game.join(LEVEL2)).unwrap(),
        b"brand new level"
    );
}

/// An update cut off before it replaces a file has not copied it: tried again and again, it leaves
/// no pile of copies.
#[tokio::test]
async fn an_update_cut_off_before_replacing_a_file_has_not_copied_it() {
    let mut env = Env::new("cut-off-uncopied");
    let (game, _, files) = installed(&env).await;
    let set = second_build(&mut env).await;
    std::fs::write(game.join(LEVEL1), b"[FAKE] my mod").unwrap();
    let level = set.files.iter().find(|(p, _)| p.ends_with("level1.pak"));
    let last = level.unwrap().1.chunks.last().unwrap();
    *env.source.fail_on.lock().unwrap() = Some(last.compressed_md5.clone());
    let record = record_of(&game, files);
    for _ in 0..2 {
        let keeper = keeper_of(&game, &record.files);
        let dl = download(&env.source);
        maintenance::apply_update(&dl, &set, &record, &game, &[], &keeper, &|| Ok(()))
            .await
            .unwrap_err();
        assert_eq!(std::fs::read(game.join(LEVEL1)).unwrap(), b"[FAKE] my mod");
    }
    assert!(copied(&game).is_empty(), "{:?}", copied(&game));
}

/// A file changed again after its copy is copied again, beside the first; one still as it was
/// copied is not. A link copied on the way of another copy is not written through.
#[tokio::test]
async fn a_file_is_copied_again_only_when_it_changed_again() {
    let env = Env::new("copied-twice");
    let (game, _, files) = installed(&env).await;
    let keeper = keeper_of(&game, &files);
    let level = Path::new(LEVEL1);
    std::fs::write(game.join(level), b"[FAKE] my mod").unwrap();
    keeper.keep(level).unwrap();
    keeper.keep(level).unwrap();
    assert_eq!(copied(&game).len(), 1);
    std::fs::write(game.join(level), b"[FAKE] my mod, finished").unwrap();
    keeper.keep(level).unwrap();
    let copies = keeper.copies().unwrap();
    assert_eq!(
        copies.files,
        [Path::new("copy-2").join(LEVEL1), PathBuf::from(LEVEL1)]
    );
    assert_eq!(
        copied(&game),
        [b"[FAKE] my mod".to_vec(), b"[FAKE] my mod, finished".into()]
    );
}

/// A link of the person's copied, then a file of theirs in a folder now at its place: the second
/// copy does not go where the first leads.
#[cfg(unix)]
#[tokio::test]
async fn a_copy_never_goes_through_a_link_copied_before() {
    let env = Env::new("copied-link");
    let (game, _, files) = installed(&env).await;
    let outside = env.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let keeper = keeper_of(&game, &files);
    std::os::unix::fs::symlink(&outside, game.join("mods")).unwrap();
    keeper.keep(Path::new("mods")).unwrap();
    std::fs::remove_file(game.join("mods")).unwrap();
    std::fs::create_dir(game.join("mods")).unwrap();
    std::fs::write(game.join("mods/a.pak"), b"[FAKE] my mod").unwrap();
    keeper.keep(Path::new("mods/a.pak")).unwrap();
    assert!(!outside.join("a.pak").exists());
    let copies = keeper.copies().unwrap();
    assert_eq!(
        copies.files,
        ["copy-2/mods/a.pak", "mods"].map(PathBuf::from)
    );
}

/// A copy keeps the file's permissions, and is not made of what a link in place of a file leads to.
#[cfg(unix)]
#[tokio::test]
async fn a_copy_keeps_the_permissions_of_the_file() {
    let env = Env::new("copied-mode");
    let (game, _, files) = installed(&env).await;
    let keeper = keeper_of(&game, &files);
    let script = game.join("mod.sh");
    std::fs::write(&script, b"#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o750)).unwrap();
    keeper.keep(Path::new("mod.sh")).unwrap();
    let copy = keeper.copies().unwrap().folder.join("mod.sh");
    let mode = std::fs::metadata(copy).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o750);
}

/// More files than are downloaded at once, after a new Game.exe.
#[cfg(unix)]
async fn a_long_build(env: &mut Env) -> FileSet {
    let mut items = vec![env.source.file("Game.exe", b"[FAKE] version two", &[])];
    for i in 0..60 {
        let content = format!("[FAKE] new file {i}");
        let path = format!("data\\new{i}.pak");
        items.push(env.source.file(&path, content.as_bytes(), &[]));
    }
    build_of(env, "m2", items).await
}

#[cfg(unix)]
fn new_files(game: &Path) -> usize {
    (0..60)
        .filter(|i| game.join(format!("data/new{i}.pak")).exists())
        .count()
}

#[cfg(unix)]
fn made_unreadable(path: &Path) {
    let _ = std::fs::remove_file(path);
    std::fs::write(path, b"[FAKE] my patched executable").unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
}

/// A file of the person's that cannot be read cannot be copied: the update is refused before
/// anything changes, and says what to do.
#[cfg(unix)]
#[tokio::test]
async fn a_file_that_cannot_be_copied_refuses_the_update_before_anything_changes() {
    let mut env = Env::new("unreadable");
    let (game, _, files) = installed(&env).await;
    made_unreadable(&game.join("Game.exe"));
    let set = a_long_build(&mut env).await;
    let record = record_of(&game, files);
    let begun = AtomicUsize::new(0);
    let begin = || {
        begun.fetch_add(1, Ordering::SeqCst);
        Ok(())
    };
    let keeper = keeper_of(&game, &record.files);
    let dl = download(&env.source);
    let refused = maintenance::apply_update(&dl, &set, &record, &game, &[], &keeper, &begin)
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("move or delete it"), "{refused}");
    assert_eq!(new_files(&game), 0);
    assert_eq!(begun.load(Ordering::SeqCst), 0);
    assert!(game.join("goggame-1.info").exists());
}

/// The fake store, where Game.exe becomes unreadable as its new version downloads, and the other
/// files arrive once that download is over.
struct Locking<'a> {
    inner: &'a MemoryContent,
    game: &'a Path,
    /// Game.exe's chunks: the first is in the other files too, the second in none.
    exe: Vec<String>,
    asked: AtomicBool,
}

impl ContentSource for Locking<'_> {
    async fn depot_manifest(&self, depot: &Depot) -> Result<Vec<DepotItem>> {
        self.inner.depot_manifest(depot).await
    }

    async fn chunk(&self, product_id: &str, compressed_md5: &str) -> Result<Vec<u8>> {
        if compressed_md5 == self.exe[1] {
            made_unreadable(&self.game.join("Game.exe"));
            self.asked.store(true, Ordering::SeqCst);
        } else if !self.exe.iter().any(|c| c == compressed_md5) {
            over(&self.asked, &self.game.join("Game.exe.slatty-dl")).await;
        }
        self.inner.chunk(product_id, compressed_md5).await
    }
}

/// A copy that fails once the update runs stops it, as a full disk does: the person's file stays,
/// and only the files already begun are downloaded.
#[cfg(unix)]
#[tokio::test]
async fn a_copy_that_fails_stops_the_update() {
    let mut env = Env::new("copy-fails");
    let (game, _, files) = installed(&env).await;
    let set = a_long_build(&mut env).await;
    let record = record_of(&game, files);
    let exe = set.files.iter().find(|(p, _)| p == Path::new("Game.exe"));
    let source = Locking {
        inner: &env.source,
        game: &game,
        exe: {
            let chunks = exe.unwrap().1.chunks.iter();
            chunks.map(|c| c.compressed_md5.clone()).collect()
        },
        asked: AtomicBool::new(false),
    };
    let keeper = keeper_of(&game, &record.files);
    let dl = download(&source);
    let stopped = maintenance::apply_update(&dl, &set, &record, &game, &[], &keeper, &|| Ok(()))
        .await
        .unwrap_err();
    assert!(matches!(stopped, Error::Io { .. }), "{stopped}");
    // Four at once, Game.exe among them.
    assert!(new_files(&game) < 4, "{} of 60", new_files(&game));
    let exe = std::fs::symlink_metadata(game.join("Game.exe")).unwrap();
    assert_eq!(exe.permissions().mode() & 0o777, 0, "still the person's");
    assert!(!game.join("Game.exe.slatty-dl").exists());
}

/// A repair, too, refuses before it changes anything a file that cannot be read, though of the
/// right size: what it holds cannot be told, nor copied.
#[tokio::test]
async fn a_file_that_cannot_be_copied_refuses_the_repair_before_anything_changes() {
    let env = Env::new("unreadable-repair");
    let (game, set, _) = installed(&env).await;
    let exe = game.join("Game.exe");
    let size = std::fs::metadata(&exe).unwrap().len() as usize;
    std::fs::write(&exe, vec![b'm'; size]).unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o000)).unwrap();
    std::fs::write(game.join("goggame-1.info"), b"[FAKE] damaged").unwrap();
    let dl = download(&env.source);
    let refused = dl
        .check_game(&set, &game, true, Some(&keeper_of(&game, &[])))
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("move or delete it"), "{refused}");
    assert_eq!(
        std::fs::read(game.join("goggame-1.info")).unwrap(),
        b"[FAKE] damaged"
    );
}

/// A file changed between its writing and the note of its state, at an install's end, is not noted
/// as the build's when its size tells.
#[tokio::test]
async fn a_file_of_another_size_is_not_noted_as_the_builds() {
    let env = Env::new("other-size");
    let (game, set, _) = installed(&env).await;
    std::fs::write(game.join(LEVEL1), b"[FAKE] my mod").unwrap();
    let files = keeper_of(&game, &[]).as_written(recorded_files(&set));
    let unnoted: Vec<_> = files.iter().filter(|f| f.modified.is_none()).collect();
    assert_eq!(unnoted.len(), 1);
    assert!(unnoted[0].path.ends_with("level1.pak"));
}

/// Paused while it reads the installed files, an update has not begun: the game can be played.
#[tokio::test]
async fn an_update_paused_while_it_checks_a_file_has_not_begun() {
    let mut env = Env::new("paused-check");
    let (game, _, files) = installed(&env).await;
    let set = second_build(&mut env).await;
    let record = record_of(&game, files);
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    // Told once before the first file is read.
    let progress = move |_| stop.cancel();
    let dl = Download {
        cancel,
        progress: &progress,
        ..download(&env.source)
    };
    let begun = AtomicUsize::new(0);
    let begin = || {
        begun.fetch_add(1, Ordering::SeqCst);
        Ok(())
    };
    let keeper = keeper_of(&game, &record.files);
    let paused = maintenance::apply_update(&dl, &set, &record, &game, &[], &keeper, &begin).await;
    assert!(matches!(paused, Err(Error::Cancelled)), "{paused:?}");
    assert_eq!(begun.load(Ordering::SeqCst), 0);
    assert!(game.join("goggame-1.info").exists());
}

/// On one disk, the new files and the copies need room together; on two, each its own.
#[tokio::test]
async fn the_copies_and_the_new_files_are_given_room_together() {
    let mut env = Env::new("room-together");
    let (game, _, files) = installed(&env).await;
    std::fs::write(game.join(LEVEL1), [b'm'; 1000]).unwrap();
    let items = vec![env.source.file("data\\level1.pak", &[b'n'; 999], &[])];
    let set = build_of(&mut env, "m2", items).await;
    let record = record_of(&game, files);
    let app = game.parent().unwrap().join("app");
    let (one_disk, two_disks) = (|_: &Path| Ok(1100), {
        let app = app.clone();
        move |p: &Path| Ok(if p.starts_with(&app) { 1100 } else { PLENTY })
    });
    let full = |p: &Path| Ok(if p.starts_with(&app) { 10 } else { PLENTY });
    for (free_space, fits) in [
        (
            &one_disk as &(dyn Fn(&Path) -> Result<u64> + Send + Sync),
            false,
        ),
        (&full, false),
        (&two_disks, true),
    ] {
        let dl = Download {
            free_space,
            ..download(&env.source)
        };
        let keeper = keeper_of(&game, &record.files);
        let updated =
            maintenance::apply_update(&dl, &set, &record, &game, &[], &keeper, &|| Ok(())).await;
        match updated {
            Ok(_) => assert!(fits),
            Err(e) => {
                assert!(!fits, "{e}");
                assert!(e.to_string().contains("copy"), "{e}");
                assert_eq!(std::fs::read(game.join(LEVEL1)).unwrap(), [b'm'; 1000]);
            }
        }
    }
    // A repair too.
    std::fs::write(game.join(LEVEL1), [b'm'; 1000]).unwrap();
    let dl = Download {
        free_space: &one_disk,
        ..download(&env.source)
    };
    let keeper = keeper_of(&game, &record.files);
    let refused = dl.check_game(&set, &game, true, Some(&keeper)).await;
    assert!(matches!(refused, Err(Error::Refused(_))), "{refused:?}");
}

/// The state of the files is taken as soon as they are in place: one the person changes while
/// GOG's setup files still download, its size kept, is not noted as Slatty's, and an uninstall
/// leaves it.
#[tokio::test]
async fn a_change_made_before_an_install_ends_is_left_by_an_uninstall() {
    let mine: &[u8] = b"[FAKE] my mod, same!";
    let mut env = Env::new("changed-before-end");
    let support = env.source.file("setup.bin", b"[FAKE] setup", &["support"]);
    env.source.manifests.get_mut("m1").unwrap().push(support);
    let set = collect_files(&env.source, &env.depots).await.unwrap();
    let game = env.target();
    let level = game.join(LEVEL1);
    let source = Hooked {
        inner: &env.source,
        hook: Box::new(|| {
            // Nothing is there until the folder is in place.
            if level.exists() {
                std::fs::write(&level, mine).unwrap();
            }
        }),
    };
    let keeper = keeper_of(&game, &[]);
    let support = support_dir(&dirs(&game), "1");
    let partial = env.partial();
    let dl = download(&source);
    let files = place_windows(&dl, &set, Some(&partial), &game, &support, &keeper)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&level).unwrap(), mine);
    record_of(&game, files).save(&dirs(&game), "1").unwrap();
    let db = registered(&game);
    let report = maintenance::uninstall(&db, &dirs(&game), "1", false).unwrap();
    assert!(report.kept.contains(&PathBuf::from(LEVEL1)));
    assert_eq!(std::fs::read(&level).unwrap(), mine);
}

/// What an update that stopped had written is added to the record, the files it did not list
/// included: they are Slatty's to delete, and not to copy.
#[tokio::test]
async fn an_update_that_stopped_notes_the_new_files_it_wrote() {
    let mut env = Env::new("stopped-notes");
    let (game, _, files) = installed(&env).await;
    let set = second_build(&mut env).await;
    let new = set.files.iter().find(|(p, _)| p.ends_with("level1.pak"));
    let chunk = new.unwrap().1.chunks.last().unwrap();
    *env.source.fail_on.lock().unwrap() = Some(chunk.compressed_md5.clone());
    let record = record_of(&game, files);
    let keeper = keeper_of(&game, &record.files);
    let dl = download(&env.source);
    maintenance::apply_update(&dl, &set, &record, &game, &[], &keeper, &|| Ok(()))
        .await
        .unwrap_err();
    let noted = keeper.progressed(&record);
    let level2 = noted
        .files
        .iter()
        .find(|f| Path::new(&f.path) == Path::new(LEVEL2));
    assert_eq!(level2.unwrap().seen(), Seen::of(&game.join(LEVEL2)));
}

/// A comparison stops between two files when it is paused, and notes nothing of a file found right
/// through a link: it is not the one Slatty wrote.
#[cfg(unix)]
#[tokio::test]
async fn a_comparison_can_be_paused_and_notes_no_file_behind_a_link() {
    let env = Env::new("settle-limits");
    let (game, set, _) = installed(&env).await;
    let elsewhere = env.root.join("level1.pak");
    std::fs::rename(game.join(LEVEL1), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, game.join(LEVEL1)).unwrap();
    let paths = || set.files.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>();
    let builds = || vec![set.files.iter().cloned().collect()];
    let keeper = keeper_of(&game, &[]);
    let paused = CancellationToken::new();
    paused.cancel();
    let stopped = keeper
        .settle(paths(), builds(), verify_file, &paused, &|_| {})
        .await;
    assert!(matches!(stopped, Err(Error::Cancelled)), "{stopped:?}");
    assert_eq!(keeper.unknown(paths()).len(), 4);

    let on = CancellationToken::new();
    keeper
        .settle(paths(), builds(), verify_file, &on, &|_| {})
        .await
        .unwrap();
    assert_eq!(keeper.unknown(paths()), [PathBuf::from(LEVEL1)]);
    // Nor does a check.
    let keeper = keeper_of(&game, &[]);
    let dl = download(&env.source);
    let checked = dl.check_game(&set, &game, false, Some(&keeper)).await;
    assert!(checked.unwrap().bad.is_empty());
    assert_eq!(keeper.unknown(paths()), [PathBuf::from(LEVEL1)]);
}

/// An operation that fails tells of the copies it made, its cause kept.
#[tokio::test]
async fn a_failure_tells_of_the_copies_made_before_it() {
    let env = Env::new("told-on-failure");
    let (game, _, files) = installed(&env).await;
    let keeper = keeper_of(&game, &files);
    let bare = keeper.telling::<()>(Err(Error::Cancelled)).unwrap_err();
    assert!(bare.copies().is_none() && matches!(bare, Error::Cancelled));
    std::fs::write(game.join(LEVEL1), b"[FAKE] my mod").unwrap();
    keeper.keep(Path::new(LEVEL1)).unwrap();
    let told = keeper.telling::<()>(Err(Error::Cancelled)).unwrap_err();
    assert_eq!(told.copies().unwrap().files, [PathBuf::from(LEVEL1)]);
    assert!(matches!(told.cause(), Error::Cancelled));
    let network = Error::Http {
        context: "test",
        status: 503,
    };
    let told = keeper.telling::<()>(Err(network)).unwrap_err();
    assert!(told.is_temporary(), "resumed by itself all the same");
}
