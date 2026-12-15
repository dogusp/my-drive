//! [`my_drive_log::init`] end to end: the test binary runs itself as a child that sets logging
//! up and logs, and the test reads what reached the child's standard error.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests and their helpers: a panic is how a test fails"
)]

use std::{
    ffi::OsStr,
    io::Read as _,
    os::unix::ffi::OsStrExt as _,
    process::{Command, Stdio},
};

use my_drive_log::{Error, Format, Options, init};

/// Set in the child: which scenario it runs.
const CHILD: &str = "MY_DRIVE_LOG_TEST_CHILD";

/// The child's side: sets logging up as the scenario says, logs one event per level and
/// target, and tries a second `init`. Does nothing when run as an ordinary test.
#[test]
fn child() {
    let Some(scenario) = std::env::var_os(CHILD) else {
        return;
    };
    let options = match scenario.to_str().unwrap() {
        "default" => Options::default(),
        "directives" => Options {
            directives: Some("info,my_drive_test=debug".to_owned()),
            format: None,
        },
        "terminal" => Options {
            directives: None,
            format: Some(Format::Terminal),
        },
        other => panic!("unknown scenario {other}"),
    };
    init(options).unwrap();
    tracing::debug!(target: "my_drive_test", "ours-debug");
    tracing::info!(target: "my_drive_test", "ours-info");
    tracing::debug!(target: "zbus", "zbus-debug");
    tracing::info!(target: "zbus", "zbus-info");
    let again = init(Options::default());
    assert!(matches!(again, Err(Error::AlreadySet(_))), "{again:?}");
    tracing::info!(target: "my_drive_test", "second init refused");
}

/// The child for `scenario`, with `MY_DRIVE_LOG` set to `log` (unset when `None`) and no
/// `JOURNAL_STREAM`.
fn child_command(scenario: &str, log: Option<&OsStr>) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "child", "--test-threads=1"])
        .env(CHILD, scenario)
        .env_remove("JOURNAL_STREAM")
        .env_remove(my_drive_log::ENV_VAR)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    if let Some(log) = log {
        command.env(my_drive_log::ENV_VAR, log);
    }
    command
}

/// Runs the child for `scenario` with `MY_DRIVE_LOG` set to `log`, and `JOURNAL_STREAM`
/// naming its standard error when `journal`; returns what it logged.
fn run(scenario: &str, log: Option<&OsStr>, journal: bool) -> String {
    let (mut reader, writer) = std::io::pipe().unwrap();
    let mut command = child_command(scenario, log);
    if journal {
        let stat = rustix::fs::fstat(&writer).unwrap();
        command.env("JOURNAL_STREAM", format!("{}:{}", stat.st_dev, stat.st_ino));
    }
    let mut child = command.stderr(writer).spawn().unwrap();
    // The command holds the pipe's writing end until it is dropped.
    drop(command);
    let mut output = String::new();
    reader.read_to_string(&mut output).unwrap();
    assert!(
        child.wait().unwrap().success(),
        "the child failed:\n{output}"
    );
    output
}

/// What the child logs at `trace` in the journal format.
const JOURNAL_AT_DEBUG: &str = "<7>DEBUG my_drive_test: ours-debug\n\
     <6> INFO my_drive_test: ours-info\n\
     <6> INFO zbus: zbus-info\n\
     <6> INFO my_drive_test: second init refused\n";

#[test]
fn by_default_it_logs_info_with_timestamps_and_refuses_a_second_init() {
    let output = run("default", None, false);
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), 3, "{output}");
    for (line, expected) in lines.iter().zip([
        " INFO my_drive_test: ours-info",
        " INFO zbus: zbus-info",
        " INFO my_drive_test: second init refused",
    ]) {
        let (time, rest) = line.split_once(' ').unwrap();
        assert!(time.ends_with('Z') && time.contains('T'), "{line}");
        assert_eq!(rest, expected);
    }
}

#[test]
fn the_environment_variable_says_what_to_log_and_third_parties_stay_capped() {
    assert_eq!(
        run("default", Some(OsStr::new("trace")), true),
        JOURNAL_AT_DEBUG
    );
}

#[test]
fn an_invalid_value_logs_at_info_and_says_why_first() {
    let output = run("default", Some(OsStr::new("my_drive_test=loud")), true);
    let mut lines = output.lines();
    let first = lines.next().unwrap();
    assert!(
        first.starts_with(
            "<4> WARN my_drive_log: MY_DRIVE_LOG is invalid; logging at the default problem=\""
        ),
        "{output}"
    );
    assert!(first.ends_with("\" directives=\"info\""), "{output}");
    assert_eq!(lines.next(), Some("<6> INFO my_drive_test: ours-info"));
}

#[test]
fn a_value_that_is_not_utf8_logs_at_info_and_says_so() {
    let output = run("default", Some(OsStr::from_bytes(b"de\xffbug")), true);
    assert!(
        output.starts_with(
            "<4> WARN my_drive_log: MY_DRIVE_LOG is invalid; logging at the default \
             problem=\"the value is not valid UTF-8\" directives=\"info\"\n\
             <6> INFO my_drive_test: ours-info\n"
        ),
        "{output}"
    );
}

#[test]
fn a_journal_stream_that_is_not_standard_error_is_ignored() {
    let (_reader, other) = std::io::pipe().unwrap();
    let stat = rustix::fs::fstat(&other).unwrap();
    let mut command = child_command("default", None);
    command
        .env("JOURNAL_STREAM", format!("{}:{}", stat.st_dev, stat.st_ino))
        .stderr(Stdio::piped());
    let output = command.output().unwrap();
    assert!(output.status.success());
    let output = String::from_utf8(output.stderr).unwrap();
    assert!(!output.starts_with('<'), "{output}");
    assert!(
        output.contains(" INFO my_drive_test: ours-info\n"),
        "{output}"
    );
}

#[test]
fn options_override_the_environment_and_the_detection() {
    // The directives in the options win over the variable.
    assert_eq!(
        run("directives", Some(OsStr::new("off")), true),
        JOURNAL_AT_DEBUG
    );
    // A chosen format wins over the journal detection.
    let output = run("terminal", None, true);
    assert!(!output.starts_with('<'), "{output}");
    assert!(
        output.contains(" INFO my_drive_test: ours-info\n"),
        "{output}"
    );
}
