//! The formats of the files Slatty keeps and cannot fetch again
//! ([ADR-0045](../../../docs/adr/0045-how-stored-formats-evolve.md)): each says its own, and a
//! newer build's is read without being rewritten when it allows it, else not read at all.

use serde::Deserialize;

use crate::error::{Error, Result};

/// What this build may do with a file it can read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    /// Read it, and never rewrite nor delete it: a newer build wrote it, and what this one does
    /// not know would be lost.
    ReadOnly,
    Write,
}

#[derive(Deserialize)]
struct Header {
    /// A file without it was written before its kind had formats.
    #[serde(default = "first")]
    format: u32,
    /// The oldest format whose builds read it rightly; without it, only those that know `format`.
    readable_from: Option<u32>,
}

fn first() -> u32 {
    1
}

/// What a build that knows a kind of file up to format `known` may do with `raw`, one of them.
/// Refused with `Error::Unsupported` when it cannot read it rightly, with `Error::Parse` when it is
/// damaged; `what` names the kind.
pub fn access(raw: &[u8], known: u32, what: &'static str) -> Result<Access> {
    let header: Header = serde_json::from_slice(raw).map_err(|e| Error::parse(what, e))?;
    if header.format <= known {
        Ok(Access::Write)
    } else if header.readable_from.is_some_and(|oldest| oldest <= known) {
        Ok(Access::ReadOnly)
    } else {
        Err(Error::Unsupported(
            "a newer version of Slatty wrote what is kept of this game, and this one cannot read \
             it: use the newer one"
                .into(),
        ))
    }
}

/// The refusal of what would rewrite or delete a file read as `Access::ReadOnly`.
pub(crate) fn newer() -> Error {
    Error::Unsupported(
        "a newer version of Slatty wrote what is kept of this game: this one can play it as it is, \
         not change it; use the newer one"
            .into(),
    )
}

/// The refusal of a launch that would run and record a setup the newer build did not.
pub(crate) fn newer_setup() -> Error {
    Error::Unsupported(
        "a newer version of Slatty installed or updated this game, whose setup has not run yet: \
         start it once with the newer one"
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_file_is_read_only_when_it_allows_it() {
        let of = |raw: &str| access(raw.as_bytes(), 2, "a test");
        assert_eq!(of("{}").unwrap(), Access::Write, "written before formats");
        assert_eq!(of(r#"{"format": 1}"#).unwrap(), Access::Write);
        assert_eq!(
            of(r#"{"format": 2, "readable_from": 1}"#).unwrap(),
            Access::Write
        );
        assert_eq!(
            of(r#"{"format": 3, "readable_from": 2, "new": []}"#).unwrap(),
            Access::ReadOnly
        );
        for refused in [r#"{"format": 3}"#, r#"{"format": 4, "readable_from": 3}"#] {
            assert!(matches!(of(refused), Err(Error::Unsupported(_))));
        }
        assert!(matches!(of("{"), Err(Error::Parse { .. })));
    }
}
