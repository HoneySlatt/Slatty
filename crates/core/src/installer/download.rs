//! Verified downloads: the files of a build, written chunk by chunk, checked twice, reusing what
//! is already on disk.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use flate2::read::ZlibDecoder;
use futures::StreamExt;
use futures::future::BoxFuture;
use md5::{Digest, Md5};
use tokio_util::sync::CancellationToken;

use crate::error::{Error, Result};
use crate::fsutil;
use crate::galaxy::{ContentSource, Depot, DepotFile, DepotItem};
use crate::platform::FileAt;

use super::{Copies, Keeper, Seen};

/// The largest chunk accepted. GOG cuts files into chunks of 1 MiB; a manifest saying otherwise is
/// not trusted with an allocation of the size it gives.
pub const MAX_CHUNK: u64 = 64 << 20;

/// Refuses chunks no real one can be, as a manifest is read: their sizes are allocated and added
/// up as they come.
pub(crate) fn check_chunks(chunks: &[crate::galaxy::Chunk]) -> Result<()> {
    if chunks
        .iter()
        .any(|c| c.size > MAX_CHUNK || c.compressed_size > MAX_CHUNK)
    {
        return Err(Error::Refused(
            "the manifest lists a chunk larger than any GOG makes".into(),
        ));
    }
    Ok(())
}

const FILE_CONCURRENCY: usize = 4;
const CHUNK_CONCURRENCY: usize = 2;
const DOWNLOAD_SUFFIX: &str = ".slatty-dl";

/// Files this large or larger are synced to disk before they take their name, so that a resumed
/// download takes one of the right size as it is: reading and hashing them all again took 40 s
/// of seven cores on a 70 GB game. Syncing costs about the time the disk takes to write them
/// anyway; smaller files, many and quick to read, are checked again rather than synced, as a hard
/// disk syncs each in about 10 ms; the filesystem is synced once for them (`sync_filesystem`).
pub(crate) const SYNCED_FROM: u64 = 1 << 20;

/// Whether a file of `size` bytes is synced to disk before it takes its name: from `SYNCED_FROM`
/// on Linux, every one on Windows, which has no sync of a whole filesystem for a user. Without
/// it a power cut could leave a file with its name but not its bytes. A resumed download still
/// takes only the large ones on their size (`synced`).
pub(crate) fn synced_on_write(size: u64) -> bool {
    cfg!(windows) || size >= SYNCED_FROM
}

/// Whether `dest`, in a partial folder only its download writes, holds a file synced before it
/// took its name (`SYNCED_FROM`) and of the size expected.
pub(crate) fn synced(dest: &Path, size: u64) -> bool {
    size >= SYNCED_FROM
        && std::fs::symlink_metadata(dest).is_ok_and(|m| m.is_file() && m.len() == size)
}

/// What an operation does before it first changes the game's folder (notes itself, deletes the
/// files the game no longer has), called before each change: it acts once.
pub(crate) type Begin<'a> = dyn Fn() -> BoxFuture<'a, Result<()>> + Sync + 'a;

/// For an operation with nothing to do then.
pub(crate) fn nothing_first() -> BoxFuture<'static, Result<()>> {
    Box::pin(std::future::ready(Ok(())))
}

/// Refuses to write `needed` bytes, for `what`, where `free` are left, with a margin of 2%.
pub(crate) fn enough(what: &str, needed: u64, free: u64) -> Result<()> {
    if needed + needed / 50 > free {
        return Err(Error::Refused(format!(
            "not enough disk space{what}: {} needed, {} free",
            crate::units::size(needed),
            crate::units::size(free)
        )));
    }
    Ok(())
}

/// Files to write, keyed by lowercase path: Windows treats differently cased paths as one file.
#[derive(Debug, Default)]
pub struct FileSet {
    pub files: Vec<(PathBuf, DepotFile)>,
    pub dirs: Vec<PathBuf>,
    /// GOG installer support files (scripts, icons), relative to the game's support folder as
    /// `<product id>/<path>`. They never go into the game folder.
    pub support: Vec<(PathBuf, DepotFile)>,
    pub skipped_links: usize,
}

impl FileSet {
    pub fn disk_size(&self) -> u64 {
        self.files.iter().map(|(_, f)| f.size()).sum()
    }

    pub fn support_set(&self) -> FileSet {
        FileSet {
            files: self.support.clone(),
            ..Default::default()
        }
    }
}

pub fn safe_relative(raw: &str) -> Result<PathBuf> {
    let parts: Vec<&str> = raw
        .split(['\\', '/'])
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    if parts.is_empty() || raw.starts_with('/') || raw.starts_with('\\') || raw.contains(':') {
        return Err(Error::Refused(format!("unsafe path in manifest: `{raw}`")));
    }
    let mut out = PathBuf::new();
    for p in parts {
        if !matches!(
            Path::new(p).components().collect::<Vec<_>>().as_slice(),
            [Component::Normal(_)]
        ) {
            return Err(Error::Refused(format!("unsafe path in manifest: `{raw}`")));
        }
        out.push(p);
    }
    Ok(out)
}

pub async fn collect_files<S: ContentSource>(source: &S, depots: &[Depot]) -> Result<FileSet> {
    let mut set = FileSet::default();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut casing: HashMap<String, PathBuf> = HashMap::new();
    for depot in depots {
        for item in source.depot_manifest(depot).await? {
            match item {
                DepotItem::DepotFile(mut f) => {
                    check_chunks(&f.chunks)?;
                    f.product_id = depot.product_id.clone();
                    if f.is_support() {
                        let rel = safe_relative(&depot.product_id)?.join(safe_relative(&f.path)?);
                        set.support.push((rel, f));
                        continue;
                    }
                    if f.chunks.is_empty() && f.sfc_ref.is_some() {
                        return Err(Error::Unsupported(format!(
                            "`{}` is stored in a small-files container",
                            f.path
                        )));
                    }
                    let rel = safe_relative(&f.path)?;
                    let key = rel.to_string_lossy().to_lowercase();
                    let rel = casing.entry(key.clone()).or_insert(rel).clone();
                    match index.get(&key) {
                        Some(&i) => set.files[i] = (rel, f),
                        None => {
                            index.insert(key, set.files.len());
                            set.files.push((rel, f));
                        }
                    }
                }
                DepotItem::DepotDirectory { path } => set.dirs.push(safe_relative(&path)?),
                DepotItem::DepotLink { .. } => set.skipped_links += 1,
            }
        }
    }
    Ok(set)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Progress {
    pub files_done: usize,
    pub files_total: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    /// Received from the network, as sent (compressed): the speed shown, as Steam shows it.
    pub network_bytes: u64,
}

/// Result of checking files in place.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Checked {
    /// Files that were missing or wrong (and, when repairing, were replaced).
    pub bad: Vec<PathBuf>,
    /// Bytes of replaced files copied from their previous version instead of downloaded.
    pub reused_bytes: u64,
    /// The files the person had changed, copied before they were replaced.
    pub copies: Option<Copies>,
}

pub struct Download<'a, S> {
    pub source: &'a S,
    pub cancel: CancellationToken,
    pub progress: &'a (dyn Fn(Progress) + Send + Sync),
    pub free_space: &'a (dyn Fn(&Path) -> Result<u64> + Send + Sync),
}

impl<S: ContentSource> Download<'_, S> {
    /// Fills `partial` (reusing verified files from an earlier attempt), then renames it to `target`.
    /// Nothing exists at `target` unless every file was verified.
    pub async fn run(&self, set: &FileSet, partial: &Path, target: &Path) -> Result<()> {
        if target.exists() {
            return Err(Error::Refused(format!(
                "{} already exists",
                target.display()
            )));
        }
        crate::paths::ensure_dir(partial)?;
        self.check_space(set, partial)?;
        self.fill(set, partial, true, true, None, &nothing_first)
            .await?;
        for dir in &set.dirs {
            crate::paths::ensure_dir(&partial.join(dir))?;
        }
        std::fs::rename(partial, target).map_err(|e| {
            Error::io(
                format!("publish {} as {}", partial.display(), target.display()),
                e,
            )
        })?;
        fsutil::sync_filesystem(target)
    }

    /// Checks files Slatty keeps for itself (setup files, redistributables) in place; with
    /// `repair`, downloads the bad ones again. A game's go through `check_game`.
    pub async fn check_installed(
        &self,
        set: &FileSet,
        dir: &Path,
        repair: bool,
    ) -> Result<Checked> {
        self.check_game(set, dir, repair, None).await
    }

    /// Checks an installed game in place, its right files noted by `keeper`; with `repair`,
    /// downloads the bad ones again, those the person changed copied first.
    pub(crate) async fn check_game(
        &self,
        set: &FileSet,
        dir: &Path,
        repair: bool,
        keeper: Option<&Arc<Keeper>>,
    ) -> Result<Checked> {
        if !repair {
            return self
                .fill(set, dir, false, false, keeper, &nothing_first)
                .await;
        }
        if let Some(keeper) = keeper {
            // One that cannot be read can be neither checked nor copied, whatever its size.
            keeper.readable(set.files.iter().map(|(rel, _)| rel.clone()).collect())?;
            // Those surely replaced: another file of the right size may be the right one, which
            // the check below tells. A disk filled by its copy stops the repair before it is.
            let replaced = set
                .files
                .iter()
                .filter(|(rel, f)| Seen::of(&dir.join(rel)).is_some_and(|s| s.size != f.size()))
                .map(|(rel, _)| rel.clone())
                .collect();
            keeper.ready(replaced, self.needed(set, dir), self.free_space)?;
        }
        self.replace_bad(set, dir, keeper, &nothing_first).await
    }

    /// Checks an installed game in place and re-downloads its bad files, calling `begin` before
    /// each one is downloaded and each missing folder made. `keeper` copies the bad files the
    /// person changed, right before each is replaced.
    pub(crate) async fn replace_bad(
        &self,
        set: &FileSet,
        dir: &Path,
        keeper: Option<&Arc<Keeper>>,
        begin: &Begin<'_>,
    ) -> Result<Checked> {
        self.check_space(set, dir)?;
        let checked = self.fill(set, dir, true, false, keeper, begin).await?;
        for d in &set.dirs {
            let d = dir.join(d);
            refuse_outside(dir, &d)?;
            if !d.is_dir() {
                begin().await?;
            }
            crate::paths::ensure_dir(&d)?;
        }
        Ok(checked)
    }

    pub(crate) fn check_space(&self, set: &FileSet, dir: &Path) -> Result<()> {
        enough("", self.needed(set, dir), (self.free_space)(dir)?)
    }

    /// The bytes writing the files of `set` missing from `dir` takes, those there of another size
    /// included: each is written whole before it replaces the old one.
    pub(crate) fn needed(&self, set: &FileSet, dir: &Path) -> u64 {
        let present: u64 = set
            .files
            .iter()
            .filter_map(|(rel, f)| {
                std::fs::metadata(dir.join(rel))
                    .ok()
                    .filter(|m| m.len() == f.size())
            })
            .map(|m| m.len())
            .sum();
        set.disk_size().saturating_sub(present)
    }

    /// Verifies every file under `dir`; returns those that were missing or wrong.
    /// With `download`, they are fetched again (atomically replaced), `begin` called before each,
    /// and `keeper` copies what the person has there right before it is replaced.
    /// With `resumed`, `dir` is a partial folder: a file synced there is taken on its size.
    async fn fill(
        &self,
        set: &FileSet,
        dir: &Path,
        download: bool,
        resumed: bool,
        keeper: Option<&Arc<Keeper>>,
        begin: &Begin<'_>,
    ) -> Result<Checked> {
        let bad: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
        let reused = AtomicU64::new(0);
        let total = Progress {
            files_total: set.files.len(),
            bytes_total: set.disk_size(),
            ..Default::default()
        };
        let files_done = AtomicUsize::new(0);
        let bytes_done = AtomicU64::new(0);
        let network = AtomicU64::new(0);
        let report = |files: usize, bytes: u64| {
            (self.progress)(Progress {
                files_done: files_done.fetch_add(files, Ordering::Relaxed) + files,
                bytes_done: bytes_done.fetch_add(bytes, Ordering::Relaxed) + bytes,
                network_bytes: network.load(Ordering::Relaxed),
                ..total
            })
        };
        // A set with no file has nothing to show: its 0 of 0 would end an install's progress.
        if !set.files.is_empty() {
            report(0, 0);
        }
        let network = &network;

        // A failed file does not stop the others, so a retry has less to fetch; cancelling stops all,
        // and so does a full disk, on which the others would fail too once downloaded, a file of
        // the person's that cannot be copied (ADR-0046), and `begin`.
        let first_error: std::sync::Mutex<Option<Error>> = std::sync::Mutex::new(None);
        let stopped = AtomicBool::new(false);
        // Indices rather than borrowed items keep the future provably Send (rustc HRTB limitation).
        futures::stream::iter(0..set.files.len())
            .for_each_concurrent(FILE_CONCURRENCY, |i| {
                let (rel, file) = &set.files[i];
                let dest = dir.join(rel);
                let first_error = &first_error;
                let bad = &bad;
                let reused = &reused;
                let stopped = &stopped;
                async move {
                    if self.cancel.is_cancelled() {
                        first_error.lock().unwrap().get_or_insert(Error::Cancelled);
                        return;
                    }
                    if stopped.load(Ordering::Relaxed) {
                        return;
                    }
                    let result = async {
                        let seen = Seen::of_file(&dest);
                        let verified = (resumed && synced(&dest, file.size())) || {
                            let (dest, file) = (dest.clone(), file.clone());
                            fsutil::in_background(move || verify_file(&dest, &file)).await?
                        };
                        if verified {
                            if let Some(keeper) = keeper {
                                keeper.note(rel, seen);
                            }
                            report(1, file.size());
                            return Ok(());
                        }
                        bad.lock().unwrap().push(rel.clone());
                        if download {
                            refuse_outside(dir, &dest)?;
                            // Paused while the file was read: nothing changes for it.
                            if self.cancel.is_cancelled() {
                                return Err(Error::Cancelled);
                            }
                            let begun = begin().await;
                            begun.inspect_err(|_| stopped.store(true, Ordering::Relaxed))?;
                            let (tmp, local) = self
                                .download_file(&dest, file, &|n| report(0, n), network)
                                .await?;
                            if let Some(keeper) = keeper {
                                keeper.keep_in_background(rel).await.inspect_err(|_| {
                                    stopped.store(true, Ordering::Relaxed);
                                    let _ = std::fs::remove_file(&tmp);
                                })?;
                            }
                            crate::platform::make_replaceable(&dest)
                                .and_then(|()| std::fs::rename(&tmp, &dest))
                                .map_err(|e| Error::io(format!("rename {}", tmp.display()), e))?;
                            reused.fetch_add(local, Ordering::Relaxed);
                            if let Some(keeper) = keeper {
                                keeper.note_written(rel);
                            }
                        }
                        report(1, if download { 0 } else { file.size() });
                        Ok::<(), Error>(())
                    }
                    .await;
                    if let Err(e) = result {
                        if e.is_disk_full() {
                            stopped.store(true, Ordering::Relaxed);
                        }
                        first_error.lock().unwrap().get_or_insert(e);
                    }
                }
            })
            .await;
        if let Some(e) = first_error.into_inner().unwrap() {
            return Err(e);
        }
        let mut bad = bad.into_inner().unwrap();
        if download && !bad.is_empty() {
            fsutil::sync_filesystem(dir)?;
        }
        bad.sort();
        Ok(Checked {
            bad,
            reused_bytes: reused.into_inner(),
            copies: keeper.and_then(|k| k.copies()),
        })
    }

    /// Writes `file` beside `dest`, ready to be renamed over it; returns where, and the bytes taken
    /// from the file already there. `network` counts the bytes received.
    async fn download_file(
        &self,
        dest: &Path,
        file: &DepotFile,
        on_bytes: &(dyn Fn(u64) + Sync),
        network: &AtomicU64,
    ) -> Result<(PathBuf, u64)> {
        if let Some(parent) = dest.parent() {
            crate::paths::ensure_dir(parent)?;
        }
        let tmp = dest.with_file_name(format!(
            "{}{DOWNLOAD_SUFFIX}",
            dest.file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default()
        ));
        let local = tokio::task::spawn_blocking({
            let (dest, file) = (dest.to_path_buf(), file.clone());
            move || local_chunks(&dest, &file)
        })
        .await
        .expect("scan task panicked")?;
        let out = fsutil::restart_staging(&tmp)?;
        // Chunks are written at their offset as they arrive, so one slow chunk does not hold back
        // the ones after it.
        let offsets: Vec<u64> = file
            .chunks
            .iter()
            .scan(0, |at, c| {
                let start = *at;
                *at += c.size;
                Some(start)
            })
            .collect();
        let mut chunks = futures::stream::iter(0..file.chunks.len())
            .map(|i| {
                let c = file.chunks[i].clone();
                let product = file.product_id.clone();
                let local = local.clone();
                async move {
                    if self.cancel.is_cancelled() {
                        return Err(Error::Cancelled);
                    }
                    if let Some(local) = local {
                        let c = c.clone();
                        let data = tokio::task::spawn_blocking(move || local.read(&c))
                            .await
                            .expect("chunk task panicked");
                        if let Some(data) = data {
                            return Ok((i, data, true));
                        }
                    }
                    let raw = self.source.chunk(&product, &c.compressed_md5).await?;
                    network.fetch_add(raw.len() as u64, Ordering::Relaxed);
                    tokio::task::spawn_blocking(move || unpack_chunk(&raw, &c))
                        .await
                        .expect("chunk task panicked")
                        .map(|data| (i, data, false))
                }
            })
            .buffer_unordered(CHUNK_CONCURRENCY);
        let written = async {
            let mut reused = 0;
            while let Some(data) = chunks.next().await {
                let (i, data, local) = data?;
                out.write_all_at(&data, offsets[i])
                    .map_err(|e| Error::io(format!("write {}", tmp.display()), e))?;
                if local {
                    reused += data.len() as u64;
                }
                on_bytes(data.len() as u64);
            }
            if synced_on_write(file.size()) {
                let (out, path) = (out.try_clone(), tmp.clone());
                tokio::task::spawn_blocking(move || {
                    out.and_then(|out| fsutil::sync_file(&out, &path))
                })
                .await
                .expect("sync task panicked")
                .map_err(|e| Error::io(format!("write {}", tmp.display()), e))?;
            }
            Ok::<_, Error>(reused)
        }
        .await;
        drop(out);
        // Windows replaces no file still open: the old one, read for its chunks, is closed first.
        drop(chunks);
        drop(local);
        let reused = written.inspect_err(|_| drop(std::fs::remove_file(&tmp)))?;
        if file.is_executable() {
            let _ = crate::platform::set_mode(&tmp, 0o755);
        }
        Ok((tmp, reused))
    }
}

fn unpack_chunk(raw: &[u8], c: &crate::galaxy::Chunk) -> Result<Vec<u8>> {
    if fsutil::hex(&Md5::digest(raw)) != c.compressed_md5 {
        return Err(Error::Refused(format!(
            "chunk {} is corrupted (compressed checksum)",
            c.compressed_md5
        )));
    }
    let mut data = Vec::with_capacity(c.size as usize);
    ZlibDecoder::new(raw)
        .take(c.size + 1)
        .read_to_end(&mut data)
        .map_err(|e| Error::io(format!("decompress chunk {}", c.compressed_md5), e))?;
    if data.len() as u64 != c.size || fsutil::hex(&Md5::digest(&data)) != c.md5 {
        return Err(Error::Refused(format!(
            "chunk {} is corrupted (content checksum)",
            c.compressed_md5
        )));
    }
    Ok(data)
}

/// Chunks of `file` already present in the file at its destination (an older version, a damaged
/// copy), found by hashing that file at the new chunk offsets. Unchanged regions of a changed file
/// are then copied locally instead of downloaded.
struct LocalChunks {
    file: std::fs::File,
    /// Content MD5 → offset in `file`.
    offsets: HashMap<String, u64>,
}

impl LocalChunks {
    /// Reads a chunk back, checking it again: the file may have changed since it was scanned.
    fn read(&self, c: &crate::galaxy::Chunk) -> Option<Vec<u8>> {
        let offset = *self.offsets.get(&c.md5)?;
        let mut data = vec![0; c.size as usize];
        self.file.read_exact_at(&mut data, offset).ok()?;
        (fsutil::hex(&Md5::digest(&data)) == c.md5).then_some(data)
    }
}

fn local_chunks(path: &Path, file: &DepotFile) -> Result<Option<std::sync::Arc<LocalChunks>>> {
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
        return Ok(None);
    }
    let mut f =
        std::fs::File::open(path).map_err(|e| Error::io(format!("open {}", path.display()), e))?;
    let mut offsets = HashMap::new();
    let mut offset = 0;
    let mut buf = Vec::new();
    for c in &file.chunks {
        buf.resize(c.size as usize, 0);
        if f.read_exact(&mut buf).is_err() {
            break;
        }
        offsets
            .entry(fsutil::hex(&Md5::digest(&buf)))
            .or_insert(offset);
        offset += c.size;
    }
    let wanted: HashSet<&str> = file.chunks.iter().map(|c| c.md5.as_str()).collect();
    offsets.retain(|md5, _| wanted.contains(md5.as_str()));
    Ok((!offsets.is_empty()).then(|| std::sync::Arc::new(LocalChunks { file: f, offsets })))
}

/// Whether `path` is still under `root` once the links on its way are followed. The part of each
/// that exists is resolved on disk; the rest, which holds no link yet, is followed by its names.
pub fn leads_inside(root: &Path, path: &Path) -> bool {
    match (resolve(root), resolve(path)) {
        (Some(root), Some(path)) => path.starts_with(root),
        _ => false,
    }
}

fn resolve(path: &Path) -> Option<PathBuf> {
    let mut existing = path;
    let mut rest = Vec::new();
    let mut real = loop {
        if let Ok(real) = existing.canonicalize() {
            break real;
        }
        rest.push(existing.file_name()?);
        existing = existing.parent()?;
    };
    for part in rest.into_iter().rev() {
        match Path::new(part).components().next() {
            Some(Component::ParentDir) => {
                real.pop();
            }
            Some(Component::Normal(name)) => real.push(name),
            _ => {}
        }
    }
    Some(real)
}

/// Refuses to write or delete `dest` when its folder leads out of `root` through a link (one a
/// game or someone else made, or one an installer chained to another).
pub fn refuse_outside(root: &Path, dest: &Path) -> Result<()> {
    match dest.parent() {
        Some(parent) if leads_inside(root, parent) => Ok(()),
        _ => Err(Error::Refused(format!(
            "{} leads out of the game folder through a link; it was left alone",
            dest.display()
        ))),
    }
}

/// True when `path` already holds exactly this file, checked chunk by chunk.
pub fn verify_file(path: &Path, file: &DepotFile) -> Result<bool> {
    let Ok(meta) = std::fs::metadata(path) else {
        return Ok(false);
    };
    if !meta.is_file() || meta.len() != file.size() {
        return Ok(false);
    }
    let f =
        std::fs::File::open(path).map_err(|e| Error::io(format!("open {}", path.display()), e))?;
    let starts: Vec<u64> = file
        .chunks
        .iter()
        .scan(0, |at, c| {
            let start = *at;
            *at += c.size;
            Some(start)
        })
        .collect();
    // A large file is checked in parts at once: MD5 runs at about 0.7 GB/s on one core, slower
    // than a local SSD reads.
    let parts = if file.size() >= VERIFY_PART {
        std::thread::available_parallelism().map_or(1, |n| n.get().min(4))
    } else {
        1
    };
    let per_part = file.chunks.len().div_ceil(parts).max(1);
    let bad = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        let checks: Vec<_> = (0..file.chunks.len())
            .step_by(per_part)
            .map(|first| {
                let (f, starts, bad) = (&f, &starts, &bad);
                s.spawn(move || {
                    // A Windows thread starts at the usual priority, whatever its creator's.
                    crate::platform::lowest_priority();
                    let mut buf = Vec::new();
                    let part = first..(first + per_part).min(file.chunks.len());
                    for (c, &start) in file.chunks[part.clone()].iter().zip(&starts[part]) {
                        if bad.load(Ordering::Relaxed) {
                            break;
                        }
                        buf.resize(c.size as usize, 0);
                        f.read_exact_at(&mut buf, start)
                            .map_err(|e| Error::io(format!("read {}", path.display()), e))?;
                        if fsutil::hex(&Md5::digest(&buf)) != c.md5 {
                            bad.store(true, Ordering::Relaxed);
                        }
                    }
                    Ok::<(), Error>(())
                })
            })
            .collect();
        checks
            .into_iter()
            .try_for_each(|c| c.join().expect("verify thread panicked"))
    })?;
    Ok(!bad.into_inner())
}

/// Files this large or larger are verified in parts on several threads.
pub(crate) const VERIFY_PART: u64 = 64 << 20;
pub fn free_space(path: &Path) -> Result<u64> {
    let mut probe = path.to_path_buf();
    while !probe.exists() {
        if !probe.pop() {
            break;
        }
    }
    crate::platform::free_space(&probe)
        .map_err(|e| Error::io(format!("statvfs {}", probe.display()), e))
}
