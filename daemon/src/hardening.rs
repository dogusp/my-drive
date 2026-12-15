//! Process protections the daemon takes before anything else (ARCHITECTURE §12).

use std::io;

use rustix::process::{DumpableBehavior, set_dumpable_behavior};

/// Marks the process as not dumpable (`prctl(PR_SET_DUMPABLE, 0)`).
///
/// A crash then leaves no core dump that could hold a token for systemd-coredump or ABRT to
/// keep or upload, other processes of the same user cannot attach to it with `ptrace`, and its
/// `/proc/<pid>` files belong to root, so its memory and environment cannot be read through
/// them. The systemd unit adds `LimitCORE=0` on top.
///
/// The kernel resets the attribute when the process changes its user or group ids, which the
/// daemon never does, and a program it starts with `execve` gets a fresh one, which is right:
/// that program holds none of the daemon's memory. Call this once, at start, before any secret
/// is in memory.
///
/// # Errors
///
/// The error of `prctl`; the daemon refuses to run then, as a crash could leak secrets.
pub fn disable_core_dumps() -> io::Result<()> {
    set_dumpable_behavior(DumpableBehavior::NotDumpable).map_err(io::Error::from)
}
