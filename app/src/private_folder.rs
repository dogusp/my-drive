//! A folder of the window's own under an XDG base folder (`~/.cache/my-drive`,
//! `~/.local/state/my-drive`), made private (0700) and never followed through a symbolic link.

use std::{
    fs::DirBuilder,
    io,
    os::unix::fs::DirBuilderExt as _,
    path::{Path, PathBuf},
};

use rustix::{
    fd::OwnedFd,
    fs::{Mode, OFlags},
    process::getuid,
};

/// The folder's name inside each base folder: the application's name, as Qt names it.
pub const NAME: &str = "my-drive";

/// The folder's permissions: the user's alone.
pub const PRIVATE: u32 = 0o700;

/// Why the folder is not private.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The folder could not be made or opened.
    #[error("cannot make the folder {path} private")]
    Io {
        /// The folder.
        path: PathBuf,
        /// What went wrong.
        #[source]
        source: io::Error,
    },
    /// Something other than a folder of the user's own is in its place: a symbolic link, a file,
    /// or another user's folder. It is left as it is.
    #[error("the folder {path} is not a folder of the user's own; it is left as it is")]
    NotOurs {
        /// The folder.
        path: PathBuf,
    },
    /// The folder is the user's, but its group or others may write in it, so what it holds
    /// may not be the user's doing ([`open_private`]). It is left as it is.
    #[error("others may write in the folder {path}; what it holds is not read")]
    OthersMayWrite {
        /// The folder.
        path: PathBuf,
    },
}

/// A base folder from the environment: `variable` when it holds an absolute path, otherwise
/// `$HOME/fallback` (the XDG base directory rules; a relative path is ignored).
#[must_use]
pub fn base(variable: &str, fallback: &str) -> Option<PathBuf> {
    let absolute = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    absolute(variable).or_else(|| absolute("HOME").map(|home| home.join(fallback)))
}

/// Makes `home/my-drive` a private folder (0700) and opens it: creates it so, or, when it
/// exists, changes its mode through a descriptor opened without following a symbolic link,
/// after checking it is the user's. Creates `home` itself if needed, private too, as the XDG
/// base directory rules ask, and leaves it as it is when it exists. Returns the folder's path
/// and the open folder.
///
/// # Errors
///
/// [`Error::NotOurs`] when a symbolic link, a file or another user's folder is in its place;
/// [`Error::Io`] when it cannot be made or changed.
pub fn make(home: &Path) -> Result<(PathBuf, OwnedFd), Error> {
    let path = home.join(NAME);
    let io = |source| Error::Io {
        path: path.clone(),
        source,
    };
    DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE)
        .create(home)
        .map_err(io)?;
    match DirBuilder::new().mode(PRIVATE).create(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(io(error)),
    }
    let folder = open(home)?;
    let stat = rustix::fs::fstat(&folder).map_err(|error| io(error.into()))?;
    if stat.st_mode & 0o7777 != PRIVATE {
        rustix::fs::fchmod(&folder, Mode::from_raw_mode(PRIVATE))
            .map_err(|error| io(error.into()))?;
    }
    Ok((path, folder))
}

/// Opens `home/my-drive` as it is, without making or changing anything: only a folder of the
/// user's own, never through a symbolic link.
///
/// # Errors
///
/// As [`make`]; [`Error::Io`] with [`io::ErrorKind::NotFound`] when it does not exist.
pub fn open(home: &Path) -> Result<OwnedFd, Error> {
    let path = home.join(NAME);
    let folder = match rustix::fs::open(
        &path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(folder) => folder,
        // A symbolic link (ELOOP) or something that is not a folder (ENOTDIR).
        Err(rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR) => {
            return Err(Error::NotOurs { path });
        }
        Err(error) => {
            return Err(Error::Io {
                path,
                source: error.into(),
            });
        }
    };
    let stat = rustix::fs::fstat(&folder).map_err(|error| Error::Io {
        path: path.clone(),
        source: error.into(),
    })?;
    if stat.st_uid != getuid().as_raw() {
        return Err(Error::NotOurs { path });
    }
    Ok(folder)
}

/// As [`open`], for reading what the folder holds: also refuses a folder its group or others may
/// write in ([`Error::OthersMayWrite`]), since a file there may have been put there by someone
/// else. [`make`] makes such a folder private again before writing.
///
/// # Errors
///
/// As [`open`], and [`Error::OthersMayWrite`].
pub fn open_private(home: &Path) -> Result<OwnedFd, Error> {
    let folder = open(home)?;
    let stat = rustix::fs::fstat(&folder).map_err(|error| Error::Io {
        path: home.join(NAME),
        source: error.into(),
    })?;
    if stat.st_mode & 0o022 != 0 {
        return Err(Error::OthersMayWrite {
            path: home.join(NAME),
        });
    }
    Ok(folder)
}
