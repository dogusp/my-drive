//! The state folder and the files in it, handled through the folder's descriptor: nothing in
//! it is followed through a symbolic link, new files are 0600 and the folder 0700 whatever the
//! umask, and renames never replace a file, on file systems that cannot promise it themselves
//! too.
//!
//! The way to the folder may hold symbolic links (`~/.local/state` moved to another disk is
//! common): it is resolved once, when the folder is opened, and only the resolved path is used
//! after that. The folder itself and its files may not be links. SQLite opens files by path, so
//! [`Folder::holds`] checks that a path still leads to the file the descriptor shows.

use std::{
    os::fd::OwnedFd,
    path::{Path, PathBuf},
};

use rustix::{
    fs::{AtFlags, FileType, FlockOperation, Mode, OFlags, RenameFlags},
    io::Errno,
};

use crate::{
    error::Error,
    steps::{may_check, may_link, step},
};

/// `statfs`'s types of the file systems that live on another machine, or in another program that
/// may reach one (FUSE: sshfs, rclone): `linux/magic.h` and the file systems' own headers.
const REMOTE_FILE_SYSTEMS: [u32; 10] = [
    0x6969,      // NFS
    0x517b,      // SMB
    0xff53_4d42, // CIFS
    0xfe53_4d42, // SMB 2 and 3
    0x6573_5546, // FUSE
    0x5346_414f, // AFS
    0x7375_7245, // Coda
    0x00c3_6400, // Ceph
    0x0102_1997, // 9p
    0x7461_636f, // OCFS2
];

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

/// An exclusive lock on a file of the folder, held until dropped (or until the process ends).
#[derive(Debug)]
pub(crate) struct Lock {
    _file: OwnedFd,
}

/// What a name in the folder is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Entry {
    /// Nothing.
    Absent,
    /// A regular file of the user's own.
    File,
}

/// Whether a folder with this owner and mode can hold the state folder of `user`. A sticky folder
/// lets nobody rename what is another's, so it is safe however open it is. One its group may write
/// to is not refused: with the common umask 002 every folder is, for the user's own group.
fn parent_is_safe(owner: u32, mode: u32, user: u32) -> bool {
    let anyone_may_write = mode & 0o002 != 0;
    let sticky = mode & 0o1000 != 0;
    (owner == user || owner == 0) && (!anyone_may_write || sticky)
}

fn is_remote_type(kind: impl TryInto<i64>) -> bool {
    // The kernel's type is a signed or unsigned long, by architecture; the numbers are 32 bits.
    let Ok(kind) = kind.try_into() else {
        return true;
    };
    let low = u32::try_from(kind & 0xffff_ffff).unwrap_or(0);
    REMOTE_FILE_SYSTEMS.contains(&low)
}

impl Folder {
    /// Makes the folder if needed (0700, and its parents too, as the XDG base directory rules
    /// ask), resolves the way to it once, and opens it without following a symbolic link, after
    /// checking it is the user's own; makes it 0700 when it is not.
    ///
    /// The parent must belong to the user or to root, and not be one where anybody may rename
    /// what others put there; otherwise the folder could be swapped after it was checked.
    pub(crate) fn open(path: &Path) -> Result<Self, Error> {
        let io_error = |what, source| Error::Io {
            what,
            path: path.to_owned(),
            source,
        };
        let not_ours = || Error::NotOurs {
            path: path.to_owned(),
        };
        let name = path.file_name().ok_or_else(not_ours)?;
        let parent = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        std::os::unix::fs::DirBuilderExt::mode(
            std::fs::DirBuilder::new().recursive(true),
            FOLDER_MODE,
        )
        .create(parent)
        .map_err(|error| io_error("create", error))?;
        let parent = parent
            .canonicalize()
            .map_err(|error| io_error("open", error))?;
        let user = rustix::process::geteuid().as_raw();
        let directory = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let parent_fd = rustix::fs::open(&parent, directory, Mode::empty())
            .map_err(|error| io_error("open", error.into()))?;
        let stat = rustix::fs::fstat(&parent_fd).map_err(|error| io_error("read", error.into()))?;
        if !parent_is_safe(stat.st_uid, stat.st_mode, user) {
            return Err(Error::NotOurs { path: parent });
        }
        match rustix::fs::mkdirat(&parent_fd, name, Mode::from_raw_mode(FOLDER_MODE)) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(error) => return Err(io_error("create", error.into())),
        }
        let fd = match rustix::fs::openat(&parent_fd, name, directory, Mode::empty()) {
            Ok(fd) => fd,
            Err(Errno::LOOP | Errno::NOTDIR) => return Err(not_ours()),
            Err(error) => return Err(io_error("open", error.into())),
        };
        let stat = rustix::fs::fstat(&fd).map_err(|error| io_error("read", error.into()))?;
        if stat.st_uid != user {
            return Err(not_ours());
        }
        if stat.st_mode & 0o7777 != FOLDER_MODE {
            rustix::fs::fchmod(&fd, Mode::from_raw_mode(FOLDER_MODE))
                .map_err(|error| io_error("create", error.into()))?;
        }
        Ok(Self {
            fd,
            path: parent.join(name),
        })
    }

    /// Whether the folder is on a file system that other machines may write to, or that cannot
    /// be told from one.
    pub(crate) fn is_remote(&self) -> Result<bool, Error> {
        let stat = rustix::fs::fstatfs(&self.fd).map_err(|error| Error::Io {
            what: "read",
            path: self.path.clone(),
            source: error.into(),
        })?;
        Ok(is_remote_type(stat.f_type))
    }

    /// Whether the path of `name` leads to the very file the folder's descriptor shows: the way
    /// to the folder was not changed since it was resolved.
    pub(crate) fn holds(&self, name: &str) -> Result<bool, Error> {
        let read = |stat: Result<rustix::fs::Stat, Errno>| {
            stat.map(|stat| (stat.st_dev, stat.st_ino))
                .map_err(|error| self.io_error("read", name, error))
        };
        let by_folder = read(rustix::fs::statat(
            &self.fd,
            name,
            AtFlags::SYMLINK_NOFOLLOW,
        ))?;
        let by_path = read(rustix::fs::lstat(self.file(name)))?;
        Ok(by_folder == by_path)
    }

    /// Takes the exclusive lock of `name`, creating the file when needed; `None` when another
    /// process, or another lock of this one, has it. (`flock`: it goes with the open file, so it
    /// ends with the process however that ends; NFS passes it on to the server.)
    pub(crate) fn lock(&self, name: &str) -> Result<Option<Lock>, Error> {
        loop {
            // Refuses a link, a special file or another user's file under the name.
            self.entry(name)?;
            let file = rustix::fs::openat(
                &self.fd,
                name,
                OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_raw_mode(FILE_MODE),
            )
            .map_err(|error| self.io_error("lock", name, error))?;
            match rustix::fs::flock(&file, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => {}
                Err(Errno::WOULDBLOCK) => return Ok(None),
                Err(Errno::INTR) => continue,
                Err(error) => return Err(self.io_error("lock", name, error)),
            }
            // An account's removal deletes the file while it holds the lock: a lock on a file
            // that is no longer there keeps nobody out.
            let locked =
                rustix::fs::fstat(&file).map_err(|error| self.io_error("lock", name, error))?;
            match rustix::fs::statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(now) if (now.st_dev, now.st_ino) == (locked.st_dev, locked.st_ino) => {
                    return Ok(Some(Lock { _file: file }));
                }
                Ok(_) | Err(Errno::NOENT) => {}
                Err(error) => return Err(self.io_error("lock", name, error)),
            }
        }
    }

    /// The names in the folder that begin with `prefix`.
    pub(crate) fn names(&self, prefix: &str) -> Result<Vec<String>, Error> {
        let fail = |error: Errno| Error::Io {
            what: "read",
            path: self.path.clone(),
            source: error.into(),
        };
        let mut names = Vec::new();
        for entry in rustix::fs::Dir::read_from(&self.fd).map_err(fail)? {
            let entry = entry.map_err(fail)?;
            // Ours are all ASCII.
            if let Ok(name) = entry.file_name().to_str()
                && name.starts_with(prefix)
            {
                names.push(name.to_owned());
            }
        }
        Ok(names)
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

    /// Removes `name` if it is there. Only for names that are ours alone: a database still being
    /// created, the oldest copies set aside, a removed account's files.
    pub(crate) fn remove_ours(&self, name: &str) -> Result<(), Error> {
        match rustix::fs::unlinkat(&self.fd, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => Ok(()),
            Err(error) => Err(self.io_error("remove", name, error)),
        }
    }

    /// Renames `from` to `to`, never replacing anything: `Ok(false)` when `to` exists as another
    /// file, and `Ok(true)` only when `from` was renamed.
    ///
    /// The kernel does this in one call (`RENAME_NOREPLACE`), but NFS, Ceph, 9p, eCryptfs and
    /// FUSE refuse the flag (`EINVAL`). There the file gets `to` as a second name by a hard link,
    /// which never replaces either, and then loses `from`. A crash between the two leaves both
    /// names on one file; renaming again finishes it. Without hard links it is looked whether
    /// `to` is free, and then renamed: nobody can take the name in between, since the folder is the
    /// user's alone and the account is locked.
    pub(crate) fn rename_new(&self, from: &str, to: &str) -> Result<bool, Error> {
        let fail = |error| self.io_error("rename", from, error);
        if may_check() {
            match rustix::fs::renameat_with(&self.fd, from, &self.fd, to, RenameFlags::NOREPLACE) {
                Ok(()) => return Ok(true),
                Err(Errno::EXIST) => return self.finish_rename(from, to),
                Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => {}
                Err(error) => return Err(fail(error)),
            }
        }
        if may_link() {
            match rustix::fs::linkat(&self.fd, from, &self.fd, to, AtFlags::empty()) {
                Ok(()) => {
                    step("remove the old name")?;
                    self.remove_ours(from)?;
                    return Ok(true);
                }
                Err(Errno::EXIST) => return self.finish_rename(from, to),
                // The ways a file system says that it has no hard links, or no more for this
                // file.
                Err(
                    Errno::PERM
                    | Errno::INVAL
                    | Errno::NOSYS
                    | Errno::OPNOTSUPP
                    | Errno::NOTTY
                    | Errno::MLINK,
                ) => {}
                Err(error) => return Err(fail(error)),
            }
        }
        if self.is_taken(to, &[])? {
            return self.finish_rename(from, to);
        }
        rustix::fs::renameat(&self.fd, from, &self.fd, to).map_err(fail)?;
        Ok(true)
    }

    /// `to` exists: whether it is `from` itself, linked by a rename that was cut short, which is
    /// then finished.
    fn finish_rename(&self, from: &str, to: &str) -> Result<bool, Error> {
        if !self.is_one_file(from, to)? {
            return Ok(false);
        }
        self.remove_ours(from)?;
        Ok(true)
    }

    /// Whether `a` and `b` are two names of one file. A file system that numbers files by their
    /// path (some FUSE ones) hides it, and then the answer is no.
    pub(crate) fn is_one_file(&self, a: &str, b: &str) -> Result<bool, Error> {
        let mut files = [None, None];
        for (file, name) in files.iter_mut().zip([a, b]) {
            match rustix::fs::statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW) {
                // Without a number, or with only one name, it cannot be shown.
                Ok(stat) if stat.st_ino != 0 && stat.st_nlink >= 2 => {
                    *file = Some((stat.st_dev, stat.st_ino));
                }
                Ok(_) | Err(Errno::NOENT) => return Ok(false),
                Err(error) => return Err(self.io_error("read", name, error)),
            }
        }
        Ok(files[0] == files[1])
    }

    /// Whether there is a `name`, or one with one of `suffixes` after it.
    pub(crate) fn is_taken(&self, name: &str, suffixes: &[&str]) -> Result<bool, Error> {
        for suffix in std::iter::once(&"").chain(suffixes) {
            let name = format!("{name}{suffix}");
            match rustix::fs::statat(&self.fd, &name, AtFlags::SYMLINK_NOFOLLOW) {
                Err(Errno::NOENT) => {}
                Ok(_) => return Ok(true),
                Err(error) => return Err(self.io_error("read", &name, error)),
            }
        }
        Ok(false)
    }

    /// The first of `to`, `to-1`, `to-2`… (from number `first`) that nothing has, neither itself
    /// nor with one of `suffixes`.
    pub(crate) fn free_name(
        &self,
        to: &str,
        first: u32,
        suffixes: &[&str],
    ) -> Result<String, Error> {
        for number in (first..=u32::MAX).take(1000) {
            let name = if number == 0 {
                to.to_owned()
            } else {
                format!("{to}-{number}")
            };
            if !self.is_taken(&name, suffixes)? {
                return Ok(name);
            }
        }
        Err(self.io_error("rename", to, Errno::EXIST))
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
    use crate::steps::{Renames, rename_as};

    #[test]
    fn the_way_to_the_folder_may_be_a_link_but_not_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = dir.path().join("other disk");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.path().join("local-state")).unwrap();
        let folder = Folder::open(&dir.path().join("local-state/my-drive/state")).unwrap();
        // What is used afterwards has no link in it.
        let real = elsewhere.canonicalize().unwrap().join("my-drive/state");
        assert_eq!(folder.file("x"), real.join("x"));
        folder.create_new("x").unwrap();
        assert!(folder.holds("x").unwrap());

        // The folder is swapped for another one after it was opened: the path no longer leads
        // to what the descriptor shows.
        std::fs::rename(&real, elsewhere.join("moved")).unwrap();
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join("x"), "another").unwrap();
        assert!(!folder.holds("x").unwrap());

        // A folder where anybody may swap the state folder is refused, as is another user's.
        let open_to_all = dir.path().join("open");
        std::fs::create_dir(&open_to_all).unwrap();
        std::fs::set_permissions(&open_to_all, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(matches!(
            Folder::open(&open_to_all.join("state")),
            Err(Error::NotOurs { .. })
        ));
        for (owner, mode, safe) in [
            (1000, 0o700, true),
            (1000, 0o775, true),
            (0, 0o755, true),
            (0, 0o1777, true),
            (1000, 0o777, false),
            (1001, 0o755, false),
        ] {
            assert_eq!(parent_is_safe(owner, mode, 1000), safe, "{owner} {mode:o}");
        }
    }

    #[test]
    fn file_systems_of_other_machines_are_told_apart() {
        // ext4, Btrfs, XFS, tmpfs, overlayfs.
        for local in [
            0xef53_i64,
            0x9123_683e,
            0x5846_5342,
            0x0102_1994,
            0x794c_7630,
        ] {
            assert!(!is_remote_type(local), "{local:#x}");
        }
        // NFS, SMB 3 as an unsigned and as a sign-extended long, FUSE.
        for remote in [0x6969_i64, 0xfe53_4d42, -28_095_166, 0x6573_5546] {
            assert!(is_remote_type(remote), "{remote:#x}");
        }
    }

    #[test]
    fn a_lock_keeps_others_out_until_it_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let folder = Folder::open(&dir.path().join("state")).unwrap();
        let lock = folder.lock("a.lock").unwrap().unwrap();
        assert!(folder.lock("a.lock").unwrap().is_none());
        assert!(folder.lock("b.lock").unwrap().is_some());
        // The file is removed while locked: whoever comes next locks a new file.
        folder.remove_ours("a.lock").unwrap();
        let next = folder.lock("a.lock").unwrap().unwrap();
        drop(lock);
        assert!(folder.lock("a.lock").unwrap().is_none());
        drop(next);
        assert!(folder.lock("a.lock").unwrap().is_some());
        std::os::unix::fs::symlink("/dev/null", dir.path().join("state/c.lock")).unwrap();
        assert!(matches!(folder.lock("c.lock"), Err(Error::NotOurs { .. })));
    }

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
        for renames in [Renames::Checked, Renames::Linked, Renames::Looked] {
            rename_as(renames);
            std::fs::write(folder.file("a"), "a").unwrap();
            assert!(!folder.rename_new("a", "b").unwrap(), "{renames:?}");
            assert_eq!(std::fs::read(folder.file("b")).unwrap(), b"");
            assert!(folder.rename_new("a", "d").unwrap(), "{renames:?}");
            assert!(folder.rename_new("a", "e").is_err(), "{renames:?}");
            assert_eq!(std::fs::read(folder.file("d")).unwrap(), b"a");
            // Cut short after the link: the same rename again finishes it.
            std::fs::hard_link(folder.file("d"), folder.file("a")).unwrap();
            assert!(folder.rename_new("d", "a").unwrap(), "{renames:?}");
            assert_eq!(folder.entry("d").unwrap(), Entry::Absent);
            assert_eq!(std::fs::read(folder.file("a")).unwrap(), b"a");
        }
        rename_as(Renames::Checked);
        assert_eq!(folder.free_name("c", 0, &["-wal"]).unwrap(), "c");
        assert_eq!(folder.free_name("b", 0, &["-wal"]).unwrap(), "b-1");
        // A name is taken as well when only a file beside it is there.
        folder.create_new("b-1-wal").unwrap();
        assert_eq!(folder.free_name("b", 0, &["-wal"]).unwrap(), "b-2");
        assert_eq!(folder.free_name("b", 0, &[]).unwrap(), "b-1");
        let mut names = folder.names("b").unwrap();
        names.sort();
        assert_eq!(names, ["b", "b-1-wal"]);
        folder.remove_ours("b-1-wal").unwrap();
        folder.remove_ours("b-1-wal").unwrap();
        folder.sync().unwrap();
    }
}
