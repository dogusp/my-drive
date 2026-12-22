//! Opening what is below a folder without ever leaving it: no symbolic link is followed, no `..`
//! exists (paths are checked names), and no other mounted file system is entered.
//!
//! `openat2` does it in one call. Where it cannot be used (a kernel before 5.6, or a system call
//! filter: systemd's `RestrictSUIDSGID=`, which our own unit sets, blocks it, since a filter
//! cannot look at its arguments), the way is walked one name at a time, each opened from the
//! folder before it with `O_NOFOLLOW`, which gives the same guarantee.

use std::{
    ffi::OsStr,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
};

use rustix::{
    fs::{Mode, OFlags, ResolveFlags},
    io::Errno,
};

use crate::{
    item::{Stat, Volume},
    name::{PATH_MAX, RelPath},
};

/// How often `openat2` is asked again when it says something moved while it looked.
const ATTEMPTS: usize = 8;

const FOLDER: OFlags = OFlags::PATH
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// A folder, and the way to what is below it.
#[derive(Debug)]
pub(crate) struct Beneath {
    fd: OwnedFd,
    volume: Volume,
    openat2: bool,
}

impl Beneath {
    /// Below the folder `fd`, opened for reading.
    pub(crate) fn new(fd: OwnedFd) -> Result<Self, Errno> {
        let volume = Stat::of(&fd)?.volume;
        // Asked once: a filter answers with an error of its choice, which later could not be told
        // from a real refusal.
        let openat2 = rustix::fs::openat2(
            &fd,
            c".",
            FOLDER,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS,
        )
        .is_ok();
        Ok(Self {
            fd,
            volume,
            openat2,
        })
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn forbid_openat2(&mut self) {
        self.openat2 = false;
    }

    pub(crate) fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    pub(crate) fn volume(&self) -> Volume {
        self.volume
    }

    /// The folder at `path`, as a place to work from (`O_PATH`).
    ///
    /// `NOTDIR` or `LOOP` when a part of the way is a link or no folder, `XDEV` when it is on
    /// another file system or in another Btrfs subvolume.
    pub(crate) fn folder(&self, path: &RelPath) -> Result<OwnedFd, Errno> {
        let folder = if path.is_root() {
            rustix::fs::openat(&self.fd, c".", FOLDER, Mode::empty())?
        } else if self.openat2 && path.len() <= PATH_MAX {
            match self.at_once(path) {
                Err(Errno::AGAIN) => self.walk(path)?,
                result => result?,
            }
        } else {
            self.walk(path)?
        };
        self.expect_here(&folder)?;
        Ok(folder)
    }

    /// Another mount is found out first and asked for nothing else: the server of one that does
    /// not answer would keep us waiting.
    fn expect_here(&self, folder: &OwnedFd) -> Result<(), Errno> {
        if Stat::mount_of(folder)? == self.volume.mount && Stat::of(folder)?.volume == self.volume {
            Ok(())
        } else {
            Err(Errno::XDEV)
        }
    }

    /// The item `name` in `folder`; `None` when it is on another file system.
    pub(crate) fn stat_at(&self, folder: impl AsFd, name: &OsStr) -> Result<Option<Stat>, Errno> {
        if Stat::mount_at(&folder, name)? != self.volume.mount {
            return Ok(None);
        }
        let stat = Stat::at(folder, name)?;
        Ok((stat.volume == self.volume).then_some(stat))
    }

    fn at_once(&self, path: &RelPath) -> Result<OwnedFd, Errno> {
        let resolve = ResolveFlags::BENEATH
            | ResolveFlags::NO_SYMLINKS
            | ResolveFlags::NO_MAGICLINKS
            | ResolveFlags::NO_XDEV;
        for _ in 0..ATTEMPTS {
            match rustix::fs::openat2(&self.fd, path.as_path(), FOLDER, Mode::empty(), resolve) {
                Err(Errno::AGAIN | Errno::INTR) => {}
                result => return result,
            }
        }
        Err(Errno::AGAIN)
    }

    fn walk(&self, path: &RelPath) -> Result<OwnedFd, Errno> {
        let mut folder: Option<OwnedFd> = None;
        for name in path.parts() {
            let from = folder.as_ref().map_or(self.fd.as_fd(), AsFd::as_fd);
            let next = rustix::fs::openat(from, name, FOLDER, Mode::empty())?;
            // A folder mounted over one of the root's is not the root's.
            self.expect_here(&next)?;
            folder = Some(next);
        }
        folder.ok_or(Errno::NOENT)
    }
}

/// `folder`, opened with `O_PATH`, opened for reading its names.
pub(crate) fn readable(folder: impl AsFd) -> Result<OwnedFd, Errno> {
    rustix::fs::openat(
        folder,
        c".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
}
