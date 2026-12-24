//! ADR-0046 for GOG's Linux builds: what the person changes or adds in a game's folder, links
//! included, is never lost.

use super::*;
use crate::installer::InstallRecord;
use crate::installer::tests::over;
use crate::maintenance;

fn file<'a>(name: &'a str, data: &'a [u8]) -> File<'a> {
    File {
        name,
        data,
        mode: 0o100644,
        deflate: false,
    }
}

fn link<'a>(name: &'a str, target: &'a str) -> File<'a> {
    File {
        mode: 0o120777,
        ..file(name, target.as_bytes())
    }
}

async fn build_of(files: &[File<'_>]) -> (Fake, LinuxSet) {
    let source = Fake::new(vec![installer(b"#!/bin/sh\n", files, false)]);
    let set = LinuxSet::new(&[Part {
        installer: installer_of("1"),
        entries: read_entries(&source, 0).await.unwrap(),
    }])
    .unwrap();
    (source, set)
}

fn download<S: Source>(source: &S) -> LinuxDownload<'_, S> {
    LinuxDownload {
        source,
        cancel: CancellationToken::new(),
        progress: &|_| {},
        free_space: &plenty,
    }
}

/// A game installed from `files`: its folder, removed at the end, and its record.
struct Game {
    root: PathBuf,
    game: PathBuf,
    source: Fake,
    set: LinuxSet,
    record: InstallRecord,
}

impl Game {
    async fn installed(name: &str, files: &[File<'_>]) -> Game {
        let (source, set) = build_of(files).await;
        let root = temp(name);
        let game = root.join("Game");
        let partial = root.join("partial");
        let dl = download(&source);
        dl.run(&set, &partial, &game).await.unwrap();
        let mut installed = Game {
            record: InstallRecord {
                build_id: "linux:1.0".into(),
                version: "1.0".into(),
                language: "en".into(),
                path: Some(game.clone()),
                dlcs: vec![],
                setup_build: None,
                setup_failures: 0,
                examined: true,
                files: Vec::new(),
            },
            root,
            game,
            source,
            set,
        };
        let files = installed.set.recorded_files();
        installed.record.files = installed.keeper().as_written(files);
        installed
    }

    fn keeper(&self) -> Arc<Keeper> {
        let dirs = Dirs::under(&self.root.join("app"));
        Keeper::new(&dirs, "1", &self.game, &self.record.files).unwrap()
    }

    async fn update<S: Source>(
        &self,
        source: &S,
        set: &LinuxSet,
    ) -> Result<maintenance::UpdateReport> {
        let (dl, keeper) = (download(source), self.keeper());
        maintenance::apply_linux_update(&dl, set, &self.record, &self.game, &keeper, &|| Ok(()))
            .await
    }

    async fn repair(&self) -> Checked {
        let dl = download(&self.source);
        dl.check_game(&self.set, &self.game, true, Some(&self.keeper()))
            .await
            .unwrap()
    }
}

impl Drop for Game {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A link of the old build becomes a folder of the new one: the new file in it is not taken for the
/// one the link led to. Nothing is copied of a game that is noted; of one never noted, the link,
/// which nothing tells of, and its update ends.
#[tokio::test]
async fn an_update_turns_a_link_into_a_folder() {
    for noted in [true, false] {
        let mut game = Game::installed(
            &format!("link-folder-{noted}"),
            &[
                file("data/noarch/start.sh", b"#!/bin/sh\n"),
                file("data/noarch/lib64/foo.so", b"[FAKE] library"),
                link("data/noarch/lib", "lib64"),
            ],
        )
        .await;
        if !noted {
            for f in &mut game.record.files {
                f.modified = None;
            }
        }
        let (source, second) = build_of(&[
            file("data/noarch/start.sh", b"#!/bin/sh\n"),
            file("data/noarch/lib/foo.so", b"[FAKE] library, version two"),
        ])
        .await;
        let report = game.update(&source, &second).await.unwrap();
        let copies = report.copies.map(|c| c.files);
        let expected = ["lib", "lib64/foo.so"].map(PathBuf::from).to_vec();
        assert_eq!(copies, (!noted).then_some(expected));
        assert!(
            !std::fs::symlink_metadata(game.game.join("lib"))
                .unwrap()
                .is_symlink()
        );
        assert_eq!(
            std::fs::read(game.game.join("lib/foo.so")).unwrap(),
            b"[FAKE] library, version two"
        );
    }
}

/// The fake installers, with something done each time a file is opened.
struct Hooked<'a>(&'a Fake, Box<dyn Fn() + Send + Sync + 'a>);

impl Source for Hooked<'_> {
    async fn size(&self, part: usize) -> Result<u64> {
        self.0.size(part).await
    }

    async fn open(
        &self,
        part: usize,
        start: u64,
        end: u64,
    ) -> Result<BoxStream<'static, Result<Vec<u8>>>> {
        (self.1)();
        self.0.open(part, start, end).await
    }
}

/// A file is copied right before it is replaced: what the person saves while its new version
/// downloads is copied too.
#[tokio::test]
async fn a_change_made_while_a_linux_file_downloads_is_copied() {
    let name = "data/noarch/game/config.txt";
    let game = Game::installed("changed-meanwhile", &[file(name, b"[FAKE] one")]).await;
    let (source, second) = build_of(&[file(name, b"[FAKE] version two")]).await;
    let config = game.game.join("game/config.txt");
    let save = || std::fs::write(&config, b"[FAKE] my settings").unwrap();
    let report = game
        .update(&Hooked(&source, Box::new(save)), &second)
        .await
        .unwrap();
    let copies = report.copies.unwrap();
    assert_eq!(
        std::fs::read(copies.folder.join("game/config.txt")).unwrap(),
        b"[FAKE] my settings"
    );
    assert_eq!(std::fs::read(&config).unwrap(), b"[FAKE] version two");
}

/// The fake installers, where the file `mine` becomes unreadable as its new version downloads, and
/// the other files arrive once that download is over.
struct Locking<'a> {
    inner: &'a Fake,
    mine: &'a Path,
    /// Where the new version starts in the installer.
    header: u64,
    asked: AtomicBool,
}

impl Source for Locking<'_> {
    async fn size(&self, part: usize) -> Result<u64> {
        self.inner.size(part).await
    }

    async fn open(
        &self,
        part: usize,
        start: u64,
        end: u64,
    ) -> Result<BoxStream<'static, Result<Vec<u8>>>> {
        if start == self.header {
            std::fs::remove_file(self.mine).unwrap();
            std::fs::write(self.mine, b"[FAKE] mine").unwrap();
            let unreadable = std::fs::Permissions::from_mode(0o000);
            std::fs::set_permissions(self.mine, unreadable).unwrap();
            self.asked.store(true, Ordering::SeqCst);
        } else {
            over(&self.asked, &self.mine.with_extension("slatty-dl")).await;
        }
        self.inner.open(part, start, end).await
    }
}

/// A copy that fails once the update runs stops it: the person's file stays, and only the files
/// already begun are downloaded.
#[tokio::test]
async fn a_copy_that_fails_stops_a_linux_update() {
    let game = Game::installed("copy-fails", &[file("data/noarch/a", b"[FAKE] one")]).await;
    let names: Vec<String> = (0..60).map(|i| format!("data/noarch/new{i}")).collect();
    let mut files = vec![file("data/noarch/a", b"[FAKE] version two")];
    files.extend(names.iter().map(|n| file(n, b"[FAKE] new")));
    let (source, second) = build_of(&files).await;
    let mine = game.game.join("a");
    let new = second.files.iter().find(|f| f.path == Path::new("a"));
    let locking = Locking {
        inner: &source,
        mine: &mine,
        header: new.unwrap().entry.header,
        asked: AtomicBool::new(false),
    };
    let stopped = game.update(&locking, &second).await;
    assert!(matches!(stopped, Err(Error::Io { .. })), "{stopped:?}");
    let written = (0..60)
        .filter(|i| game.game.join(format!("new{i}")).exists())
        .count();
    assert!(written < FILE_CONCURRENCY, "{written} of 60");
    assert_eq!(std::fs::metadata(&mine).unwrap().len(), 11, "still theirs");
    // Refused before anything changes the next time.
    let refused = game.update(&source, &second).await.unwrap_err().to_string();
    assert!(refused.contains("move or delete it"), "{refused}");
}

/// The copy of a file the build drops fails once, as when another program writes it: the update
/// stops there, tries it no more for the other files, and downloads none.
#[tokio::test]
async fn a_dropped_file_that_cannot_be_copied_stops_the_update() {
    let game = Game::installed("drop-fails", &[file("data/noarch/old", b"[FAKE] one")]).await;
    let names: Vec<String> = (0..60).map(|i| format!("data/noarch/new{i}")).collect();
    let files: Vec<_> = names.iter().map(|n| file(n, b"[FAKE] new")).collect();
    let (source, second) = build_of(&files).await;
    let old = game.game.join("old");
    // Called right before the dropped files are copied: unreadable at the first try only.
    let tries = AtomicUsize::new(0);
    let begin = || {
        let first = tries.fetch_add(1, Ordering::SeqCst) == 0;
        let mode = if first { 0o000 } else { 0o644 };
        std::fs::set_permissions(&old, std::fs::Permissions::from_mode(mode)).unwrap();
        Ok(())
    };
    std::fs::write(&old, b"[FAKE] mine").unwrap();
    let (dl, keeper) = (download(&source), game.keeper());
    let (record, dir) = (&game.record, &game.game);
    let stopped = maintenance::apply_linux_update(&dl, &second, record, dir, &keeper, &begin).await;
    assert!(matches!(stopped, Err(Error::Io { .. })), "{stopped:?}");
    assert_eq!(tries.load(Ordering::SeqCst), 1);
    let written = names
        .iter()
        .filter(|n| dir.join(n.trim_start_matches("data/noarch/")).exists())
        .count();
    assert_eq!(written, 0);
    assert!(old.exists());
}

/// A repair refuses, before it changes anything, a file that cannot be read, and one whose copy has
/// no room.
#[tokio::test]
async fn a_linux_repair_refuses_what_it_cannot_copy_before_anything_changes() {
    let files = [
        file("data/noarch/a", b"[FAKE] one"),
        file("data/noarch/b", b"[FAKE] two"),
    ];
    let game = Game::installed("repair-refused", &files).await;
    let (a, b) = (game.game.join("a"), game.game.join("b"));
    std::fs::write(&b, b"[FAKE] my longer file").unwrap();
    let copies = game.root.join("app");
    let full = |p: &Path| {
        if p.starts_with(&copies) {
            Ok(1)
        } else {
            plenty(p)
        }
    };
    let mut dl = download(&game.source);
    dl.free_space = &full;
    let keeper = game.keeper();
    let refused = dl.check_game(&game.set, &game.game, true, Some(&keeper));
    let refused = refused.await.unwrap_err().to_string();
    assert!(refused.contains("not enough disk space"), "{refused}");

    std::fs::write(&a, b"[FAKE] ONE").unwrap();
    std::fs::set_permissions(&a, std::fs::Permissions::from_mode(0o000)).unwrap();
    dl.free_space = &plenty;
    let refused = dl.check_game(&game.set, &game.game, true, Some(&keeper));
    let refused = refused.await.unwrap_err().to_string();
    assert!(refused.contains("move or delete it"), "{refused}");
    assert_eq!(std::fs::read(&b).unwrap(), b"[FAKE] my longer file");
}

/// A link leading out of the game that the person made where the installer has one Slatty leaves
/// out: a repair takes it away, copied first, and tells of it.
#[tokio::test]
async fn a_repair_that_removes_a_link_copies_it_and_tells_of_it() {
    let game = Game::installed(
        "removes-link",
        &[
            file("data/noarch/start.sh", b"#!/bin/sh\n"),
            link("data/noarch/libfake.so", "/usr/lib/[FAKE]/libfake.so"),
        ],
    )
    .await;
    let mine = game.game.join("libfake.so");
    assert!(std::fs::symlink_metadata(&mine).is_err(), "left out");
    std::os::unix::fs::symlink("/opt/[FAKE]/libfake.so", &mine).unwrap();
    let checked = game.repair().await;
    assert!(std::fs::symlink_metadata(&mine).is_err());
    assert_eq!(checked.bad, [PathBuf::from("libfake.so")]);
    let copies = checked.copies.unwrap();
    assert_eq!(
        std::fs::read_link(copies.folder.join("libfake.so")).unwrap(),
        Path::new("/opt/[FAKE]/libfake.so")
    );
}

/// A link that leads out only through another one, in a place the person had a file: the file is
/// copied before the link is made, then found to lead out, and told of though nothing was repaired.
#[tokio::test]
async fn a_link_leading_out_through_another_tells_of_the_file_it_replaced() {
    let game = Game::installed(
        "link-chain",
        &[
            file("data/noarch/sub/start.sh", b"#!/bin/sh\n"),
            link("data/noarch/sub/up", ".."),
            link("data/noarch/out", "sub/up/.."),
        ],
    )
    .await;
    let mine = game.game.join("out");
    let _ = std::fs::remove_file(&mine);
    std::fs::write(&mine, b"[FAKE] mine").unwrap();
    let checked = game.repair().await;
    let copies = checked.copies.unwrap();
    assert_eq!(
        std::fs::read(copies.folder.join("out")).unwrap(),
        b"[FAKE] mine"
    );
    assert_eq!(checked.bad, [PathBuf::from("out")]);
}
