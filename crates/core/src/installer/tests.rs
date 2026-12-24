use std::collections::{HashMap, HashSet};
use std::io::{Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use flate2::Compression;
use flate2::write::ZlibEncoder;
use md5::{Digest, Md5};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::fsutil;
use crate::galaxy::{Build, Chunk, ContentSource, Depot, DepotFile, DepotItem, Meta, Product};

const CHUNK: usize = 4;

/// In-memory CDN with fault injection; content is fictitious test data.
#[derive(Default)]
struct MemoryContent {
    manifests: HashMap<String, Vec<DepotItem>>,
    chunks: HashMap<String, Vec<u8>>,
    fetched: AtomicUsize,
    fail_on: Mutex<Option<String>>,
    /// Stands for a disk found full as this chunk is written.
    full_on: Mutex<Option<String>>,
    corrupt: Mutex<Option<String>>,
    /// This chunk arrives late, after the ones that follow it.
    slow: Mutex<Option<String>>,
    products: Mutex<std::collections::HashSet<String>>,
}

impl MemoryContent {
    fn file(&mut self, path: &str, content: &[u8], flags: &[&str]) -> DepotItem {
        let chunks = content
            .chunks(CHUNK)
            .map(|part| {
                let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
                z.write_all(part).unwrap();
                let compressed = z.finish().unwrap();
                let c = Chunk {
                    md5: fsutil::hex(&Md5::digest(part)),
                    compressed_md5: fsutil::hex(&Md5::digest(&compressed)),
                    size: part.len() as u64,
                    compressed_size: compressed.len() as u64,
                };
                self.chunks.insert(c.compressed_md5.clone(), compressed);
                c
            })
            .collect();
        DepotItem::DepotFile(DepotFile {
            path: path.into(),
            chunks,
            flags: flags.iter().map(|f| f.to_string()).collect(),
            md5: None,
            sfc_ref: None,
            product_id: String::new(),
        })
    }
}

impl ContentSource for MemoryContent {
    async fn depot_manifest(&self, depot: &Depot) -> Result<Vec<DepotItem>> {
        self.manifests
            .get(&depot.manifest)
            .cloned()
            .ok_or(Error::Http {
                context: "test manifest",
                status: 404,
            })
    }

    async fn chunk(&self, product_id: &str, compressed_md5: &str) -> Result<Vec<u8>> {
        self.fetched.fetch_add(1, Ordering::SeqCst);
        self.products.lock().unwrap().insert(product_id.to_string());
        if self.fail_on.lock().unwrap().as_deref() == Some(compressed_md5) {
            return Err(Error::Http {
                context: "test network",
                status: 503,
            });
        }
        if self.full_on.lock().unwrap().as_deref() == Some(compressed_md5) {
            return Err(Error::io(
                "test write",
                std::io::ErrorKind::StorageFull.into(),
            ));
        }
        let mut data = self
            .chunks
            .get(compressed_md5)
            .cloned()
            .ok_or(Error::Http {
                context: "test chunk",
                status: 404,
            })?;
        if self.corrupt.lock().unwrap().as_deref() == Some(compressed_md5) {
            data[0] ^= 0xff;
        }
        let slow = self.slow.lock().unwrap().as_deref() == Some(compressed_md5);
        if slow {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        Ok(data)
    }
}

/// A keeper told of nothing for the game in `game`, its copies beside it.
fn keeper(game: &Path) -> Arc<Keeper> {
    let app = game.parent().unwrap().join("app");
    Keeper::new(&crate::paths::Dirs::under(&app), "1", game, &[]).unwrap()
}

struct Env {
    root: PathBuf,
    source: MemoryContent,
    depots: Vec<Depot>,
}

impl Env {
    fn new(name: &str) -> Env {
        let root = std::env::temp_dir().join(format!("slatty-inst-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut source = MemoryContent::default();
        let items = vec![
            source.file("Game.exe", b"[FAKE] executable bytes", &["executable"]),
            source.file("data\\level1.pak", b"0123456789abcdefghij", &[]),
            source.file("goggame-1.info", b"{}", &[]),
            source.file("empty.txt", b"", &[]),
            source.file("support.ico", b"icon", &["support"]),
            DepotItem::DepotDirectory {
                path: "saves".into(),
            },
        ];
        source.manifests.insert("m1".into(), items);
        let depots = vec![Depot {
            product_id: "1".into(),
            languages: vec!["*".into()],
            manifest: "m1".into(),
            size: 0,
            compressed_size: 0,
        }];
        Env {
            root,
            source,
            depots,
        }
    }

    fn target(&self) -> PathBuf {
        self.root.join("Game")
    }

    fn partial(&self) -> PathBuf {
        partial_dir(&self.root, "Game")
    }

    async fn run(&self, cancel: &CancellationToken, free: u64) -> Result<()> {
        let set = collect_files(&self.source, &self.depots).await?;
        let free_space = move |_: &Path| Ok(free);
        Download {
            source: &self.source,
            cancel: cancel.clone(),
            progress: &|_| {},
            free_space: &free_space,
        }
        .run(&set, &self.partial(), &self.target())
        .await
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

const PLENTY: u64 = 1 << 40;

#[cfg(unix)]
#[tokio::test]
async fn downloading_cannot_truncate_a_temporary_symlink_target() {
    let env = Env::new("temporary-link");
    std::fs::create_dir_all(env.partial()).unwrap();
    let outside = env.root.join("unrelated");
    std::fs::write(&outside, b"keep").unwrap();
    std::os::unix::fs::symlink(&outside, env.partial().join("Game.exe.slatty-dl")).unwrap();
    let _ = env.run(&CancellationToken::new(), PLENTY).await;
    assert_eq!(std::fs::read(outside).unwrap(), b"keep");
}

/// A chunk's sizes come from the manifest: one no chunk can have is refused as the manifest is
/// read, before anything is allocated for it or added up with the others.
#[tokio::test]
async fn a_manifest_with_an_impossible_chunk_size_is_refused() {
    for huge in [u64::MAX, MAX_CHUNK + 1] {
        let mut env = Env::new("huge-chunk");
        for item in env.source.manifests.get_mut("m1").unwrap() {
            if let DepotItem::DepotFile(f) = item {
                f.chunks[0].size = huge;
                break;
            }
        }
        let r = collect_files(&env.source, &env.depots).await;
        assert!(matches!(r, Err(Error::Refused(_))), "{huge}: {r:?}");
    }
}

/// A game writes its folder: an empty folder of the build, under one the game replaced with a
/// link out of it (a junction on Windows), is never made there by a repair.
#[tokio::test]
async fn a_repair_never_makes_folders_through_a_folder_the_game_replaced() {
    let mut env = Env::new("planted-dirs");
    env.source
        .manifests
        .get_mut("m1")
        .unwrap()
        .push(DepotItem::DepotDirectory {
            path: "saves\\profiles".into(),
        });
    env.run(&CancellationToken::new(), PLENTY).await.unwrap();
    assert!(env.target().join("saves/profiles").is_dir());
    let outside = env.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::remove_dir_all(env.target().join("saves")).unwrap();
    crate::platform::link_folder(&outside, &env.target().join("saves"));
    let set = collect_files(&env.source, &env.depots).await.unwrap();
    let free_space = |_: &Path| Ok(PLENTY);
    let result = Download {
        source: &env.source,
        cancel: CancellationToken::new(),
        progress: &|_| {},
        free_space: &free_space,
    }
    .check_installed(&set, &env.target(), true)
    .await;
    assert!(matches!(result, Err(Error::Refused(_))), "{result:?}");
    assert!(!outside.join("profiles").exists());
}

#[tokio::test]
async fn installs_verified_files_and_publishes_atomically() {
    let env = Env::new("ok");
    env.run(&CancellationToken::new(), PLENTY).await.unwrap();
    let t = env.target();
    assert_eq!(
        std::fs::read(t.join("data/level1.pak")).unwrap(),
        b"0123456789abcdefghij"
    );
    assert_eq!(std::fs::read(t.join("empty.txt")).unwrap(), b"");
    assert!(t.join("saves").is_dir());
    assert!(!t.join("support.ico").exists());
    #[cfg(unix)]
    assert_eq!(
        std::fs::metadata(t.join("Game.exe"))
            .unwrap()
            .permissions()
            .mode()
            & 0o111,
        0o111
    );
    assert!(!env.partial().exists());
}

#[tokio::test]
async fn chunks_arriving_out_of_order_land_at_their_place() {
    let env = Env::new("order");
    let level = env.source.manifests["m1"]
        .iter()
        .find_map(|i| match i {
            DepotItem::DepotFile(f) if f.path.ends_with("level1.pak") => Some(f.clone()),
            _ => None,
        })
        .unwrap();
    *env.source.slow.lock().unwrap() = Some(level.chunks[0].compressed_md5.clone());
    env.run(&CancellationToken::new(), PLENTY).await.unwrap();
    assert_eq!(
        std::fs::read(env.target().join("data/level1.pak")).unwrap(),
        b"0123456789abcdefghij"
    );
}

#[tokio::test]
async fn interrupted_install_resumes_without_refetching_finished_files() {
    let env = Env::new("resume");
    let total_chunks = env.source.chunks.len() - 1;
    let DepotItem::DepotFile(exe) = &env.source.manifests["m1"][0] else {
        unreachable!()
    };
    *env.source.fail_on.lock().unwrap() = Some(exe.chunks.last().unwrap().compressed_md5.clone());
    assert!(env.run(&CancellationToken::new(), PLENTY).await.is_err());
    assert!(
        !env.target().exists(),
        "nothing may be published after a failure"
    );
    assert!(env.partial().exists());

    *env.source.fail_on.lock().unwrap() = None;
    let before = env.source.fetched.load(Ordering::SeqCst);
    env.run(&CancellationToken::new(), PLENTY).await.unwrap();
    let refetched = env.source.fetched.load(Ordering::SeqCst) - before;
    assert!(
        refetched < total_chunks,
        "{refetched} of {total_chunks} chunks fetched again"
    );
    assert_eq!(
        std::fs::read(env.target().join("Game.exe")).unwrap(),
        b"[FAKE] executable bytes"
    );
}

/// Progress tells the bytes received from the network (chunks as GOG sends them, compressed) apart
/// from those written: the speed shown is the network's. A chunk copied from the file already
/// there is not received.
#[tokio::test]
async fn progress_counts_the_bytes_received_apart_from_those_written() {
    let env = Env::new("network-bytes");
    let set = collect_files(&env.source, &env.depots).await.unwrap();
    let sent: u64 = set
        .files
        .iter()
        .flat_map(|(_, f)| &f.chunks)
        .map(|c| c.compressed_size)
        .sum();
    let last = Mutex::new(Progress::default());
    let free_space = |_: &Path| Ok(PLENTY);
    Download {
        source: &env.source,
        cancel: CancellationToken::new(),
        progress: &|p| *last.lock().unwrap() = p,
        free_space: &free_space,
    }
    .run(&set, &env.partial(), &env.target())
    .await
    .unwrap();
    let p = *last.lock().unwrap();
    assert_eq!(p.network_bytes, sent);
    assert_eq!(p.bytes_done, set.disk_size());
    assert_ne!(p.network_bytes, p.bytes_done, "compressed on the way");

    // Repaired in place: the chunks still right are copied, not received.
    std::fs::write(
        env.target().join("data/level1.pak"),
        b"0123456789abcdefghiX",
    )
    .unwrap();
    let last = Mutex::new(Progress::default());
    Download {
        source: &env.source,
        cancel: CancellationToken::new(),
        progress: &|p| *last.lock().unwrap() = p,
        free_space: &free_space,
    }
    .check_installed(&set, &env.target(), true)
    .await
    .unwrap();
    let p = *last.lock().unwrap();
    assert!(p.network_bytes > 0 && p.network_bytes < sent, "{p:?}");
}

/// A set with no file, as a game's support files often are, reports no progress: an install would
/// otherwise end on a line of 0 files of 0.
#[tokio::test]
async fn an_empty_set_reports_no_progress() {
    let env = Env::new("empty-set");
    std::fs::create_dir_all(env.target()).unwrap();
    let reported = AtomicUsize::new(0);
    let free_space = |_: &Path| Ok(PLENTY);
    for repair in [false, true] {
        Download {
            source: &env.source,
            cancel: CancellationToken::new(),
            progress: &|_| {
                reported.fetch_add(1, Ordering::Relaxed);
            },
            free_space: &free_space,
        }
        .check_installed(&FileSet::default(), &env.target(), repair)
        .await
        .unwrap();
    }
    assert_eq!(reported.load(Ordering::Relaxed), 0);
}

/// A disk found full stops every file at once: the others would fail the same way after their
/// chunks were downloaded for nothing. No temporary file is left behind.
#[tokio::test]
async fn a_full_disk_stops_the_other_files() {
    let mut env = Env::new("full");
    let mut items = env.source.manifests["m1"].clone();
    for n in 0..24 {
        // Ten chunks of their own each.
        let contents: String = (0..10).map(|k| format!("{n:02}{k:02}")).collect();
        items.push(env.source.file(
            &format!("data\\[FAKE] part {n}.pak"),
            contents.as_bytes(),
            &[],
        ));
    }
    env.source.manifests.insert("m1".into(), items);
    let total = env.source.chunks.len();
    let DepotItem::DepotFile(exe) = &env.source.manifests["m1"][0] else {
        unreachable!()
    };
    *env.source.full_on.lock().unwrap() = Some(exe.chunks[0].compressed_md5.clone());
    let err = env
        .run(&CancellationToken::new(), PLENTY)
        .await
        .unwrap_err();
    assert!(err.is_disk_full(), "{err}");
    let fetched = env.source.fetched.load(Ordering::SeqCst);
    assert!(fetched < total / 4, "{fetched} of {total} chunks fetched");
    let temporary: Vec<_> = walkdir(&env.partial())
        .into_iter()
        .filter(|p| p.to_string_lossy().ends_with(".slatty-dl"))
        .collect();
    assert!(temporary.is_empty(), "{temporary:?}");
}

/// A download GOG cannot serve for now (offline, rate limited, failing) is left cut off, to resume
/// by itself once GOG answers; one that would fail again (a full disk, a refusal) is failed.
#[test]
fn a_download_gog_cannot_serve_for_now_is_left_to_resume() {
    let http = |status| Error::Http {
        context: "test",
        status,
    };
    assert_eq!(super::state_after(&http(503)), DOWNLOADING);
    assert_eq!(super::state_after(&http(429)), DOWNLOADING);
    assert_eq!(super::state_after(&http(404)), FAILED);
    assert_eq!(
        super::state_after(&Error::io("test", std::io::ErrorKind::StorageFull.into())),
        FAILED
    );
    assert_eq!(super::state_after(&Error::Refused("[FAKE]".into())), FAILED);
    assert_eq!(super::state_after(&Error::Cancelled), PAUSED);
}

fn walkdir(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(walkdir(&path));
        }
        found.push(path);
    }
    found
}

#[tokio::test]
async fn corrupted_chunk_stops_the_install() {
    let env = Env::new("corrupt");
    let DepotItem::DepotFile(pak) = &env.source.manifests["m1"][1] else {
        unreachable!()
    };
    *env.source.corrupt.lock().unwrap() = Some(pak.chunks[2].compressed_md5.clone());
    let err = env
        .run(&CancellationToken::new(), PLENTY)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("corrupted"));
    assert!(!env.target().exists());
}

/// A large file an earlier attempt finished was synced to disk before it took its name: a resumed
/// download takes it on its size rather than reading the whole game again. Verify still reads it.
#[tokio::test]
async fn a_resumed_download_takes_large_finished_files_on_their_size() {
    let mut env = Env::new("synced");
    let big = vec![7u8; SYNCED_FROM as usize];
    let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
    z.write_all(&big).unwrap();
    let compressed = z.finish().unwrap();
    let chunk = Chunk {
        md5: fsutil::hex(&Md5::digest(&big)),
        compressed_md5: fsutil::hex(&Md5::digest(&compressed)),
        size: big.len() as u64,
        compressed_size: compressed.len() as u64,
    };
    env.source
        .chunks
        .insert(chunk.compressed_md5.clone(), compressed);
    env.source
        .manifests
        .get_mut("m1")
        .unwrap()
        .push(DepotItem::DepotFile(DepotFile {
            path: "data\\big.pak".into(),
            chunks: vec![chunk],
            flags: Vec::new(),
            md5: None,
            sfc_ref: None,
            product_id: String::new(),
        }));
    std::fs::create_dir_all(env.partial().join("data")).unwrap();
    let left = vec![0u8; big.len()];
    std::fs::write(env.partial().join("data/big.pak"), &left).unwrap();
    env.run(&CancellationToken::new(), PLENTY).await.unwrap();
    assert!(
        std::fs::read(env.target().join("data/big.pak")).unwrap() == left,
        "not read again"
    );

    let set = collect_files(&env.source, &env.depots).await.unwrap();
    let free_space = |_: &Path| Ok(PLENTY);
    let dl = Download {
        source: &env.source,
        cancel: CancellationToken::new(),
        progress: &|_| {},
        free_space: &free_space,
    };
    let bad = dl
        .check_installed(&set, &env.target(), false)
        .await
        .unwrap();
    assert_eq!(bad.bad, [PathBuf::from("data/big.pak")]);
}

#[tokio::test]
async fn tampered_file_left_from_an_earlier_attempt_is_redownloaded() {
    let env = Env::new("tamper");
    std::fs::create_dir_all(env.partial().join("data")).unwrap();
    std::fs::write(
        env.partial().join("data/level1.pak"),
        b"XXXXXXXXXXXXXXXXXXXX",
    )
    .unwrap();
    env.run(&CancellationToken::new(), PLENTY).await.unwrap();
    assert_eq!(
        std::fs::read(env.target().join("data/level1.pak")).unwrap(),
        b"0123456789abcdefghij"
    );
}

#[tokio::test]
async fn paths_escaping_the_install_folder_are_refused() {
    for bad in [
        "..\\..\\evil.dll",
        "/etc/passwd",
        "C:\\Windows\\x.dll",
        "a/../../b",
    ] {
        let mut env = Env::new("escape");
        let item = env.source.file(bad, b"x", &[]);
        env.source.manifests.get_mut("m1").unwrap().push(item);
        assert!(
            matches!(
                env.run(&CancellationToken::new(), PLENTY).await,
                Err(Error::Refused(_))
            ),
            "{bad}"
        );
        assert_eq!(
            env.source.fetched.load(Ordering::SeqCst),
            0,
            "nothing downloaded for {bad}"
        );
    }
}

#[tokio::test]
async fn cancellation_keeps_partial_data_and_publishes_nothing() {
    let env = Env::new("cancel");
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        env.run(&cancel, PLENTY).await,
        Err(Error::Cancelled)
    ));
    assert!(!env.target().exists());
}

#[tokio::test]
async fn insufficient_space_is_refused_before_downloading() {
    let env = Env::new("space");
    assert!(matches!(
        env.run(&CancellationToken::new(), 10).await,
        Err(Error::Refused(_))
    ));
    assert_eq!(env.source.fetched.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn existing_destination_is_never_overwritten() {
    let env = Env::new("exists");
    std::fs::create_dir_all(env.target()).unwrap();
    std::fs::write(env.target().join("mine.txt"), b"keep").unwrap();
    assert!(env.run(&CancellationToken::new(), PLENTY).await.is_err());
    assert_eq!(
        std::fs::read(env.target().join("mine.txt")).unwrap(),
        b"keep"
    );
}

#[tokio::test]
async fn paths_differing_by_case_are_one_file() {
    let mut env = Env::new("case");
    let item = env.source.file("DATA\\LEVEL1.PAK", b"override!", &[]);
    env.source.manifests.get_mut("m1").unwrap().push(item);
    let set = collect_files(&env.source, &env.depots).await.unwrap();
    let paks: Vec<_> = set
        .files
        .iter()
        .filter(|(p, _)| p.to_string_lossy().to_lowercase().contains("level1"))
        .collect();
    assert_eq!(paks.len(), 1);
    assert_eq!(paks[0].0, PathBuf::from("data/level1.pak"));
    assert_eq!(paks[0].1.size(), 9);
}

fn build() -> Build {
    Build {
        build_id: "b1".into(),
        version_name: "1.0".into(),
        link: String::new(),
        branch: None,
        generation: 2,
        date_published: None,
    }
}

fn meta(depots: Vec<Depot>) -> Meta {
    Meta {
        version: Some(2),
        base_product_id: "1".into(),
        client_id: Some("c".into()),
        install_directory: "Game".into(),
        depots,
        dependencies: vec!["MSVC2017".into()],
        products: vec![Product {
            product_id: "1".into(),
            name: "[FAKE] Game".into(),
            temp_executable: None,
            temp_arguments: None,
        }],
        script_interpreter: false,
    }
}

fn depot(product: &str, langs: &[&str], size: u64) -> Depot {
    Depot {
        product_id: product.into(),
        languages: langs.iter().map(|l| l.to_string()).collect(),
        manifest: format!("{product}-{}", langs.join("+")),
        size,
        compressed_size: size / 2,
    }
}

#[test]
fn plan_selects_depots_for_one_language_and_owned_dlc() {
    let mut m = meta(vec![
        depot("1", &["*"], 100),
        depot("1", &["en-US"], 10),
        depot("1", &["fr-FR"], 20),
        depot("2", &["*"], 999),
        depot("3", &["*"], 7),
    ]);
    m.products.push(Product {
        product_id: "2".into(),
        name: "[FAKE] Owned DLC".into(),
        temp_executable: None,
        temp_arguments: None,
    });
    m.products.push(Product {
        product_id: "3".into(),
        name: "[FAKE] Other DLC".into(),
        temp_executable: None,
        temp_arguments: None,
    });
    let owned: HashSet<String> = ["1", "2"].map(String::from).into();
    let plan = |lang: Option<&str>, sel: DlcSelection| {
        InstallPlan::new("1", build(), m.clone(), lang, &owned, &sel)
    };

    let all = plan(None, DlcSelection::AllOwned).unwrap();
    assert_eq!(all.language, "en-US");
    assert_eq!(all.disk_size, 110 + 999);
    assert_eq!(all.selected_dlcs(), vec!["2"]);
    assert!(
        all.dlcs
            .iter()
            .any(|d| d.id == "3" && !d.owned && !d.selected)
    );

    let base_only = plan(Some("FR-fr"), DlcSelection::Only(vec![])).unwrap();
    assert_eq!(base_only.disk_size, 120);
    assert!(
        plan(None, DlcSelection::Only(vec!["3".into()])).is_err(),
        "unowned DLC is refused"
    );
    assert!(plan(Some("de-DE"), DlcSelection::AllOwned).is_err());
}

#[test]
fn plan_refuses_unsafe_install_directory() {
    let mut m = meta(vec![depot("1", &["*"], 1)]);
    m.install_directory = "../outside".into();
    let plan = InstallPlan::new(
        "1",
        build(),
        m,
        None,
        &HashSet::new(),
        &DlcSelection::AllOwned,
    )
    .unwrap();
    assert!(plan.directory_name().is_err());
}

#[tokio::test]
async fn check_finds_damaged_files_and_repair_fetches_only_those() {
    let env = Env::new("repair");
    env.run(&CancellationToken::new(), PLENTY).await.unwrap();
    let game = env.target();
    std::fs::write(game.join("data/level1.pak"), b"0123456789abcdefghiX").unwrap();
    std::fs::remove_file(game.join("goggame-1.info")).unwrap();
    std::fs::write(game.join("saves/mine.sav"), b"keep me").unwrap();

    let set = collect_files(&env.source, &env.depots).await.unwrap();
    let free_space = |_: &Path| Ok(PLENTY);
    let dl = Download {
        source: &env.source,
        cancel: CancellationToken::new(),
        progress: &|_| {},
        free_space: &free_space,
    };

    let before = env.source.fetched.load(Ordering::SeqCst);
    let bad = dl.check_installed(&set, &game, false).await.unwrap().bad;
    assert_eq!(
        bad,
        vec![
            PathBuf::from("data/level1.pak"),
            PathBuf::from("goggame-1.info")
        ]
    );
    assert_eq!(
        env.source.fetched.load(Ordering::SeqCst),
        before,
        "checking downloads nothing"
    );

    let repaired = dl.check_installed(&set, &game, true).await.unwrap();
    assert_eq!(repaired.bad, bad);
    let fetched = env.source.fetched.load(Ordering::SeqCst) - before;
    assert_eq!(
        fetched,
        1 + 1,
        "only the damaged chunk of level1.pak, and the missing file"
    );
    assert_eq!(repaired.reused_bytes, 16, "intact chunks copied locally");
    assert_eq!(
        std::fs::read(game.join("data/level1.pak")).unwrap(),
        b"0123456789abcdefghij"
    );
    assert_eq!(
        std::fs::read(game.join("saves/mine.sav")).unwrap(),
        b"keep me"
    );
    assert!(
        dl.check_installed(&set, &game, false)
            .await
            .unwrap()
            .bad
            .is_empty()
    );
}

/// A damaged file the game left read-only is repaired all the same, on Windows too, which refuses
/// to replace a read-only file.
#[tokio::test]
async fn a_read_only_damaged_file_is_repaired() {
    let env = Env::new("repair-read-only");
    env.run(&CancellationToken::new(), PLENTY).await.unwrap();
    let pak = env.target().join("data/level1.pak");
    std::fs::write(&pak, b"0123456789abcdefghiX").unwrap();
    let mut permissions = std::fs::metadata(&pak).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&pak, permissions).unwrap();
    let set = collect_files(&env.source, &env.depots).await.unwrap();
    let free_space = |_: &Path| Ok(PLENTY);
    let dl = Download {
        source: &env.source,
        cancel: CancellationToken::new(),
        progress: &|_| {},
        free_space: &free_space,
    };
    let repaired = dl.check_installed(&set, &env.target(), true).await.unwrap();
    assert_eq!(repaired.bad, [PathBuf::from("data/level1.pak")]);
    assert_eq!(std::fs::read(&pak).unwrap(), b"0123456789abcdefghij");
}

#[tokio::test]
async fn update_replaces_changed_files_and_removes_dropped_ones_only() {
    let mut env = Env::new("update");
    env.run(&CancellationToken::new(), PLENTY).await.unwrap();
    let game = env.target();
    std::fs::write(game.join("saves/mine.sav"), b"keep me").unwrap();
    let old_set = collect_files(&env.source, &env.depots).await.unwrap();
    let old_record = InstallRecord {
        build_id: "b1".into(),
        version: "1.0".into(),
        language: "en-US".into(),
        path: Some(game.clone()),
        dlcs: vec![],
        setup_build: None,
        setup_failures: 0,
        examined: true,
        files: recorded_files(&old_set),
    };

    let items = vec![
        env.source
            .file("Game.exe", b"[FAKE] executable bytes", &["executable"]),
        env.source
            .file("data\\level1.pak", b"0123456789 version two", &[]),
        env.source.file("data\\level2.pak", b"brand new level", &[]),
        env.source.file("empty.txt", b"", &[]),
        DepotItem::DepotDirectory {
            path: "saves".into(),
        },
    ];
    env.source.manifests.insert("m2".into(), items);
    let depots = vec![Depot {
        manifest: "m2".into(),
        ..env.depots[0].clone()
    }];
    let new_set = collect_files(&env.source, &depots).await.unwrap();

    let free_space = |_: &Path| Ok(PLENTY);
    let dl = Download {
        source: &env.source,
        cancel: CancellationToken::new(),
        progress: &|_| {},
        free_space: &free_space,
    };
    let before = env.source.fetched.load(Ordering::SeqCst);
    let report = crate::maintenance::apply_update(
        &dl,
        &new_set,
        &old_record,
        &game,
        &[],
        &keeper(&game),
        &|| Ok(()),
    )
    .await
    .unwrap();

    assert_eq!(
        report.downloaded,
        vec![
            PathBuf::from("data/level1.pak"),
            PathBuf::from("data/level2.pak")
        ]
    );
    assert_eq!(report.removed, vec![PathBuf::from("goggame-1.info")]);
    let fetched = env.source.fetched.load(Ordering::SeqCst) - before;
    // level1.pak keeps its first two chunks ("0123", "4567"); level2.pak is new.
    assert_eq!(fetched, 4 + 4, "only new chunks of changed and new files");
    assert_eq!(report.reused_bytes, 8);
    assert_eq!(
        std::fs::read(game.join("data/level1.pak")).unwrap(),
        b"0123456789 version two"
    );
    assert_eq!(
        std::fs::read(game.join("saves/mine.sav")).unwrap(),
        b"keep me"
    );
    assert!(!game.join("goggame-1.info").exists());
}

/// An update refused for space leaves the game as it was and is not noted as started, so the game
/// stays playable; one that goes ahead is noted before its first file changes.
#[tokio::test]
async fn an_update_without_room_changes_nothing_and_is_not_noted() {
    let mut env = Env::new("update-space");
    env.run(&CancellationToken::new(), PLENTY).await.unwrap();
    let game = env.target();
    let old_set = collect_files(&env.source, &env.depots).await.unwrap();
    let old_record = InstallRecord {
        build_id: "b1".into(),
        version: "1.0".into(),
        language: "en-US".into(),
        path: Some(game.clone()),
        dlcs: vec![],
        setup_build: None,
        setup_failures: 0,
        examined: true,
        files: recorded_files(&old_set),
    };
    let items = vec![env.source.file(
        "Game.exe",
        b"[FAKE] executable bytes, version two",
        &["executable"],
    )];
    env.source.manifests.insert("m2".into(), items);
    let depots = vec![Depot {
        manifest: "m2".into(),
        ..env.depots[0].clone()
    }];
    let new_set = collect_files(&env.source, &depots).await.unwrap();
    let old_exe = std::fs::read(game.join("Game.exe")).unwrap();
    let begun = AtomicUsize::new(0);
    let begin = || {
        assert_eq!(std::fs::read(game.join("Game.exe")).unwrap(), old_exe);
        begun.fetch_add(1, Ordering::SeqCst);
        Ok(())
    };
    let update = |free: u64| {
        let free_space = move |_: &Path| Ok(free);
        let (source, set, record, game, begin) =
            (&env.source, &new_set, &old_record, &game, &begin);
        async move {
            let dl = Download {
                source,
                cancel: CancellationToken::new(),
                progress: &|_| {},
                free_space: &free_space,
            };
            crate::maintenance::apply_update(&dl, set, record, game, &[], &keeper(game), begin)
                .await
        }
    };

    let refused = update(0).await;
    assert!(matches!(refused, Err(Error::Refused(_))), "{refused:?}");
    assert_eq!(begun.load(Ordering::SeqCst), 0);
    assert_eq!(std::fs::read(game.join("Game.exe")).unwrap(), old_exe);

    update(PLENTY).await.unwrap();
    assert_eq!(begun.load(Ordering::SeqCst), 1);
    assert_eq!(
        std::fs::read(game.join("Game.exe")).unwrap(),
        b"[FAKE] executable bytes, version two"
    );
}

/// An update paused before any file changed (as it starts, or while it checks the installed files)
/// is not noted as started: the game stays playable rather than wait for an update that changed
/// nothing.
#[tokio::test]
async fn an_update_paused_before_any_file_changed_is_not_noted() {
    let env = Env::new("update-paused");
    env.run(&CancellationToken::new(), PLENTY).await.unwrap();
    let game = env.target();
    // Already on the build it is updated to.
    let set = collect_files(&env.source, &env.depots).await.unwrap();
    let record = InstallRecord {
        build_id: "b1".into(),
        version: "1.0".into(),
        language: "en-US".into(),
        path: Some(game.clone()),
        dlcs: vec![],
        setup_build: None,
        setup_failures: 0,
        examined: true,
        files: recorded_files(&set),
    };
    let begun = AtomicUsize::new(0);
    let begin = || {
        begun.fetch_add(1, Ordering::SeqCst);
        Ok(())
    };
    let update = |cancel: CancellationToken, pause_as_checking: bool| {
        let (source, set, record, game, begin) = (&env.source, &set, &record, &game, &begin);
        async move {
            let token = cancel.clone();
            let progress = move |_: Progress| {
                if pause_as_checking {
                    token.cancel();
                }
            };
            let free_space = |_: &Path| Ok(PLENTY);
            let dl = Download {
                source,
                cancel,
                progress: &progress,
                free_space: &free_space,
            };
            crate::maintenance::apply_update(&dl, set, record, game, &[], &keeper(game), begin)
                .await
        }
    };

    let paused = CancellationToken::new();
    paused.cancel();
    let before = update(paused, false).await;
    assert!(matches!(before, Err(Error::Cancelled)), "{before:?}");
    let checking = update(CancellationToken::new(), true).await;
    assert!(matches!(checking, Err(Error::Cancelled)), "{checking:?}");
    assert_eq!(begun.load(Ordering::SeqCst), 0, "nothing noted");
    // Not paused: noted once every file is checked, for its record to be rewritten.
    update(CancellationToken::new(), false).await.unwrap();
    assert_eq!(begun.load(Ordering::SeqCst), 1);
}

/// A file of the old build where the new one has a folder, or the reverse, is removed before the
/// new files are written: otherwise neither could be, and the update could never finish.
#[tokio::test]
async fn an_update_turns_a_file_into_a_folder_and_back() {
    let mut env = Env::new("file-folder");
    env.run(&CancellationToken::new(), PLENTY).await.unwrap();
    let game = env.target();
    std::fs::write(game.join("Movies"), b"[FAKE] old movie").unwrap();
    let mut files = recorded_files(&collect_files(&env.source, &env.depots).await.unwrap());
    files.push(RecordedFile {
        path: "Movies".into(),
        size: 16,
        modified: None,
    });
    let record = |files| InstallRecord {
        build_id: "b1".into(),
        version: "1.0".into(),
        language: "en-US".into(),
        path: Some(game.clone()),
        dlcs: vec![],
        setup_build: None,
        setup_failures: 0,
        examined: true,
        files,
    };
    let exe = env
        .source
        .file("Game.exe", b"[FAKE] executable bytes", &["executable"]);
    let as_folder = vec![
        exe.clone(),
        env.source
            .file("Movies\\intro.bik", b"[FAKE] new movie", &[]),
    ];
    let as_file = vec![exe, env.source.file("Movies", b"[FAKE] movie again", &[])];
    env.source.manifests.insert("folder".into(), as_folder);
    env.source.manifests.insert("file".into(), as_file);
    let set_of = |manifest: &str| {
        let depots = vec![Depot {
            manifest: manifest.into(),
            ..env.depots[0].clone()
        }];
        let source = &env.source;
        async move { collect_files(source, &depots).await.unwrap() }
    };
    let free_space = |_: &Path| Ok(PLENTY);
    let dl = Download {
        source: &env.source,
        cancel: CancellationToken::new(),
        progress: &|_| {},
        free_space: &free_space,
    };

    let folder = set_of("folder").await;
    let report = crate::maintenance::apply_update(
        &dl,
        &folder,
        &record(files),
        &game,
        &[],
        &keeper(&game),
        &|| Ok(()),
    )
    .await
    .unwrap();
    assert!(report.removed.contains(&PathBuf::from("Movies")));
    assert_eq!(
        std::fs::read(game.join("Movies/intro.bik")).unwrap(),
        b"[FAKE] new movie"
    );

    let file = set_of("file").await;
    let report = crate::maintenance::apply_update(
        &dl,
        &file,
        &record(recorded_files(&folder)),
        &game,
        &[],
        &keeper(&game),
        &|| Ok(()),
    )
    .await
    .unwrap();
    assert_eq!(report.removed, [PathBuf::from("Movies/intro.bik")]);
    assert_eq!(
        std::fs::read(game.join("Movies")).unwrap(),
        b"[FAKE] movie again"
    );
}

/// Nor does a file of the old build keep an empty folder of the new one from being made, when no
/// other file changes.
#[tokio::test]
async fn an_update_makes_a_folder_where_a_file_it_drops_was() {
    let mut env = Env::new("file-empty-folder");
    env.run(&CancellationToken::new(), PLENTY).await.unwrap();
    let game = env.target();
    std::fs::write(game.join("Screens"), b"[FAKE] old file").unwrap();
    let old = collect_files(&env.source, &env.depots).await.unwrap();
    let mut files = recorded_files(&old);
    files.push(RecordedFile {
        path: "Screens".into(),
        size: 15,
        modified: None,
    });
    let record = InstallRecord {
        build_id: "b1".into(),
        version: "1.0".into(),
        language: "en-US".into(),
        path: Some(game.clone()),
        dlcs: vec![],
        setup_build: None,
        setup_failures: 0,
        examined: true,
        files,
    };
    let mut items = env.source.manifests["m1"].clone();
    items.push(DepotItem::DepotDirectory {
        path: "Screens".into(),
    });
    env.source.manifests.insert("m2".into(), items);
    let depots = vec![Depot {
        manifest: "m2".into(),
        ..env.depots[0].clone()
    }];
    let set = collect_files(&env.source, &depots).await.unwrap();
    let free_space = |_: &Path| Ok(PLENTY);
    let dl = Download {
        source: &env.source,
        cancel: CancellationToken::new(),
        progress: &|_| {},
        free_space: &free_space,
    };
    let report = crate::maintenance::apply_update(
        &dl,
        &set,
        &record,
        &game,
        &[],
        &keeper(&game),
        &|| Ok(()),
    )
    .await
    .unwrap();
    assert!(report.downloaded.is_empty());
    assert_eq!(report.removed, [PathBuf::from("Screens")]);
    assert!(game.join("Screens").is_dir());
}

#[tokio::test]
async fn chunks_moved_inside_a_changed_file_are_reused() {
    let mut env = Env::new("moved");
    env.run(&CancellationToken::new(), PLENTY).await.unwrap();
    let game = env.target();
    // A whole chunk inserted at the start shifts the old chunks by one chunk.
    let items = vec![
        env.source
            .file("data\\level1.pak", b"NEW!0123456789abcdefghij", &[]),
    ];
    env.source.manifests.insert("m2".into(), items);
    let depots = vec![Depot {
        manifest: "m2".into(),
        ..env.depots[0].clone()
    }];
    let set = collect_files(&env.source, &depots).await.unwrap();
    let free_space = |_: &Path| Ok(PLENTY);
    let dl = Download {
        source: &env.source,
        cancel: CancellationToken::new(),
        progress: &|_| {},
        free_space: &free_space,
    };
    let before = env.source.fetched.load(Ordering::SeqCst);
    let checked = dl.check_installed(&set, &game, true).await.unwrap();
    assert_eq!(env.source.fetched.load(Ordering::SeqCst) - before, 1);
    assert_eq!(checked.reused_bytes, 20);
    assert_eq!(
        std::fs::read(game.join("data/level1.pak")).unwrap(),
        b"NEW!0123456789abcdefghij"
    );
}

#[tokio::test]
async fn dlc_files_come_from_their_product_and_removing_the_dlc_deletes_only_them() {
    let mut env = Env::new("dlc");
    let dlc_items = vec![
        env.source
            .file("dlc\\expansion.pak", b"[FAKE] expansion data", &[]),
        env.source.file("goggame-2.info", b"{}", &[]),
    ];
    env.source.manifests.insert("dlc".into(), dlc_items);
    let base = env.depots[0].clone();
    let dlc = Depot {
        product_id: "2".into(),
        manifest: "dlc".into(),
        ..base.clone()
    };
    env.depots = vec![base.clone(), dlc];
    env.run(&CancellationToken::new(), PLENTY).await.unwrap();
    let game = env.target();
    assert!(game.join("dlc/expansion.pak").exists());
    let products = env.source.products.lock().unwrap().clone();
    assert_eq!(products, ["1", "2"].map(String::from).into());

    let with_dlc = collect_files(&env.source, &env.depots).await.unwrap();
    let record = InstallRecord {
        build_id: "b1".into(),
        version: "1.0".into(),
        language: "en-US".into(),
        path: Some(game.clone()),
        dlcs: vec!["2".into()],
        setup_build: None,
        setup_failures: 0,
        examined: true,
        files: recorded_files(&with_dlc),
    };
    let base_only = collect_files(&env.source, &[base]).await.unwrap();
    let free_space = |_: &Path| Ok(PLENTY);
    let dl = Download {
        source: &env.source,
        cancel: CancellationToken::new(),
        progress: &|_| {},
        free_space: &free_space,
    };
    let report = crate::maintenance::apply_update(
        &dl,
        &base_only,
        &record,
        &game,
        &[],
        &keeper(&game),
        &|| Ok(()),
    )
    .await
    .unwrap();
    assert!(report.downloaded.is_empty());
    assert_eq!(
        report.removed,
        vec![
            PathBuf::from("dlc/expansion.pak"),
            PathBuf::from("goggame-2.info")
        ]
    );
    assert!(!game.join("dlc").exists(), "emptied DLC folder removed");
    assert!(game.join("Game.exe").exists());
}

#[tokio::test]
async fn support_files_stay_out_of_the_game_folder_and_dependencies_come_from_the_store() {
    let mut env = Env::new("support");
    let dep_items = vec![
        env.source
            .file("DirectX\\dxsetup.exe", b"[FAKE] redist", &[]),
    ];
    env.source.manifests.insert("dep".into(), dep_items);
    env.depots.push(Depot {
        product_id: crate::galaxy::REDIST.into(),
        manifest: "dep".into(),
        ..env.depots[0].clone()
    });
    let set = collect_files(&env.source, &env.depots).await.unwrap();
    assert_eq!(set.support.len(), 1);
    assert_eq!(set.support[0].0, PathBuf::from("1/support.ico"));

    env.run(&CancellationToken::new(), PLENTY).await.unwrap();
    assert!(!env.target().join("support.ico").exists());
    assert!(env.target().join("DirectX/dxsetup.exe").exists());
    assert!(
        env.source
            .products
            .lock()
            .unwrap()
            .contains(crate::galaxy::REDIST)
    );

    let support = env.root.join("support");
    let free_space = |_: &Path| Ok(PLENTY);
    let dl = Download {
        source: &env.source,
        cancel: CancellationToken::new(),
        progress: &|_| {},
        free_space: &free_space,
    };
    dl.check_installed(&set.support_set(), &support, true)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(support.join("1/support.ico")).unwrap(),
        b"icon"
    );
}

#[test]
fn discarding_an_unfinished_install_removes_only_its_partial_folder() {
    let root = std::env::temp_dir().join(format!("slatty-discard-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dirs = Dirs::under(&root.join("app"));
    let db = Db::in_memory().unwrap();
    std::fs::create_dir_all(partial_dir(&root, "Game").join("data")).unwrap();
    std::fs::create_dir_all(root.join("Other")).unwrap();
    InstallJob {
        game_id: "1".into(),
        build_id: "b".into(),
        language: "en-US".into(),
        root: root.clone(),
        directory: "Game".into(),
        state: "downloading".into(),
        dlcs: vec![],
        proton: None,
    }
    .save(&db)
    .unwrap();
    assert_eq!(
        discard(&db, &dirs, "1").unwrap(),
        Some(partial_dir(&root, "Game"))
    );
    assert!(!partial_dir(&root, "Game").exists());
    assert!(root.join("Other").exists());
    assert!(InstallJob::load(&db, "1").unwrap().is_none());
    assert_eq!(discard(&db, &dirs, "1").unwrap(), None);
    std::fs::remove_dir_all(root).unwrap();
}

/// Cancelled while GOG's support files were fetched: the game folder is already in place, and only
/// the job lets the next install finish it.
#[test]
fn discarding_an_install_whose_folder_was_published_is_refused() {
    let root = std::env::temp_dir().join(format!("slatty-discard-done-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dirs = Dirs::under(&root.join("app"));
    let db = Db::in_memory().unwrap();
    std::fs::create_dir_all(root.join("Game")).unwrap();
    std::fs::write(root.join("Game/Game.exe"), "[FAKE]").unwrap();
    std::fs::write(root.join("Game").join(STAGED_MARK), "1").unwrap();
    InstallJob {
        game_id: "1".into(),
        build_id: "b".into(),
        language: "en-US".into(),
        root: root.clone(),
        directory: "Game".into(),
        state: "paused".into(),
        dlcs: vec![],
        proton: None,
    }
    .save(&db)
    .unwrap();
    assert!(matches!(
        discard(&db, &dirs, "1"),
        Err(crate::Error::Refused(_))
    ));
    assert!(InstallJob::load(&db, "1").unwrap().is_some());
    assert!(root.join("Game/Game.exe").exists());
    std::fs::remove_dir_all(root).unwrap();
}

/// GOG never learns of a Steam game or of a game added by hand: planning one refuses it before
/// anything is sent (here, to an address that cannot answer).
#[tokio::test]
async fn planning_a_game_not_from_gog_asks_gog_nothing() {
    let http = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all("http://127.0.0.1:9").unwrap())
        .build()
        .unwrap();
    let tokens = Tokens {
        user_id: "1".into(),
        access_token: crate::secret::Secret::new("[FAKE]"),
        refresh_token: crate::secret::Secret::new("[FAKE]"),
        expires_at: i64::MAX,
    };
    for id in ["steam-440", "local-1"] {
        for platform in [Platform::Windows, Platform::Linux] {
            let planned = plan_for(
                &http,
                &tokens,
                id,
                platform,
                None,
                None,
                &DlcSelection::AllOwned,
            )
            .await;
            assert!(
                matches!(planned, Err(Error::Refused(_))),
                "{id} {platform:?}"
            );
        }
    }
}

/// A download resumed while its library folder is gone (a network share not mounted yet) is not
/// started again on the empty mount point: it stops as failed, asking GOG nothing.
#[tokio::test]
async fn a_download_whose_folder_is_gone_is_not_resumed_elsewhere() {
    let root = std::env::temp_dir().join(format!("slatty-gone-root-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dirs = Dirs::under(&root.join("app"));
    let db = Db::in_memory().unwrap();
    let library = root.join("nas/GOG");
    InstallJob {
        game_id: "1".into(),
        build_id: "b".into(),
        language: "en-US".into(),
        root: library.clone(),
        directory: "Game".into(),
        state: DOWNLOADING.into(),
        dlcs: vec![],
        proton: None,
    }
    .save(&db)
    .unwrap();
    let http = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all("http://127.0.0.1:9").unwrap())
        .build()
        .unwrap();
    let tokens = Tokens {
        user_id: "1".into(),
        access_token: crate::secret::Secret::new("[FAKE]"),
        refresh_token: crate::secret::Secret::new("[FAKE]"),
        expires_at: i64::MAX,
    };
    let request = InstallRequest {
        game_id: "1".into(),
        language: None,
        build: None,
        platform: Platform::Windows,
        root: root.join("elsewhere"),
        proton: "/p".into(),
        dlcs: DlcSelection::AllOwned,
        restart: false,
    };
    let result = install(
        &db,
        &dirs,
        &http,
        &tokens,
        request,
        |_| {},
        CancellationToken::new(),
    )
    .await;
    assert!(
        matches!(&result, Err(Error::NotFound(m)) if m.contains("mounted")),
        "{:?}",
        result.err()
    );
    assert!(!library.exists());
    assert_eq!(InstallJob::load(&db, "1").unwrap().unwrap().state, FAILED);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_build_without_language_packs_can_be_planned_again() {
    let m = meta(vec![depot("1", &["*"], 100)]);
    let plan = |lang: Option<&str>| {
        InstallPlan::new(
            "1",
            build(),
            m.clone(),
            lang,
            &HashSet::new(),
            &DlcSelection::AllOwned,
        )
    };
    let first = plan(None).unwrap();
    assert_eq!(first.language, "*");
    assert!(first.languages.is_empty());
    let again = plan(Some(&first.language)).unwrap();
    assert_eq!(again.disk_size, 100);
    assert!(plan(Some("fr-FR")).is_err());
}

#[test]
fn an_install_cut_off_after_publishing_is_checked_where_it_landed() {
    let root = std::env::temp_dir().join(format!("slatty-published-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (partial, target) = (partial_dir(&root, "Game"), root.join("Game"));
    mark_staged(&partial, "1", "b").unwrap();
    assert!(
        !published_unregistered(true, &partial, &target, "1"),
        "still downloading"
    );
    // Another product going into a folder of the same name: not its download.
    assert!(matches!(
        mark_staged(&partial, "2", "b"),
        Err(Error::Refused(_))
    ));
    std::fs::rename(&partial, &target).unwrap();
    assert!(published_unregistered(true, &partial, &target, "1"));
    assert!(
        !published_unregistered(false, &partial, &target, "1"),
        "a new install never adopts an existing folder"
    );
    assert!(
        !published_unregistered(true, &partial, &target, "2"),
        "nor another game's"
    );
    std::fs::remove_dir_all(root).unwrap();
}

/// A folder already where the game goes that Slatty did not publish (another launcher's
/// copy of the game, modded) is never adopted by a retried install, which would overwrite its
/// files and record them as its own; its job can be discarded without touching it.
#[test]
fn a_folder_slatty_did_not_publish_is_never_adopted() {
    let root = std::env::temp_dir().join(format!("slatty-foreign-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dirs = Dirs::under(&root.join("app"));
    let db = Db::in_memory().unwrap();
    let (partial, target) = (partial_dir(&root, "Game"), root.join("Game"));
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("[FAKE] mod.dll"), "mod").unwrap();
    assert!(!published_unregistered(true, &partial, &target, "1"));
    InstallJob {
        game_id: "1".into(),
        build_id: "b".into(),
        language: "en-US".into(),
        root: root.clone(),
        directory: "Game".into(),
        state: FAILED.into(),
        dlcs: vec![],
        proton: None,
    }
    .save(&db)
    .unwrap();
    assert!(discard(&db, &dirs, "1").is_ok());
    assert!(InstallJob::load(&db, "1").unwrap().is_none());
    assert_eq!(
        std::fs::read(target.join("[FAKE] mod.dll")).unwrap(),
        b"mod"
    );
    std::fs::remove_dir_all(root).unwrap();
}

/// A Linux download resumed on GOG's current installer, the one it started with replaced since:
/// what it staged is not all the new installer's, and none of it would be recorded, so it starts
/// again. One resumed on the build it started with keeps what it downloaded.
#[test]
fn a_download_resumed_on_a_replaced_installer_starts_again() {
    let root = std::env::temp_dir().join(format!("slatty-replaced-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let partial = partial_dir(&root, "Game");
    std::fs::create_dir_all(&partial).unwrap();
    std::fs::write(partial.join("[FAKE] old.pak"), "1.0").unwrap();
    drop_replaced(&partial, "1", Some("linux:1.0"), "linux:1.0").unwrap();
    drop_replaced(&partial, "1", None, "linux:1.1").unwrap();
    assert!(partial.join("[FAKE] old.pak").exists(), "the same build");
    drop_replaced(&partial, "1", Some("linux:1.0"), "linux:1.1").unwrap();
    assert!(!partial.exists(), "the installer replaced");
    std::fs::remove_dir_all(root).unwrap();
}

/// Starting an install again keeps its job while its partial folder cannot be deleted whole: the
/// new install would otherwise adopt what is left of it.
#[cfg(unix)]
#[test]
fn a_restart_that_cannot_delete_the_download_keeps_it() {
    let root = std::env::temp_dir().join(format!("slatty-restart-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let db = Db::in_memory().unwrap();
    let job = InstallJob {
        game_id: "1".into(),
        build_id: "b".into(),
        language: "en-US".into(),
        root: root.clone(),
        directory: "Game".into(),
        state: PAUSED.into(),
        dlcs: vec![],
        proton: None,
    };
    job.save(&db).unwrap();
    let locked = partial_dir(&root, "Game").join("[FAKE] data");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::write(locked.join("[FAKE] file.pak"), "x").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    assert!(restart(&db, &job).is_err());
    assert!(InstallJob::load(&db, "1").unwrap().is_some());
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    restart(&db, &job).unwrap();
    assert!(InstallJob::load(&db, "1").unwrap().is_none());
    assert!(!partial_dir(&root, "Game").exists());
    restart(&db, &job).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

/// Resumed from the queue, a download's job names the build planned when it was queued, GOG's new
/// installer: the partial folder's mark still tells the one it started with, so its files, some
/// of the same size as the new installer's, are not taken for the new one's.
#[test]
fn a_queued_download_on_a_replaced_installer_starts_again() {
    let root = std::env::temp_dir().join(format!("slatty-queued-replaced-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let partial = partial_dir(&root, "Game");
    mark_staged(&partial, "1", "linux:1.0").unwrap();
    std::fs::write(partial.join("[FAKE] old.pak"), "1.0").unwrap();
    drop_replaced(&partial, "2", None, "linux:1.1").unwrap();
    assert!(partial.exists(), "another game's download is not dropped");
    drop_replaced(&partial, "1", None, "linux:1.0").unwrap();
    assert!(partial.exists(), "the build it started with");
    drop_replaced(&partial, "1", None, "linux:1.1").unwrap();
    assert!(!partial.exists(), "the installer replaced");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn jobs_left_behind_by_a_registered_install_are_forgotten() {
    use crate::install::{Install, Platform};
    use crate::runner::Runner;
    let db = Db::in_memory().unwrap();
    let job = |id: &str, state: &str| InstallJob {
        game_id: id.into(),
        build_id: "b".into(),
        language: "en-US".into(),
        root: "/games".into(),
        directory: "Game".into(),
        state: state.into(),
        dlcs: vec![],
        proton: None,
    };
    job("1", "downloading").save(&db).unwrap();
    job("2", crate::maintenance::UPDATING).save(&db).unwrap();
    job("3", PAUSED).save(&db).unwrap();
    job("4", crate::maintenance::UPDATE_PAUSED)
        .save(&db)
        .unwrap();
    for id in ["1", "2", "4"] {
        Install {
            game_id: id.into(),
            title: "[FAKE] Game".into(),
            platform: Platform::Windows,
            path: "/games/Game".into(),
            client_id: None,
            runner: Runner::Native,
            umu_id: None,
            isolated: false,
        }
        .save(&db)
        .unwrap();
    }
    InstallJob::forget_finished(&db).unwrap();
    let left: Vec<String> = InstallJob::list(&db)
        .unwrap()
        .into_iter()
        .map(|j| j.game_id)
        .collect();
    assert_eq!(
        left,
        ["2", "3", "4"],
        "updates of installed games, paused or not, and other installs stay"
    );
    assert!(InstallJob::load(&db, "3").unwrap().unwrap().is_paused());
    let paused_update = InstallJob::load(&db, "4").unwrap().unwrap();
    assert!(paused_update.is_update() && paused_update.is_paused());
    assert!(
        crate::maintenance::update_pending(&db, "4")
            .unwrap()
            .is_some(),
        "a paused update still holds the game back"
    );
}

#[test]
fn a_game_id_unsafe_in_a_file_name_is_never_used() {
    use crate::install::{Install, Platform};
    use crate::runner::Runner;
    let root = std::env::temp_dir().join(format!("slatty-unsafe-id-{}", std::process::id()));
    let dirs = Dirs::under(&root);
    let db = Db::in_memory().unwrap();
    let refused = |r: Result<()>| assert!(matches!(r, Err(Error::Refused(_))), "{r:?}");
    let id = "../1";
    refused(crate::lock::game(&dirs, id).map(drop));
    refused(
        Install {
            game_id: id.into(),
            title: "[FAKE] Game".into(),
            platform: Platform::Windows,
            path: "/games/Game".into(),
            client_id: None,
            runner: Runner::Native,
            umu_id: None,
            isolated: false,
        }
        .save(&db),
    );
    refused(
        InstallJob {
            game_id: id.into(),
            build_id: "b".into(),
            language: "en-US".into(),
            root: "/games".into(),
            directory: "Game".into(),
            state: QUEUED.into(),
            dlcs: vec![],
            proton: None,
        }
        .save(&db),
    );
    refused(
        InstallRecord {
            build_id: "b".into(),
            version: "1".into(),
            language: "en-US".into(),
            path: None,
            dlcs: vec![],
            setup_build: None,
            setup_failures: 0,
            examined: true,
            files: vec![],
        }
        .save(&dirs, id),
    );
    assert!(Install::list(&db).unwrap().is_empty());
    assert!(InstallJob::list(&db).unwrap().is_empty());
    assert!(!root.exists(), "nothing written");
}

#[test]
fn a_queued_install_waits_and_keeps_its_place() {
    let db = Db::in_memory().unwrap();
    let job = InstallJob {
        game_id: "1".into(),
        build_id: "b".into(),
        language: "en-US".into(),
        root: "/games".into(),
        directory: "Game".into(),
        state: QUEUED.into(),
        dlcs: vec![],
        proton: Some("/proton/[FAKE]-Proton-1".into()),
    };
    job.save(&db).unwrap();
    let loaded = InstallJob::load(&db, "1").unwrap().unwrap();
    assert_eq!(loaded, job, "the Proton chosen included");
    let job = loaded;
    assert!(job.is_queued() && !job.is_paused() && !job.is_update());
    let order = vec!["2".to_string(), "1".to_string()];
    crate::settings::set_download_queue(&db, &order).unwrap();
    assert_eq!(crate::settings::download_queue(&db).unwrap(), order);
    crate::settings::set_download_queue(&db, &[]).unwrap();
    assert!(crate::settings::download_queue(&db).unwrap().is_empty());
}

#[test]
fn an_older_build_holds_a_game_back_as_chosen_not_as_resumed() {
    let owned: HashSet<String> = ["1"].map(String::from).into();
    let newer = Build {
        build_id: "b2".into(),
        version_name: "2.0".into(),
        ..build()
    };
    let plan = |b: Build| {
        let mut p = InstallPlan::new(
            "1",
            b,
            meta(vec![depot("1", &["*"], 1)]),
            None,
            &owned,
            &DlcSelection::AllOwned,
        )
        .unwrap();
        p.builds = vec![newer.clone(), build()];
        p
    };
    assert_eq!(held_on_start(None, &plan(build())), Some(true));
    assert_eq!(held_on_start(None, &plan(newer.clone())), Some(false));
    // Queued or interrupted on what was the newest build; GOG has published b2 since.
    let job = InstallJob {
        game_id: "1".into(),
        build_id: "b1".into(),
        language: "en-US".into(),
        root: "/games".into(),
        directory: "Game".into(),
        state: QUEUED.into(),
        dlcs: vec![],
        proton: None,
    };
    assert_eq!(held_on_start(Some(&job), &plan(build())), None);
}

/// A large file is checked in parts on several threads: a damaged chunk in any part is found.
#[test]
fn a_large_file_is_verified_in_parts() {
    let dir = std::env::temp_dir().join(format!("slatty-verify-parts-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("big.pak");
    let size = VERIFY_PART + (3 << 20);
    std::fs::File::create(&path).unwrap().set_len(size).unwrap();
    let zeros = fsutil::hex(&Md5::digest(vec![0u8; 1 << 20]));
    let file = DepotFile {
        path: "big.pak".into(),
        chunks: (0..size >> 20)
            .map(|_| Chunk {
                md5: zeros.clone(),
                compressed_md5: String::new(),
                size: 1 << 20,
                compressed_size: 0,
            })
            .collect(),
        flags: Vec::new(),
        md5: None,
        sfc_ref: None,
        product_id: "1".into(),
    };
    assert!(verify_file(&path, &file).unwrap());
    for at in [0, size / 2, size - 1] {
        let mut f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        f.seek(SeekFrom::Start(at)).unwrap();
        f.write_all(b"x").unwrap();
        assert!(!verify_file(&path, &file).unwrap(), "damaged at {at}");
        f.seek(SeekFrom::Start(at)).unwrap();
        f.write_all(&[0]).unwrap();
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Times verifying a large file as GOG lists it, in chunks of 1 MiB:
/// `SLATTY_BENCH_FILE=<file> cargo test --release -p slatty-core verifying_a_large_file --
/// --ignored --nocapture`. The file is read first to list its chunks, so it is checked from
/// memory: this times the hashing.
#[test]
#[ignore]
fn verifying_a_large_file() {
    let path = PathBuf::from(std::env::var_os("SLATTY_BENCH_FILE").expect("a file"));
    let data = std::fs::read(&path).unwrap();
    let file = DepotFile {
        path: "big".into(),
        chunks: data
            .chunks(1 << 20)
            .map(|c| Chunk {
                md5: fsutil::hex(&Md5::digest(c)),
                compressed_md5: String::new(),
                size: c.len() as u64,
                compressed_size: 0,
            })
            .collect(),
        flags: Vec::new(),
        md5: None,
        sfc_ref: None,
        product_id: "1".into(),
    };
    drop(data);
    for _ in 0..2 {
        let t = std::time::Instant::now();
        assert!(verify_file(&path, &file).unwrap());
        println!("verify: {:?}", t.elapsed());
    }
}

/// Installs the fake game and returns it with its files as an install records them.
async fn installed(env: &Env) -> (PathBuf, FileSet, Vec<RecordedFile>) {
    env.run(&CancellationToken::new(), PLENTY).await.unwrap();
    let set = collect_files(&env.source, &env.depots).await.unwrap();
    let files = keeper(&env.target()).as_written(recorded_files(&set));
    assert!(files.iter().all(|f| f.modified.is_some()), "{files:?}");
    (env.target(), set, files)
}

/// A keeper told of `files`, its copies beside the game.
fn keeper_of(game: &Path, files: &[RecordedFile]) -> Arc<Keeper> {
    let app = game.parent().unwrap().join("app");
    Keeper::new(&crate::paths::Dirs::under(&app), "1", game, files).unwrap()
}

/// Repairing a GOG game brings back the build's files, the ones the person changed copied first. A
/// copy that fails (its disk full, here a file in the way) leaves the person's file where it is.
#[tokio::test]
async fn repairing_copies_the_files_the_person_changed() {
    let env = Env::new("repair-changed");
    let (game, set, files) = installed(&env).await;
    std::fs::write(game.join("data/level1.pak"), b"[FAKE] mod").unwrap();
    let free_space = |_: &Path| Ok(PLENTY);
    let dl = Download {
        source: &env.source,
        cancel: CancellationToken::new(),
        progress: &|_| {},
        free_space: &free_space,
    };
    let backups = game.parent().unwrap().join("app");
    let keeper = keeper_of(&game, &files);
    std::fs::write(&backups, b"in the way").unwrap();
    assert!(
        dl.check_game(&set, &game, true, Some(&keeper))
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::read(game.join("data/level1.pak")).unwrap(),
        b"[FAKE] mod"
    );
    std::fs::remove_file(&backups).unwrap();

    let checked = dl
        .check_game(&set, &game, true, Some(&keeper))
        .await
        .unwrap();
    let copies = checked.copies.unwrap();
    assert_eq!(copies.files, [PathBuf::from("data/level1.pak")]);
    assert_eq!(
        std::fs::read(copies.folder.join("data/level1.pak")).unwrap(),
        b"[FAKE] mod"
    );
    assert_eq!(
        std::fs::read(game.join("data/level1.pak")).unwrap(),
        b"0123456789abcdefghij"
    );
    // The file repaired is Slatty's again: nothing more to copy.
    let files = keeper.stamped(files);
    let paths = files.iter().map(|f| PathBuf::from(&f.path)).collect();
    assert!(keeper_of(&game, &files).unknown(paths).is_empty());
}

/// An update copies the files the person changed that it replaces or removes, and one they added
/// where the new build brings its own. What Slatty wrote goes without a copy.
#[tokio::test]
async fn an_update_copies_the_files_the_person_changed() {
    let mut env = Env::new("update-changed");
    let (game, _, files) = installed(&env).await;
    std::fs::write(game.join("goggame-1.info"), b"[FAKE] mine").unwrap();
    std::fs::write(game.join("data/level2.pak"), b"[FAKE] added").unwrap();
    let items = vec![
        env.source
            .file("Game.exe", b"[FAKE] executable bytes", &["executable"]),
        env.source
            .file("data\\level1.pak", b"0123456789 version two", &[]),
        env.source.file("data\\level2.pak", b"brand new level", &[]),
    ];
    env.source.manifests.insert("m2".into(), items);
    let depots = vec![Depot {
        manifest: "m2".into(),
        ..env.depots[0].clone()
    }];
    let set = collect_files(&env.source, &depots).await.unwrap();
    let record = InstallRecord {
        build_id: "b1".into(),
        version: "1.0".into(),
        language: "en-US".into(),
        path: Some(game.clone()),
        dlcs: vec![],
        setup_build: None,
        setup_failures: 0,
        examined: true,
        files,
    };
    let free_space = |_: &Path| Ok(PLENTY);
    let dl = Download {
        source: &env.source,
        cancel: CancellationToken::new(),
        progress: &|_| {},
        free_space: &free_space,
    };
    let keeper = keeper_of(&game, &record.files);
    let report =
        crate::maintenance::apply_update(&dl, &set, &record, &game, &[], &keeper, &|| Ok(()))
            .await
            .unwrap();
    assert!(!game.join("goggame-1.info").exists());
    assert_eq!(
        std::fs::read(game.join("data/level2.pak")).unwrap(),
        b"brand new level"
    );
    let copies = report.copies.unwrap();
    assert_eq!(
        copies.files,
        ["data/level2.pak", "goggame-1.info"].map(PathBuf::from),
        "not level1.pak, which the person never touched"
    );
    assert_eq!(
        std::fs::read(copies.folder.join("goggame-1.info")).unwrap(),
        b"[FAKE] mine"
    );
    assert_eq!(
        std::fs::read(copies.folder.join("data/level2.pak")).unwrap(),
        b"[FAKE] added"
    );
}

/// Files nothing tells of (0.2.0 installed them, or their folder was copied without its dates) are
/// compared with the installed build: only those that differ are the person's.
#[tokio::test]
async fn files_never_noted_are_compared_with_the_installed_build() {
    let env = Env::new("settle");
    let (game, set, _) = installed(&env).await;
    std::fs::write(game.join("data/level1.pak"), b"[FAKE] mod").unwrap();
    let never_noted = recorded_files(&set);
    let keeper = keeper_of(&game, &never_noted);
    let paths = never_noted.iter().map(|f| PathBuf::from(&f.path)).collect();
    let unknown = keeper.unknown(paths);
    assert_eq!(unknown.len(), 4, "every file");
    let builds = vec![set.files.iter().cloned().collect()];
    let last = Mutex::new(Progress::default());
    let progress = |p| *last.lock().unwrap() = p;
    keeper
        .settle(
            unknown.clone(),
            builds,
            verify_file,
            &CancellationToken::new(),
            &progress,
        )
        .await
        .unwrap();
    assert_eq!(last.lock().unwrap().files_done, 4);
    assert_eq!(
        keeper.unknown(unknown.clone()),
        [PathBuf::from("data/level1.pak")]
    );
    let noted = keeper.stamped(never_noted);
    assert_eq!(noted.iter().filter(|f| f.modified.is_none()).count(), 1);
}

/// Waits until a download was `asked` for and its partial file, at `partial`, is gone: it replaced
/// the file, or was given up on. For the other downloads of a test about what that one stops.
#[cfg(unix)]
pub(super) async fn over(asked: &std::sync::atomic::AtomicBool, partial: &Path) {
    let started = std::time::Instant::now();
    while !asked.load(Ordering::SeqCst) || partial.exists() {
        assert!(started.elapsed().as_secs() < 30, "never over");
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
}

/// What the person changed or added, through whole operations on the fake store.
#[cfg(unix)]
mod changed;
