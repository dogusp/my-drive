//! The sync folder and the way to folders inside it: always through a descriptor, never through
//! a symbolic link or onto another mount.

use std::{
    ffi::OsStr,
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::{Path, PathBuf},
};

use rustix::{
    fs::{AtFlags, FileType, Mode, OFlags, ResolveFlags, Statx, StatxFlags},
    io::Errno,
};

use crate::error::RootLost;

/// The longest path given to the kernel at once; `PATH_MAX` is 4096 with its NUL.
const LONGEST: usize = 4000;

/// Which folder it is, for as long as it stays mounted (so the device number will do).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    device: (u32, u32),
    inode: u64,
    born: Option<(i64, u32)>,
}

impl Identity {
    fn of(folder: BorrowedFd<'_>) -> Result<Self, Errno> {
        let stat = stat(folder)?;
        Ok(Self {
            device: (stat.stx_dev_major, stat.stx_dev_minor),
            inode: stat.stx_ino,
            born: born(&stat),
        })
    }
}

/// The sync folder: its path, and which folder must be there.
#[derive(Debug)]
pub(crate) struct Root {
    path: PathBuf,
    identity: Identity,
    /// What opening it gives, for tests.
    #[cfg(test)]
    pub(crate) shortage: Option<Errno>,
}

impl Root {
    pub(crate) fn new(path: PathBuf, folder: BorrowedFd<'_>) -> Result<Self, Errno> {
        Ok(Self {
            path,
            identity: Identity::of(folder)?,
            #[cfg(test)]
            shortage: None,
        })
    }

    /// Opens the sync folder, once it is certain that it is the same one.
    pub(crate) fn open(&self) -> Result<OwnedFd, NotOpened> {
        #[cfg(test)]
        if let Some(error) = self.shortage {
            return Err(error.into());
        }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let folder = loop {
            match rustix::fs::open(&self.path, flags, Mode::empty()) {
                Ok(folder) => break folder,
                Err(Errno::INTR) => {}
                Err(Errno::NOENT) => return Err(RootLost::Missing.into()),
                Err(Errno::NOTDIR | Errno::LOOP) => return Err(RootLost::Replaced.into()),
                Err(error) => return Err(error.into()),
            }
        };
        if Identity::of(folder.as_fd())? == self.identity {
            Ok(folder)
        } else {
            Err(RootLost::Replaced.into())
        }
    }
}

/// Why the sync folder could not be opened.
#[derive(Debug)]
pub(crate) enum NotOpened {
    Lost(RootLost),
    /// Out of descriptors or memory: it says nothing about the folder.
    Busy(Errno),
}

impl From<RootLost> for NotOpened {
    fn from(lost: RootLost) -> Self {
        Self::Lost(lost)
    }
}

impl From<Errno> for NotOpened {
    fn from(error: Errno) -> Self {
        if is_shortage(error) {
            Self::Busy(error)
        } else {
            Self::Lost(unreachable(error))
        }
    }
}

/// The sync folder is there and cannot be used.
pub(crate) fn unreachable(error: Errno) -> RootLost {
    RootLost::Unreachable(std::io::Error::from(error).kind())
}

/// The system or this process ran out of something for now.
pub(crate) fn is_shortage(error: Errno) -> bool {
    matches!(
        error,
        Errno::MFILE | Errno::NFILE | Errno::NOMEM | Errno::AGAIN
    )
}

/// Everything `statx` says about an open file.
pub(crate) fn stat(file: BorrowedFd<'_>) -> Result<Statx, Errno> {
    rustix::fs::statx(
        file,
        c"",
        AtFlags::EMPTY_PATH | AtFlags::SYMLINK_NOFOLLOW,
        StatxFlags::BASIC_STATS | StatxFlags::BTIME,
    )
}

/// The birth time, where the file system has one.
pub(crate) fn born(stat: &Statx) -> Option<(i64, u32)> {
    (stat.stx_mask & StatxFlags::BTIME.bits() != 0)
        .then_some((stat.stx_btime.tv_sec, stat.stx_btime.tv_nsec))
}

pub(crate) fn is_folder(stat: &Statx) -> bool {
    FileType::from_raw_mode(stat.stx_mode.into()).is_dir()
}

/// Opens the folder `path` leads to below `from`; the empty path is `from` itself.
pub(crate) fn open_folder(from: BorrowedFd<'_>, path: &Path) -> Result<OwnedFd, Errno> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW;
    let mut rest = path.as_os_str().as_bytes();
    if rest.is_empty() {
        return open_below(from, OsStr::new("."), flags);
    }
    // A path may be longer than the kernel takes at once: then in steps, each from the last.
    let mut folder: Option<OwnedFd> = None;
    loop {
        let at = folder.as_ref().map_or(from, AsFd::as_fd);
        let step = if rest.len() <= LONGEST {
            rest.len()
        } else {
            // Names have at most 255 bytes, so there is always a separator.
            rest[..LONGEST]
                .iter()
                .rposition(|byte| *byte == b'/')
                .ok_or(Errno::NAMETOOLONG)?
        };
        let opened = open_below(at, OsStr::from_bytes(&rest[..step]), flags)?;
        if step == rest.len() {
            return Ok(opened);
        }
        rest = &rest[step + 1..];
        folder = Some(opened);
    }
}

/// Looks at what is at `path` below `from`, without following a link in its place.
pub(crate) fn look(from: BorrowedFd<'_>, path: &Path) -> Result<Statx, Errno> {
    let parent = open_folder(from, path.parent().unwrap_or(Path::new("")))?;
    let name = path.file_name().ok_or(Errno::INVAL)?;
    stat(open_below(parent.as_fd(), name, OFlags::PATH | OFlags::NOFOLLOW)?.as_fd())
}

/// `openat2` that stays below `from`, on its mount, and follows no symbolic link.
pub(crate) fn open_below(
    from: BorrowedFd<'_>,
    path: &OsStr,
    flags: OFlags,
) -> Result<OwnedFd, Errno> {
    let resolve = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV;
    loop {
        match rustix::fs::openat2(from, path, flags | OFlags::CLOEXEC, Mode::empty(), resolve) {
            Err(Errno::INTR) => {}
            other => return other,
        }
    }
}
