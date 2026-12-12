//! Where Slatty keeps its secrets: the GOG and Epic sessions and the API keys the person pastes.
//! They go to the system keyring, unless the person chose files of their own for a session whose
//! keyring cannot be unlocked, as the Steam Deck's Game Mode
//! ([ADR-0040](../../../docs/adr/0040-secrets-in-files-when-chosen.md)): one file per secret in
//! `<data>/secrets`, the folder and each file readable by their owner only. The folder's existence
//! is that choice, so every process (the window, the command line, a game's supervisor) makes the
//! same one.

use std::path::{Path, PathBuf};

use crate::auth::Tokens;
use crate::error::{Error, Result};
use crate::paths::Dirs;
use crate::secret::Secret;

const SERVICE: &str = "slatty";

/// The API keys Slatty keeps, moved with the sessions.
const KEYS: [&str; 2] = [crate::steamgriddb::KEY, crate::steam::web::KEY];

/// The folder that holds the secrets once they are kept in files.
pub fn folder(dirs: &Dirs) -> PathBuf {
    dirs.data.join("secrets")
}

/// Whether the secrets are kept in files rather than in the keyring.
pub fn in_files(dirs: &Dirs) -> bool {
    folder(dirs).is_dir()
}

/// A place secrets are kept, under the names of the keyring's entries (`gog:<user id>`,
/// `epic:<account id>`, `key:<name>`).
trait Vault {
    fn get(&self, name: &str) -> Result<Option<String>>;
    fn set(&self, name: &str, value: &str) -> Result<()>;
    fn delete(&self, name: &str) -> Result<()>;
}

struct Keyring;

impl Vault for Keyring {
    fn get(&self, name: &str) -> Result<Option<String>> {
        match entry(name)?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(describe(e)),
        }
    }

    fn set(&self, name: &str, value: &str) -> Result<()> {
        entry(name)?.set_password(value).map_err(describe)
    }

    fn delete(&self, name: &str) -> Result<()> {
        match entry(name)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(describe(e)),
        }
    }
}

fn entry(name: &str) -> Result<keyring::Entry> {
    keyring::Entry::new(SERVICE, name).map_err(describe)
}

fn describe(e: keyring::Error) -> Error {
    let msg = match e {
        keyring::Error::BadEncoding(_) | keyring::Error::BadDataFormat(..) => {
            "stored credential is unreadable".to_string()
        }
        other => other.to_string(),
    };
    Error::Keyring(msg)
}

/// One file per secret in a folder, named after its entry with `-` for `:`.
struct Files(PathBuf);

impl Files {
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name.replace(':', "-"))
    }
}

impl Vault for Files {
    fn get(&self, name: &str) -> Result<Option<String>> {
        let path = self.path(name);
        match std::fs::read_to_string(&path) {
            Ok(value) => Ok(Some(value)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::io(format!("read {}", path.display()), e)),
        }
    }

    fn set(&self, name: &str, value: &str) -> Result<()> {
        crate::fsutil::write_private(&self.path(name), value.as_bytes())
    }

    fn delete(&self, name: &str) -> Result<()> {
        let path = self.path(name);
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(Error::io(format!("delete {}", path.display()), e))
            }
            _ => Ok(()),
        }
    }
}

/// Where secrets are kept now.
fn vault(dirs: &Dirs) -> Box<dyn Vault> {
    let dir = folder(dirs);
    if dir.is_dir() {
        Box::new(Files(dir))
    } else {
        Box::new(Keyring)
    }
}

/// The entries of a GOG and of an Epic session. Their ids name files.
fn gog_entry(user_id: &str) -> Result<String> {
    crate::paths::check_user_id(user_id)?;
    Ok(format!("gog:{user_id}"))
}

fn epic_entry(account_id: &str) -> Result<String> {
    crate::epic::auth::check_account_id(account_id)?;
    Ok(format!("epic:{account_id}"))
}

fn key_entry(name: &str) -> String {
    format!("key:{name}")
}

fn save_json(dirs: &Dirs, name: &str, value: &impl serde::Serialize) -> Result<()> {
    let json = serde_json::to_string(value).map_err(|e| Error::Keyring(e.to_string()))?;
    vault(dirs).set(name, &json)
}

fn load_json<T: serde::de::DeserializeOwned>(dirs: &Dirs, name: &str) -> Result<Option<T>> {
    let Some(json) = vault(dirs).get(name)? else {
        return Ok(None);
    };
    serde_json::from_str(&json)
        .map(Some)
        .map_err(|_| Error::Keyring("stored credential is unreadable".into()))
}

pub fn save(dirs: &Dirs, tokens: &Tokens) -> Result<()> {
    save_json(dirs, &gog_entry(&tokens.user_id)?, tokens)
}

pub fn load(dirs: &Dirs, user_id: &str) -> Result<Option<Tokens>> {
    load_json(dirs, &gog_entry(user_id)?)
}

pub fn delete(dirs: &Dirs, user_id: &str) -> Result<()> {
    vault(dirs).delete(&gog_entry(user_id)?)
}

/// The Epic Games account's tokens, under its account id.
pub fn save_epic(dirs: &Dirs, tokens: &crate::epic::auth::Tokens) -> Result<()> {
    save_json(dirs, &epic_entry(&tokens.account_id)?, tokens)
}

pub fn load_epic(dirs: &Dirs, account_id: &str) -> Result<Option<crate::epic::auth::Tokens>> {
    load_json(dirs, &epic_entry(account_id)?)
}

pub fn delete_epic(dirs: &Dirs, account_id: &str) -> Result<()> {
    vault(dirs).delete(&epic_entry(account_id)?)
}

/// Another secret of Slatty's, kept under its own name (an API key).
pub fn save_key(dirs: &Dirs, name: &str, key: &Secret) -> Result<()> {
    vault(dirs).set(&key_entry(name), key.expose())
}

pub fn load_key(dirs: &Dirs, name: &str) -> Result<Option<Secret>> {
    Ok(vault(dirs).get(&key_entry(name))?.map(Secret::new))
}

pub fn delete_key(dirs: &Dirs, name: &str) -> Result<()> {
    vault(dirs).delete(&key_entry(name))
}

/// Moves the GOG sessions of `gog_users`, the Epic session of `epic_account` and the API keys to
/// files of their own (`to_files`), or back to the keyring. Nothing changes when one cannot be
/// read or written: a keyring that cannot ask for its password (Game Mode) refuses both ways. The
/// caller keeps sessions from being refreshed meanwhile (`account::keep_secrets_in_files`).
pub fn move_secrets(
    dirs: &Dirs,
    gog_users: &[String],
    epic_account: Option<&str>,
    to_files: bool,
) -> Result<()> {
    let mut names = gog_users
        .iter()
        .map(|id| gog_entry(id))
        .collect::<Result<Vec<_>>>()?;
    if let Some(id) = epic_account {
        names.push(epic_entry(id)?);
    }
    names.extend(KEYS.map(key_entry));
    move_between(&Keyring, &folder(dirs), &names, to_files)
}

fn move_between(keyring: &dyn Vault, dir: &Path, names: &[String], to_files: bool) -> Result<()> {
    if dir.is_dir() == to_files {
        return Ok(());
    }
    if to_files {
        let secrets = read_all(keyring, names)?;
        // Written in a staging folder, then renamed: the files are used all at once, complete.
        let staging = crate::fsutil::temp_sibling(dir);
        let written = create_private_dir(&staging).and_then(|()| {
            let files = Files(staging.clone());
            secrets
                .iter()
                .try_for_each(|(name, value)| files.set(name, value))
        });
        let switched = written.and_then(|()| {
            std::fs::rename(&staging, dir)
                .map_err(|e| Error::io(format!("rename {}", staging.display()), e))
        });
        if let Err(e) = switched {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
        // The files are used from now on; a copy left in the keyring is only stale.
        for (name, _) in &secrets {
            if let Err(e) = keyring.delete(name) {
                tracing::warn!("could not delete {name} from the keyring: {e}");
            }
        }
    } else {
        let secrets = read_all(&Files(dir.to_path_buf()), names)?;
        for (name, value) in &secrets {
            keyring.set(name, value)?;
        }
        // Renamed first, so that the keyring is used from now on even if deleting stops halfway.
        let old = crate::fsutil::temp_sibling(dir);
        std::fs::rename(dir, &old)
            .map_err(|e| Error::io(format!("rename {}", dir.display()), e))?;
        std::fs::remove_dir_all(&old)
            .map_err(|e| Error::io(format!("delete {}", old.display()), e))?;
    }
    Ok(())
}

/// The secrets among `names` that `vault` holds.
fn read_all(vault: &dyn Vault, names: &[String]) -> Result<Vec<(String, String)>> {
    let mut found = Vec::new();
    for name in names {
        if let Some(value) = vault.get(name)? {
            found.push((name.clone(), value));
        }
    }
    Ok(found)
}

fn create_private_dir(dir: &Path) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(|e| Error::io(format!("create {}", dir.display()), e))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::*;

    /// The keyring finds a sign-in and the keys by this name, given in SECURITY.md and the user
    /// guide: changing it makes everyone sign in and enter their keys again.
    #[test]
    fn secrets_are_kept_under_the_programs_name() {
        assert_eq!(super::SERVICE, "slatty");
    }

    /// A keyring in memory; `locked`, it refuses everything, as one whose password cannot be
    /// asked for.
    #[derive(Default)]
    struct FakeKeyring {
        entries: Mutex<HashMap<String, String>>,
        locked: bool,
    }

    impl FakeKeyring {
        fn check(&self) -> Result<()> {
            if self.locked {
                return Err(Error::Keyring("[FAKE] locked".into()));
            }
            Ok(())
        }
    }

    impl Vault for FakeKeyring {
        fn get(&self, name: &str) -> Result<Option<String>> {
            self.check()?;
            Ok(self.entries.lock().unwrap().get(name).cloned())
        }
        fn set(&self, name: &str, value: &str) -> Result<()> {
            self.check()?;
            self.entries
                .lock()
                .unwrap()
                .insert(name.into(), value.into());
            Ok(())
        }
        fn delete(&self, name: &str) -> Result<()> {
            self.check()?;
            self.entries.lock().unwrap().remove(name);
            Ok(())
        }
    }

    fn temp(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("slatty-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    fn names() -> Vec<String> {
        [
            "gog:111",
            "epic:0123456789abcdef0123456789abcdef",
            "key:steamgriddb",
            "key:steam-web-api",
        ]
        .map(String::from)
        .to_vec()
    }

    /// Turned on, the secrets leave the keyring for files only their owner can read; turned off,
    /// they go back, and the folder is gone.
    #[test]
    fn secrets_move_to_private_files_and_back() {
        let root = temp("secrets-move");
        let dir = root.join("secrets");
        let keyring = FakeKeyring::default();
        keyring.set("gog:111", "[FAKE] session").unwrap();
        let epic = "epic:0123456789abcdef0123456789abcdef";
        keyring.set(epic, "[FAKE] epic session").unwrap();
        keyring.set("key:steamgriddb", "[FAKE] key").unwrap();

        move_between(&keyring, &dir, &names(), true).unwrap();
        assert!(keyring.entries.lock().unwrap().is_empty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(mode(&dir.join("gog-111")), 0o600);
        }
        let files = Files(dir.clone());
        let get = |name| files.get(name).unwrap();
        assert_eq!(get("gog:111").as_deref(), Some("[FAKE] session"));
        assert_eq!(get(epic).as_deref(), Some("[FAKE] epic session"));
        assert_eq!(get("key:steamgriddb").as_deref(), Some("[FAKE] key"));
        assert_eq!(get("key:steam-web-api"), None);
        let left = std::fs::read_dir(&root).unwrap().count();
        assert_eq!(left, 1, "no staging folder left");

        move_between(&keyring, &dir, &names(), false).unwrap();
        assert!(!dir.exists());
        let get = |name| keyring.get(name).unwrap();
        assert_eq!(get("gog:111").as_deref(), Some("[FAKE] session"));
        assert_eq!(get(epic).as_deref(), Some("[FAKE] epic session"));
        assert_eq!(get("key:steamgriddb").as_deref(), Some("[FAKE] key"));
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A keyring that cannot be unlocked changes nothing either way: no session is lost.
    #[test]
    fn a_locked_keyring_changes_nothing() {
        let root = temp("secrets-locked");
        let dir = root.join("secrets");
        let locked = FakeKeyring {
            locked: true,
            ..FakeKeyring::default()
        };
        assert!(matches!(
            move_between(&locked, &dir, &names(), true),
            Err(Error::Keyring(_))
        ));
        assert!(!root.exists() || std::fs::read_dir(&root).unwrap().count() == 0);

        Files(dir.clone()).set("gog:111", "[FAKE] session").unwrap();
        assert!(move_between(&locked, &dir, &names(), false).is_err());
        let kept = Files(dir.clone()).get("gog:111").unwrap();
        assert_eq!(kept.as_deref(), Some("[FAKE] session"));
        let _ = std::fs::remove_dir_all(root);
    }

    /// Once the folder exists, sessions and keys are read, written and deleted there, without the
    /// keyring; an id that is not an account's never names a file.
    #[test]
    fn the_folder_holds_the_secrets_once_it_exists() {
        let root = temp("secrets-files");
        let dirs = Dirs::under(&root);
        create_private_dir(&folder(&dirs)).unwrap();
        assert!(in_files(&dirs));
        let tokens = Tokens {
            user_id: "111".into(),
            access_token: Secret::new("[FAKE] access"),
            refresh_token: Secret::new("[FAKE] refresh"),
            expires_at: 0,
        };
        save(&dirs, &tokens).unwrap();
        let loaded = load(&dirs, "111").unwrap().unwrap();
        assert_eq!(loaded.refresh_token.expose(), "[FAKE] refresh");
        delete(&dirs, "111").unwrap();
        assert!(load(&dirs, "111").unwrap().is_none());

        save_key(&dirs, "steamgriddb", &Secret::new("[FAKE] key")).unwrap();
        assert!(load_key(&dirs, "steamgriddb").unwrap().is_some());
        delete_key(&dirs, "steamgriddb").unwrap();
        assert!(load_key(&dirs, "steamgriddb").unwrap().is_none());

        assert!(matches!(load(&dirs, "../111"), Err(Error::Refused(_))));
        assert!(matches!(load_epic(&dirs, "../x"), Err(Error::Refused(_))));
        std::fs::remove_dir_all(root).unwrap();
    }
}
