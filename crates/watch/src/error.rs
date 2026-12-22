//! Why a watcher cannot start, and why one ends.

use std::io;

/// Why a sync folder could not be watched at all.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StartError {
    /// The path does not lead to the folder that was given with it.
    #[error("the sync folder is not at its path: {0}")]
    Root(#[from] RootLost),
    /// The system refused something the watcher needs.
    #[error("could not start watching: {0}")]
    Io(#[from] io::Error),
}

/// Why a watcher ended by itself. Nothing may be deleted because of it.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Stopped {
    /// The sync folder is not where it was.
    #[error(transparent)]
    Root(#[from] RootLost),
    /// The system refused something the watcher needs.
    #[error("watching failed: {0}")]
    Io(#[from] io::Error),
    /// A mistake in the watcher itself; the log has the details. A new one can be started.
    #[error("watching failed because of an internal error")]
    Internal,
}

/// What became of the sync folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RootLost {
    /// Its file system was unmounted.
    #[error("the disk of the sync folder was unmounted")]
    Unmounted,
    /// It was deleted.
    #[error("the sync folder was deleted")]
    Deleted,
    /// Nothing is at its path: it, or a folder above it, was moved, renamed or deleted.
    #[error("the sync folder is missing")]
    Missing,
    /// Another folder is at its path: a disk mounted over it, or a folder put in its place.
    #[error("another folder is in the place of the sync folder")]
    Replaced,
    /// It cannot be opened.
    #[error("the sync folder cannot be opened: {0}")]
    Unreachable(io::ErrorKind),
}
