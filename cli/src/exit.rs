//! The program's exit statuses. Scripts decide by them, so a value never changes meaning.

use std::process::ExitCode;

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Status {
    /// What was asked for was printed.
    Success = 0,
    /// It failed; the reason is printed.
    Failure = 1,
    /// The command line was wrong.
    Usage = 2,
    /// The daemon could not be reached or started, or the program answering in its place is not
    /// ours.
    NoDaemon = 3,
    /// There is no such account or folder.
    NotFound = 4,
    /// Nothing of the drive was read yet: asking again later may work.
    NotReady = 5,
}

impl From<Status> for ExitCode {
    fn from(status: Status) -> Self {
        ExitCode::from(status as u8)
    }
}

#[cfg(test)]
mod tests {
    use super::Status;

    #[test]
    fn the_codes_never_change() {
        let all = [
            Status::Success,
            Status::Failure,
            Status::Usage,
            Status::NoDaemon,
            Status::NotFound,
            Status::NotReady,
        ];
        assert_eq!(all.map(|status| status as u8), [0, 1, 2, 3, 4, 5]);
    }
}
