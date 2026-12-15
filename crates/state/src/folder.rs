//! The state folder and the files in it, handled through the folder's descriptor: nothing in
//! it is followed through a symbolic link, new files are 0600 and the folder 0700 whatever the
//! umask, and renames never replace a file.

use std::{
    io,
    os::fd::OwnedFd,
    path::{Path, PathBuf},
};

use rustix::{
    fs::{AtFlags, FileType, Mode, OFlags, RenameFlags},
    io::Errno,
};

use crate::error::Error;

/// The permissions of the state folder: the user's alone.
const FOLDER_MODE: u32 = 0o700;
/// The permissions of every file in it.
const FILE_MODE: u32 = 0o600;

/// An open state folder.
#[derive(Debug)]
pub(crate) struct Folder {
    fd: OwnedFd,
    path: PathBuf,
}

/// What a name in the folder is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Entry {
    /// Nothing.
    Absent,
    /// A regular file of the user's own.
    File,
}

impl Folder {
    /// Makes the folder if needed (0700, and its parents too, as the XDG base directory rules
    /// ask) and opens it without following a symbolic link, after checking it is the user's
    /// own; makes it 0700 when it is not.
    pub(crate) fn open(path: &Path) -> Result<Self, Error> {
        let io_error = |what, source| Error::Io {
            what,
            path: path.to_owned(),
            source,
        };
        if let Some(parent) = path.parent() {
            std::os::unix::fs::DirBuilderExt::mode(
                std::fs::DirBuilder::new().recursive(true),
                FOLDER_MODE,
            )
            .create(parent)
            .map_err(|error| io_error("create", error))?;
        }
        match std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), FOLDER_MODE)
            .create(path)
        {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(io_error("create", error)),
        }
        let fd = match rustix::fs::open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(Errno::LOOP | Errno::NOTDIR) => {
                return Err(Error::NotOurs {
                    path: path.to_owned(),
                });
            }
            Err(error) => return Err(io_error("open", error.into())),
        };
        let stat = rustix::fs::fstat(&fd).map_err(|error| io_error("read", error.into()))?;
        if stat.st_uid != rustix::process::geteuid().as_raw() {
            return Err(Error::NotOurs {
                path: path.to_owned(),
            });
        }
        if stat.st_mode & 0o7777 != FOLDER_MODE {
            rustix::fs::fchmod(&fd, Mode::from_raw_mode(FOLDER_MODE))
                .map_err(|error| io_error("create", error.into()))?;
        }
        Ok(Self {
            fd,
            path: path.to_owned(),
        })
    }

    /// The path of `name` in the folder.
    pub(crate) fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    fn io_error(&self, what: &'static str, name: &str, error: Errno) -> Error {
        Error::Io {
            what,
            path: self.file(name),
            source: error.into(),
        }
    }

    /// What `name` is. A link, a folder, a special file or another user's file is
    /// [`Error::NotOurs`]; a file of ours that others could read is made 0600.
    pub(crate) fn entry(&self, name: &str) -> Result<Entry, Error> {
        // Looked at without opening it: opening a special file can have effects of its own.
        let stat = match rustix::fs::statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => stat,
            Err(Errno::NOENT) => return Ok(Entry::Absent),
            Err(error) => return Err(self.io_error("read", name, error)),
        };
        let ours = |stat: &rustix::fs::Stat| {
            FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
                && stat.st_uid == rustix::process::geteuid().as_raw()
        };
        if !ours(&stat) {
            return Err(Error::NotOurs {
                path: self.file(name),
            });
        }
        if stat.st_mode & 0o7777 != FILE_MODE {
            let file = rustix::fs::openat(
                &self.fd,
                name,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|error| self.io_error("open", name, error))?;
            let opened =
                rustix::fs::fstat(&file).map_err(|error| self.io_error("read", name, error))?;
            // The same file as the one looked at, still a regular file of ours.
            if !ours(&opened) || (opened.st_dev, opened.st_ino) != (stat.st_dev, stat.st_ino) {
                return Err(Error::NotOurs {
                    path: self.file(name),
                });
            }
            rustix::fs::fchmod(&file, Mode::from_raw_mode(FILE_MODE))
                .map_err(|error| self.io_error("open", name, error))?;
        }
        Ok(Entry::File)
    }

    /// Creates `name`, which must not exist, as an empty file 0600.
    pub(crate) fn create_new(&self, name: &str) -> Result<(), Error> {
        let file = rustix::fs::openat(
            &self.fd,
            name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(FILE_MODE),
        )
        .map_err(|error| self.io_error("create", name, error))?;
        // The mode asked for is lowered by the umask; make sure it is exactly 0600.
        rustix::fs::fchmod(&file, Mode::from_raw_mode(FILE_MODE))
            .map_err(|error| self.io_error("create", name, error))
    }

    /// Flushes `name`'s content to the disk.
    pub(crate) fn sync_file(&self, name: &str) -> Result<(), Error> {
        let file = rustix::fs::openat(
            &self.fd,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|error| self.io_error("sync", name, error))?;
        rustix::fs::fsync(&file).map_err(|error| self.io_error("sync", name, error))
    }

    /// Removes `name` if it is there. Only for names that are ours alone (a database still
    /// being created).
    pub(crate) fn remove_ours(&self, name: &str) -> Result<(), Error> {
        match rustix::fs::unlinkat(&self.fd, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => Ok(()),
            Err(error) => Err(self.io_error("remove", name, error)),
        }
    }

    /// Renames `from` to `to`, never replacing anything: `Ok(false)` when `to` exists, and
    /// `Ok(true)` only when `from` was renamed.
    pub(crate) fn rename_new(&self, from: &str, to: &str) -> Result<bool, Error> {
        match rustix::fs::renameat_with(&self.fd, from, &self.fd, to, RenameFlags::NOREPLACE) {
            Ok(()) => Ok(true),
            Err(Errno::EXIST) => Ok(false),
            Err(error) => Err(self.io_error("rename", from, error)),
        }
    }

    /// Renames `from`, if it is there, to the first of `to`, `to-1`, `to-2`… that is free
    /// (`suffix` is appended after the number); returns the name it took.
    pub(crate) fn set_aside(
        &self,
        from: &str,
        to: &str,
        suffix: &str,
    ) -> Result<Option<String>, Error> {
        for attempt in 0..1000_u32 {
            let name = if attempt == 0 {
                format!("{to}{suffix}")
            } else {
                format!("{to}-{attempt}{suffix}")
            };
            match rustix::fs::renameat_with(
                &self.fd,
                from,
                &self.fd,
                name.as_str(),
                RenameFlags::NOREPLACE,
            ) {
                Ok(()) => return Ok(Some(name)),
                Err(Errno::EXIST) => {}
                Err(Errno::NOENT) => return Ok(None),
                Err(error) => return Err(self.io_error("rename", from, error)),
            }
        }
        Err(self.io_error("rename", from, Errno::EXIST))
    }

    /// Flushes the folder's entries (a rename) to the disk.
    pub(crate) fn sync(&self) -> Result<(), Error> {
        rustix::fs::fsync(&self.fd).map_err(|error| Error::Io {
            what: "sync",
            path: self.path.clone(),
            source: error.into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path)
            .unwrap()
            .permissions()
            .mode()
            & 0o7777
    }

    #[test]
    fn the_folder_and_its_files_are_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/b/state");
        let folder = Folder::open(&path).unwrap();
        assert_eq!(mode(&path), 0o700);
        assert_eq!(mode(&dir.path().join("a")), 0o700);
        folder.create_new("x").unwrap();
        assert_eq!(mode(&path.join("x")), 0o600);
        // A folder or file others could read is closed again.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(path.join("x"), std::fs::Permissions::from_mode(0o644)).unwrap();
        let folder = Folder::open(&path).unwrap();
        assert_eq!(mode(&path), 0o700);
        assert_eq!(folder.entry("x").unwrap(), Entry::File);
        assert_eq!(mode(&path.join("x")), 0o600);
        assert_eq!(folder.entry("y").unwrap(), Entry::Absent);
    }

    #[test]
    fn links_and_special_files_are_not_ours() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.path().join("state")).unwrap();
        assert!(matches!(
            Folder::open(&dir.path().join("state")),
            Err(Error::NotOurs { .. })
        ));
        let folder = Folder::open(&dir.path().join("real")).unwrap();
        std::fs::write(elsewhere.join("target"), "x").unwrap();
        std::os::unix::fs::symlink(elsewhere.join("target"), dir.path().join("real/link")).unwrap();
        assert!(matches!(folder.entry("link"), Err(Error::NotOurs { .. })));
        std::fs::create_dir(dir.path().join("real/folder")).unwrap();
        assert!(matches!(folder.entry("folder"), Err(Error::NotOurs { .. })));
        rustix::fs::mknodat(
            rustix::fs::CWD,
            dir.path().join("real/fifo"),
            FileType::Fifo,
            Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        assert!(matches!(folder.entry("fifo"), Err(Error::NotOurs { .. })));
        // The link's target was not touched.
        assert_eq!(std::fs::read(elsewhere.join("target")).unwrap(), b"x");
    }

    #[test]
    fn renames_never_replace() {
        let dir = tempfile::tempdir().unwrap();
        let folder = Folder::open(&dir.path().join("state")).unwrap();
        folder.create_new("a").unwrap();
        folder.create_new("b").unwrap();
        assert!(!folder.rename_new("a", "b").unwrap());
        assert!(folder.create_new("a").is_err());
        assert_eq!(
            folder.set_aside("a", "b", "").unwrap().as_deref(),
            Some("b-1")
        );
        assert_eq!(folder.set_aside("a", "b", "").unwrap(), None);
        folder.create_new("c").unwrap();
        assert_eq!(
            folder.set_aside("c", "b", "-wal").unwrap().as_deref(),
            Some("b-wal")
        );
        folder.remove_ours("b-1").unwrap();
        folder.remove_ours("b-1").unwrap();
        folder.sync().unwrap();
    }
}
