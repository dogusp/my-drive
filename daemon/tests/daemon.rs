//! The `my-drived` binary end to end, on a private session bus: run by hand, refused when one
//! already runs, started by D-Bus activation, stopped by signals (while starting up too) and by
//! the end of the session, not dumpable, and logging no third-party detail.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests and their helpers: a panic is how a test fails"
)]

use std::{
    io::Read as _,
    os::unix::{fs::MetadataExt as _, process::CommandExt as _},
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

use my_drive_ipc::{BUS_NAME, DaemonProxy};
use my_drive_test_bus::{SilentListener, TestBus, wait_for_owner, wait_until_unowned};
use my_drived::exit::Status;
use rustix::process::{Pid, Signal, kill_process};
use zbus::{Connection, fdo::DBusProxy, names::BusName};

const DAEMON: &str = env!("CARGO_BIN_EXE_my-drived");
const TIMEOUT: Duration = Duration::from_secs(10);

/// A daemon started by the test; killed if the test ends without stopping it.
struct Daemon(Child);

impl Daemon {
    /// Starts the daemon on `bus`, logging at the default level.
    fn start(bus: &TestBus) -> Self {
        Self::spawn(bus.command(DAEMON))
    }

    /// Starts the daemon on a bus that never answers, so it stays in its start-up.
    fn start_on(silent: &SilentListener) -> Self {
        let mut command = Command::new(DAEMON);
        command.env("DBUS_SESSION_BUS_ADDRESS", silent.address());
        Self::spawn(command)
    }

    /// Starts `command` with its standard error captured, not as a journal stream, and at the
    /// default log level unless the command sets one.
    fn spawn(mut command: Command) -> Self {
        if !command.get_envs().any(|(name, _)| name == "MY_DRIVE_LOG") {
            command.env_remove("MY_DRIVE_LOG");
        }
        // Never the user's own state folder, whatever bus the daemon is on: a folder under the
        // build's temporary folder that this daemon would make only after owning its name.
        if !command.get_envs().any(|(name, _)| name == "XDG_STATE_HOME") {
            command.env(
                "XDG_STATE_HOME",
                std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("daemon-tests-state"),
            );
        }
        let child = command
            .env_remove("JOURNAL_STREAM")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("cannot start my-drived");
        Self(child)
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }

    fn signal(&self, signal: Signal) {
        kill_process(pid(self.pid()), signal).expect("cannot signal my-drived");
    }

    /// Waits for the daemon to exit and returns its status and what it logged.
    async fn exit(mut self) -> (ExitStatus, String) {
        let deadline = Instant::now() + TIMEOUT;
        let status = loop {
            if let Some(status) = self.0.try_wait().expect("cannot wait for my-drived") {
                break status;
            }
            assert!(Instant::now() < deadline, "my-drived did not exit in time");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let mut log = String::new();
        if let Some(mut stderr) = self.0.stderr.take() {
            stderr
                .read_to_string(&mut log)
                .expect("cannot read the log");
        }
        (status, log)
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn pid(raw: u32) -> Pid {
    Pid::from_raw(i32::try_from(raw).expect("pid out of range")).expect("pid zero")
}

/// The process id of the owner of the daemon's name.
async fn owner_pid(connection: &Connection) -> u32 {
    wait_for_owner(connection, BUS_NAME, TIMEOUT)
        .await
        .expect("nobody owns the daemon's name");
    DBusProxy::new(connection)
        .await
        .unwrap()
        .get_connection_unix_process_id(BusName::try_from(BUS_NAME).unwrap())
        .await
        .unwrap()
}

fn code(status: Status) -> i32 {
    i32::from(status.code())
}

#[tokio::test]
async fn run_by_hand_it_owns_the_name_reports_its_version_and_stops_on_sigterm() {
    let bus = TestBus::builder().start_or_fail();
    let daemon = Daemon::start(&bus);
    let client = bus.connect().await.unwrap();
    assert_eq!(owner_pid(&client).await, daemon.pid());

    #[expect(
        clippy::disallowed_methods,
        reason = "tests the daemon's own interface, on a private bus"
    )]
    let proxy = DaemonProxy::new(&client, BUS_NAME).await.unwrap();
    assert_eq!(proxy.version().await.unwrap(), env!("CARGO_PKG_VERSION"));
    assert_eq!(proxy.version().await.unwrap(), my_drived::VERSION);

    daemon.signal(Signal::TERM);
    let (status, log) = daemon.exit().await;
    assert_eq!(status.code(), Some(code(Status::Success)), "{log}");
    assert!(
        log.contains("released io.github.dogusp.MyDrive.Daemon"),
        "{log}"
    );
    wait_until_unowned(&client, BUS_NAME, TIMEOUT)
        .await
        .unwrap();
}

#[tokio::test]
async fn sigint_stops_it_cleanly_too() {
    let bus = TestBus::builder().start_or_fail();
    let daemon = Daemon::start(&bus);
    let client = bus.connect().await.unwrap();
    assert_eq!(owner_pid(&client).await, daemon.pid());

    daemon.signal(Signal::INT);
    let (status, log) = daemon.exit().await;
    assert_eq!(status.code(), Some(code(Status::Success)), "{log}");
    wait_until_unowned(&client, BUS_NAME, TIMEOUT)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_second_daemon_exits_with_already_running_and_the_first_keeps_the_name() {
    let bus = TestBus::builder().start_or_fail();
    let first = Daemon::start(&bus);
    let client = bus.connect().await.unwrap();
    assert_eq!(owner_pid(&client).await, first.pid());

    let second = Daemon::start(&bus);
    let (status, log) = second.exit().await;
    assert_eq!(status.code(), Some(code(Status::AlreadyRunning)), "{log}");
    assert!(log.contains("already running"), "{log}");
    // It says who owns the name: the first daemon's unique name, process and control group.
    let owner = wait_for_owner(&client, BUS_NAME, TIMEOUT).await.unwrap();
    // Named through the bus's pidfd for it (dbus-daemon 1.16 and dbus-broker send one).
    let pid_field = format!("pid=\"{}\"", first.pid());
    let owner_field = format!("owner=\"{owner}\"");
    for expected in ["another process owns", &owner_field, &pid_field] {
        assert!(log.contains(expected), "{expected} missing from {log}");
    }
    // Its control group, in whichever format the machine has: `0::/…` on the unified
    // hierarchy (cgroup v2), one `N:controllers:/…` line per hierarchy on v1.
    let cgroup = log.split_once("cgroup=\"").map_or_else(
        || panic!("no cgroup field in {log}"),
        |(_, rest)| rest.split('"').next().unwrap_or_default(),
    );
    assert!(cgroup.contains(":/"), "cgroup {cgroup:?} in {log}");

    assert_eq!(owner_pid(&client).await, first.pid());
    #[expect(
        clippy::disallowed_methods,
        reason = "tests the daemon's own interface, on a private bus"
    )]
    let proxy = DaemonProxy::new(&client, BUS_NAME).await.unwrap();
    assert_eq!(proxy.version().await.unwrap(), my_drived::VERSION);
}

#[tokio::test]
async fn d_bus_activation_starts_it_on_the_first_call() {
    let bus = TestBus::builder()
        .activatable(BUS_NAME, DAEMON)
        .start_or_fail();
    let client = bus.connect().await.unwrap();
    let names = DBusProxy::new(&client).await.unwrap();
    let name = BusName::try_from(BUS_NAME).unwrap();
    assert!(!names.name_has_owner(name.clone()).await.unwrap());
    assert!(
        names
            .list_activatable_names()
            .await
            .unwrap()
            .iter()
            .any(|activatable| activatable.as_str() == BUS_NAME)
    );

    // Nobody owns the name: this call makes the bus start the daemon, and is answered by it.
    #[expect(
        clippy::disallowed_methods,
        reason = "tests the daemon's own interface, on a private bus"
    )]
    let proxy = DaemonProxy::new(&client, BUS_NAME).await.unwrap();
    let version = tokio::time::timeout(TIMEOUT, proxy.version())
        .await
        .expect("activation timed out")
        .unwrap();
    assert_eq!(version, my_drived::VERSION);

    let activated = owner_pid(&client).await;
    kill_process(pid(activated), Signal::TERM).unwrap();
    wait_until_unowned(&client, BUS_NAME, TIMEOUT)
        .await
        .unwrap();
    wait_for_process_end(activated).await;
}

#[tokio::test]
async fn it_exits_when_the_session_bus_goes_away() {
    let bus = TestBus::builder().start_or_fail();
    let daemon = Daemon::start(&bus);
    let client = bus.connect().await.unwrap();
    assert_eq!(owner_pid(&client).await, daemon.pid());

    drop(client);
    drop(bus);
    let (status, log) = daemon.exit().await;
    assert_eq!(status.code(), Some(code(Status::Success)), "{log}");
    assert!(log.contains("the session bus closed"), "{log}");
}

#[tokio::test]
async fn without_a_session_bus_it_fails_with_a_clear_message() {
    let empty = tempfile::tempdir().unwrap();
    let address = format!("unix:path={}/no-bus-here", empty.path().display());
    let child = std::process::Command::new(DAEMON)
        .env("DBUS_SESSION_BUS_ADDRESS", address)
        .env("XDG_RUNTIME_DIR", empty.path())
        .env("XDG_STATE_HOME", empty.path())
        .env_remove("JOURNAL_STREAM")
        .env_remove("MY_DRIVE_LOG")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (status, log) = Daemon(child).exit().await;
    assert_eq!(status.code(), Some(code(Status::Failure)), "{log}");
    assert!(
        log.contains("cannot connect to the D-Bus session bus"),
        "{log}"
    );
}

#[test]
fn version_prints_the_version() {
    let output = std::process::Command::new(DAEMON)
        .arg("--version")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(code(Status::Success)));
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("my-drived {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn help_prints_the_usage() {
    let output = std::process::Command::new(DAEMON)
        .arg("--help")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(code(Status::Success)));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("Usage: my-drived [--help | --version]"),
        "{text}"
    );
}

#[test]
fn an_unknown_argument_is_a_usage_error() {
    let output = std::process::Command::new(DAEMON)
        .arg("--frobnicate")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(code(Status::Usage)));
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains("unknown argument `--frobnicate`"), "{text}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "");
}

/// Waits until a process that is not our child has exited (gone, or a zombie left for its
/// parent, the bus, to reap).
async fn wait_for_process_end(pid: u32) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Err(_) => return,
            Ok(stat) => {
                // The state follows the command name, which is in parentheses.
                let state = stat.rsplit_once(") ").map(|(_, rest)| rest.chars().next());
                if state == Some(Some('Z')) {
                    return;
                }
            }
        }
        assert!(Instant::now() < deadline, "process {pid} did not exit");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn sigterm_while_the_bus_does_not_answer_stops_it_cleanly() {
    let silent = SilentListener::start().unwrap();
    let daemon = Daemon::start_on(&silent);
    assert!(
        silent.wait_for_connection(TIMEOUT),
        "the daemon never connected"
    );

    daemon.signal(Signal::TERM);
    let (status, log) = daemon.exit().await;
    assert_eq!(status.code(), Some(code(Status::Success)), "{log}");
    assert!(log.contains("stopping while starting up"), "{log}");
}

/// The owner of a process's `/proc/<pid>/status` file.
fn proc_owner(pid: u32) -> u32 {
    std::fs::metadata(format!("/proc/{pid}/status"))
        .unwrap()
        .uid()
}

#[tokio::test]
async fn it_is_not_dumpable() {
    // The proof (proc(5)): the kernel gives the `/proc/<pid>` files of a process that is not
    // dumpable to root, and those of any other process to its effective user. It needs the
    // daemon to run as a user other than root, so as root it runs as `nobody` (65534); a
    // control process of the same user shows that the files would otherwise be that user's.
    let euid = rustix::process::geteuid().as_raw();
    let user = if euid == 0 { 65534 } else { euid };
    let as_user = |command: &mut Command| {
        if euid == 0 {
            command.uid(user).gid(user);
        }
    };

    let mut control = Command::new("sleep");
    control.arg("30");
    as_user(&mut control);
    let control = Daemon::spawn(control);
    // Polled: while a process is still in `execve`, the kernel briefly reports root as the
    // owner, so a read right after the spawn may see 0. Once started it is its user's.
    let deadline = Instant::now() + TIMEOUT;
    while proc_owner(control.pid()) != user {
        assert!(
            Instant::now() < deadline,
            "the control process's /proc files never became uid {user}'s"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(control);

    // On a bus that never answers the daemon waits in its start-up, long after it turned core
    // dumps off: that is the first thing it does, before it connects.
    let silent = SilentListener::start().unwrap();
    let mut command = Command::new(DAEMON);
    command.env("DBUS_SESSION_BUS_ADDRESS", silent.address());
    as_user(&mut command);
    let daemon = Daemon::spawn(command);
    assert!(
        silent.wait_for_connection(TIMEOUT),
        "the daemon never connected (as uid {user}: can it execute {DAEMON}?)"
    );
    assert_eq!(proc_owner(daemon.pid()), 0, "the daemon's /proc files");

    daemon.signal(Signal::TERM);
    let (status, log) = daemon.exit().await;
    assert_eq!(status.code(), Some(code(Status::Success)), "{log}");
}

#[tokio::test]
async fn at_trace_level_no_third_party_crate_logs_below_info() {
    let bus = TestBus::builder().start_or_fail();
    let mut command = bus.command(DAEMON);
    let daemon = Daemon::spawn({
        command.env("MY_DRIVE_LOG", "trace");
        command
    });
    let client = bus.connect().await.unwrap();
    assert_eq!(owner_pid(&client).await, daemon.pid());
    #[expect(
        clippy::disallowed_methods,
        reason = "tests the daemon's own interface, on a private bus"
    )]
    let reader = DaemonProxy::new(&client, BUS_NAME).await.unwrap();
    assert_eq!(reader.version().await.unwrap(), my_drived::VERSION);

    daemon.signal(Signal::TERM);
    let (status, log) = daemon.exit().await;
    assert_eq!(status.code(), Some(code(Status::Success)), "{log}");

    let mut ours_below_info = 0;
    for line in log.lines() {
        // `<timestamp> <LEVEL> <target>: <message>`; the daemon opens no spans.
        let mut words = line.split_whitespace();
        let (Some(_time), Some(level), Some(target)) = (words.next(), words.next(), words.next())
        else {
            panic!("malformed log line {line:?}");
        };
        if level == "DEBUG" || level == "TRACE" {
            assert!(
                target.starts_with("my_drive"),
                "third-party {level}: {line}"
            );
            ours_below_info += 1;
        }
    }
    assert!(ours_below_info > 0, "no debug line at all: {log}");
    assert!(
        log.contains("DEBUG my_drived::service: connecting to the session bus"),
        "{log}"
    );
}
