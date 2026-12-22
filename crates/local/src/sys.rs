//! The three system calls no crate wraps safely: a lease on a file, and the UUID of a mounted file
//! system asked in two ways. The only unsafe code of this crate.

#![allow(
    unsafe_code,
    reason = "each block says why it is sound; everything outside sees safe functions"
)]

use std::os::fd::{AsFd, AsRawFd as _, OwnedFd};

use rustix::{
    io::Errno,
    ioctl::{Getter, Opcode, ioctl, opcode},
};

/// `F_SETSIG` (`asm-generic/fcntl.h`); libc has it for some systems only.
const F_SETSIG: libc::c_int = 10;

/// `fcntl` with a number as its argument.
fn number(file: impl AsFd, command: libc::c_int, argument: libc::c_int) -> Result<i32, Errno> {
    // SAFETY: the descriptor is open for as long as it is borrowed, and the commands this module
    // gives (F_SETSIG, F_SETLEASE, F_GETLEASE) take a number or nothing, never a pointer.
    let answer = unsafe { libc::fcntl(file.as_fd().as_raw_fd(), command, argument) };
    if answer == -1 {
        Err(Errno::from_io_error(&std::io::Error::last_os_error()).unwrap_or(Errno::IO))
    } else {
        Ok(answer)
    }
}

/// A read lease on a file: while it is held no program has the file open for writing, and one that
/// tries waits until it is let go (at most `/proc/sys/fs/lease-break-time`, 45 seconds).
#[derive(Debug)]
pub(crate) struct Lease {
    file: OwnedFd,
}

/// What asking for a lease gave.
#[derive(Debug)]
pub(crate) enum Asked {
    Held(Lease),
    /// A program has the file open for writing.
    InUse,
    /// The file system or the system gives no leases on it.
    Impossible,
}

impl Lease {
    /// Asks for a lease on `file`, open for reading only.
    pub(crate) fn ask(file: OwnedFd) -> Asked {
        // The kernel tells the holder with a signal when somebody waits, and the usual one (SIGIO)
        // ends the process. This one is ignored unless a program asks for it.
        if number(&file, F_SETSIG, libc::SIGURG).is_err() {
            return Asked::Impossible;
        }
        match number(&file, libc::F_SETLEASE, libc::F_RDLCK) {
            Ok(_) => Asked::Held(Self { file }),
            Err(Errno::AGAIN) => Asked::InUse,
            Err(_) => Asked::Impossible,
        }
    }

    /// Whether it still keeps every writer out; if not, one waits for it to be let go (or waited
    /// too long) and has the file, wherever it is by then.
    pub(crate) fn is_whole(&self) -> bool {
        number(&self.file, libc::F_GETLEASE, 0) == Ok(libc::F_RDLCK)
    }

    /// Lets go. Said, not left to closing the file: a child process started at this moment holds
    /// a copy of the descriptor until it runs its own program.
    pub(crate) fn release(self) {
        // It cannot fail for a lease that is held, and closing the file ends it all the same.
        let _ = number(&self.file, libc::F_SETLEASE, libc::F_UNLCK);
    }
}

/// `struct fsuuid2` (`linux/fs.h`).
#[repr(C)]
struct FsUuid {
    len: u8,
    uuid: [u8; 16],
}

/// `struct xfs_fsop_geom_v1` (`xfs_fs.h`): 64 bytes of sizes, the UUID, and 32 more of sizes.
#[repr(C, align(8))]
struct XfsGeometry {
    sizes: [u8; 64],
    uuid: [u8; 16],
    more: [u8; 32],
}

const GET_UUID: Opcode = opcode::read::<FsUuid>(0x15, 0);
const XFS_GEOMETRY: Opcode = opcode::read::<XfsGeometry>(b'X', 100);

/// The UUID of the file system `folder` (open for reading) is on. `None` where the kernel does not
/// say: before 6.9, but for XFS.
pub(crate) fn disk_uuid(folder: impl AsFd, is_xfs: bool) -> Option<[u8; 16]> {
    // SAFETY: `linux/fs.h` defines the opcode by `_IOR(0x15, 0, struct fsuuid2)`, whose layout
    // `FsUuid` has: the kernel writes that many bytes and nothing else, and any bytes are valid.
    let general = unsafe { ioctl(&folder, Getter::<GET_UUID, FsUuid>::new()) };
    let uuid = match general {
        Ok(answer) if answer.len == 16 => Some(answer.uuid),
        _ if is_xfs => {
            // SAFETY: as above, by `_IOR('X', 100, struct xfs_fsop_geom_v1)`, asked of XFS only.
            unsafe { ioctl(&folder, Getter::<XFS_GEOMETRY, XfsGeometry>::new()) }
                .ok()
                .map(|answer| answer.uuid)
        }
        _ => None,
    };
    uuid.filter(|uuid| *uuid != [0; 16])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_opcodes_are_the_kernels() {
        assert_eq!(size_of::<XfsGeometry>(), 112);
        assert_eq!(size_of::<FsUuid>(), 17);
        // `_IOC_READ` is another bit on some architectures.
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        {
            assert_eq!(GET_UUID, 0x8011_1500);
            assert_eq!(XFS_GEOMETRY, 0x8070_5864);
        }
    }

    #[test]
    fn a_lease_says_whether_somebody_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x");
        let writer = std::fs::File::create(&path).unwrap();
        let open = || OwnedFd::from(std::fs::File::open(&path).unwrap());
        assert!(matches!(Lease::ask(open()), Asked::InUse));
        drop(writer);
        let Asked::Held(lease) = Lease::ask(open()) else {
            panic!("no lease")
        };
        assert!(lease.is_whole());
        let waiting = {
            let path = path.clone();
            std::thread::spawn(move || std::fs::File::options().write(true).open(path).unwrap())
        };
        // Taken away by the writer, which waits; this process gets a signal and lives.
        while lease.is_whole() {
            std::thread::yield_now();
        }
        lease.release();
        drop(waiting.join().unwrap());
    }
}
