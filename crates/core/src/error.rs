pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("network error while {context}: {source}")]
    Network {
        context: &'static str,
        #[source]
        source: reqwest::Error,
    },
    #[error("{context} failed with HTTP {status}")]
    Http { context: &'static str, status: u16 },
    #[error("not logged in")]
    NotLoggedIn,
    #[error("the GOG session was rejected (expired or revoked); log in again")]
    SessionRejected,
    #[error(
        "the Epic Games session was rejected (expired or revoked); sign out of Epic Games and sign in again"
    )]
    EpicSessionRejected,
    #[error("secret storage unavailable: {0}")]
    Keyring(String),
    #[error("invalid login input: {0}")]
    InvalidLoginInput(&'static str),
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
    #[error("unexpected data from {context}: {detail}")]
    Parse {
        context: &'static str,
        detail: String,
    },
    #[error("{0}")]
    Unsupported(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Refused(String),
    #[error("cancelled")]
    Cancelled,
    /// An operation on a game's files that stopped on `error` after it copied some the person may
    /// have changed: match on `cause`, and tell where they are (`copies`).
    #[error("{error}")]
    Copied {
        copies: crate::installer::Copies,
        error: Box<Error>,
    },
}

impl Error {
    pub fn network(context: &'static str, source: reqwest::Error) -> Self {
        Self::Network {
            context,
            source: source.without_url(),
        }
    }

    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }

    /// What stopped the operation, whether files were copied before it (`Copied`) or not.
    pub fn cause(&self) -> &Error {
        match self {
            Self::Copied { error, .. } => error.cause(),
            error => error,
        }
    }

    /// The files copied before the operation stopped.
    pub fn copies(&self) -> Option<&crate::installer::Copies> {
        match self {
            Self::Copied { copies, .. } => Some(copies),
            _ => None,
        }
    }

    /// A dropped connection, a timeout, a rate limit or a server error: worth another try later.
    pub fn is_temporary(&self) -> bool {
        match self.cause() {
            Self::Network { .. } => true,
            Self::Http { status, .. } => *status == 429 || *status >= 500,
            _ => false,
        }
    }

    /// No room left on the disk, or in the user's quota.
    pub fn is_disk_full(&self) -> bool {
        matches!(self.cause(), Self::Io { source, .. } if matches!(
            source.kind(),
            std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded
        ))
    }

    pub fn parse(context: &'static str, detail: impl ToString) -> Self {
        Self::Parse {
            context,
            detail: detail.to_string(),
        }
    }
}
