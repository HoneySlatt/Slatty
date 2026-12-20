//! Launch settings for the game process only. The runner owns its tools and isolation.

use std::collections::{BTreeMap, HashSet};

use rusqlite::{OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::{Error, Result, db::Db, paths::check_owned_id};

/// Maximum number of entries in one editor, including disabled ones.
pub const MAX_VARIABLES: usize = 64;

/// One literal name and value. A disabled game entry masks the global default.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Variable {
    pub name: String,
    pub value: String,
    pub enabled: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u32,
    variables: Vec<Variable>,
}

fn key(game: Option<&str>) -> Result<String> {
    match game {
        None => Ok("launch_env".into()),
        Some(id) => {
            check_owned_id(id)?;
            Ok(format!("launch_env:{id}"))
        }
    }
}

impl Variable {
    /// Whether this entry replaces the given default on the current host.
    pub fn overrides(&self, default: &Self) -> bool {
        if cfg!(windows) {
            self.name.eq_ignore_ascii_case(&default.name)
        } else {
            self.name == default.name
        }
    }
}

// Check protected names in every case, including on profiles moved between hosts.
fn reserved(name: &str) -> bool {
    [
        "PRESSURE_VESSEL_",
        "STEAM_",
        "UMU_",
        "SLATTY_",
        "XDG_",
        "DBUS_",
        "LD_",
        "DYLD_",
        "PYTHON",
        "BWRAP_",
        "PROTONFIXES_",
        "GOG_",
        "EPIC_",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
        || matches!(
            name,
            "HOME"
                | "PATH"
                | "PWD"
                | "SHELL"
                | "ENV"
                | "BASH_ENV"
                | "IFS"
                | "TEMP"
                | "TMP"
                | "TMPDIR"
                | "TEMPDIR"
                | "WINEPREFIX"
                | "WINESERVER"
                | "WINELOADER"
                | "WINEDLLPATH"
                | "GAMEID"
                | "RUNTIMEPATH"
                | "STEAMGAMEID"
                | "STEAMAPPID"
                | "STORE"
                | "PROTONPATH"
                | "PROTON_LOG_DIR"
                | "PROTON_VERB"
                | "APPIMAGE_EXTRACT_AND_RUN"
                | "DISPLAY"
                | "WAYLAND_DISPLAY"
                | "XAUTHORITY"
                | "SYSTEMROOT"
                | "COMSPEC"
                | "USERPROFILE"
                | "APPDATA"
                | "LOCALAPPDATA"
        )
}

/// Rejects invalid rows, duplicates, launch controls and excessive input before writing
/// or using a saved list. Errors identify the row without echoing its contents.
pub fn validate(rows: &[Variable]) -> Result<()> {
    if rows.len() > MAX_VARIABLES {
        return Err(Error::Refused(format!(
            "Use at most {MAX_VARIABLES} variables."
        )));
    }
    let mut names = HashSet::new();
    for (index, row) in rows.iter().enumerate() {
        let invalid = |reason: &str| Error::Refused(format!("Variable {}: {reason}", index + 1));
        if row.name.is_empty()
            || row.name.len() > 128
            || !row
                .name
                .bytes()
                .enumerate()
                .all(|(i, b)| b.is_ascii_alphabetic() || b == b'_' || (i > 0 && b.is_ascii_digit()))
        {
            return Err(invalid(
                "Use up to 128 letters (A–Z, a–z), digits or underscores. Start with a letter or underscore.",
            ));
        }
        let name = row.name.to_ascii_uppercase();
        if reserved(&name) {
            return Err(invalid("This name is reserved for the system or launcher."));
        }
        if !names.insert(if cfg!(windows) {
            name
        } else {
            row.name.clone()
        }) {
            return Err(invalid("This name is already in the list."));
        }
        if row.value.len() > 4096 || row.value.chars().any(char::is_control) {
            return Err(invalid(
                "Use one line of up to 4096 bytes without control characters.",
            ));
        }
    }
    Ok(())
}

fn decode(raw: Option<String>) -> Result<Vec<Variable>> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let invalid = || {
        Error::Refused(
            "Invalid or unsupported launch environment. Check the saved settings.".into(),
        )
    };
    if raw.len() > 1024 * 1024 {
        return Err(invalid());
    }
    let saved: Saved = serde_json::from_str(&raw).map_err(|_| invalid())?;
    if saved.version != 1 {
        return Err(invalid());
    }
    validate(&saved.variables)?;
    Ok(saved.variables)
}

/// Reads global defaults or one game's overrides. Refuses Steam, malformed IDs and
/// invalid or newer settings. A missing setting gives an empty list.
pub fn load(db: &Db, game: Option<&str>) -> Result<Vec<Variable>> {
    decode(db.setting(&key(game)?)?)
}

/// Replaces a single validated list atomically. Refuses a stale edit, an invalid scope
/// or invalid rows. The last saved list survives any failed write.
pub fn save(db: &Db, game: Option<&str>, original: &[Variable], rows: Vec<Variable>) -> Result<()> {
    let key = key(game)?;
    validate(&rows)?;
    let mut conn = db.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current = tx
        .query_row("SELECT value FROM settings WHERE key = ?1", [&key], |r| {
            r.get(0)
        })
        .optional()?;
    if decode(current)? != original {
        return Err(Error::Refused(
            "These variables changed elsewhere. Reopen the editor before saving.".into(),
        ));
    }
    if rows.is_empty() {
        tx.execute("DELETE FROM settings WHERE key = ?1", [&key])?;
    } else {
        let value = serde_json::to_string(&Saved {
            version: 1,
            variables: rows,
        })
        .map_err(|e| Error::parse("launch environment", e))?;
        tx.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
                    ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [&key, &value],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// A game entry takes the place of the corresponding default even when switched off.
pub(crate) fn effective(db: &Db, id: &str) -> Result<BTreeMap<String, String>> {
    let mut variables = BTreeMap::new();
    for row in load(db, None)?.into_iter().chain(load(db, Some(id))?) {
        let name = if cfg!(windows) {
            row.name.to_ascii_uppercase()
        } else {
            row.name
        };
        if row.enabled {
            variables.insert(name, row.value);
        } else {
            variables.remove(&name);
        }
    }
    Ok(variables)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, value: &str) -> Variable {
        Variable {
            name: name.into(),
            value: value.into(),
            enabled: true,
        }
    }

    #[test]
    fn overrides_are_local_and_removing_one_restores_the_default() {
        let db = Db::in_memory().unwrap();
        let game = Some("local-2");
        let defaults = vec![row("MANGOHUD", "1"), row("DXVK_FRAME_RATE", "60")];
        save(&db, None, &[], defaults.clone()).unwrap();
        let mut rows = vec![row("MANGOHUD", "1"), row("DXVK_FRAME_RATE", "120")];
        rows[0].enabled = false;
        save(&db, game, &[], rows.clone()).unwrap();
        assert_eq!(load(&db, game).unwrap(), rows);
        assert_eq!(
            effective(&db, "local-2").unwrap(),
            BTreeMap::from([("DXVK_FRAME_RATE".into(), "120".into())])
        );
        assert_eq!(effective(&db, "1").unwrap()["MANGOHUD"], "1");
        assert!(save(&db, game, &[], vec![]).is_err());
        assert_eq!(load(&db, game).unwrap(), rows);
        save(&db, game, &rows, vec![]).unwrap();
        assert_eq!(effective(&db, "local-2").unwrap()["DXVK_FRAME_RATE"], "60");
        assert_eq!(load(&db, None).unwrap(), defaults);
    }

    #[test]
    fn invalid_edits_do_not_replace_settings_or_echo_values() {
        let db = Db::in_memory().unwrap();
        let original = vec![row("PROTON_LOG", "1")];
        save(&db, None, &[], original.clone()).unwrap();
        for name in [
            "",
            "2BAD",
            "A B",
            "A=B",
            "NUL\0",
            "Home",
            "PATH",
            "LD_PRELOAD",
            "WINEPREFIX",
            "GAMEID",
            "PROTONPATH",
            "PROTON_LOG_DIR",
            "UMU_NO_PROTON",
            "DBUS_SESSION_BUS_ADDRESS",
            "STEAM_COMPAT_MOUNT_PATHS",
            "PRESSURE_VESSEL_SHARE_HOME",
            "XDG_DATA_HOME",
            "TMPDIR",
            "PYTHONPATH",
            "BASH_ENV",
        ] {
            let error = save(&db, None, &original, vec![row(name, "[FAKE] value")]).unwrap_err();
            assert!(!error.to_string().contains("[FAKE] value"));
        }
        for rows in [
            vec![row("V", "a"), row("V", "b")],
            vec![row("V", "a\0b")],
            vec![row("V", "a\nb")],
            vec![row("V", &"x".repeat(4097))],
            vec![row("V", ""); MAX_VARIABLES + 1],
        ] {
            assert!(save(&db, None, &original, rows).is_err());
        }
        assert_eq!(load(&db, None).unwrap(), original);
        for id in ["steam-10", "../1", ""] {
            assert!(save(&db, Some(id), &[], vec![]).is_err());
        }
    }

    #[test]
    fn malformed_newer_and_reserved_settings_are_refused_at_launch() {
        let db = Db::in_memory().unwrap();
        for raw in [
            "{",
            r#"{"version":2,"variables":[]}"#,
            r#"{"version":1,"variables":[{"name":"WINEPREFIX","value":"/fake","enabled":true}]}"#,
        ] {
            db.set_setting("launch_env:1", Some(raw)).unwrap();
            assert!(effective(&db, "1").is_err());
            assert!(save(&db, Some("1"), &[], vec![]).is_err());
            assert_eq!(db.setting("launch_env:1").unwrap().as_deref(), Some(raw));
        }
    }
}
