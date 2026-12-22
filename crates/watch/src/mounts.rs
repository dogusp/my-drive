//! Mounts inside the sync folder. inotify says nothing when a disk is mounted on a folder or
//! unmounted from it, but the kernel wakes whoever polls `/proc/self/mountinfo`.

use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs::File,
    io::{self, Read, Seek},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::ffi::OsStringExt,
    },
    path::{Path, PathBuf},
};

/// The mount table, open for polling.
#[derive(Debug)]
pub(crate) struct Mounts {
    table: File,
    /// The sync folder with every link resolved, as the table names it.
    root: PathBuf,
}

impl Mounts {
    pub(crate) fn open(root: PathBuf) -> io::Result<Self> {
        Ok(Self {
            table: File::open("/proc/self/mountinfo")?,
            root,
        })
    }

    /// The mount points below the sync folder, relative to it.
    pub(crate) fn below_root(&mut self) -> io::Result<BTreeSet<PathBuf>> {
        let mut table = Vec::new();
        self.table.rewind()?;
        self.table.read_to_end(&mut table)?;
        Ok(parse(&table, &self.root))
    }

    /// Reports `POLLPRI` when the table changed since the last poll.
    pub(crate) fn fd(&self) -> BorrowedFd<'_> {
        self.table.as_fd()
    }
}

/// The mount point is the fifth field of a line (`proc_pid_mountinfo(5)`).
fn parse(table: &[u8], root: &Path) -> BTreeSet<PathBuf> {
    table
        .split(|byte| *byte == b'\n')
        .filter_map(|line| line.split(|byte| *byte == b' ').nth(4))
        .filter_map(|field| {
            let point = PathBuf::from(OsString::from_vec(unescape(field)));
            let below = point.strip_prefix(root).ok()?;
            (!below.as_os_str().is_empty()).then(|| below.to_owned())
        })
        .collect()
}

/// The table writes space, tab, newline and backslash as `\` and three octal digits.
fn unescape(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut rest = field;
    while let Some((&byte, after)) = rest.split_first() {
        rest = after;
        if let (
            b'\\',
            [
                a @ b'0'..=b'3',
                b @ b'0'..=b'7',
                c @ b'0'..=b'7',
                after @ ..,
            ],
        ) = (byte, after)
        {
            out.push(((a - b'0') << 6) | ((b - b'0') << 3) | (c - b'0'));
            rest = after;
        } else {
            out.push(byte);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_points_below_the_root_are_found() {
        let table = b"22 1 0:21 / / rw - ext4 /dev/a rw\n\
            30 22 0:30 / /home/u/Drive rw - ext4 /dev/b rw\n\
            31 30 0:31 / /home/u/Drive/my\\040disk\\134x rw,noexec shared:1 - ext4 /dev/c rw\n\
            32 30 0:32 / /home/u/Drive2/other rw - ext4 /dev/d rw\n\
            broken line\n";
        let found = parse(table, Path::new("/home/u/Drive"));
        assert_eq!(found, BTreeSet::from([PathBuf::from("my disk\\x")]));
    }

    #[test]
    fn a_stray_backslash_stays() {
        assert_eq!(unescape(b"a\\9\\0"), b"a\\9\\0");
        assert_eq!(unescape(b"\\011\\"), b"\t\\");
    }

    #[test]
    fn the_real_table_reads() {
        let mut mounts = Mounts::open(PathBuf::from("/")).unwrap();
        assert!(mounts.below_root().unwrap().contains(Path::new("proc")));
    }
}
