//! What can go wrong with the state database, typed so the core can tell the user and decide.

use std::{io, path::PathBuf};

use crate::ids::ItemId;

/// A boxed error from below (SQLite), kept as the source without making SQLite's types part of
/// this crate's interface.
pub(crate) type Source = Box<dyn std::error::Error + Send + Sync + 'static>;

/// Why the state database cannot do what was asked.
///
/// Only [`Error::Corrupt`] (and, at open, a file that proves unreadable) ever leads to a
/// database being set aside; every other error leaves the file exactly as it was, so a passing
/// fault (a full disk, a locked file, a permission) can never look like a fresh, empty state.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The SQLite library this program runs with is older than the oldest it supports (only
    /// possible when a distribution links its own library).
    #[error("the SQLite library is {found}; my-drive needs {required} or newer")]
    SqliteTooOld {
        /// The library's version.
        found: String,
        /// The oldest version supported.
        required: &'static str,
    },
    /// The state folder or the database file is not a folder or regular file of the user's own
    /// (a symbolic link, another user's file, a special file); it is left as it is.
    #[error("{path} is not a folder or file of the user's own; it is left as it is")]
    NotOurs {
        /// The folder or file.
        path: PathBuf,
    },
    /// The file is an SQLite database of some other program; it is left as it is.
    #[error("{path} is not a my-drive state database; it is left as it is")]
    Foreign {
        /// The file.
        path: PathBuf,
    },
    /// The database belongs to another account (a file copied or renamed by hand); it is left
    /// as it is, and nothing of it is compared with this account's drive.
    #[error("{path} belongs to another account; it is left as it is")]
    OtherAccount {
        /// The file.
        path: PathBuf,
    },
    /// Another process, or another [`crate::Store`] of this one, has the account's database open.
    #[error("the state database {path} is in use by another my-drive")]
    InUse {
        /// The database.
        path: PathBuf,
    },
    /// A newer version of my-drive wrote the database; this one does not change it.
    #[error(
        "{path} was written by a newer my-drive (schema {found}, this one reads up to \
         {supported}); start the newer version"
    )]
    Newer {
        /// The file.
        path: PathBuf,
        /// Its schema version.
        found: i64,
        /// The newest this version reads.
        supported: i64,
    },
    /// The database was found damaged while it was in use, by SQLite or because a value in it
    /// cannot be one this crate wrote. Stop using it: the next
    /// [`crate::Store::open`] checks it and sets it aside if it is.
    #[error("the state database {path} is damaged: {detail}")]
    Corrupt {
        /// The file.
        path: PathBuf,
        /// What SQLite or the check said.
        detail: String,
    },
    /// A folder or file operation failed. The database's content is as it was; when it happened
    /// while an unreadable database was being replaced, the next [`crate::Store::open`] goes on
    /// from wherever that stopped, and still reports the replacement.
    #[error("cannot {what} {path}")]
    Io {
        /// What failed: "create", "open", "read", "rename", "remove", "lock", "sync".
        what: &'static str,
        /// The folder or file.
        path: PathBuf,
        /// The system's error.
        #[source]
        source: io::Error,
    },
    /// SQLite could not do it now (disk full, the file locked by another process, an I/O
    /// error). Nothing of the call was applied: its transaction was rolled back, or is when the
    /// database is next opened. The files need not be the same byte for byte: opening a database
    /// can bring it to this version's schema and journal, and apply what its log still held.
    #[error("the state database {path} cannot be used now")]
    Unavailable {
        /// The file.
        path: PathBuf,
        /// SQLite's error.
        #[source]
        source: Source,
    },
    /// A delta page breaks a rule (for example a second root, or an item that is its own
    /// parent); nothing of it was applied and the cursor did not move. Asking for the same page
    /// may well give the same answer: [`crate::Store::recover`] ([`crate::Failure::PageRefused`])
    /// says where to go on.
    #[error("a delta page was refused, nothing of it was applied: {0}")]
    InvalidPage(String),
    /// The page was fetched with a cursor that is no longer the drive's (a restart or a resync
    /// came in between); nothing of it was applied.
    #[error("the delta page was fetched with a cursor that is no longer current")]
    StaleCursor,
    /// The sequence does not get anywhere: a page names the link it came from as the next one,
    /// or too many pages in a row listed nothing the sequence had not listed. Nothing of the
    /// page was applied; [`crate::Store::recover`] ([`crate::Failure::LinkRefused`]) says where to
    /// go on.
    #[error("the change sequence does not end: its pages bring nothing new")]
    Endless,
    /// A change sequence lists a root with another id than the drive's. Nothing of the page was
    /// applied; only a full enumeration can take a new root in ([`crate::Store::recover`] with
    /// [`crate::Failure::RootReplaced`]).
    #[error("the drive's root has another id; it has to be enumerated again")]
    RootReplaced,
    /// The tree is not what a completed sequence left, so nothing may be planned against it.
    #[error("the drive's tree is not settled")]
    NotSettled,
    /// The drive is not in this database.
    #[error("the drive is not in this state database")]
    UnknownDrive,
    /// The full enumeration of a resync has not completed, so the resync cannot be marked
    /// reconciled yet.
    #[error("the full enumeration of the resync has not completed")]
    Enumerating,
    /// The drive is in this database with another hash kind.
    #[error("the drive is already kept with another hash kind")]
    HashKindChanged,
    /// The item is not a folder of the drive's tree (unknown, deleted, a file, or the root),
    /// so it cannot be excluded or listed.
    #[error("{0} is not a folder of the drive's tree")]
    NotAFolder(ItemId),
    /// The sync root names a drive folder that is already another root's, or a local folder
    /// that is already a root.
    #[error("that folder is already a sync root")]
    RootTaken,
    /// The drive still has a sync root here, so it cannot be removed: the root's base would go with
    /// it.
    #[error("the drive still has a sync root")]
    DriveHasRoots,
    /// The sync root is not in this database.
    #[error("the sync root is not in this state database")]
    UnknownRoot,
    /// A sync root or base item breaks a rule (a relative path, an item that is its own
    /// parent, a time out of range); nothing was written.
    #[error("refused: {0}")]
    InvalidBase(String),
}

/// Whether SQLite itself says the file is damaged or not a database at all: the only errors
/// that let [`crate::Store::open`] set a database aside (with a failed integrity check).
pub(crate) fn is_corruption(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
    )
}

/// Whether a statement broke a rule of the schema, and so wrote nothing.
pub(crate) fn is_constraint(error: &rusqlite::Error) -> bool {
    error.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation)
}

/// `error` as this crate's error for the database at `path`. A value read back that breaks its
/// type's rule also counts as damage here (stop using the database), but not at open, where
/// only SQLite's own verdict sets a file aside.
pub(crate) fn from_sqlite(path: &std::path::Path, error: rusqlite::Error) -> Error {
    if is_corruption(&error)
        || matches!(
            error,
            rusqlite::Error::FromSqlConversionFailure(..) | rusqlite::Error::InvalidColumnType(..)
        )
    {
        Error::Corrupt {
            path: path.to_owned(),
            detail: error.to_string(),
        }
    } else {
        Error::Unavailable {
            path: path.to_owned(),
            source: Box::new(error),
        }
    }
}
