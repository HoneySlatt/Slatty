//! The files of a game's folder the person changed: told from those still as Slatty wrote them, and
//! copied to the backups before a repair or an update replaces or deletes them (ADR-0046).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tokio_util::sync::CancellationToken;

use super::download::enough;
use super::{InstallRecord, Progress, RecordedFile, safe_relative};
use crate::error::{Error, Result};
use crate::fsutil;
use crate::paths::Dirs;

/// The state of a file, or of a link itself: its size and when it was last changed. A file of the
/// same state as when Slatty wrote it is taken as unchanged, without being read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    pub size: u64,
    /// In seconds and nanoseconds since 1970 (`platform::modified`).
    pub modified: (i64, i64),
}

impl Seen {
    /// The file or the link at `path` as it is now; `None` when nothing is there, nor for a folder
    /// or anything else that holds nothing to keep (a pipe).
    pub fn of(path: &Path) -> Option<Seen> {
        Self::when(path, |m| m.is_file() || m.is_symlink())
    }

    /// `of`, for a regular file alone: what a link leads to is not Slatty's.
    pub(crate) fn of_file(path: &Path) -> Option<Seen> {
        Self::when(path, |m| m.is_file())
    }

    fn when(path: &Path, accepted: impl Fn(&std::fs::Metadata) -> bool) -> Option<Seen> {
        std::fs::symlink_metadata(path)
            .ok()
            .filter(|m| accepted(m))
            .map(|m| Seen {
                size: m.len(),
                modified: crate::platform::modified(&m),
            })
    }
}

/// The copies an operation made of files the person may have changed or added: where they are, and
/// which.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Copies {
    pub folder: PathBuf,
    /// Their places under `folder`: those they had in the game's folder, but for a second copy of
    /// one changed again meanwhile (`free_place`).
    pub files: Vec<PathBuf>,
}

/// Watches over the files of a game's folder while an operation changes them: copies those that
/// are not as Slatty left them before they go (`keep`), and notes the state of those it finds
/// right or writes (`note`), for the install record.
pub(crate) struct Keeper {
    dir: PathBuf,
    /// The game's folder in the backups.
    backups: PathBuf,
    /// The files as Slatty last left them: from the install record, then as `note` tells.
    ours: Mutex<HashMap<PathBuf, Seen>>,
    /// Those noted since, alone.
    noted: Mutex<HashMap<PathBuf, Seen>>,
    copied: Mutex<Copied>,
}

#[derive(Default)]
struct Copied {
    /// This operation's folder in the backups, made with the first copy.
    folder: Option<PathBuf>,
    /// The state each file was last copied in, by its place in the game's folder.
    files: HashMap<PathBuf, Seen>,
    /// Where the copies are, under `folder`.
    places: Vec<PathBuf>,
}

/// A path as `Keeper` compares it: Windows sees differently cased paths as one file.
fn key(rel: &Path) -> PathBuf {
    if cfg!(windows) {
        rel.to_string_lossy().to_lowercase().into()
    } else {
        rel.to_path_buf()
    }
}

impl Keeper {
    /// For the game installed in `dir`, whose files `recorded` lists; none for a game not recorded
    /// yet.
    pub fn new(
        dirs: &Dirs,
        game_id: &str,
        dir: &Path,
        recorded: &[RecordedFile],
    ) -> Result<Arc<Keeper>> {
        let mut ours = HashMap::new();
        for f in recorded {
            if let Some(seen) = f.seen() {
                ours.insert(key(&safe_relative(&f.path)?), seen);
            }
        }
        Ok(Arc::new(Keeper {
            dir: dir.to_path_buf(),
            backups: dirs.data.join("backups/games").join(game_id),
            ours: Mutex::new(ours),
            noted: Mutex::default(),
            copied: Mutex::default(),
        }))
    }

    /// Notes that the file at `rel`, in the state `seen` before it was read, is the build's.
    pub fn note(&self, rel: &Path, seen: Option<Seen>) {
        if let Some(seen) = seen {
            self.ours.lock().unwrap().insert(key(rel), seen);
            self.noted.lock().unwrap().insert(rel.to_path_buf(), seen);
        }
    }

    /// Notes the file or link Slatty just wrote at `rel`.
    pub fn note_written(&self, rel: &Path) {
        self.note(rel, Seen::of(&self.dir.join(rel)));
    }

    /// The state of the file at `rel` when it is not as Slatty left it, or when nothing tells.
    fn changed(&self, rel: &Path) -> Option<Seen> {
        let now = Seen::of(&self.dir.join(rel))?;
        (self.ours.lock().unwrap().get(&key(rel)) != Some(&now)).then_some(now)
    }

    /// Copies the file at `rel` to the backups, on the disk, unless it is as Slatty left it or was
    /// copied as it is: call it right before the file is replaced or deleted, not earlier, as the
    /// person may change it until then. When it fails, the file must stay and the operation stop.
    /// A link is copied as a link. Reads the file whole: not on a thread that must not wait.
    pub fn keep(&self, rel: &Path) -> Result<()> {
        let mut copied = self.copied.lock().unwrap();
        // Looked at again after each copy: one changed while it was read is copied again.
        for _ in 0..3 {
            let Some(now) = self
                .changed(rel)
                .filter(|now| copied.files.get(rel) != Some(now))
            else {
                return Ok(());
            };
            let folder = copied
                .folder
                .get_or_insert_with(|| free_folder(&self.backups))
                .clone();
            let place = free_place(&folder, rel);
            copy_synced(&self.dir.join(rel), &folder.join(&place))?;
            copied.files.insert(rel.to_path_buf(), now);
            copied.places.push(place);
        }
        Err(Error::Refused(format!(
            "another program is writing {}: close it, then try again",
            self.dir.join(rel).display()
        )))
    }

    /// `keep`, on a thread of its own at the lowest priority.
    pub async fn keep_in_background(self: &Arc<Self>, rel: &Path) -> Result<()> {
        if self.changed(rel).is_none() {
            return Ok(());
        }
        let (keeper, rel) = (self.clone(), rel.to_path_buf());
        fsutil::in_background(move || keeper.keep(&rel)).await
    }

    /// Those of `files` that are not as Slatty left them, or that nothing tells of, each once.
    pub fn unknown(&self, mut files: Vec<PathBuf>) -> Vec<PathBuf> {
        let mut seen = std::collections::HashSet::new();
        files.retain(|rel| seen.insert(key(rel)) && self.changed(rel).is_some());
        files
    }

    /// Reads the files of `unknown` to note those `verify` finds to be the file of one of
    /// `builds`: their folder was copied without its dates, or an older Slatty installed them and
    /// noted nothing. One that cannot be read is left unknown. Stops between two files when
    /// `cancel` is.
    pub async fn settle<F: Send + 'static>(
        self: &Arc<Self>,
        unknown: Vec<PathBuf>,
        builds: Vec<HashMap<PathBuf, F>>,
        verify: impl Fn(&Path, &F) -> Result<bool> + Send + 'static,
        cancel: &CancellationToken,
        progress: &(dyn Fn(Progress) + Send + Sync),
    ) -> Result<()> {
        if unknown.is_empty() {
            return Ok(());
        }
        let (keeper, cancel) = (self.clone(), cancel.clone());
        let size = |rel: &PathBuf| Seen::of(&self.dir.join(rel)).map_or(0, |s| s.size);
        let mut done = Progress {
            files_total: unknown.len(),
            bytes_total: unknown.iter().map(size).sum(),
            ..Default::default()
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let reading = tokio::spawn(fsutil::in_background(move || {
            for rel in unknown {
                if cancel.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                let path = keeper.dir.join(&rel);
                let seen = Seen::of_file(&path);
                for file in builds.iter().filter_map(|b| b.get(&rel)) {
                    match verify(&path, file) {
                        Ok(true) => {
                            keeper.note(&rel, seen);
                            break;
                        }
                        Err(Error::Cancelled) => return Err(Error::Cancelled),
                        Ok(false) | Err(_) => {}
                    }
                }
                let _ = tx.send(seen.map_or(0, |s| s.size));
            }
            Ok(())
        }));
        progress(done);
        // Ends once the reading has, which drops its sender.
        while let Some(size) = rx.recv().await {
            done.files_done += 1;
            done.bytes_done += size;
            progress(done);
        }
        reading.await.expect("file check panicked")
    }

    /// Refuses, before it changes anything, an operation that writes `new` bytes in the game's
    /// folder and replaces or deletes `files`: when one the person may have changed cannot be read,
    /// or when the disks cannot hold the new files and the copies.
    pub fn ready(
        &self,
        files: Vec<PathBuf>,
        new: u64,
        free_space: &(dyn Fn(&Path) -> Result<u64> + Send + Sync),
    ) -> Result<()> {
        let copies = self.readable(files)?;
        let free = free_space(&self.dir)?;
        if copies == 0 {
            return enough("", new, free);
        }
        let for_copies = free_space(&self.backups)?;
        // On one disk they need room together. Told by the room left, which the folders of one
        // disk share even where their device numbers differ (Btrfs subvolumes); it moves a little
        // as other programs write.
        if free.abs_diff(for_copies) < 64 << 20 {
            let what = " for the new files and a copy of those you may have changed";
            return enough(what, new + copies, free.min(for_copies));
        }
        enough("", new, free)?;
        let what = format!(
            " to copy the files you may have changed to {}",
            self.backups.display()
        );
        enough(&what, copies, for_copies)
    }

    /// Refuses when one of `files` the person may have changed cannot be read, so not copied.
    /// Returns the bytes the copies of those take.
    pub fn readable(&self, files: Vec<PathBuf>) -> Result<u64> {
        let mut copies = 0;
        for rel in self.unknown(files) {
            let path = self.dir.join(&rel);
            if let Some(seen) = Seen::of_file(&path) {
                std::fs::File::open(&path).map_err(|e| {
                    Error::Refused(format!(
                        "{} cannot be copied before it is replaced ({e}): move or delete it, then \
                         try again",
                        path.display()
                    ))
                })?;
                copies += seen.size;
            }
        }
        Ok(copies)
    }

    /// `files`, a build's, each with its state when it is known to be as Slatty left it.
    pub fn stamped(&self, mut files: Vec<RecordedFile>) -> Vec<RecordedFile> {
        let ours = self.ours.lock().unwrap();
        for f in &mut files {
            f.modified = safe_relative(&f.path)
                .ok()
                .and_then(|rel| ours.get(&key(&rel)))
                // Found right through a link, it is not the file Slatty wrote.
                .filter(|seen| seen.size == f.size)
                .map(|seen| seen.modified);
        }
        files
    }

    /// `files`, just written by an install, each with its state: that noted when it was checked in
    /// place, else the one it has now.
    pub fn as_written(&self, files: Vec<RecordedFile>) -> Vec<RecordedFile> {
        for f in &files {
            if let Ok(rel) = safe_relative(&f.path)
                && !self.ours.lock().unwrap().contains_key(&key(&rel))
            {
                self.note_written(&rel);
            }
        }
        self.stamped(files)
    }

    /// `record` with what was noted since, files it did not list included: what an operation that
    /// stopped half-way leaves.
    pub fn progressed(&self, record: &InstallRecord) -> InstallRecord {
        let mut noted = self.noted.lock().unwrap().clone();
        let mut record = record.clone();
        let of = |f: &RecordedFile| safe_relative(&f.path).ok();
        for f in &mut record.files {
            if let Some(seen) = of(f).and_then(|rel| noted.remove(&rel)) {
                f.size = seen.size;
                f.modified = Some(seen.modified);
            }
        }
        let mut new: Vec<_> = noted
            .into_iter()
            .map(|(rel, seen)| RecordedFile {
                path: rel.to_string_lossy().into_owned(),
                size: seen.size,
                modified: Some(seen.modified),
            })
            .collect();
        new.sort_by(|a, b| a.path.cmp(&b.path));
        record.files.extend(new);
        record
    }

    /// Whether the file at `rel` was copied.
    pub fn has_copied(&self, rel: &Path) -> bool {
        self.copied.lock().unwrap().files.contains_key(rel)
    }

    /// The copies made so far, when any was.
    pub fn copies(&self) -> Option<Copies> {
        let copied = self.copied.lock().unwrap();
        let mut files = copied.places.clone();
        files.sort();
        let folder = copied.folder.clone().filter(|_| !files.is_empty())?;
        Some(Copies { folder, files })
    }

    /// `result`, its error telling of the copies made before it (`Error::Copied`): the person
    /// learns where they are when the operation fails or is stopped too.
    pub fn telling<T>(&self, result: Result<T>) -> Result<T> {
        result.map_err(|error| match self.copies() {
            Some(copies) => Error::Copied {
                copies,
                error: Box::new(error),
            },
            None => error,
        })
    }
}

/// Where the copy of the file at `rel` goes under `folder`: at `rel`, else under `copy-2`, `copy-3`
/// when another copy is there or on the way. Never through a link copied before.
fn free_place(folder: &Path, rel: &Path) -> PathBuf {
    let there = |place: &Path| std::fs::symlink_metadata(folder.join(place));
    std::iter::once(rel.to_path_buf())
        .chain((2..).map(|n| Path::new(&format!("copy-{n}")).join(rel)))
        .find(|place| {
            there(place).is_err()
                && place
                    .ancestors()
                    .skip(1)
                    .all(|parent| there(parent).map_or(true, |m| m.is_dir()))
        })
        .expect("a number not taken")
}

/// A folder of `backups` named after the time, taken by no earlier operation.
fn free_folder(backups: &Path) -> PathBuf {
    let time = chrono::Utc::now().format("%Y%m%d-%H%M%S").to_string();
    (1..)
        .map(|n| match n {
            1 => backups.join(&time),
            n => backups.join(format!("{time}-{n}")),
        })
        .find(|folder| std::fs::symlink_metadata(folder).is_err())
        .expect("a number not taken")
}

/// Copies the file or link at `from` to `to`, where nothing is, flushed to the disk; what a failed
/// copy wrote is deleted.
fn copy_synced(from: &Path, to: &Path) -> Result<()> {
    let failed = |e| Error::io(format!("copy {} to {}", from.display(), to.display()), e);
    let parent = to.parent().expect("a file in the backups");
    crate::paths::ensure_dir(parent)?;
    if std::fs::symlink_metadata(from)
        .map_err(failed)?
        .is_symlink()
    {
        std::fs::read_link(from)
            .and_then(|target| crate::platform::symlink(&target, to))
            .map_err(failed)?;
    } else {
        // Not `fs::copy`, which leaves a read-only file Windows then refuses to flush. On Linux
        // this shares the file's blocks too, where the file system can.
        let mut source = std::fs::File::open(from).map_err(failed)?;
        let mut copy = std::fs::File::create_new(to).map_err(failed)?;
        let mut write = || {
            std::io::copy(&mut source, &mut copy)?;
            #[cfg(unix)]
            copy.set_permissions(source.metadata()?.permissions())?;
            fsutil::sync_file(&copy, to)
        };
        write().map_err(|e| {
            let _ = std::fs::remove_file(to);
            failed(e)
        })?;
    }
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}
