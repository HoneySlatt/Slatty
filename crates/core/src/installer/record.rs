//! What slatty wrote for each game, so that only its own files are ever changed or removed.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::fsutil;
use crate::paths::Dirs;
use crate::stored::{self, Access};

use super::{FileSet, Seen};

/// The format of the install record this build writes: 2 added `RecordedFile::modified` and
/// `InstallRecord::examined` (ADR-0046).
const FORMAT: u32 = 2;
/// The oldest format whose builds may read a record this one writes: one that knows nothing of
/// what was added plays the game rightly.
const READABLE_FROM: u32 = 1;

/// What slatty wrote for a game. Its presence is what marks a game as installed by slatty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallRecord {
    pub build_id: String,
    pub version: String,
    pub language: String,
    #[serde(default)]
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub dlcs: Vec<String>,
    /// Build whose post-install setup has run.
    #[serde(default)]
    pub setup_build: Option<String>,
    /// Runs of the setup for `build_id` that had a step fail; it is run again until
    /// `setup::SETUP_RUNS`.
    #[serde(default)]
    pub setup_failures: u32,
    /// Whether every file was looked at by a Slatty that notes their state: at the install, in a
    /// whole check or in a whole update. False in the record of an older one, where the files the
    /// person changed cannot be told from the others.
    #[serde(default)]
    pub examined: bool,
    pub files: Vec<RecordedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedFile {
    pub path: String,
    pub size: u64,
    /// When the file was last changed (`platform::modified`), as Slatty wrote it or found it to be
    /// the build's. `None` when nothing tells, from a record an older Slatty wrote or for a file
    /// that was not right: the person may have changed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<(i64, i64)>,
}

impl RecordedFile {
    /// The file as Slatty left it, when known.
    pub(crate) fn seen(&self) -> Option<Seen> {
        self.modified.map(|modified| Seen {
            size: self.size,
            modified,
        })
    }
}

/// The files of `set`, whose state `Keeper::stamped` adds.
pub fn recorded_files(set: &FileSet) -> Vec<RecordedFile> {
    set.files
        .iter()
        .map(|(p, f)| RecordedFile {
            path: p.to_string_lossy().into_owned(),
            size: f.size(),
            modified: None,
        })
        .collect()
}

/// What this build may do with what is kept of an installed game: the stricter of its install
/// record and, for an Epic game, `epic::install::EpicInstall`. A game nothing is kept of can be
/// written, and so can a damaged file, which is no newer one: what reads it says so. Refused with
/// `Error::Unsupported` when a newer Slatty wrote one this build cannot read.
pub fn access(dirs: &Dirs, game_id: &str) -> Result<Access> {
    let record = read_kept(&InstallRecord::file(dirs, game_id))?
        .map(|raw| stored::access(&raw, FORMAT, CONTEXT));
    let epic = crate::store::epic_app(game_id)
        .and_then(|_| crate::epic::install::EpicInstall::access(dirs, game_id).transpose());
    let mut strictest = Access::Write;
    for access in [record, epic].into_iter().flatten() {
        match access {
            Err(Error::Parse { .. }) => {}
            access => strictest = strictest.min(access?),
        }
    }
    Ok(strictest)
}

/// Refuses to change what is kept of a game when a newer Slatty wrote it.
pub(crate) fn check_writable(dirs: &Dirs, game_id: &str) -> Result<()> {
    match access(dirs, game_id)? {
        Access::Write => Ok(()),
        Access::ReadOnly => Err(stored::newer()),
    }
}

const CONTEXT: &str = "install record";

/// The bytes at `path`, or `None` when nothing is there.
pub(crate) fn read_kept(path: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(raw) => Ok(Some(raw)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io(format!("read {}", path.display()), e)),
    }
}

impl InstallRecord {
    pub fn file(dirs: &Dirs, game_id: &str) -> PathBuf {
        dirs.data.join("manifests").join(format!("{game_id}.json"))
    }

    /// The record of a game, `None` when Slatty did not install it. One a newer Slatty wrote is
    /// read when it allows it (`access` tells), else refused with `Error::Unsupported`.
    pub fn load(dirs: &Dirs, game_id: &str) -> Result<Option<InstallRecord>> {
        let Some(raw) = read_kept(&Self::file(dirs, game_id))? else {
            return Ok(None);
        };
        stored::access(&raw, FORMAT, CONTEXT)?;
        serde_json::from_slice(&raw)
            .map(Some)
            .map_err(|e| Error::parse(CONTEXT, e))
    }

    /// Writes the record in this build's format; refused over one a newer Slatty wrote.
    pub fn save(&self, dirs: &Dirs, game_id: &str) -> Result<()> {
        #[derive(Serialize)]
        struct Stored<'a> {
            format: u32,
            readable_from: u32,
            #[serde(flatten)]
            record: &'a InstallRecord,
        }
        crate::paths::check_owned_id(game_id)?;
        check_writable(dirs, game_id)?;
        // Not indented: every record is read at each start of the window.
        let json = serde_json::to_vec(&Stored {
            format: FORMAT,
            readable_from: READABLE_FROM,
            record: self,
        })
        .map_err(|e| Error::parse(CONTEXT, e))?;
        fsutil::write_atomic(&Self::file(dirs, game_id), &json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record says its format; one written before it had any, or without a file's state, is read
    /// with that state unknown.
    #[test]
    fn a_record_says_its_format_and_reads_what_an_older_one_left_out_as_unknown() {
        let root = std::env::temp_dir().join(format!("slatty-record-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dirs = Dirs::under(&root);
        let file = InstallRecord::file(&dirs, "1");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            &file,
            r#"{"build_id": "b", "version": "1", "language": "en-US",
                "files": [{"path": "Game.exe", "size": 3}]}"#,
        )
        .unwrap();
        let mut record = InstallRecord::load(&dirs, "1").unwrap().unwrap();
        assert_eq!(record.files[0].modified, None);
        record.files[0].modified = Some((1, 2));
        record.save(&dirs, "1").unwrap();
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(json["format"], FORMAT);
        assert_eq!(json["readable_from"], READABLE_FROM);
        assert_eq!(InstallRecord::load(&dirs, "1").unwrap(), Some(record));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// What the files' state costs: the records of 100 games of 2,000 files read, as at each
    /// start, without it and with it, then the 20,000 files of one game compared with its record,
    /// as an uninstall does. A measurement, run by hand (docs/testing.md#benchmarks).
    #[test]
    #[ignore = "a measurement, run by hand"]
    fn reading_the_state_of_installed_files() {
        let root = std::env::temp_dir().join(format!("slatty-record-cost-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dirs = Dirs::under(&root.join("app"));
        let record = |count: usize, modified| InstallRecord {
            build_id: "b".into(),
            version: "1".into(),
            language: "en-US".into(),
            path: None,
            dlcs: Vec::new(),
            setup_build: None,
            setup_failures: 0,
            examined: true,
            files: (0..count)
                .map(|i| RecordedFile {
                    path: format!("Data/Folder {}/[FAKE] file {i}.dat", i / 200),
                    size: 1,
                    modified,
                })
                .collect(),
        };
        for modified in [None, Some((1_766_000_000, 123_456_789))] {
            for id in 1..=100 {
                record(2000, modified).save(&dirs, &id.to_string()).unwrap();
            }
            let bytes = std::fs::metadata(InstallRecord::file(&dirs, "1"))
                .unwrap()
                .len();
            let mut times: Vec<_> = (0..10)
                .map(|_| {
                    let started = std::time::Instant::now();
                    for id in 1..=100 {
                        InstallRecord::load(&dirs, &id.to_string())
                            .unwrap()
                            .unwrap();
                    }
                    started.elapsed()
                })
                .collect();
            times.sort();
            println!(
                "state {}: {bytes} bytes a record, 100 read in {:?} (median of 10, {:?}-{:?})",
                modified.is_some(),
                times[5],
                times[0],
                times[9]
            );
        }
        let game = root.join("game");
        let one = record(20_000, None);
        for f in &one.files {
            let path = game.join(&f.path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        let started = std::time::Instant::now();
        let there = one
            .files
            .iter()
            .filter(|f| Seen::of(&game.join(&f.path)).is_some());
        println!(
            "{} files compared in {:?}",
            there.count(),
            started.elapsed()
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
