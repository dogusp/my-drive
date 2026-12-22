//! Which file systems a sync root can be on.

use std::os::fd::AsFd;

use rustix::io::Errno;

/// What a file system is to my-drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    /// It has inodes that stay, birth times, and renames that replace nothing. Whether its id
    /// (`f_fsid`) is made from something on the disk, or is the device number, which can be
    /// another after a restart.
    Good { stable_id: bool },
    /// In memory: gone after a restart.
    Volatile,
    /// On another machine, or served by a program: changes made elsewhere are not seen.
    Remote,
    /// Its inodes or names are not what my-drive needs.
    Unsuitable,
}

/// A mounted file system.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FileSystem {
    pub(crate) kind: Kind,
    pub(crate) name: &'static str,
    pub(crate) id: u64,
}

impl FileSystem {
    pub(crate) fn of(fd: impl AsFd) -> Result<Self, Errno> {
        let fd = fd.as_fd();
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the magic numbers are 32 bits, sign-extended on some architectures"
        )]
        let magic = rustix::fs::fstatfs(fd)?.f_type as u32;
        let (kind, name) = classify(magic);
        Ok(Self {
            kind,
            name,
            id: rustix::fs::fstatvfs(fd)?.f_fsid,
        })
    }
}

/// By `statfs`'s type (`linux/magic.h` and the file systems' own headers). What is not known to
/// have all my-drive needs is unsuitable.
///
/// XFS and F2FS fill `f_fsid` with the device number, the others here with (part of) the UUID on
/// the disk.
fn classify(magic: u32) -> (Kind, &'static str) {
    const STABLE: Kind = Kind::Good { stable_id: true };
    const BY_DEVICE: Kind = Kind::Good { stable_id: false };
    match magic {
        0xef53 => (STABLE, "ext4"),
        0x9123_683e => (STABLE, "Btrfs"),
        0xca45_1a4e => (STABLE, "bcachefs"),
        0x2fc1_2fc1 => (STABLE, "ZFS"),
        0x5846_5342 => (BY_DEVICE, "XFS"),
        0xf2f5_2010 => (BY_DEVICE, "F2FS"),
        0x0102_1994 => (Kind::Volatile, "tmpfs"),
        0x8584_58f6 => (Kind::Volatile, "ramfs"),
        0x6969 => (Kind::Remote, "NFS"),
        0x517b | 0xff53_4d42 | 0xfe53_4d42 => (Kind::Remote, "SMB"),
        0x6573_5546 => (Kind::Remote, "FUSE"),
        0x5346_414f | 0x6b41_4653 => (Kind::Remote, "AFS"),
        0x7375_7245 => (Kind::Remote, "Coda"),
        0x00c3_6400 => (Kind::Remote, "Ceph"),
        0x0102_1997 => (Kind::Remote, "9p"),
        0x7461_636f => (Kind::Remote, "OCFS2"),
        0x0116_1970 => (Kind::Remote, "GFS2"),
        0x786f_4256 => (Kind::Remote, "VirtualBox shared folder"),
        0x9fa0 | 0x6265_6572 | 0x6462_6720 | 0x6367_7270 | 0x0027_e0eb | 0x1cd1 => {
            (Kind::Remote, "a system folder")
        }
        0x4d44 => (Kind::Unsuitable, "FAT"),
        0x2011_bab0 => (Kind::Unsuitable, "exFAT"),
        0x5346_544e | 0x7366_746e => (Kind::Unsuitable, "NTFS"),
        0x794c_7630 => (Kind::Unsuitable, "OverlayFS"),
        0xf15f => (Kind::Unsuitable, "eCryptfs"),
        _ => (Kind::Unsuitable, "an unknown file system"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_file_systems_known_to_be_good_are() {
        assert_eq!(classify(0xef53).0, Kind::Good { stable_id: true });
        assert_eq!(classify(0x5846_5342).0, Kind::Good { stable_id: false });
        assert_eq!(classify(0x6573_5546).0, Kind::Remote);
        assert_eq!(classify(0x4d44).0, Kind::Unsuitable);
        assert_eq!(classify(0x1234_5678).0, Kind::Unsuitable);
    }
}
