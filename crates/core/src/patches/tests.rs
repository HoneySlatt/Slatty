use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use flate2::Compression;
use flate2::write::ZlibEncoder;
use oxidelta::compress::encoder::{self, CompressOptions};

use super::*;
use crate::galaxy::{Depot, DepotFile, DepotItem};
use crate::installer::{Download, recorded_files};

const CHUNK: usize = 4096;

/// In-memory CDN; content is fictitious test data.
#[derive(Default)]
struct Store {
    chunks: HashMap<String, Vec<u8>>,
    fetched: AtomicUsize,
    products: Mutex<HashSet<String>>,
}

impl Store {
    fn chunks(&mut self, data: &[u8]) -> Vec<Chunk> {
        data.chunks(CHUNK)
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
            .collect()
    }
}

impl ContentSource for Store {
    async fn depot_manifest(&self, _: &Depot) -> Result<Vec<DepotItem>> {
        Err(Error::Unsupported("no manifests in this test".into()))
    }

    async fn chunk(&self, product_id: &str, compressed_md5: &str) -> Result<Vec<u8>> {
        self.fetched.fetch_add(1, Ordering::SeqCst);
        self.products.lock().unwrap().insert(product_id.to_string());
        self.chunks.get(compressed_md5).cloned().ok_or(Error::Http {
            context: "test chunk",
            status: 404,
        })
    }
}

/// Deterministic pseudo-random bytes, so deltas are not trivially compressible.
fn bytes(len: usize, seed: u32) -> Vec<u8> {
    let mut x = seed;
    (0..len)
        .map(|_| {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (x >> 16) as u8
        })
        .collect()
}

fn md5(data: &[u8]) -> String {
    fsutil::hex(&Md5::digest(data))
}

struct Env {
    root: PathBuf,
    store: Store,
    old: Vec<u8>,
    new: Vec<u8>,
    set: FileSet,
    record: InstallRecord,
    patch: FilePatch,
}

impl Env {
    fn new(name: &str) -> Env {
        let root = std::env::temp_dir().join(format!("slatty-patch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Data")).unwrap();
        let old = bytes(200_000, 1);
        let mut new = old.clone();
        new[50_000..50_100].copy_from_slice(&bytes(100, 2));
        new.extend_from_slice(b"[FAKE] appended in the new build");
        std::fs::write(root.join("Data/level1"), &old).unwrap();

        let mut store = Store::default();
        let delta =
            encoder::encode_all(Vec::new(), &old, &new, CompressOptions::default()).unwrap();
        assert!(delta.len() < new.len() / 10, "the delta is small");
        let patch = FilePatch {
            source: "Data\\level1".into(),
            target: "Data\\level1".into(),
            md5_source: md5(&old),
            md5_target: md5(&new),
            chunks: store.chunks(&delta),
            product_id: "1".into(),
        };
        let file = DepotFile {
            path: "Data\\level1".into(),
            chunks: store.chunks(&new),
            flags: vec![],
            md5: None,
            sfc_ref: None,
            product_id: "1".into(),
        };
        // Named as a manifest's paths are, with the system's separator.
        let level1 = crate::installer::safe_relative("Data/level1").unwrap();
        let set = FileSet {
            files: vec![(level1.clone(), file)],
            ..Default::default()
        };
        let old_set = FileSet {
            files: vec![(
                level1,
                DepotFile {
                    chunks: store.chunks(&old),
                    ..set.files[0].1.clone()
                },
            )],
            ..Default::default()
        };
        let record = InstallRecord {
            build_id: "b1".into(),
            version: "1.0".into(),
            language: "en-US".into(),
            path: Some(root.clone()),
            dlcs: vec![],
            setup_build: None,
            setup_failures: 0,
            examined: true,
            files: recorded_files(&old_set),
        };
        Env {
            root,
            store,
            old,
            new,
            set,
            record,
            patch,
        }
    }

    fn file(&self) -> Vec<u8> {
        std::fs::read(self.root.join("Data/level1")).unwrap()
    }

    fn leftovers(&self) -> Vec<String> {
        std::fs::read_dir(self.root.join("Data"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n != "level1")
            .collect()
    }

    fn keeper(&self) -> Arc<Keeper> {
        let dirs = crate::paths::Dirs::under(&self.root.join("app"));
        Keeper::new(&dirs, "1", &self.root, &self.record.files).unwrap()
    }

    async fn apply(&self) -> Patched {
        apply_all(
            &self.store,
            std::slice::from_ref(&self.patch),
            &self.set,
            &self.record,
            &self.root,
            &self.keeper(),
            &CancellationToken::new(),
            &|| Ok(()),
        )
        .await
        .unwrap()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[tokio::test]
async fn a_patch_rebuilds_the_new_file_from_the_old_one() {
    let env = Env::new("apply");
    let patched = env.apply().await;
    assert_eq!(patched.files, [PathBuf::from("Data/level1")]);
    assert_eq!(patched.delta_bytes, env.patch.delta_size());
    assert_eq!(env.file(), env.new);
    assert!(env.leftovers().is_empty(), "{:?}", env.leftovers());
    assert_eq!(
        *env.store.products.lock().unwrap(),
        HashSet::from([galaxy::patch_store("1")])
    );
}

#[tokio::test]
async fn an_update_downloads_only_the_delta_of_a_patched_file() {
    let env = Env::new("update");
    let free_space = |_: &Path| Ok(1 << 40);
    let dl = Download {
        source: &env.store,
        cancel: CancellationToken::new(),
        progress: &|_| {},
        free_space: &free_space,
    };
    let report = crate::maintenance::apply_update(
        &dl,
        &env.set,
        &env.record,
        &env.root,
        std::slice::from_ref(&env.patch),
        &env.keeper(),
        &|| Ok(()),
    )
    .await
    .unwrap();
    assert_eq!(report.patched, [PathBuf::from("Data/level1")]);
    assert!(report.downloaded.is_empty());
    assert_eq!(
        env.store.fetched.load(Ordering::SeqCst),
        env.patch.chunks.len(),
        "no chunk of the new file was downloaded"
    );
    assert_eq!(env.file(), env.new);
}

#[tokio::test]
async fn a_locally_modified_source_is_not_patched() {
    let env = Env::new("modified");
    let mut changed = env.old.clone();
    changed[0] ^= 0xff;
    std::fs::write(env.root.join("Data/level1"), &changed).unwrap();
    let patched = env.apply().await;
    assert!(patched.files.is_empty());
    assert_eq!(env.store.fetched.load(Ordering::SeqCst), 0);
    assert_eq!(env.file(), changed);
}

#[tokio::test]
async fn a_wrong_result_leaves_the_file_untouched() {
    let mut env = Env::new("wrong");
    env.patch.md5_target = md5(b"[FAKE] something else");
    let patched = env.apply().await;
    assert!(patched.files.is_empty());
    assert_eq!(env.file(), env.old);
    assert!(env.leftovers().is_empty(), "{:?}", env.leftovers());
}

/// A game writes its own folder: links it plants at the names a patch is staged under, or in
/// place of a folder a patched file goes into, never lead the patch out of the game folder.
#[cfg(unix)]
#[tokio::test]
async fn links_planted_by_the_game_never_lead_a_patch_out_of_its_folder() {
    let mut env = Env::new("planted");
    let outside = env.root.with_file_name(format!(
        "slatty-patch-planted-outside-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&outside);
    std::fs::create_dir_all(&outside).unwrap();
    for name in ["slatty-patch", "slatty-delta"] {
        std::fs::write(outside.join(name), b"[FAKE] user file").unwrap();
        std::os::unix::fs::symlink(
            outside.join(name),
            env.root.join(format!("Data/level1.{name}")),
        )
        .unwrap();
    }
    let patched = env.apply().await;
    assert_eq!(patched.files, [PathBuf::from("Data/level1")]);
    assert_eq!(env.file(), env.new);
    for name in ["slatty-patch", "slatty-delta"] {
        let kept = std::fs::read(outside.join(name)).unwrap() == b"[FAKE] user file";
        assert!(kept, "{name} was written through the link");
    }

    // The new build moves the file into a folder the game replaced with a link.
    std::fs::write(env.root.join("Data/level1"), &env.old).unwrap();
    env.patch.target = "Moved\\level1".into();
    env.set.files[0].0 = PathBuf::from("Moved/level1");
    std::os::unix::fs::symlink(&outside, env.root.join("Moved")).unwrap();
    let patched = env.apply().await;
    assert!(patched.files.is_empty());
    assert!(!outside.join("level1").exists());
    std::fs::remove_dir_all(outside).unwrap();
}

/// A pipe a game left where a patched file was would make reading it wait for a writer forever,
/// holding the game's lock.
#[cfg(unix)]
#[tokio::test]
async fn a_pipe_in_place_of_a_patched_file_is_passed_over() {
    use std::os::unix::fs::OpenOptionsExt;
    let env = Env::new("pipe");
    let file = env.root.join("Data/level1");
    std::fs::remove_file(&file).unwrap();
    nix::unistd::mkfifo(&file, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), env.apply()).await;
    // Lets a reader stuck on the pipe go, so the test ends either way.
    let _ = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(nix::fcntl::OFlag::O_NONBLOCK.bits())
        .open(&file);
    assert!(
        result
            .expect("the update waited on the pipe")
            .files
            .is_empty()
    );
}

/// The fake store, with something done each time a chunk is asked for.
struct Hooked<'a>(&'a Store, Box<dyn Fn() + Send + Sync + 'a>);

impl ContentSource for Hooked<'_> {
    async fn depot_manifest(&self, depot: &Depot) -> Result<Vec<DepotItem>> {
        self.0.depot_manifest(depot).await
    }

    async fn chunk(&self, product_id: &str, compressed_md5: &str) -> Result<Vec<u8>> {
        (self.1)();
        self.0.chunk(product_id, compressed_md5).await
    }
}

/// A patch that writes its result where the person has a file, put there before the update or while
/// the patch downloads: that file is copied right before it is replaced.
#[tokio::test]
async fn a_patch_copies_the_file_the_person_has_where_it_writes() {
    for before in [true, false] {
        let mut env = Env::new(&format!("mine-{before}"));
        env.patch.target = "Data\\level2".into();
        env.set.files[0].0 = crate::installer::safe_relative("Data/level2").unwrap();
        let mine = env.root.join("Data/level2");
        let put = || std::fs::write(&mine, b"[FAKE] my own level").unwrap();
        if before {
            put();
        }
        let source = Hooked(
            &env.store,
            Box::new(|| {
                if !before {
                    put();
                }
            }),
        );
        let keeper = env.keeper();
        let patched = apply_all(
            &source,
            std::slice::from_ref(&env.patch),
            &env.set,
            &env.record,
            &env.root,
            &keeper,
            &CancellationToken::new(),
            &|| Ok(()),
        )
        .await
        .unwrap();
        assert_eq!(patched.files, [PathBuf::from("Data/level2")]);
        assert_eq!(std::fs::read(&mine).unwrap(), env.new);
        let copies = keeper.copies().unwrap();
        assert_eq!(copies.files, [PathBuf::from("Data/level2")]);
        assert_eq!(
            std::fs::read(copies.folder.join("Data/level2")).unwrap(),
            b"[FAKE] my own level"
        );
    }
}

/// When the copy fails, the patches stop, rather than leave the file to a download whose copy would
/// fail too.
#[cfg(unix)]
#[tokio::test]
async fn a_copy_that_fails_stops_the_patches() {
    use std::os::unix::fs::PermissionsExt;
    let mut env = Env::new("copy-fails");
    env.patch.target = "Data\\level2".into();
    env.set.files[0].0 = PathBuf::from("Data/level2");
    let mine = env.root.join("Data/level2");
    let put = std::sync::Once::new();
    let source = Hooked(
        &env.store,
        Box::new(|| {
            put.call_once(|| {
                std::fs::write(&mine, b"[FAKE] my own level").unwrap();
                std::fs::set_permissions(&mine, std::fs::Permissions::from_mode(0o000)).unwrap();
            });
        }),
    );
    let begun = AtomicUsize::new(0);
    let begin = || {
        begun.fetch_add(1, Ordering::SeqCst);
        Ok(())
    };
    let patches = [env.patch.clone(), env.patch.clone()];
    let (keeper, cancel) = (env.keeper(), CancellationToken::new());
    let (set, record, root) = (&env.set, &env.record, &env.root);
    let stopped = apply_all(
        &source, &patches, set, record, root, &keeper, &cancel, &begin,
    )
    .await;
    assert!(matches!(stopped, Err(Error::Io { .. })), "{stopped:?}");
    assert_eq!(begun.load(Ordering::SeqCst), 1);
    assert_eq!(std::fs::metadata(&mine).unwrap().len(), 19, "still theirs");
}

/// The old build's own file, found by its content whatever its date, is replaced without a copy.
#[tokio::test]
async fn a_patched_file_is_not_copied() {
    let env = Env::new("not-copied");
    let keeper = env.keeper();
    let patches = std::slice::from_ref(&env.patch);
    let cancel = CancellationToken::new();
    let (store, set, record, root) = (&env.store, &env.set, &env.record, &env.root);
    apply_all(store, patches, set, record, root, &keeper, &cancel, &|| {
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(env.file(), env.new);
    assert!(keeper.copies().is_none());
}

#[tokio::test]
async fn a_corrupted_delta_chunk_leaves_the_file_untouched() {
    let mut env = Env::new("corrupt");
    let key = env.patch.chunks[0].compressed_md5.clone();
    env.store.chunks.get_mut(&key).unwrap()[0] ^= 0xff;
    let patched = env.apply().await;
    assert!(patched.files.is_empty());
    assert_eq!(env.file(), env.old);
    assert!(env.leftovers().is_empty(), "{:?}", env.leftovers());
}

#[test]
fn only_xdelta3_depots_of_installed_products_and_language_are_used() {
    let data = |algorithm: &str| PatchData {
        algorithm: algorithm.into(),
        base_product_id: "1".into(),
        depots: vec![
            PatchDepot {
                product_id: "1".into(),
                languages: vec!["*".into()],
                manifest: "m-base".into(),
            },
            PatchDepot {
                product_id: "1".into(),
                languages: vec!["fr-FR".into()],
                manifest: "m-fr".into(),
            },
            PatchDepot {
                product_id: "2".into(),
                languages: vec!["en-US".into()],
                manifest: "m-dlc".into(),
            },
        ],
    };
    let manifests = |d: Option<Vec<PatchDepot>>| -> Vec<String> {
        d.unwrap().into_iter().map(|d| d.manifest).collect()
    };
    assert_eq!(
        manifests(usable_depots(data("xdelta3"), "en-US", &["1".into()])),
        ["m-base"]
    );
    assert_eq!(
        manifests(usable_depots(
            data("xdelta3"),
            "en-US",
            &["1".into(), "2".into()]
        )),
        ["m-base", "m-dlc"]
    );
    assert!(usable_depots(data("bsdiff"), "en-US", &["1".into()]).is_none());
}

#[test]
fn patch_manifests_are_parsed_and_unknown_items_refused() {
    let items: Vec<serde_json::Value> = serde_json::from_str(
        r#"[{"type":"DepotDiff","path_source":"a\\b","path_target":"a\\b","md5_source":"s",
             "md5_target":"t","md5":"d",
             "chunks":[{"md5":"x","compressedMd5":"y","size":3,"compressedSize":2}]}]"#,
    )
    .unwrap();
    let patches = parse_diffs(items, "7").unwrap();
    assert_eq!(patches[0].product_id, "7");
    assert_eq!(patches[0].delta_size(), 2);
    let odd: Vec<serde_json::Value> = serde_json::from_str(r#"[{"type":"DepotLink"}]"#).unwrap();
    assert!(parse_diffs(odd, "7").is_err());
}
