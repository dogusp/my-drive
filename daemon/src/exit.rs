//! The daemon's exit statuses. They are part of its interface: the systemd user unit and
//! scripts tell "already running" from a failure by them, so a value never changes meaning.

use std::process::ExitCode;

/// How the daemon ended, as its exit status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Status {
    /// Stopped normally: by `SIGTERM` or `SIGINT`, at the end of the session, or after
    /// `--help` or `--version`.
    Success = 0,
    /// Failed; the reason is logged.
    Failure = 1,
    /// The command line was wrong; the reason is printed.
    Usage = 2,
    /// Another daemon already owns the bus name in this session. Owning the name is the lock
    /// that keeps one daemon per session, so this is not a fault and must not be retried.
    AlreadyRunning = 3,
    /// The account file was written by a newer my-drive (`version` above this build's). The
    /// daemon never overwrites it; restarting cannot help, only a newer my-drive or moving the
    /// file away (ARCHITECTURE §4, "The core in M1").
    NewerState = 4,
}

impl Status {
    /// The numeric exit status.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }
}

impl From<Status> for ExitCode {
    fn from(status: Status) -> Self {
        ExitCode::from(status.code())
    }
}

#[cfg(test)]
mod tests {
    use super::Status;

    #[test]
    fn the_codes_never_change_and_never_collide() {
        let all = [
            Status::Success,
            Status::Failure,
            Status::Usage,
            Status::AlreadyRunning,
            Status::NewerState,
        ];
        assert_eq!(all.map(Status::code), [0, 1, 2, 3, 4]);
    }
}
