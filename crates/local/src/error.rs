//! What can go wrong with the user's files, typed so the engine can decide and the user be told.
//!
//! No error carries a path or a name: the caller knows them, and names of the user's files are
//! logged only at debug level (ARCHITECTURE §11).

use std::io;

use rustix::io::Errno;

/// How something is not what the caller expected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Unexpected {
    /// Nothing has that name any more.
    Gone,
    /// Another item has that name.
    Other,
    /// It is the same item, changed since.
    Edited,
    /// What is in the folder is not what the caller accepted, or not all of it could be read.
    Contents,
}

/// Why the system's trash cannot take an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TrashProblem {
    /// The home trash is on another disk, and this one has no trash folder that can be used.
    NoneHere,
    /// The folder is in a Btrfs subvolume that is not mounted by itself: nothing can be moved out
    /// of it by a rename, and no trash window would show a trash folder made inside it.
    Subvolume,
    /// No free name was found.
    Full,
}

/// Why an operation on a local file or folder was not done.
///
/// Except where a method says otherwise, nothing was changed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// What is there is not what the caller expected: look again and plan again.
    #[error("the local item is not what was expected ({0:?})")]
    Changed(Unexpected),
    /// Something already has the name; it was not touched.
    #[error("something already has that name")]
    Occupied,
    /// The item, or a folder on the way to it, does not exist.
    #[error("no such file or folder")]
    NotFound,
    /// A part of the way is a symbolic link or not a folder; it was not followed.
    #[error("a part of the path is a link or not a folder")]
    NotAFolder,
    /// The item is not a regular file.
    #[error("not a regular file")]
    NotAFile,
    /// The path leads to another file system, or the item cannot be moved there by a rename.
    #[error("on another file system")]
    OtherFileSystem,
    /// The user may not do this.
    #[error("cannot {what}: permission denied")]
    Denied {
        /// What failed.
        what: &'static str,
    },
    /// The file system is mounted read only.
    #[error("the file system is read only")]
    ReadOnly,
    /// Another program has the file open for writing: what it saves next would land in the version
    /// that is on its way out. Nothing is wrong; try again in the next cycle.
    #[error("another program is writing to this file")]
    InUse,
    /// The disk, or the user's share of it, is full, or nearly so: my-drive leaves the last of the
    /// free space to other programs. Every further step would meet the same, the trash too (it
    /// keeps every replaced version, so emptying it is often what helps): pause and say so.
    #[error("no space left")]
    NoSpace,
    /// The file is larger than the file system or the process may write.
    #[error("the file is too large for this file system")]
    TooLarge,
    /// The file system cannot hold the name, or my-drive keeps it for itself.
    #[error("this name cannot be used here")]
    Name,
    /// A folder cannot be moved into itself.
    #[error("a folder cannot be moved into itself")]
    IntoItself,
    /// The file system cannot rename without replacing, or exchange two names.
    #[error("the file system lacks a kind of rename my-drive needs")]
    Unsupported,
    /// What was downloaded is not the content that was announced.
    #[error("the content is not what was announced")]
    WrongContent,
    /// The item cannot be moved to the trash; it stays where it is.
    #[error("the trash cannot take this item ({0:?})")]
    Trash(TrashProblem),
    /// The caller asked to stop.
    #[error("stopped")]
    Stopped,
    /// The file was not read from beginning to end, so nothing can be said of its content.
    #[error("the file was not read to its end")]
    NotRead,
    /// Another failure of the system.
    #[error("cannot {what}")]
    Io {
        /// What failed.
        what: &'static str,
        /// The system's error.
        #[source]
        source: io::Error,
    },
}

impl Error {
    /// `errno` as this crate's error, met while doing `what`.
    pub(crate) fn os(what: &'static str, errno: Errno) -> Self {
        match errno {
            Errno::NOENT => Self::NotFound,
            Errno::EXIST | Errno::NOTEMPTY => Self::Occupied,
            Errno::LOOP | Errno::NOTDIR => Self::NotAFolder,
            Errno::XDEV => Self::OtherFileSystem,
            Errno::ACCESS | Errno::PERM => Self::Denied { what },
            Errno::ROFS => Self::ReadOnly,
            Errno::NOSPC | Errno::DQUOT => Self::NoSpace,
            Errno::FBIG => Self::TooLarge,
            Errno::NAMETOOLONG | Errno::ILSEQ => Self::Name,
            other => Self::Io {
                what,
                source: other.into(),
            },
        }
    }

    /// This error, met after a rename was done: always [`Error::Io`], so that every other error can
    /// promise that nothing was changed.
    pub(crate) fn late(self) -> Self {
        match self {
            Self::Io { .. } => self,
            other => Self::Io {
                what: "finish what a rename began",
                source: io::Error::other(other),
            },
        }
    }

    pub(crate) fn io(what: &'static str, error: io::Error) -> Self {
        match Errno::from_io_error(&error) {
            Some(errno) => Self::os(what, errno),
            None => Self::Io {
                what,
                source: error,
            },
        }
    }
}

/// `map_err` with what was being done.
pub(crate) trait During<T> {
    fn during(self, what: &'static str) -> Result<T, Error>;
}

impl<T> During<T> for rustix::io::Result<T> {
    fn during(self, what: &'static str) -> Result<T, Error> {
        self.map_err(|errno| Error::os(what, errno))
    }
}

impl<T> During<T> for io::Result<T> {
    fn during(self, what: &'static str) -> Result<T, Error> {
        self.map_err(|error| Error::io(what, error))
    }
}
