use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use super::plan::{ConflictKind, Warning};
#[cfg(unix)]
use super::sync::folder_identity;
use super::sync::{Prefer, SyncOptions, SyncReport, SyncTarget, sync};
use super::transport::memory::{MemoryCloud, stored};
use super::transport::{CloudTransport, IGNORED_REMOTE_HASH, RemoteEntry};
use crate::db::Db;
use crate::paths::Dirs;

struct Env {
    tmp: PathBuf,
    dirs: Dirs,
    db: Db,
    cloud: MemoryCloud,
}

impl Env {
    fn new(name: &str) -> Env {
        let tmp = std::env::temp_dir().join(format!("slatty-cloud-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        Env {
            dirs: Dirs::under(&tmp.join("app")),
            tmp,
            db: Db::in_memory().unwrap(),
            cloud: MemoryCloud::default(),
        }
    }

    fn root(&self) -> PathBuf {
        self.tmp.join("saves")
    }

    fn write(&self, rel: &str, data: &str) {
        let p = self.root().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, data).unwrap();
    }

    fn read(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.root().join(rel)).ok()
    }

    async fn sync_as(&self, user: &str, root: &Path, opts: SyncOptions) -> SyncReport {
        let target = SyncTarget {
            db: &self.db,
            dirs: &self.dirs,
            user_id: user,
            game_id: "g",
            location: "saves",
            root,
            keep: None,
        };
        sync(&self.cloud, &target, opts).await.unwrap()
    }

    async fn sync(&self, opts: SyncOptions) -> SyncReport {
        self.sync_as("u", &self.root(), opts).await
    }

    /// Records that the save folder last synced had the device and inode the folder now has, as
    /// when the folder was deleted and ext4 gave the inode back to the one made again.
    #[cfg(unix)]
    fn reuse_inode(&self) {
        let now = folder_identity(&self.root()).unwrap();
        let conn = self.db.conn();
        let was: String = conn
            .query_row("SELECT identity FROM sync_roots", [], |r| r.get(0))
            .unwrap();
        // `device:inode`, then what else tells the folder apart, kept from the old folder.
        let inode = |id: &str| id.splitn(3, ':').take(2).collect::<Vec<_>>().join(":");
        let rest = &was[inode(&was).len()..];
        conn.execute(
            "UPDATE sync_roots SET identity = ?1",
            [format!("{}{rest}", inode(&now))],
        )
        .unwrap();
    }

    fn remote(&self, rel: &str) -> Option<String> {
        self.cloud
            .get(&format!("saves/{rel}"))
            .map(|b| String::from_utf8(b).unwrap())
    }

    fn put_remote(&self, rel: &str, data: &str) {
        self.cloud.put(&format!("saves/{rel}"), data.as_bytes());
    }

    fn backups(&self) -> Vec<String> {
        let root = self.dirs.backups("u", "g");
        let mut out = Vec::new();
        collect(&root, &root, &mut out);
        out.sort();
        out
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.tmp);
    }
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<String>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.path().is_dir() {
            collect(root, &e.path(), out);
        } else {
            // Below the backup's time, with `/` on every system.
            let rel = e
                .path()
                .strip_prefix(root)
                .unwrap()
                .components()
                .skip(1)
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            let content = std::fs::read_to_string(e.path()).unwrap();
            out.push(format!("{rel}={content}"));
        }
    }
}

const ALLOW_DELETIONS: SyncOptions = SyncOptions {
    dry_run: false,
    allow_deletions: true,
    prefer: None,
};

#[tokio::test]
async fn first_upload_then_nothing_to_do() {
    let env = Env::new("first");
    env.write("slot1.sav", "A");
    env.write("Profile/opts.cfg", "O");
    let r = env.sync(SyncOptions::default()).await;
    assert_eq!(r.uploaded.len(), 2);
    assert_eq!(env.remote("Profile/opts.cfg").as_deref(), Some("O"));
    let again = env.sync(SyncOptions::default()).await;
    assert!(again.plan.is_noop() && again.uploaded.is_empty() && again.is_clean());
}

/// A cloud listing, after an upload, another content than the one sent (another computer's,
/// sent meanwhile): no history for it, so that change is not hidden; the next sync compares.
#[tokio::test]
async fn an_upload_listed_with_another_content_gets_no_history() {
    struct Elsewhere(MemoryCloud);
    impl CloudTransport for Elsewhere {
        async fn list(&self) -> crate::error::Result<Vec<RemoteEntry>> {
            self.0.list().await
        }
        async fn download(&self, name: &str) -> crate::error::Result<Vec<u8>> {
            self.0.download(name).await
        }
        async fn upload(
            &self,
            name: &str,
            data: &[u8],
            modified: chrono::DateTime<chrono::Utc>,
        ) -> crate::error::Result<()> {
            self.0.upload(name, data, modified).await
        }
        async fn delete(&self, name: &str) -> crate::error::Result<()> {
            self.0.delete(name).await
        }
        fn listed_hash(&self, _: &[u8]) -> Option<String> {
            Some("[FAKE] another content".into())
        }
    }
    let env = Env::new("listed-other");
    env.write("slot1.sav", "A");
    let root = env.root();
    let target = |cloud_user| SyncTarget {
        db: &env.db,
        dirs: &env.dirs,
        user_id: cloud_user,
        game_id: "g",
        location: "saves",
        root: &root,
        keep: None,
    };
    let elsewhere = Elsewhere(MemoryCloud::default());
    let r = sync(&elsewhere, &target("u"), SyncOptions::default())
        .await
        .unwrap();
    assert!(r.uploaded.is_empty());
    assert_eq!(r.errors.len(), 1, "{r:?}");
    let r = sync(&elsewhere.0, &target("u"), SyncOptions::default())
        .await
        .unwrap();
    assert_eq!(r.adopted, ["slot1.sav"], "compared, without history");
}

#[tokio::test]
async fn local_change_is_uploaded_alone() {
    let env = Env::new("localchange");
    env.write("a.sav", "1");
    env.write("b.sav", "1");
    env.sync(SyncOptions::default()).await;
    env.write("a.sav", "2");
    let r = env.sync(SyncOptions::default()).await;
    assert_eq!(r.uploaded, vec!["a.sav"]);
    assert_eq!(env.remote("a.sav").as_deref(), Some("2"));
}

#[tokio::test]
async fn remote_change_is_downloaded_with_a_backup() {
    let env = Env::new("remotechange");
    env.write("a.sav", "mine");
    env.sync(SyncOptions::default()).await;
    env.put_remote("a.sav", "other machine");
    let r = env.sync(SyncOptions::default()).await;
    assert_eq!(r.downloaded, vec!["a.sav"]);
    assert_eq!(env.read("a.sav").as_deref(), Some("other machine"));
    assert_eq!(env.backups(), vec!["saves/local/a.sav=mine"]);
}

/// The modification time a save is given, then checked, to tell whether a sync wrote it again.
const LONG_AGO: std::time::Duration = std::time::Duration::from_secs(1_000_000_000);

fn touch_long_ago(path: &Path) {
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + LONG_AGO).unwrap();
}

fn modified(path: &Path) -> std::time::SystemTime {
    std::fs::metadata(path).unwrap().modified().unwrap()
}

/// GOG lists a hash of the gzip it stores, not of the content: a save sent again with the same
/// content (by GOG Galaxy, or another computer) is listed with another hash. It is in sync.
#[tokio::test]
async fn a_cloud_file_sent_again_with_the_same_content_changes_nothing_locally() {
    let env = Env::new("sent-again");
    env.write("a.sav", "[FAKE] progress");
    env.sync(SyncOptions::default()).await;
    let save = env.root().join("a.sav");
    touch_long_ago(&save);
    env.put_remote("a.sav", "[FAKE] progress");
    let r = env.sync(SyncOptions::default()).await;
    assert!(r.is_clean(), "{r:?}");
    assert!(r.downloaded.is_empty(), "{r:?}");
    assert_eq!(r.adopted, ["a.sav"]);
    assert!(env.backups().is_empty(), "{:?}", env.backups());
    assert_eq!(modified(&save), std::time::UNIX_EPOCH + LONG_AGO);
    let downloads = env.cloud.downloads.load(Ordering::SeqCst);
    let again = env.sync(SyncOptions::default()).await;
    assert!(again.plan.is_noop(), "the new hash is recorded: {again:?}");
    assert_eq!(env.cloud.downloads.load(Ordering::SeqCst), downloads);
}

/// GOG Galaxy beside Slatty sends the save the game just wrote while Slatty's sync after the
/// session is about to send it too: no refusal, as the cloud already holds that content.
#[tokio::test]
async fn an_upload_finding_its_content_already_sent_is_in_sync() {
    let env = Env::new("sent-meanwhile");
    env.write("a.sav", "[FAKE] before the session");
    env.sync(SyncOptions::default()).await;
    env.write("a.sav", "[FAKE] after the session");
    env.cloud.after_list(env.cloud.list_count() + 1, |files| {
        files.insert("saves/a.sav".into(), stored(b"[FAKE] after the session"));
    });
    let r = env.sync(SyncOptions::default()).await;
    assert!(r.is_clean(), "{r:?}");
    assert_eq!(r.adopted, ["a.sav"]);
    assert_eq!(
        env.cloud.uploads.load(Ordering::SeqCst),
        1,
        "the first sync's only"
    );
    assert!(env.sync(SyncOptions::default()).await.plan.is_noop());
}

/// A save changed here while the cloud's was sent again as it was at the last sync: the cloud
/// did not change, so the save is uploaded, not a conflict.
#[tokio::test]
async fn a_local_change_over_a_cloud_file_sent_again_is_uploaded() {
    let env = Env::new("changed-over-sent-again");
    env.write("a.sav", "[FAKE] level 1");
    env.sync(SyncOptions::default()).await;
    env.write("a.sav", "[FAKE] level 2");
    env.put_remote("a.sav", "[FAKE] level 1");
    let r = env.sync(SyncOptions::default()).await;
    assert!(r.is_clean(), "{r:?}");
    assert_eq!(r.uploaded, ["a.sav"]);
    assert_eq!(env.remote("a.sav").as_deref(), Some("[FAKE] level 2"));
    assert_eq!(env.backups(), ["saves/remote/a.sav=[FAKE] level 1"]);
    assert!(env.sync(SyncOptions::default()).await.plan.is_noop());
}

/// A check compares no content, so it shows such a file as a conflict: the side the person then
/// chooses is kept, as for any conflict.
#[tokio::test]
async fn a_side_chosen_over_a_cloud_file_sent_again_is_kept() {
    let env = Env::new("chosen-over-sent-again");
    env.write("a.sav", "[FAKE] level 1");
    env.sync(SyncOptions::default()).await;
    env.write("a.sav", "[FAKE] level 2");
    env.put_remote("a.sav", "[FAKE] level 1");
    let r = env
        .sync(SyncOptions {
            prefer: Some(Prefer::Remote),
            ..Default::default()
        })
        .await;
    assert_eq!(r.downloaded, ["a.sav"]);
    assert_eq!(env.read("a.sav").as_deref(), Some("[FAKE] level 1"));
    assert_eq!(env.backups(), ["saves/local/a.sav=[FAKE] level 2"]);
}

/// A save deleted here while the cloud's was sent again as it was at the last sync: a deletion
/// waiting for permission, as for a cloud file that did not change, not a conflict.
#[tokio::test]
async fn a_local_deletion_over_a_cloud_file_sent_again_waits_for_permission() {
    let env = Env::new("deleted-over-sent-again");
    env.write("a.sav", "[FAKE] old run");
    env.write("b.sav", "[FAKE] kept");
    env.sync(SyncOptions::default()).await;
    std::fs::remove_file(env.root().join("a.sav")).unwrap();
    env.put_remote("a.sav", "[FAKE] old run");
    let r = env.sync(SyncOptions::default()).await;
    assert!(r.is_clean(), "{r:?}");
    assert_eq!(r.pending_deletions, ["a.sav"]);
    let r = env.sync(ALLOW_DELETIONS).await;
    assert_eq!(r.deleted_remote, ["a.sav"]);
    assert_eq!(env.remote("a.sav"), None);
    assert_eq!(env.backups(), ["saves/remote/a.sav=[FAKE] old run"]);
}

/// Uploads fail; everything else goes to the memory cloud.
struct NoUploads<'a>(&'a MemoryCloud);

impl CloudTransport for NoUploads<'_> {
    async fn list(&self) -> crate::Result<Vec<RemoteEntry>> {
        self.0.list().await
    }
    async fn download(&self, name: &str) -> crate::Result<Vec<u8>> {
        self.0.download(name).await
    }
    async fn upload(
        &self,
        _: &str,
        _: &[u8],
        _: chrono::DateTime<chrono::Utc>,
    ) -> crate::Result<()> {
        Err(crate::Error::Http {
            context: "[FAKE] upload refused",
            status: 503,
        })
    }
    async fn delete(&self, name: &str) -> crate::Result<()> {
        self.0.delete(name).await
    }
}

/// Keeping the local side of a local deletion over a cloud file sent again deletes the cloud copy
/// without --allow-deletions, as for any such conflict (the guard `prefer.is_none()`).
#[tokio::test]
async fn prefer_local_over_a_sent_again_deletion_deletes_the_cloud_copy() {
    let env = Env::new("prefer-local-sent-again");
    env.write("a.sav", "[FAKE] old run");
    env.write("b.sav", "[FAKE] kept");
    env.sync(SyncOptions::default()).await;
    std::fs::remove_file(env.root().join("a.sav")).unwrap();
    env.put_remote("a.sav", "[FAKE] old run");
    let r = env
        .sync(SyncOptions {
            prefer: Some(Prefer::Local),
            ..Default::default()
        })
        .await;
    assert!(r.is_clean(), "{r:?}");
    assert!(r.pending_deletions.is_empty(), "{r:?}");
    assert_eq!(r.deleted_remote, ["a.sav"], "{r:?}");
    assert_eq!(env.remote("a.sav"), None);
}

/// Keeping the cloud side of a local deletion over a cloud file sent again brings the save back.
#[tokio::test]
async fn prefer_remote_over_a_sent_again_deletion_restores_the_save() {
    let env = Env::new("prefer-remote-sent-again");
    env.write("a.sav", "[FAKE] old run");
    env.write("b.sav", "[FAKE] kept");
    env.sync(SyncOptions::default()).await;
    std::fs::remove_file(env.root().join("a.sav")).unwrap();
    env.put_remote("a.sav", "[FAKE] old run");
    let r = env
        .sync(SyncOptions {
            prefer: Some(Prefer::Remote),
            ..Default::default()
        })
        .await;
    assert!(r.is_clean(), "{r:?}");
    assert_eq!(r.downloaded, ["a.sav"], "{r:?}");
    assert_eq!(env.read("a.sav").as_deref(), Some("[FAKE] old run"));
}

/// The new hash recorded before an upload that fails: the next sync uploads, no conflict.
#[tokio::test]
async fn a_failed_upload_over_a_cloud_file_sent_again_is_uploaded_next_time() {
    let env = Env::new("upload-fails-sent-again");
    env.write("a.sav", "[FAKE] level 1");
    env.sync(SyncOptions::default()).await;
    env.write("a.sav", "[FAKE] level 2");
    env.put_remote("a.sav", "[FAKE] level 1");
    let root = env.root();
    let target = SyncTarget {
        db: &env.db,
        dirs: &env.dirs,
        user_id: "u",
        game_id: "g",
        location: "saves",
        root: &root,
        keep: None,
    };
    let r = sync(&NoUploads(&env.cloud), &target, SyncOptions::default())
        .await
        .unwrap();
    assert_eq!(r.errors.len(), 1, "{r:?}");
    assert!(r.uploaded.is_empty() && r.conflicts.is_empty(), "{r:?}");
    assert_eq!(env.remote("a.sav").as_deref(), Some("[FAKE] level 1"));
    let r = env.sync(SyncOptions::default()).await;
    assert!(r.is_clean(), "{r:?}");
    assert_eq!(
        r.plan.files["a.sav"],
        super::plan::Action::Upload,
        "the new hash was recorded"
    );
    assert_eq!(r.uploaded, ["a.sav"]);
    assert_eq!(env.remote("a.sav").as_deref(), Some("[FAKE] level 2"));
}

/// A download that fails while a local deletion is compared: an error, nothing deleted, and the
/// next sync decides.
#[tokio::test]
async fn a_failed_download_over_a_local_deletion_changes_nothing() {
    let env = Env::new("deletion-download-fails");
    env.write("a.sav", "[FAKE] old run");
    env.write("b.sav", "[FAKE] kept");
    env.sync(SyncOptions::default()).await;
    std::fs::remove_file(env.root().join("a.sav")).unwrap();
    env.put_remote("a.sav", "[FAKE] old run");
    env.cloud.fail_downloads.store(true, Ordering::SeqCst);
    let r = env.sync(ALLOW_DELETIONS).await;
    assert!(r.conflicts.is_empty(), "{r:?}");
    assert_eq!(r.errors.len(), 1, "{r:?}");
    assert!(r.deleted_remote.is_empty(), "{r:?}");
    assert_eq!(env.remote("a.sav").as_deref(), Some("[FAKE] old run"));
    env.cloud.fail_downloads.store(false, Ordering::SeqCst);
    let r = env.sync(SyncOptions::default()).await;
    assert_eq!(r.pending_deletions, ["a.sav"], "{r:?}");
}

/// The game writes the save while the sync runs, over a cloud file sent again: the save is left
/// alone (adopted as scanned), and the next sync uploads it.
#[tokio::test]
async fn a_save_written_during_a_sync_over_a_cloud_file_sent_again_is_uploaded_next() {
    let env = Env::new("written-during-sent-again");
    env.write("a.sav", "[FAKE] level 1");
    env.sync(SyncOptions::default()).await;
    env.put_remote("a.sav", "[FAKE] level 1");
    let path = env.root().join("a.sav");
    env.cloud.after_list(env.cloud.list_count() + 1, move |_| {
        std::fs::write(path, "[FAKE] level 2").unwrap();
    });
    let r = env.sync(SyncOptions::default()).await;
    assert_eq!(r.adopted, ["a.sav"], "{r:?}");
    assert_eq!(env.read("a.sav").as_deref(), Some("[FAKE] level 2"));
    assert!(env.backups().is_empty(), "{:?}", env.backups());
    let r = env.sync(SyncOptions::default()).await;
    assert!(r.is_clean(), "{r:?}");
    assert_eq!(r.uploaded, ["a.sav"]);
    assert_eq!(env.remote("a.sav").as_deref(), Some("[FAKE] level 2"));
}

/// The new hash of a cloud file sent again over a local deletion is recorded: the next sync plans
/// a plain deletion and downloads nothing.
#[tokio::test]
async fn the_new_hash_over_a_local_deletion_is_recorded() {
    let env = Env::new("deletion-records");
    env.write("a.sav", "[FAKE] old run");
    env.write("b.sav", "[FAKE] kept");
    env.sync(SyncOptions::default()).await;
    std::fs::remove_file(env.root().join("a.sav")).unwrap();
    env.put_remote("a.sav", "[FAKE] old run");
    env.sync(SyncOptions::default()).await;
    let downloads = env.cloud.downloads.load(Ordering::SeqCst);
    let r = env.sync(SyncOptions::default()).await;
    assert_eq!(r.plan.files["a.sav"], super::plan::Action::DeleteRemote);
    assert_eq!(env.cloud.downloads.load(Ordering::SeqCst), downloads);
}

/// A new save uploaded by the sync while GOG Galaxy sends the same content first: in sync.
#[tokio::test]
async fn a_new_save_already_sent_meanwhile_is_in_sync() {
    let env = Env::new("new-sent-meanwhile");
    env.write("b.sav", "[FAKE] other");
    env.sync(SyncOptions::default()).await;
    env.write("a.sav", "[FAKE] new slot");
    env.cloud.after_list(env.cloud.list_count() + 1, |files| {
        files.insert("saves/a.sav".into(), stored(b"[FAKE] new slot"));
    });
    let r = env.sync(SyncOptions::default()).await;
    assert!(r.is_clean(), "{r:?}");
    assert_eq!(r.adopted, ["a.sav"], "{r:?}");
    assert!(env.sync(SyncOptions::default()).await.plan.is_noop());
}

/// The download that would tell an upload's content was sent meanwhile fails: an error, nothing
/// uploaded over the cloud's file, and the next sync decides.
#[tokio::test]
async fn a_failed_download_of_a_file_sent_meanwhile_uploads_nothing() {
    let env = Env::new("sent-meanwhile-download-fails");
    env.write("a.sav", "[FAKE] before the session");
    env.sync(SyncOptions::default()).await;
    env.write("a.sav", "[FAKE] after the session");
    env.cloud.after_list(env.cloud.list_count() + 1, |files| {
        files.insert("saves/a.sav".into(), stored(b"[FAKE] after the session"));
    });
    env.cloud.fail_downloads.store(true, Ordering::SeqCst);
    let r = env.sync(SyncOptions::default()).await;
    assert_eq!(r.errors.len(), 1, "{r:?}");
    assert!(r.uploaded.is_empty() && r.adopted.is_empty(), "{r:?}");
    assert_eq!(
        env.cloud.uploads.load(Ordering::SeqCst),
        1,
        "the first sync's only"
    );
    env.cloud.fail_downloads.store(false, Ordering::SeqCst);
    let r = env.sync(SyncOptions::default()).await;
    assert!(r.is_clean(), "{r:?}");
    assert_eq!(r.adopted, ["a.sav"]);
}

fn make_read_only(path: &Path) {
    let mut permissions = std::fs::metadata(path).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(path, permissions).unwrap();
}

/// A save the game left read-only is still backed up, then replaced, on Windows too, which refuses
/// to replace a read-only file.
#[tokio::test]
async fn a_read_only_save_is_backed_up_and_replaced() {
    let env = Env::new("read-only");
    env.write("a.sav", "mine");
    env.sync(SyncOptions::default()).await;
    make_read_only(&env.root().join("a.sav"));
    env.put_remote("a.sav", "other machine");
    let r = env.sync(SyncOptions::default()).await;
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(env.read("a.sav").as_deref(), Some("other machine"));
    assert_eq!(env.backups(), vec!["saves/local/a.sav=mine"]);
}

/// A read-only save the person chose to delete (the cloud's side of a deletion) is backed up,
/// then deleted, on Windows too.
#[tokio::test]
async fn a_read_only_save_is_backed_up_and_deleted() {
    let env = Env::new("read-only-deleted");
    env.write("a.sav", "base");
    env.write("b.sav", "keep cloud nonempty");
    env.sync(SyncOptions::default()).await;
    env.write("a.sav", "local edit");
    make_read_only(&env.root().join("a.sav"));
    env.cloud.files.lock().unwrap().remove("saves/a.sav");
    let r = env
        .sync(SyncOptions {
            prefer: Some(Prefer::Remote),
            ..Default::default()
        })
        .await;
    assert_eq!(r.deleted_local, vec!["a.sav"], "{:?}", r.errors);
    assert!(env.read("a.sav").is_none());
    assert_eq!(env.backups(), vec!["saves/local/a.sav=local edit"]);
}

#[tokio::test]
async fn concurrent_edits_are_a_conflict_and_nothing_is_written() {
    let env = Env::new("conflict");
    env.write("a.sav", "base");
    env.sync(SyncOptions::default()).await;
    env.write("a.sav", "local edit");
    env.put_remote("a.sav", "remote edit");
    let r = env.sync(SyncOptions::default()).await;
    assert_eq!(
        r.conflicts,
        vec![("a.sav".to_string(), ConflictKind::BothModified)]
    );
    assert_eq!(env.read("a.sav").as_deref(), Some("local edit"));
    assert_eq!(env.remote("a.sav").as_deref(), Some("remote edit"));
    assert_eq!(env.cloud.uploads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn keeping_remote_version_backs_up_local_one() {
    let env = Env::new("preferremote");
    env.write("a.sav", "base");
    env.sync(SyncOptions::default()).await;
    env.write("a.sav", "local edit");
    env.put_remote("a.sav", "remote edit");
    let r = env
        .sync(SyncOptions {
            prefer: Some(Prefer::Remote),
            ..Default::default()
        })
        .await;
    assert!(r.is_clean());
    assert_eq!(env.read("a.sav").as_deref(), Some("remote edit"));
    assert_eq!(env.backups(), vec!["saves/local/a.sav=local edit"]);
}

#[tokio::test]
async fn keeping_local_version_preserves_remote_copy() {
    let env = Env::new("preferlocal");
    env.write("a.sav", "base");
    env.sync(SyncOptions::default()).await;
    env.write("a.sav", "local edit");
    env.put_remote("a.sav", "remote edit");
    let r = env
        .sync(SyncOptions {
            prefer: Some(Prefer::Local),
            ..Default::default()
        })
        .await;
    assert!(r.is_clean());
    assert_eq!(env.remote("a.sav").as_deref(), Some("local edit"));
    assert_eq!(env.backups(), vec!["saves/remote/a.sav=remote edit"]);
}

/// A save the game damaged (a crash while writing it) is uploaded like any change: the cloud
/// version it replaces is kept in the backups first.
#[tokio::test]
async fn an_upload_keeps_the_cloud_version_it_replaces() {
    let env = Env::new("upload-keeps");
    env.write("a.sav", "good");
    env.sync(SyncOptions::default()).await;
    env.write("a.sav", "");
    let r = env.sync(SyncOptions::default()).await;
    assert!(r.is_clean() && r.uploaded == ["a.sav"]);
    assert_eq!(env.remote("a.sav").as_deref(), Some(""));
    assert_eq!(env.backups(), vec!["saves/remote/a.sav=good"]);
}

/// So is a cloud copy deleted because the save was deleted here.
#[tokio::test]
async fn a_cloud_deletion_keeps_the_copy_it_deletes() {
    let env = Env::new("delete-keeps");
    env.write("a.sav", "1");
    env.write("b.sav", "2");
    env.sync(SyncOptions::default()).await;
    std::fs::remove_file(env.root().join("b.sav")).unwrap();
    let r = env.sync(ALLOW_DELETIONS).await;
    assert!(r.is_clean() && r.deleted_remote == ["b.sav"]);
    assert_eq!(env.remote("b.sav"), None);
    assert_eq!(env.backups(), vec!["saves/remote/b.sav=2"]);
}

#[tokio::test]
async fn missing_or_empty_local_folder_gets_the_cloud_back() {
    // As after uninstalling a game with its prefix and installing it again: the history of the
    // saves remains, the folder is gone.
    let env = Env::new("emptylocal");
    env.write("a.sav", "1");
    env.write("b.sav", "2");
    env.sync(SyncOptions::default()).await;

    std::fs::remove_dir_all(env.root()).unwrap();
    let r = env.sync(ALLOW_DELETIONS).await;
    assert!(r.plan.warnings.contains(&Warning::LocalRootMissing));
    assert!(r.deleted_remote.is_empty());
    assert_eq!(r.downloaded.len(), 2);
    assert_eq!(
        std::fs::read_to_string(env.root().join("a.sav")).unwrap(),
        "1"
    );

    for f in ["a.sav", "b.sav"] {
        std::fs::remove_file(env.root().join(f)).unwrap();
    }
    let r = env.sync(ALLOW_DELETIONS).await;
    assert!(r.plan.warnings.contains(&Warning::LocalEmptyWithHistory));
    assert!(r.deleted_remote.is_empty());
    assert_eq!(r.downloaded.len(), 2);
    assert!(env.remote("a.sav").is_some() && env.remote("b.sav").is_some());
}

#[tokio::test]
async fn single_deletion_needs_explicit_permission() {
    let env = Env::new("deletion");
    env.write("a.sav", "1");
    env.write("b.sav", "2");
    env.sync(SyncOptions::default()).await;
    std::fs::remove_file(env.root().join("b.sav")).unwrap();

    let r = env.sync(SyncOptions::default()).await;
    assert_eq!(r.pending_deletions, vec!["b.sav"]);
    assert!(env.remote("b.sav").is_some());

    let r = env.sync(ALLOW_DELETIONS).await;
    assert_eq!(r.deleted_remote, vec!["b.sav"]);
    assert!(env.remote("b.sav").is_none());
}

#[tokio::test]
async fn empty_cloud_with_history_never_deletes_local_files() {
    let env = Env::new("emptyremote");
    env.write("a.sav", "1");
    env.sync(SyncOptions::default()).await;
    env.cloud.files.lock().unwrap().clear();
    let r = env.sync(ALLOW_DELETIONS).await;
    assert!(r.plan.warnings.contains(&Warning::RemoteEmptyWithHistory));
    assert!(r.deleted_local.is_empty());
    assert_eq!(env.read("a.sav").as_deref(), Some("1"));
}

#[tokio::test]
async fn failed_download_leaves_local_file_and_history_untouched() {
    let env = Env::new("netfail");
    env.write("a.sav", "mine");
    env.sync(SyncOptions::default()).await;
    env.put_remote("a.sav", "newer");
    env.cloud.fail_downloads.store(true, Ordering::SeqCst);
    let r = env.sync(SyncOptions::default()).await;
    assert_eq!(r.errors.len(), 1);
    assert_eq!(env.read("a.sav").as_deref(), Some("mine"));
    env.cloud.fail_downloads.store(false, Ordering::SeqCst);
    let r = env.sync(SyncOptions::default()).await;
    assert_eq!(r.downloaded, vec!["a.sav"]);
}

#[tokio::test]
async fn offline_sync_fails_without_touching_anything() {
    let env = Env::new("offline");
    env.write("a.sav", "1");
    env.cloud.offline.store(true, Ordering::SeqCst);
    let target = SyncTarget {
        db: &env.db,
        dirs: &env.dirs,
        user_id: "u",
        game_id: "g",
        location: "saves",
        root: &env.root(),
        keep: None,
    };
    assert!(
        sync(&env.cloud, &target, SyncOptions::default())
            .await
            .is_err()
    );
    assert_eq!(env.read("a.sav").as_deref(), Some("1"));
}

#[tokio::test]
async fn upload_is_refused_when_cloud_changes_mid_sync() {
    let env = Env::new("race");
    env.write("a.sav", "base");
    env.sync(SyncOptions::default()).await;
    env.write("a.sav", "local edit");
    env.cloud.after_list(env.cloud.list_count() + 1, |files| {
        files.insert("saves/a.sav".into(), stored(b"sneaky remote edit"));
    });
    let r = env.sync(SyncOptions::default()).await;
    assert_eq!(r.refused.len(), 1);
    assert_eq!(env.remote("a.sav").as_deref(), Some("sneaky remote edit"));
    let next = env.sync(SyncOptions::default()).await;
    assert_eq!(next.conflicts.len(), 1);
}

/// Known limit: without conditional uploads, a change landing between the fresh listing
/// and the upload is overwritten. This test pins the behaviour so it is not forgotten.
#[tokio::test]
async fn residual_window_after_fresh_listing_is_not_detected() {
    let env = Env::new("residual");
    env.write("a.sav", "base");
    env.sync(SyncOptions::default()).await;
    env.write("a.sav", "local edit");
    env.cloud.after_list(env.cloud.list_count() + 2, |files| {
        files.insert("saves/a.sav".into(), stored(b"too late"));
    });
    let r = env.sync(SyncOptions::default()).await;
    assert!(r.refused.is_empty());
    assert_eq!(env.remote("a.sav").as_deref(), Some("local edit"));
}

#[tokio::test]
async fn identical_files_without_history_are_adopted() {
    let env = Env::new("adopt");
    env.write("a.sav", "same");
    env.write("b.sav", "local");
    env.put_remote("a.sav", "same");
    env.put_remote("b.sav", "remote");
    let r = env.sync(SyncOptions::default()).await;
    assert_eq!(r.adopted, vec!["a.sav"]);
    assert_eq!(
        r.conflicts,
        vec![("b.sav".to_string(), ConflictKind::Unrelated)]
    );
    assert_eq!(env.cloud.uploads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn another_account_does_not_inherit_history() {
    let env = Env::new("accounts");
    env.write("a.sav", "1");
    env.sync(SyncOptions::default()).await;
    env.write("a.sav", "2");
    env.put_remote("a.sav", "other account data");
    let r = env
        .sync_as("someone-else", &env.root(), SyncOptions::default())
        .await;
    assert_eq!(
        r.conflicts,
        vec![("a.sav".to_string(), ConflictKind::Unrelated)]
    );
    assert_eq!(env.read("a.sav").as_deref(), Some("2"));
}

#[tokio::test]
async fn changed_save_folder_does_not_reuse_history() {
    let env = Env::new("rootchange");
    env.write("a.sav", "old prefix");
    env.sync(SyncOptions::default()).await;
    let other = env.tmp.join("other-prefix");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("a.sav"), "new prefix").unwrap();
    let r = env.sync_as("u", &other, ALLOW_DELETIONS).await;
    assert!(r.plan.warnings.contains(&Warning::RootChanged));
    assert_eq!(r.conflicts.len(), 1);
    assert_eq!(env.remote("a.sav").as_deref(), Some("old prefix"));
}

#[tokio::test]
async fn case_differences_match_the_same_file() {
    let env = Env::new("case");
    env.write("Slot1.SAV", "1");
    env.put_remote("slot1.sav", "1");
    let r = env.sync(SyncOptions::default()).await;
    assert_eq!(r.adopted.len(), 1);
    assert!(r.is_clean());
}

#[tokio::test]
async fn ignored_marker_entries_are_not_downloaded() {
    let env = Env::new("marker");
    std::fs::create_dir_all(env.root()).unwrap();
    env.cloud
        .files
        .lock()
        .unwrap()
        .insert("saves/ghost.sav".into(), stored(b"x"));
    let listing = env.cloud.files.lock().unwrap().len();
    assert_eq!(listing, 1);
    let r = super::sync::sync(
        &MarkerCloud(&env.cloud),
        &SyncTarget {
            db: &env.db,
            dirs: &env.dirs,
            user_id: "u",
            game_id: "g",
            location: "saves",
            root: &env.root(),
            keep: None,
        },
        SyncOptions::default(),
    )
    .await
    .unwrap();
    assert!(r.plan.files.is_empty());
}

#[tokio::test]
async fn remote_paths_cannot_escape_the_save_folder() {
    let env = Env::new("escape");
    std::fs::create_dir_all(env.root()).unwrap();
    env.put_remote("../../evil.sh", "x");
    env.put_remote("b.sav", "b");
    let r = env.sync(SyncOptions::default()).await;
    assert!(
        !env.tmp.join("evil.sh").exists() && !env.tmp.parent().unwrap().join("evil.sh").exists()
    );
    // Left out and reported, without blocking the launch or the other saves.
    assert!(r.is_clean(), "{:?}", r.errors);
    assert_eq!(r.skipped_remote, ["../../evil.sh"]);
    assert_eq!(r.downloaded, ["b.sav"]);
}

/// Windows writes paths with backslashes, which saves are resolved with: a `..` written that way
/// is left out like any other, rather than refused later with the whole sync.
#[tokio::test]
async fn remote_paths_with_backslashes_cannot_escape_the_save_folder() {
    let env = Env::new("escape-backslash");
    std::fs::create_dir_all(env.root()).unwrap();
    env.put_remote("a\\..\\..\\evil.sh", "x");
    env.put_remote("b.sav", "b");
    let r = env.sync(SyncOptions::default()).await;
    assert!(r.is_clean(), "{:?}", r.errors);
    assert_eq!(r.skipped_remote, ["a\\..\\..\\evil.sh"]);
    assert_eq!(r.downloaded, ["b.sav"]);
}

/// A save in a folder, named with a backslash as Windows clients upload it, is the file the scan
/// finds under `/`: once downloaded, the next syncs have nothing to do, and the cloud keeps one
/// object under its own name.
#[tokio::test]
async fn a_cloud_save_named_with_backslashes_is_in_sync_once_downloaded() {
    let env = Env::new("backslash-folder");
    std::fs::create_dir_all(env.root()).unwrap();
    env.put_remote("Dir\\slot.sav", "slot");
    let r = env.sync(SyncOptions::default()).await;
    assert!(r.is_clean(), "{:?}", r.errors);
    assert_eq!(r.downloaded, ["Dir/slot.sav"]);
    assert_eq!(env.read("Dir/slot.sav").as_deref(), Some("slot"));
    for opts in [SyncOptions::default(), ALLOW_DELETIONS] {
        let r = env.sync(opts).await;
        assert!(r.is_clean(), "{:?}", r.errors);
        assert!(r.uploaded.is_empty(), "{:?}", r.uploaded);
        assert!(r.pending_deletions.is_empty(), "{:?}", r.pending_deletions);
        assert!(r.deleted_local.is_empty() && r.deleted_remote.is_empty());
    }
    assert_eq!(env.remote("Dir\\slot.sav").as_deref(), Some("slot"));
    assert_eq!(env.remote("Dir/slot.sav"), None, "not uploaded again");

    // Changed by the game, it replaces the object of that name.
    env.write("Dir/slot.sav", "played");
    let r = env.sync(SyncOptions::default()).await;
    assert!(r.is_clean(), "{:?}", r.errors);
    assert_eq!(r.uploaded, ["Dir/slot.sav"]);
    assert_eq!(env.remote("Dir\\slot.sav").as_deref(), Some("played"));
    assert_eq!(env.remote("Dir/slot.sav"), None);
}

/// `Save.dat` and `save.dat` in the cloud are one file on Windows: that pair is left out, on both
/// sides, and the location's other saves still sync.
#[tokio::test]
async fn case_duplicates_in_the_cloud_skip_only_that_pair() {
    let env = Env::new("case-pair");
    env.put_remote("Save.dat", "upper");
    env.put_remote("save.dat", "lower");
    env.put_remote("b.sav", "b");
    env.write("save.dat", "local");
    let r = env.sync(SyncOptions::default()).await;
    assert!(r.is_clean(), "{:?}", r.errors);
    let mut skipped = r.skipped_remote.clone();
    skipped.sort();
    assert_eq!(skipped, ["Save.dat", "save.dat"]);
    assert_eq!(r.downloaded, ["b.sav"]);
    assert!(r.uploaded.is_empty());
    assert_eq!(env.read("save.dat").as_deref(), Some("local"));
    assert_eq!(env.remote("save.dat").as_deref(), Some("lower"));
    assert_eq!(env.remote("Save.dat").as_deref(), Some("upper"));
}

/// A folder of the saves that is a link out of them (a junction on Windows) is not followed.
#[tokio::test]
async fn a_download_cannot_follow_a_directory_symlink_outside_saves() {
    let env = Env::new("symlink-download");
    let outside = env.tmp.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(env.root()).unwrap();
    std::fs::write(outside.join("a.sav"), "keep me").unwrap();
    crate::platform::link_folder(&outside, &env.root().join("linked"));
    env.put_remote("linked/a.sav", "remote");
    let r = env.sync(SyncOptions::default()).await;
    assert!(!r.is_clean());
    assert!(r.downloaded.is_empty());
    assert_eq!(
        std::fs::read_to_string(outside.join("a.sav")).unwrap(),
        "keep me"
    );
}

#[tokio::test]
async fn a_download_refuses_a_local_change_after_the_scan() {
    let env = Env::new("local-download-race");
    env.write("a.sav", "base");
    env.sync(SyncOptions::default()).await;
    env.put_remote("a.sav", "remote");
    let path = env.root().join("a.sav");
    env.cloud.after_list(env.cloud.list_count() + 1, move |_| {
        std::fs::write(path, "new local save").unwrap();
    });
    let r = env.sync(SyncOptions::default()).await;
    assert!(!r.is_clean());
    assert!(r.downloaded.is_empty());
    assert_eq!(env.read("a.sav").as_deref(), Some("new local save"));
    assert_eq!(env.sync(SyncOptions::default()).await.conflicts.len(), 1);
}

/// A game writes its save folder: a pipe left where a save goes would make reading it wait forever
/// for a writer, holding the game's lock.
#[cfg(unix)]
#[test]
fn a_pipe_in_place_of_a_save_is_never_waited_on() {
    use std::os::unix::fs::OpenOptionsExt;
    let (path_tx, path_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    // On a thread of its own: a sync stuck on the pipe would hold the test's runtime too.
    std::thread::spawn(move || {
        let env = Env::new("pipe-save");
        env.write("b.sav", "keeps the folder in use");
        env.put_remote("a.sav", "remote");
        let pipe = env.root().join("a.sav");
        nix::unistd::mkfifo(&pipe, nix::sys::stat::Mode::S_IRWXU).unwrap();
        path_tx.send(pipe).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let r = runtime.block_on(env.sync(SyncOptions::default()));
        let _ = done_tx.send(!r.is_clean() && r.downloaded.is_empty());
    });
    let pipe = path_rx.recv().unwrap();
    let refused = done_rx.recv_timeout(std::time::Duration::from_secs(5));
    // Lets a reader stuck on the pipe go, so the test ends either way.
    let _ = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(nix::fcntl::OFlag::O_NONBLOCK.bits())
        .open(&pipe);
    assert_eq!(refused, Ok(true), "the sync waited on the pipe, or used it");
}

#[tokio::test]
async fn cloud_deletion_refuses_a_local_file_recreated_after_the_scan() {
    let env = Env::new("recreated-save");
    env.write("a.sav", "base");
    env.write("b.sav", "keep root nonempty");
    env.sync(SyncOptions::default()).await;
    std::fs::remove_file(env.root().join("a.sav")).unwrap();
    let path = env.root().join("a.sav");
    env.cloud.after_list(env.cloud.list_count() + 1, move |_| {
        std::fs::write(path, "recreated").unwrap();
    });
    let r = env.sync(ALLOW_DELETIONS).await;
    assert!(!r.is_clean() && r.deleted_remote.is_empty());
    assert_eq!(env.remote("a.sav").as_deref(), Some("base"));
}

#[tokio::test]
async fn consecutive_syncs_preserve_each_previous_version() {
    let env = Env::new("backup-versions");
    env.write("a.sav", "first");
    env.sync(SyncOptions::default()).await;
    env.put_remote("a.sav", "second");
    let first = env.sync(SyncOptions::default()).await;
    env.put_remote("a.sav", "third");
    let second = env.sync(SyncOptions::default()).await;
    assert_ne!(first.backup_dir, second.backup_dir);
    assert_eq!(
        env.backups(),
        vec!["saves/local/a.sav=first", "saves/local/a.sav=second"]
    );
}

#[tokio::test]
async fn keeping_the_cloud_side_of_a_cloud_deletion_backs_up_then_deletes() {
    // The interface's "Keep the cloud version" never sets allow_deletions: the choice itself
    // must resolve the conflict, or the game stays blocked.
    let env = Env::new("prefer-remote-deletion");
    env.write("a.sav", "base");
    env.write("b.sav", "keep cloud nonempty");
    env.sync(SyncOptions::default()).await;
    env.write("a.sav", "local edit");
    env.cloud.files.lock().unwrap().remove("saves/a.sav");
    assert_eq!(env.sync(SyncOptions::default()).await.conflicts.len(), 1);
    let r = env
        .sync(SyncOptions {
            prefer: Some(Prefer::Remote),
            ..Default::default()
        })
        .await;
    assert_eq!(r.deleted_local, vec!["a.sav"]);
    assert!(env.read("a.sav").is_none());
    assert_eq!(env.backups(), vec!["saves/local/a.sav=local edit"]);
    assert!(env.sync(SyncOptions::default()).await.is_clean());
}

#[tokio::test]
async fn concurrent_sync_of_the_same_game_is_refused() {
    let env = Env::new("lock");
    let _held = crate::lock::try_acquire(&env.dirs.locks().join("cloud-u-g.lock"))
        .unwrap()
        .unwrap();
    let target = SyncTarget {
        db: &env.db,
        dirs: &env.dirs,
        user_id: "u",
        game_id: "g",
        location: "saves",
        root: &env.root(),
        keep: None,
    };
    assert!(matches!(
        sync(&env.cloud, &target, SyncOptions::default()).await,
        Err(crate::Error::Refused(_))
    ));
}

/// The mirror of keeping the cloud's side of a cloud deletion: keeping the local side of a local
/// deletion is the permission to delete the cloud copy, which is kept first.
#[tokio::test]
async fn keeping_the_local_side_of_a_local_deletion_deletes_the_cloud_copy() {
    let env = Env::new("keep-local-deletion");
    env.write("a.sav", "base");
    env.write("b.sav", "other");
    env.sync(SyncOptions::default()).await;
    std::fs::remove_file(env.root().join("a.sav")).unwrap();
    env.put_remote("a.sav", "remote edit");
    let r = env.sync(SyncOptions::default()).await;
    assert_eq!(
        r.conflicts,
        vec![(
            "a.sav".to_string(),
            ConflictKind::LocalDeletedRemoteModified
        )]
    );
    let r = env
        .sync(SyncOptions {
            prefer: Some(Prefer::Local),
            ..Default::default()
        })
        .await;
    assert_eq!(r.deleted_remote, vec!["a.sav"]);
    assert!(env.remote("a.sav").is_none());
    assert_eq!(env.backups(), vec!["saves/remote/a.sav=remote edit"]);
    assert!(env.sync(SyncOptions::default()).await.is_clean());
}

/// Two accounts own the game and share its save folder. When the first signs back in, its history
/// no longer describes the folder: the other account's save is not uploaded over its own.
#[tokio::test]
async fn history_is_not_trusted_after_another_account_synced_the_folder() {
    let env = Env::new("two-accounts");
    let cloud_b = MemoryCloud::default();
    cloud_b.put("saves/a.sav", b"B1");
    let root = env.root();
    let target = |user_id| SyncTarget {
        db: &env.db,
        dirs: &env.dirs,
        user_id,
        game_id: "g",
        location: "saves",
        root: &root,
        keep: None,
    };
    env.write("a.sav", "A1");
    sync(&env.cloud, &target("a"), SyncOptions::default())
        .await
        .unwrap();
    let keep_remote = SyncOptions {
        prefer: Some(Prefer::Remote),
        ..Default::default()
    };
    sync(&cloud_b, &target("b"), keep_remote).await.unwrap();
    assert_eq!(env.read("a.sav").as_deref(), Some("B1"));
    env.write("a.sav", "B2");
    sync(&cloud_b, &target("b"), SyncOptions::default())
        .await
        .unwrap();

    let r = sync(&env.cloud, &target("a"), SyncOptions::default())
        .await
        .unwrap();
    assert_eq!(
        r.conflicts,
        vec![("a.sav".to_string(), ConflictKind::Unrelated)]
    );
    assert_eq!(env.remote("a.sav").as_deref(), Some("A1"));
}

/// The save folder was deleted outside the launcher (a broken prefix made again), the game
/// started offline, and saved a new game where the progress was: at the next sync the folder is
/// not empty, so only its identity tells it is another folder. The new game is not uploaded over
/// the progress; the file becomes a conflict. On Linux the new folder is given the old one's
/// device and inode, as ext4 does at times: its creation time still tells them apart, so the test
/// needs a temporary folder on a filesystem that keeps creation times. Windows' are not used: there
/// the folder's index alone tells it, which NTFS changes for a folder made again.
#[tokio::test]
async fn a_save_folder_made_again_does_not_reuse_its_history() {
    let env = Env::new("made-again");
    env.write("a.sav", "progress");
    env.write("b.sav", "progress too");
    env.sync(SyncOptions::default()).await;
    assert_eq!(env.remote("a.sav").as_deref(), Some("progress"));

    std::fs::remove_dir_all(env.root()).unwrap();
    // The clock that dates a new folder moves by ticks of up to 10 ms.
    std::thread::sleep(std::time::Duration::from_millis(20));
    env.write("a.sav", "new game");
    #[cfg(unix)]
    env.reuse_inode();
    let r = env.sync(SyncOptions::default()).await;
    assert_eq!(
        r.conflicts,
        vec![("a.sav".to_string(), ConflictKind::Unrelated)]
    );
    assert!(r.uploaded.is_empty());
    assert_eq!(env.remote("a.sav").as_deref(), Some("progress"));
    assert_eq!(env.remote("b.sav").as_deref(), Some("progress too"));
    assert_eq!(
        env.read("b.sav").as_deref(),
        Some("progress too"),
        "what the folder lacks comes back from the cloud"
    );

    // The same folder synced again: its history is trusted as before.
    let r = env
        .sync(SyncOptions {
            prefer: Some(Prefer::Remote),
            ..Default::default()
        })
        .await;
    assert!(r.conflicts.is_empty());
    env.write("a.sav", "progress, later");
    let r = env.sync(SyncOptions::default()).await;
    assert_eq!(r.uploaded, ["a.sav"]);
}

/// Slatty 0.2 recorded a folder's device and inode alone: the same folder is still trusted after
/// the update, its change uploaded rather than a conflict, and its creation time recorded from then.
#[tokio::test]
async fn a_save_folder_recorded_without_its_creation_time_is_still_trusted() {
    let env = Env::new("identity-0.2");
    env.write("a.sav", "progress");
    env.sync(SyncOptions::default()).await;
    let identity = || -> String {
        env.db
            .conn()
            .query_row("SELECT identity FROM sync_roots", [], |r| r.get(0))
            .unwrap()
    };
    let now = identity();
    let inode = now.splitn(3, ':').take(2).collect::<Vec<_>>().join(":");
    env.db
        .conn()
        .execute("UPDATE sync_roots SET identity = ?1", [&inode])
        .unwrap();

    env.write("a.sav", "progress, later");
    let r = env.sync(SyncOptions::default()).await;
    assert!(r.conflicts.is_empty());
    assert_eq!(r.uploaded, ["a.sav"]);
    assert_eq!(identity(), now);
}

/// A cloud whose first listing waits until `gate` is opened.
struct SlowCloud<'a> {
    inner: &'a MemoryCloud,
    gate: tokio::sync::Notify,
    first: std::sync::atomic::AtomicBool,
}

impl super::transport::CloudTransport for SlowCloud<'_> {
    async fn list(&self) -> crate::Result<Vec<super::transport::RemoteEntry>> {
        if self.first.swap(false, Ordering::SeqCst) {
            self.gate.notified().await;
        }
        self.inner.list().await
    }
    async fn download(&self, name: &str) -> crate::Result<Vec<u8>> {
        self.inner.download(name).await
    }
    async fn upload(
        &self,
        name: &str,
        data: &[u8],
        m: chrono::DateTime<chrono::Utc>,
    ) -> crate::Result<()> {
        self.inner.upload(name, data, m).await
    }
    async fn delete(&self, name: &str) -> crate::Result<()> {
        self.inner.delete(name).await
    }
}

/// A Check, which the game page starts by itself, waiting on a slow network must not refuse the
/// sync of a launch.
#[tokio::test]
async fn a_check_in_progress_does_not_refuse_a_sync() {
    let env = Env::new("check-lock");
    env.write("a.sav", "A");
    let cloud = SlowCloud {
        inner: &env.cloud,
        gate: tokio::sync::Notify::new(),
        first: true.into(),
    };
    let root = env.root();
    let target = SyncTarget {
        db: &env.db,
        dirs: &env.dirs,
        user_id: "u",
        game_id: "g",
        location: "saves",
        root: &root,
        keep: None,
    };
    let check = sync(
        &cloud,
        &target,
        SyncOptions {
            dry_run: true,
            ..Default::default()
        },
    );
    let launch = async {
        let r = sync(&cloud, &target, SyncOptions::default()).await;
        cloud.gate.notify_one();
        r
    };
    let (check, launch) = tokio::join!(check, launch);
    assert!(check.is_ok());
    assert_eq!(launch.unwrap().uploaded, vec!["a.sav"]);
}

/// A cloud whose `fail`-th listing (1-based) fails, as when the connection drops.
struct FlakyCloud<'a> {
    inner: &'a MemoryCloud,
    fail: usize,
    lists: std::sync::atomic::AtomicUsize,
}

impl super::transport::CloudTransport for FlakyCloud<'_> {
    async fn list(&self) -> crate::Result<Vec<super::transport::RemoteEntry>> {
        if self.lists.fetch_add(1, Ordering::SeqCst) + 1 == self.fail {
            return Err(crate::Error::Http {
                context: "flaky cloud",
                status: 503,
            });
        }
        self.inner.list().await
    }
    async fn download(&self, name: &str) -> crate::Result<Vec<u8>> {
        self.inner.download(name).await
    }
    async fn upload(
        &self,
        name: &str,
        data: &[u8],
        m: chrono::DateTime<chrono::Utc>,
    ) -> crate::Result<()> {
        self.inner.upload(name, data, m).await
    }
    async fn delete(&self, name: &str) -> crate::Result<()> {
        self.inner.delete(name).await
    }
}

/// The listing that confirms an upload fails: the sync still reports what it did, and the next
/// one finds the same content on both sides, which is no conflict.
#[tokio::test]
async fn an_unconfirmed_upload_is_not_a_conflict_next_time() {
    let env = Env::new("unconfirmed");
    env.write("a.sav", "1");
    env.sync(SyncOptions::default()).await;
    env.write("a.sav", "2");
    let flaky = FlakyCloud {
        inner: &env.cloud,
        fail: 3,
        lists: 0.into(),
    };
    let root = env.root();
    let target = SyncTarget {
        db: &env.db,
        dirs: &env.dirs,
        user_id: "u",
        game_id: "g",
        location: "saves",
        root: &root,
        keep: None,
    };
    let r = sync(&flaky, &target, SyncOptions::default()).await.unwrap();
    assert_eq!(r.errors.len(), 1, "{:?}", r.errors);
    assert!(r.backup_dir.is_some(), "the cloud copy it replaced is kept");
    assert_eq!(env.remote("a.sav").as_deref(), Some("2"));

    let next = env.sync(SyncOptions::default()).await;
    assert!(next.is_clean(), "{:?}", next.conflicts);
    assert_eq!(next.adopted, vec!["a.sav"]);
    assert!(env.sync(SyncOptions::default()).await.plan.is_noop());
}

/// Two machines that changed a file the same way.
#[tokio::test]
async fn the_same_change_on_both_sides_is_no_conflict() {
    let env = Env::new("same-change");
    env.write("a.sav", "1");
    env.sync(SyncOptions::default()).await;
    env.write("a.sav", "2");
    env.put_remote("a.sav", "2");
    let r = env.sync(SyncOptions::default()).await;
    assert!(r.is_clean(), "{:?}", r.conflicts);
    assert_eq!(r.adopted, vec!["a.sav"]);
    env.write("a.sav", "3");
    env.put_remote("a.sav", "4");
    let r = env.sync(SyncOptions::default()).await;
    assert_eq!(
        r.conflicts,
        vec![("a.sav".to_string(), ConflictKind::BothModified)]
    );
}

/// A process started by another thread holds a copy of every open file until it runs its program,
/// the lock just released by the last sync included: a lock held for an instant is waited for.
#[tokio::test]
async fn a_lock_held_for_an_instant_does_not_refuse_a_sync() {
    let env = Env::new("lock-instant");
    env.write("a.sav", "A");
    let held = crate::lock::try_acquire(&env.dirs.locks().join("cloud-u-g.lock"))
        .unwrap()
        .unwrap();
    let release = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        drop(held);
    });
    let r = env.sync(SyncOptions::default()).await;
    assert_eq!(r.uploaded, vec!["a.sav"]);
    release.await.unwrap();
}

struct MarkerCloud<'a>(&'a MemoryCloud);

impl super::transport::CloudTransport for MarkerCloud<'_> {
    async fn list(&self) -> crate::Result<Vec<super::transport::RemoteEntry>> {
        let mut entries = self.0.list().await?;
        for e in &mut entries {
            e.hash = IGNORED_REMOTE_HASH.into();
        }
        Ok(entries)
    }
    async fn download(&self, name: &str) -> crate::Result<Vec<u8>> {
        self.0.download(name).await
    }
    async fn upload(
        &self,
        name: &str,
        data: &[u8],
        m: chrono::DateTime<chrono::Utc>,
    ) -> crate::Result<()> {
        self.0.upload(name, data, m).await
    }
    async fn delete(&self, name: &str) -> crate::Result<()> {
        self.0.delete(name).await
    }
}

#[tokio::test]
async fn inspection_is_read_only_and_flags_compressed_downloads() {
    let env = Env::new("inspect");
    env.write("same.sav", "x");
    env.write("diff.sav", "local");
    env.put_remote("same.sav", "x");
    env.cloud.put("saves/diff.sav", b"\x1f\x8bstill gzip");
    let copies = env.tmp.join("copies");
    env.write("left.log", "not a save");
    env.put_remote("left.log", "not a save either");
    // Epic's include/exclude list: what the sync leaves alone is not compared.
    let keep = |rel: &str| !rel.ends_with(".log");
    let files =
        super::inspect::compare(&env.cloud, "saves", &env.root(), &copies, None, Some(&keep))
            .await
            .unwrap();
    assert!(files.iter().all(|f| f.path != "left.log"));
    assert!(!copies.join("left.log").exists());
    let same = files.iter().find(|f| f.path == "same.sav").unwrap();
    let diff = files.iter().find(|f| f.path == "diff.sav").unwrap();
    assert!(same.identical() && !diff.identical());
    assert!(diff.remote.as_ref().unwrap().gzip_magic);
    assert_eq!(env.read("diff.sav").as_deref(), Some("local"));
    assert!(copies.join("diff.sav").exists());
    assert!(env.cloud.uploads.load(Ordering::SeqCst) == 0);
}

#[tokio::test]
async fn nothing_is_written_into_a_prefix_proton_has_not_created_yet() {
    use crate::auth::Tokens;
    use crate::install::{Install, Platform};
    use crate::runner::Runner;
    use crate::secret::Secret;

    let root = std::env::temp_dir().join(format!("slatty-cloud-noprefix-{}", std::process::id()));
    let dirs = Dirs::under(&root.join("app"));
    let db = Db::in_memory().unwrap();
    let install = Install {
        game_id: "1".into(),
        title: "[FAKE] Game".into(),
        platform: Platform::Windows,
        path: root.join("game"),
        client_id: Some("c".into()),
        runner: Runner::Umu {
            proton: "/p".into(),
            prefix: root.join("pfx"),
        },
        umu_id: None,
        isolated: false,
    };
    let tokens = Tokens {
        user_id: "u".into(),
        access_token: Secret::new("[FAKE]"),
        refresh_token: Secret::new("[FAKE]"),
        expires_at: i64::MAX,
    };
    let http = crate::http::client().unwrap();
    let result =
        super::sync_game(&db, &dirs, &http, &tokens, &install, SyncOptions::default()).await;
    assert!(matches!(result, Err(crate::Error::Refused(_))));
    assert!(
        !root.exists(),
        "the prefix stays untouched for Proton to create"
    );
}

#[tokio::test]
async fn saves_are_not_synced_while_the_game_is_in_use() {
    use crate::auth::Tokens;
    use crate::install::{Install, Platform};
    use crate::runner::Runner;
    use crate::secret::Secret;

    let root = std::env::temp_dir().join(format!("slatty-cloud-busy-{}", std::process::id()));
    let dirs = Dirs::under(&root.join("app"));
    let db = Db::in_memory().unwrap();
    std::fs::create_dir_all(root.join("pfx/drive_c/users")).unwrap();
    let install = Install {
        game_id: "1".into(),
        title: "[FAKE] Game".into(),
        platform: Platform::Windows,
        path: root.join("game"),
        client_id: Some("c".into()),
        runner: Runner::Umu {
            proton: "/p".into(),
            prefix: root.join("pfx"),
        },
        umu_id: None,
        isolated: false,
    };
    let tokens = Tokens {
        user_id: "u".into(),
        access_token: Secret::new("[FAKE]"),
        refresh_token: Secret::new("[FAKE]"),
        expires_at: i64::MAX,
    };
    let http = crate::http::client().unwrap();
    let playing = crate::lock::game(&dirs, "1").unwrap();
    let result =
        super::sync_game(&db, &dirs, &http, &tokens, &install, SyncOptions::default()).await;
    assert!(matches!(result, Err(crate::Error::Refused(_))));
    drop(playing);
    std::fs::remove_dir_all(&root).unwrap();
}
