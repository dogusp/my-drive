//! The daemon's command line. The daemon is started by D-Bus activation or its systemd unit
//! with no arguments; the options exist for people at a terminal.

use std::ffi::OsString;

/// What the command line asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Run the daemon (no arguments).
    Run,
    /// Print [`help`] and exit.
    Help,
    /// Print the version and exit.
    Version,
}

/// A command line the daemon does not accept.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum UsageError {
    /// An argument that is not an option of the daemon.
    #[error("unknown argument `{0}`")]
    Unknown(String),
    /// More than one option; the daemon takes at most one.
    #[error("too many arguments: the daemon takes at most one option")]
    TooMany,
}

/// Reads the arguments that follow the program's name.
///
/// # Errors
///
/// [`UsageError`] for anything but no arguments, `-h`/`--help` or `-V`/`--version`. An unknown
/// argument is reported lossily converted to UTF-8 and with control characters escaped, so it
/// cannot change the terminal.
pub fn parse(arguments: impl IntoIterator<Item = OsString>) -> Result<Command, UsageError> {
    let mut arguments = arguments.into_iter();
    let Some(first) = arguments.next() else {
        return Ok(Command::Run);
    };
    let command = match first.to_str() {
        Some("-h" | "--help") => Command::Help,
        Some("-V" | "--version") => Command::Version,
        _ => {
            let shown = first.to_string_lossy().escape_debug().to_string();
            return Err(UsageError::Unknown(shown));
        }
    };
    if arguments.next().is_some() {
        return Err(UsageError::TooMany);
    }
    Ok(command)
}

/// The text `--help` prints.
#[must_use]
pub fn help() -> String {
    format!(
        "my-drived {version}
The my-drive daemon: it keeps your cloud drives in sync and serves the my-drive window and
command-line tool over the D-Bus session bus. D-Bus activation or the systemd user unit
my-drived.service starts it; there is no need to start it by hand.

Usage: my-drived [--help | --version]

Options:
  -h, --help     Show this help and exit
  -V, --version  Show the version and exit

Environment:
  {log_variable}   What to log: a level (off, error, warn, info, debug, trace) or tracing
                 directives; \"info\" when unset. Directives without a level of their
                 own silence every other target: write \"info,my_drived=debug\", not
                 \"my_drived=debug\". Other libraries log at \"info\" at most, whatever
                 is asked.

Exit status:
  {success}  stopped normally (SIGTERM, SIGINT or the end of the session)
  {failure}  failed; the reason is logged
  {usage}  wrong command-line arguments
  {running}  another my-drived already runs in this session
",
        version = crate::VERSION,
        log_variable = my_drive_log::ENV_VAR,
        success = crate::exit::Status::Success.code(),
        failure = crate::exit::Status::Failure.code(),
        usage = crate::exit::Status::Usage.code(),
        running = crate::exit::Status::AlreadyRunning.code(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_strs(arguments: &[&str]) -> Result<Command, UsageError> {
        parse(arguments.iter().map(OsString::from))
    }

    #[test]
    fn no_arguments_runs_the_daemon() {
        assert_eq!(parse_strs(&[]), Ok(Command::Run));
    }

    #[test]
    fn short_and_long_options_are_accepted() {
        assert_eq!(parse_strs(&["-h"]), Ok(Command::Help));
        assert_eq!(parse_strs(&["--help"]), Ok(Command::Help));
        assert_eq!(parse_strs(&["-V"]), Ok(Command::Version));
        assert_eq!(parse_strs(&["--version"]), Ok(Command::Version));
    }

    #[test]
    fn anything_else_is_a_usage_error() {
        assert_eq!(
            parse_strs(&["--verbose"]),
            Err(UsageError::Unknown("--verbose".to_owned()))
        );
        assert_eq!(
            parse_strs(&["run"]),
            Err(UsageError::Unknown("run".to_owned()))
        );
        assert_eq!(
            parse_strs(&["--help", "--version"]),
            Err(UsageError::TooMany)
        );
        assert_eq!(parse_strs(&["-V", "extra"]), Err(UsageError::TooMany));
    }

    #[test]
    fn unknown_arguments_are_shown_escaped() {
        let error = parse_strs(&["\u{1b}[2J"]).unwrap_err();
        assert_eq!(error.to_string(), "unknown argument `\\u{1b}[2J`");
    }

    #[test]
    fn arguments_that_are_not_utf8_are_reported() {
        use std::os::unix::ffi::OsStringExt;
        let error = parse([OsString::from_vec(vec![b'-', 0xff])]).unwrap_err();
        assert_eq!(error, UsageError::Unknown("-\u{fffd}".to_owned()));
    }

    #[test]
    fn the_help_documents_the_options_and_the_exit_statuses() {
        let text = help();
        assert!(text.starts_with(&format!("my-drived {}\n", crate::VERSION)));
        for expected in [
            "--help",
            "--version",
            "MY_DRIVE_LOG",
            "info,my_drived=debug",
            "  3  another my-drived",
        ] {
            assert!(text.contains(expected), "missing {expected:?}");
        }
    }
}
