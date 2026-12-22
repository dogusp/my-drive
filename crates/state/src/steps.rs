//! Named steps of what the crate does to files, where a test can stop it: as a crash (the
//! function never returns, no clean-up runs) or as a full disk (the step fails). In a shipped
//! program [`step`] does nothing.

use crate::error::Error;

/// How a test stops at a step.
#[cfg(any(test, feature = "fuzzing"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// A panic with [`Crashed`]: what a killed process leaves.
    Crash,
    /// The step fails as it does on a full disk.
    DiskFull,
}

/// The payload of a [`Stop::Crash`] panic: the step it stopped at.
#[cfg(any(test, feature = "fuzzing"))]
#[derive(Debug, Clone, Copy)]
pub struct Crashed(pub &'static str);

#[cfg(any(test, feature = "fuzzing"))]
thread_local! {
    static PLAN: std::cell::Cell<Option<(u32, Stop)>> = const { std::cell::Cell::new(None) };
}

/// Stops this thread at the `after`th step from now (0 is the next one).
#[cfg(any(test, feature = "fuzzing"))]
pub fn stop_after(after: u32, how: Stop) {
    PLAN.set(Some((after, how)));
}

/// Forgets a stop that was not reached; whether there was one.
#[cfg(any(test, feature = "fuzzing"))]
#[must_use]
pub fn never_stopped() -> bool {
    PLAN.take().is_some()
}

/// About to do `what`.
#[cfg(any(test, feature = "fuzzing"))]
pub(crate) fn step(what: &'static str) -> Result<(), Error> {
    match PLAN.get() {
        None => Ok(()),
        Some((0, how)) => {
            PLAN.set(None);
            match how {
                Stop::Crash => std::panic::panic_any(Crashed(what)),
                Stop::DiskFull => Err(Error::Io {
                    what,
                    path: std::path::PathBuf::from("a file of the test"),
                    source: std::io::ErrorKind::StorageFull.into(),
                }),
            }
        }
        Some((left, how)) => {
            PLAN.set(Some((left - 1, how)));
            Ok(())
        }
    }
}

#[cfg(not(any(test, feature = "fuzzing")))]
#[inline]
#[allow(
    clippy::unnecessary_wraps,
    reason = "the same shape as the one tests use"
)]
pub(crate) fn step(_what: &'static str) -> Result<(), Error> {
    Ok(())
}

/// What the file system can do towards renaming without replacing a file, in a test
/// (`Folder::rename_new`).
#[cfg(any(test, feature = "fuzzing"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Renames {
    /// The kernel checks, in the one call that renames.
    Checked,
    /// Not that, but hard links, which never replace (NFS, some FUSE file systems).
    Linked,
    /// Neither.
    Looked,
}

#[cfg(any(test, feature = "fuzzing"))]
thread_local! {
    static RENAMES: std::cell::Cell<Renames> = const { std::cell::Cell::new(Renames::Checked) };
}

/// Makes this thread's renames as on a file system that can do no more than `renames`.
#[cfg(any(test, feature = "fuzzing"))]
pub fn rename_as(renames: Renames) {
    RENAMES.set(renames);
}

/// Whether to try the kernel's own check; always, but in a test.
pub(crate) fn may_check() -> bool {
    #[cfg(any(test, feature = "fuzzing"))]
    return RENAMES.get() == Renames::Checked;
    #[cfg(not(any(test, feature = "fuzzing")))]
    true
}

/// Whether to try hard links; always, but in a test.
pub(crate) fn may_link() -> bool {
    #[cfg(any(test, feature = "fuzzing"))]
    return RENAMES.get() != Renames::Looked;
    #[cfg(not(any(test, feature = "fuzzing")))]
    true
}
