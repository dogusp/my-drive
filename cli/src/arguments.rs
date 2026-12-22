//! The command line.

use std::ffi::OsString;

use my_drive_log::escape;

/// The deepest `--depth`; far more levels than OneDrive's 400 characters of path hold in practice.
pub(crate) const DEPTH_MAX: u32 = 200;

/// What the command line asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Command {
    /// Print [`help`].
    Help,
    /// Print the version.
    Version,
    /// List the accounts.
    Accounts { json: bool },
    /// Show the folders of an account.
    Folders(Folders),
}

/// `my-drive-cli folders`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Folders {
    /// The account's name, e-mail address or id; `None`: the only one.
    pub(crate) account: Option<String>,
    /// The folder, one name per level; empty: the top level.
    pub(crate) path: Vec<String>,
    /// How many levels below it are shown.
    pub(crate) depth: u32,
    pub(crate) json: bool,
}

/// A command line the program does not accept. Arguments are shown escaped, so none can change
/// the terminal.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum UsageError {
    #[error("no command given")]
    NoCommand,
    #[error("unknown command `{0}`")]
    UnknownCommand(String),
    #[error("unknown option `{0}`")]
    UnknownOption(String),
    #[error("unexpected argument `{0}`")]
    TooMany(String),
    #[error("`--depth` needs a number from 1 to {DEPTH_MAX}")]
    Depth,
    #[error("the argument `{0}` is not valid UTF-8")]
    NotUtf8(String),
}

/// Reads the arguments that follow the program's name.
pub(crate) fn parse(arguments: impl IntoIterator<Item = OsString>) -> Result<Command, UsageError> {
    let mut arguments = arguments
        .into_iter()
        .map(|argument| {
            argument
                .into_string()
                .map_err(|argument| UsageError::NotUtf8(escape(&argument.to_string_lossy())))
        })
        .collect::<Result<Vec<_>, _>>()?
        .into_iter();
    let command = arguments.next().ok_or(UsageError::NoCommand)?;
    let is_folders = match command.as_str() {
        "-h" | "--help" | "help" => return Ok(Command::Help),
        "-V" | "--version" => return Ok(Command::Version),
        "accounts" => false,
        "folders" => true,
        option if option.starts_with('-') => {
            return Err(UsageError::UnknownOption(escape(option)));
        }
        other => return Err(UsageError::UnknownCommand(escape(other))),
    };
    let mut json = false;
    let mut depth = 1;
    let mut names = Vec::new();
    // After `--` everything is a name, also what starts with a dash.
    let mut only_names = false;
    while let Some(argument) = arguments.next() {
        if only_names || !argument.starts_with('-') {
            names.push(argument);
            continue;
        }
        match argument.as_str() {
            "--" => only_names = true,
            "-h" | "--help" => return Ok(Command::Help),
            "--json" => json = true,
            "--depth" if is_folders => {
                depth = parse_depth(&arguments.next().ok_or(UsageError::Depth)?)?;
            }
            option => match option.strip_prefix("--depth=") {
                Some(value) if is_folders => depth = parse_depth(value)?,
                _ => return Err(UsageError::UnknownOption(escape(option))),
            },
        }
    }
    let mut names = names.into_iter().peekable();
    if !is_folders {
        return match names.next() {
            None => Ok(Command::Accounts { json }),
            Some(extra) => Err(UsageError::TooMany(escape(&extra))),
        };
    }
    // `/…` can only be meant as a path, so with one account its name may be left out.
    let account = names.next_if(|name| !name.starts_with('/'));
    let path = names.next().map_or_else(Vec::new, |path| {
        path.split('/')
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect()
    });
    if let Some(extra) = names.next() {
        return Err(UsageError::TooMany(escape(&extra)));
    }
    Ok(Command::Folders(Folders {
        account,
        path,
        depth,
        json,
    }))
}

fn parse_depth(text: &str) -> Result<u32, UsageError> {
    text.parse()
        .ok()
        .filter(|depth| (1..=DEPTH_MAX).contains(depth))
        .ok_or(UsageError::Depth)
}

/// The text `--help` prints.
pub(crate) fn help() -> String {
    format!(
        "my-drive-cli {version}
The my-drive command line. It asks the my-drive service, which is started when needed, and works
without a desktop.

Usage:
  my-drive-cli accounts [--json]
  my-drive-cli folders [ACCOUNT] [PATH] [--depth N] [--json]

Commands:
  accounts  List the accounts
  folders   Show the folders on an account's drive, with what they hold

Arguments:
  ACCOUNT   The account's name, e-mail address or id; may be left out with only one account
  PATH      The folder to show, such as /Documents/Work; the top level when left out. Without
            ACCOUNT it has to start with a slash

Options:
      --depth N  How many levels to show, 1 to {DEPTH_MAX}; 1 when left out
      --json     Print JSON
  -h, --help     Show this help and exit
  -V, --version  Show the version and exit

Exit status:
  0  done
  1  failed; the reason is printed
  2  wrong command-line arguments
  3  the my-drive service cannot be reached
  4  no such account or folder
  5  nothing of the drive was read yet
",
        version = env!("CARGO_PKG_VERSION"),
    )
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn read(arguments: &[&str]) -> Result<Command, UsageError> {
        parse(arguments.iter().map(OsString::from))
    }

    fn folders(account: Option<&str>, path: &[&str], depth: u32, json: bool) -> Command {
        Command::Folders(Folders {
            account: account.map(str::to_owned),
            path: path.iter().map(|&name| name.to_owned()).collect(),
            depth,
            json,
        })
    }

    #[test]
    fn commands_and_options_are_read() {
        assert_eq!(read(&["accounts"]), Ok(Command::Accounts { json: false }));
        assert_eq!(
            read(&["accounts", "--json"]),
            Ok(Command::Accounts { json: true })
        );
        assert_eq!(read(&["folders"]), Ok(folders(None, &[], 1, false)));
        assert_eq!(
            read(&["folders", "Personal", "Documents//Work/", "--depth", "3"]),
            Ok(folders(Some("Personal"), &["Documents", "Work"], 3, false))
        );
        assert_eq!(
            read(&["folders", "--json", "/Documents", "--depth=2"]),
            Ok(folders(None, &["Documents"], 2, true))
        );
        assert_eq!(
            read(&["folders", "--", "-odd", "-name"]),
            Ok(folders(Some("-odd"), &["-name"], 1, false))
        );
        for help in [&["--help"][..], &["-h"], &["folders", "x", "--help"]] {
            assert_eq!(read(help), Ok(Command::Help));
        }
        assert_eq!(read(&["-V"]), Ok(Command::Version));
    }

    #[test]
    fn anything_else_is_a_usage_error() {
        assert_eq!(read(&[]), Err(UsageError::NoCommand));
        assert_eq!(
            read(&["remove"]),
            Err(UsageError::UnknownCommand("remove".to_owned()))
        );
        assert_eq!(
            read(&["accounts", "--depth", "1"]),
            Err(UsageError::UnknownOption("--depth".to_owned()))
        );
        assert_eq!(
            read(&["accounts", "x"]),
            Err(UsageError::TooMany("x".to_owned()))
        );
        assert_eq!(
            read(&["folders", "/a", "/b"]),
            Err(UsageError::TooMany("/b".to_owned()))
        );
        for depth in ["0", "201", "-1", "x", ""] {
            assert_eq!(read(&["folders", "--depth", depth]), Err(UsageError::Depth));
        }
        assert_eq!(read(&["folders", "--depth"]), Err(UsageError::Depth));
        let shown = read(&["--\u{1b}[2J\u{202e}"]).unwrap_err().to_string();
        assert!(!shown.contains(['\u{1b}', '\u{202e}']), "{shown}");
    }

    #[test]
    fn arguments_that_are_not_text_are_refused() {
        use std::os::unix::ffi::OsStringExt as _;
        let odd = OsString::from_vec(vec![b'a', 0xff]);
        assert!(matches!(
            parse([OsString::from("folders"), odd]),
            Err(UsageError::NotUtf8(_))
        ));
    }

    #[test]
    fn the_help_says_every_command_and_status() {
        let help = help();
        for expected in ["accounts", "folders", "--depth", "--json", "  5  nothing"] {
            assert!(help.contains(expected), "{expected}");
        }
        assert!(help.lines().all(|line| line.len() <= 100));
    }

    proptest! {
        #[test]
        fn no_command_line_panics(arguments in proptest::collection::vec(".{0,12}", 0..6)) {
            let _ = parse(arguments.into_iter().map(OsString::from));
        }
    }
}
