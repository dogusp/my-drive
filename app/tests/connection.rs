//! The window's link to the daemon end to end: the real `my-drived` on a private session bus,
//! started by D-Bus activation, stopped by signals, started again, and buses that fail.
//!
//! Each test watches the statuses the link reports, as `DaemonStatus` shows them to QML.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stderr,
    reason = "integration tests and their helpers: a panic is how a test fails"
)]

mod support;

use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::OnceLock,
    time::Duration,
};

use my_drive::connection::{Bus, Distrust, Link, Phase, Problem, Status, Timeouts};
use my_drive_ipc::{BUS_NAME, OwnerCheck};
use my_drive_test_bus::{
    Answer as SystemdAnswer, FakeSystemd, FakeUnit, SilentListener, TestBus, UnitFolder,
    wait_for_owner, wait_until_unowned,
};
use rustix::process::{Pid, Signal, kill_process};
use support::{
    fake_daemon::{Answer, FakeDaemon},
    systemd::{SystemManager, Systemd, check_trusting},
};
use tokio::sync::mpsc;
use zbus::{Connection, fdo::DBusProxy, names::BusName};

/// How long any expected status may take.
const TIMEOUT: Duration = Duration::from_secs(20);

/// How long to watch that nothing happens: the daemon is not started again by itself.
const QUIET: Duration = Duration::from_millis(1500);

/// The real daemon, built once per test run into a target folder of its own, so the outer
/// `cargo test` keeps its lock and `cargo test -p my-drive` works on its own too.
fn daemon_program() -> PathBuf {
    static PROGRAM: OnceLock<PathBuf> = OnceLock::new();
    PROGRAM
        .get_or_init(|| {
            let target = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("my-drived");
            let status = Command::new(env!("CARGO"))
                .args([
                    "build",
                    "--quiet",
                    "--locked",
                    "-p",
                    "my-drived",
                    "--bin",
                    "my-drived",
                ])
                .arg("--target-dir")
                .arg(&target)
                .current_dir(env!("CARGO_MANIFEST_DIR"))
                .status()
                .expect("cannot run cargo to build my-drived");
            assert!(status.success(), "building my-drived failed: {status}");
            target.join("debug").join("my-drived")
        })
        .clone()
}

/// A private bus on which the window's activation starts the real daemon.
fn bus_with_daemon() -> TestBus {
    TestBus::builder()
        .activatable(BUS_NAME, daemon_program())
        .start_or_fail()
}

/// The statuses a link reports, in order.
struct Statuses {
    received: mpsc::UnboundedReceiver<Status>,
    seen: Vec<Status>,
}

impl Statuses {
    fn link(bus: Bus, check: OwnerCheck) -> (Link, Self) {
        Self::link_with(bus, check, Timeouts::default())
    }

    fn link_with(bus: Bus, check: OwnerCheck, timeouts: Timeouts) -> (Link, Self) {
        let (sender, received) = mpsc::unbounded_channel();
        let link = Link::spawn_with(
            &tokio::runtime::Handle::current(),
            bus,
            check,
            timeouts,
            move |status| {
                let _ = sender.send(status);
            },
        );
        (
            link,
            Self {
                received,
                seen: Vec::new(),
            },
        )
    }

    /// Waits for the first status in `phase` and returns it.
    async fn until(&mut self, phase: Phase) -> Status {
        self.until_matching(&format!("{phase:?}"), |status| status.phase == phase)
            .await
    }

    /// Waits for the first status `wanted` accepts and returns it.
    async fn until_matching(&mut self, what: &str, wanted: impl Fn(&Status) -> bool) -> Status {
        let wait = async {
            loop {
                let status = self
                    .received
                    .recv()
                    .await
                    .expect("the link stopped reporting");
                self.seen.push(status.clone());
                if wanted(&status) {
                    return status;
                }
            }
        };
        let outcome = tokio::time::timeout(TIMEOUT, wait).await;
        let seen = &self.seen;
        outcome.unwrap_or_else(|_| panic!("no {what} status in time; seen: {seen:#?}"))
    }

    /// Asserts the link reports nothing for a while.
    async fn quiet(&mut self) {
        if let Ok(Some(status)) = tokio::time::timeout(QUIET, self.received.recv()).await {
            panic!("unexpected status {status:?}; before it: {:#?}", self.seen);
        }
    }
}

fn address(bus: &TestBus) -> Bus {
    Bus::Address(bus.address().to_owned())
}

/// A fake systemd user manager on `bus` that places every process in `my-drived.service`.
async fn systemd(bus: &TestBus) -> Systemd {
    Systemd::serve(bus, Path::new(env!("CARGO_TARGET_TMPDIR"))).await
}

async fn owner_pid(connection: &Connection) -> u32 {
    wait_for_owner(connection, BUS_NAME, TIMEOUT).await.unwrap();
    DBusProxy::new(connection)
        .await
        .unwrap()
        .get_connection_unix_process_id(BusName::try_from(BUS_NAME).unwrap())
        .await
        .unwrap()
}

async fn has_owner(connection: &Connection) -> bool {
    DBusProxy::new(connection)
        .await
        .unwrap()
        .name_has_owner(BusName::try_from(BUS_NAME).unwrap())
        .await
        .unwrap()
}

fn terminate(pid: u32) {
    let pid = Pid::from_raw(i32::try_from(pid).unwrap()).unwrap();
    kill_process(pid, Signal::TERM).unwrap();
}

/// A daemon started by hand on `bus`; killed when dropped.
struct ByHand(Child);

impl ByHand {
    fn start(bus: &TestBus) -> Self {
        let child = bus
            .command(daemon_program())
            .env_remove("MY_DRIVE_LOG")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Self(child)
    }
}

impl Drop for ByHand {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_window_starts_the_daemon_once_and_shows_its_version() {
    let bus = bus_with_daemon();
    let systemd = systemd(&bus).await;
    let client = bus.connect().await.unwrap();
    assert!(!has_owner(&client).await);

    let (_link, mut statuses) = Statuses::link(address(&bus), systemd.check());
    let first = statuses.until(Phase::Connecting).await;
    assert_eq!(first.daemon_version, None);
    let running = statuses.until(Phase::Running).await;
    assert_eq!(running.daemon_version.as_deref(), Some(my_drived::VERSION));
    assert_eq!(running.problem, None);
    // Activation started it: the bus's own child, not anything the test started.
    assert!(owner_pid(&client).await > 0);
    statuses.quiet().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_that_stops_shows_stopped_and_is_not_started_again() {
    let bus = bus_with_daemon();
    let systemd = systemd(&bus).await;
    let client = bus.connect().await.unwrap();
    let (_link, mut statuses) = Statuses::link(address(&bus), systemd.check());
    statuses.until(Phase::Running).await;

    terminate(owner_pid(&client).await);
    let stopped = statuses.until(Phase::Stopped).await;
    assert_eq!(stopped.daemon_version, None);
    assert_eq!(stopped.problem, None);
    wait_until_unowned(&client, BUS_NAME, TIMEOUT)
        .await
        .unwrap();

    // The window never starts it again by itself.
    statuses.quiet().await;
    assert!(!has_owner(&client).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn start_again_starts_the_daemon_again() {
    let bus = bus_with_daemon();
    let systemd = systemd(&bus).await;
    let client = bus.connect().await.unwrap();
    let (link, mut statuses) = Statuses::link(address(&bus), systemd.check());
    statuses.until(Phase::Running).await;
    let first = owner_pid(&client).await;
    terminate(first);
    statuses.until(Phase::Stopped).await;

    link.start_again();
    statuses.until(Phase::Starting).await;
    let running = statuses.until(Phase::Running).await;
    assert_eq!(running.daemon_version.as_deref(), Some(my_drived::VERSION));
    assert_ne!(owner_pid(&client).await, first);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_stopped_page_leaves_by_itself_when_the_daemon_comes_back() {
    let bus = bus_with_daemon();
    let systemd = systemd(&bus).await;
    let client = bus.connect().await.unwrap();
    let (_link, mut statuses) = Statuses::link(address(&bus), systemd.check());
    statuses.until(Phase::Running).await;
    terminate(owner_pid(&client).await);
    statuses.until(Phase::Stopped).await;
    wait_until_unowned(&client, BUS_NAME, TIMEOUT)
        .await
        .unwrap();

    // As when systemd restarts it, or the user runs it at a terminal.
    let by_hand = ByHand::start(&bus);
    let running = statuses.until(Phase::Running).await;
    assert_eq!(running.daemon_version.as_deref(), Some(my_drived::VERSION));
    assert_eq!(owner_pid(&client).await, by_hand.0.id());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_daemon_is_used_as_it_is() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    let client = bus.connect().await.unwrap();
    let by_hand = ByHand::start(&bus);
    assert_eq!(owner_pid(&client).await, by_hand.0.id());

    let (_link, mut statuses) = Statuses::link(address(&bus), systemd.check());
    let running = statuses.until(Phase::Running).await;
    assert_eq!(running.daemon_version.as_deref(), Some(my_drived::VERSION));
    assert_eq!(owner_pid(&client).await, by_hand.0.id());
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_the_window_leaves_the_daemon_running() {
    let bus = bus_with_daemon();
    let systemd = systemd(&bus).await;
    let client = bus.connect().await.unwrap();
    let (link, mut statuses) = Statuses::link(address(&bus), systemd.check());
    statuses.until(Phase::Running).await;
    let pid = owner_pid(&client).await;

    drop(link);
    tokio::time::sleep(QUIET).await;
    assert_eq!(owner_pid(&client).await, pid);
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_to_start_says_it_is_not_installed() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    let (link, mut statuses) = Statuses::link(address(&bus), systemd.check());
    let stopped = statuses.until(Phase::Stopped).await;
    assert_eq!(stopped.problem, Some(Problem::NotInstalled));

    link.start_again();
    statuses.until(Phase::Starting).await;
    let stopped = statuses.until(Phase::Stopped).await;
    assert_eq!(stopped.problem, Some(Problem::NotInstalled));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_that_fails_to_start_says_why() {
    let bus = TestBus::builder()
        .activatable(BUS_NAME, "/usr/bin/false")
        .start_or_fail();
    let systemd = systemd(&bus).await;
    let (_link, mut statuses) = Statuses::link(address(&bus), systemd.check());
    let stopped = statuses.until(Phase::Stopped).await;
    match stopped.problem {
        Some(Problem::StartFailed(detail)) => assert_ne!(detail, ""),
        other => panic!("expected StartFailed, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_bus_try_again_connects_again() {
    let missing = std::env::temp_dir()
        .join("my-drive-no-such-bus")
        .join("bus");
    let (link, mut statuses) = Statuses::link(
        Bus::Address(format!("unix:path={}", missing.display())),
        OwnerCheck::systemd(),
    );
    let no_bus = statuses.until(Phase::NoBus).await;
    assert!(
        matches!(no_bus.problem, Some(Problem::NoSessionBus(_))),
        "{no_bus:?}"
    );

    link.start_again();
    statuses.until(Phase::Connecting).await;
    statuses.until(Phase::NoBus).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bus_that_never_answers_is_reported_in_time() {
    let silent = SilentListener::start().unwrap();
    let timeouts = Timeouts {
        connect: Duration::from_millis(500),
        ..Timeouts::default()
    };
    let (_link, mut statuses) = Statuses::link_with(
        Bus::Address(silent.address().to_owned()),
        OwnerCheck::systemd(),
        timeouts,
    );
    let no_bus = statuses.until(Phase::NoBus).await;
    assert_eq!(no_bus.problem, Some(Problem::NoAnswer));
    assert!(silent.accepted() >= 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bus_that_goes_away_is_reported() {
    let bus = bus_with_daemon();
    let systemd = systemd(&bus).await;
    let (_link, mut statuses) = Statuses::link(address(&bus), systemd.check());
    statuses.until(Phase::Running).await;
    drop(bus);
    let no_bus = statuses.until(Phase::NoBus).await;
    assert_eq!(no_bus.problem, Some(Problem::BusClosed));
}

/// Short timeouts, for daemons that never answer.
fn short_timeouts() -> Timeouts {
    Timeouts {
        activation: Duration::from_millis(600),
        read: Duration::from_millis(600),
        ..Timeouts::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_that_never_answers_is_not_answering_until_a_real_one_runs() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    let client = bus.connect().await.unwrap();
    let hung = FakeDaemon::start(bus.address(), Answer::Never)
        .await
        .unwrap();

    // The start's activation reaches the hung owner and times out.
    let (link, mut statuses) =
        Statuses::link_with(address(&bus), systemd.check(), short_timeouts());
    let not_answering = statuses.until(Phase::NotAnswering).await;
    assert_eq!(not_answering.problem, Some(Problem::NoAnswer));
    assert!(!not_answering.retrying);

    // Try again is a read without activation; it times out too.
    link.start_again();
    statuses
        .until_matching("retrying", |status| status.retrying)
        .await;
    let again = statuses
        .until_matching("not retrying", |status| !status.retrying)
        .await;
    assert_eq!(again.phase, Phase::NotAnswering);
    assert_eq!(again.problem, Some(Problem::NoAnswer));

    // The hung owner goes away: stopped, and nothing starts it again.
    hung.stop().await;
    let stopped = statuses.until(Phase::Stopped).await;
    assert_eq!(stopped.problem, None);
    wait_until_unowned(&client, BUS_NAME, TIMEOUT)
        .await
        .unwrap();

    // A real daemon comes later: running, by itself.
    let by_hand = ByHand::start(&bus);
    let running = statuses.until(Phase::Running).await;
    assert_eq!(running.daemon_version.as_deref(), Some(my_drived::VERSION));
    assert_eq!(owner_pid(&client).await, by_hand.0.id());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hung_daemon_appearing_while_stopped_times_out_its_read() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    let (link, mut statuses) =
        Statuses::link_with(address(&bus), systemd.check(), short_timeouts());
    assert_eq!(
        statuses.until(Phase::Stopped).await.problem,
        Some(Problem::NotInstalled)
    );
    let hung = FakeDaemon::start(bus.address(), Answer::Never)
        .await
        .unwrap();
    let not_answering = statuses.until(Phase::NotAnswering).await;
    assert_eq!(not_answering.problem, Some(Problem::NoAnswer));
    // It answers after all: Try again finds it running.
    hung.answer(Answer::Text("2.0.0".to_owned()));
    link.start_again();
    let running = statuses.until(Phase::Running).await;
    assert_eq!(running.daemon_version.as_deref(), Some("2.0.0"));
    hung.stop().await;
    statuses.until(Phase::Stopped).await;
}

/// A bus refusal is the bus's, not the daemon's: never "It's running but didn't answer", and
/// with the name owned, the daemon is there, so the page is "isn't answering", not "stopped".
#[tokio::test(flavor = "multi_thread")]
async fn a_call_the_bus_refused_says_so() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    let fake = FakeDaemon::start(bus.address(), Answer::Refused("Rejected".to_owned()))
        .await
        .unwrap();
    let (link, mut statuses) = Statuses::link(address(&bus), systemd.check());
    let refused = statuses.until(Phase::NotAnswering).await;
    assert_eq!(refused.problem, Some(Problem::bus("Rejected")));
    assert_eq!(
        refused.problem.as_ref().unwrap().to_string(),
        "The session bus refused the request: \u{2068}Rejected\u{2069}"
    );
    for status in &statuses.seen {
        assert!(
            !matches!(status.problem, Some(Problem::NoVersion(_))),
            "{status:?}"
        );
    }

    // The daemon's own error is the daemon's.
    fake.answer(Answer::Error("Busy".to_owned()));
    link.start_again();
    let own = statuses
        .until_matching("the daemon's own error", |status| {
            status.problem == Some(Problem::no_version("Busy"))
        })
        .await;
    assert_eq!(own.phase, Phase::NotAnswering);
}

/// Text from outside of every length and content: line breaks, bidirectional overrides,
/// terminal escapes, separators, a bell and a forged journal priority, repeated to `length`
/// bytes. (D-Bus strings cannot hold NUL; the bus disconnects a sender that tries.)
fn hostile(length: usize) -> String {
    let piece = "\u{202E}gpj.exe\n<3>FORGED \u{1b}[2J\u{2028}\u{7}";
    piece.repeat(length / piece.len() + 1)
}

#[tokio::test(flavor = "multi_thread")]
async fn hostile_answers_are_refused_or_cut_and_escaped() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    let fake = FakeDaemon::start(bus.address(), Answer::Text(hostile(1 << 20)))
        .await
        .unwrap();
    let (link, mut statuses) = Statuses::link(address(&bus), systemd.check());

    // A megabyte "version": not a version.
    let refused = statuses.until(Phase::NotAnswering).await;
    assert_eq!(refused.problem, Some(Problem::InvalidVersion));
    assert_eq!(refused.daemon_version, None);

    // A megabyte error message: cut to 512 characters, then escaped.
    fake.answer(Answer::Error(hostile(1 << 20)));
    link.start_again();
    let failed = statuses
        .until_matching("a failed read", |status| {
            matches!(status.problem, Some(Problem::NoVersion(_))) && !status.retrying
        })
        .await;
    let Some(Problem::NoVersion(detail)) = &failed.problem else {
        unreachable!("matched above");
    };
    assert!(detail.ends_with('…'), "{detail}");
    assert!(
        detail.chars().count() <= my_drive::text::OUTSIDE_TEXT_LIMIT * 8,
        "{}",
        detail.chars().count()
    );
    assert!(!detail.chars().any(my_drive::text::is_escaped));

    // A real version: running.
    fake.answer(Answer::Text("1.2.3+build.4".to_owned()));
    link.start_again();
    let running = statuses.until(Phase::Running).await;
    assert_eq!(running.daemon_version.as_deref(), Some("1.2.3+build.4"));
}

#[tokio::test(flavor = "multi_thread")]
async fn try_again_reaches_a_bus_that_came_up_meanwhile() {
    let folder = tempfile::Builder::new()
        .prefix("my-drive-bus-later-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let path = folder.path().join("bus");
    // The unit folder the systemd on that bus will name, known to the window from the start.
    let units = UnitFolder::new_in(Path::new(env!("CARGO_TARGET_TMPDIR"))).unwrap();
    let fragment = units.write("my-drived.service", "[Service]\n").unwrap();
    let system = SystemManager::start().await;
    let (link, mut statuses) = Statuses::link(
        Bus::Address(format!("unix:path={}", path.display())),
        check_trusting(units.path(), units.owners(), system.system_bus()),
    );
    statuses.until(Phase::NoBus).await;

    // The bus comes up at that address.
    let bus = bus_with_daemon();
    let _systemd = FakeSystemd::serve(
        &bus,
        SystemdAnswer::Unit(FakeUnit::daemon(fragment.to_string_lossy())),
    )
    .await
    .unwrap();
    std::os::unix::fs::symlink(bus.runtime_dir().join("bus"), &path).unwrap();
    link.start_again();
    statuses.until(Phase::Connecting).await;
    let running = statuses.until(Phase::Running).await;
    assert_eq!(running.daemon_version.as_deref(), Some(my_drived::VERSION));
}

/// Set in the child process of [`a_hostile_error_is_logged_as_one_bounded_line`] to the bus
/// address it runs the link on.
const LOG_CHILD: &str = "MY_DRIVE_TEST_LOG_CHILD";

/// The unit folder the child's owner check trusts, and its owners (comma-separated).
const LOG_CHILD_UNITS: &str = "MY_DRIVE_TEST_LOG_CHILD_UNITS";
const LOG_CHILD_OWNERS: &str = "MY_DRIVE_TEST_LOG_CHILD_OWNERS";
/// The address of the bus standing in for the system bus, for the child's owner check.
const LOG_CHILD_SYSTEM: &str = "MY_DRIVE_TEST_LOG_CHILD_SYSTEM_BUS";

/// The window logs through `my_drive_log`: an error from the bus carrying a megabyte of line
/// breaks and escapes is exactly one line, within the log's line cap, and forges nothing.
/// Logging is set up once per process, so the link runs in a child process whose standard
/// error is read here.
#[test]
fn a_hostile_error_is_logged_as_one_bounded_line() {
    if let Ok(address) = std::env::var(LOG_CHILD) {
        log_child(&address);
        return;
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let bus = TestBus::builder().start_or_fail();
    let systemd = runtime.block_on(systemd(&bus));
    let owners: Vec<String> = systemd
        .folder
        .owners()
        .iter()
        .map(ToString::to_string)
        .collect();
    let fake = runtime
        .block_on(FakeDaemon::start(
            bus.address(),
            Answer::Error(hostile(1 << 20)),
        ))
        .unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_hostile_error_is_logged_as_one_bounded_line",
            "--nocapture",
        ])
        .env(LOG_CHILD, bus.address())
        .env(LOG_CHILD_UNITS, systemd.folder.path())
        .env(LOG_CHILD_OWNERS, owners.join(","))
        .env(LOG_CHILD_SYSTEM, systemd.system.bus.address())
        .env("MY_DRIVE_LOG", "info")
        .env_remove("JOURNAL_STREAM")
        .output()
        .unwrap();
    runtime.block_on(fake.stop());
    assert!(output.status.success(), "{output:?}");
    let log = String::from_utf8(output.stderr).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    let failures = lines
        .iter()
        .filter(|line| line.contains("reading the daemon's version failed"))
        .count();
    assert_eq!(failures, 1, "{lines:#?}");
    const { assert!(my_drive_log::LINE_CAP <= 16 * 1024) };
    for line in &lines {
        assert!(line.len() <= my_drive_log::LINE_CAP, "{}", line.len());
        assert!(
            !line.starts_with("<3>") && !line.starts_with("FORGED"),
            "{line}"
        );
        assert!(
            !line.contains('\u{202E}') && !line.contains('\u{1b}'),
            "{line}"
        );
    }
}

/// The child of [`a_hostile_error_is_logged_as_one_bounded_line`]: logs as the window does and
/// runs the link until the daemon is found not answering.
fn log_child(address: &str) {
    my_drive_log::init(my_drive_log::Options {
        directives: Some("info".to_owned()),
        format: Some(my_drive_log::Format::Terminal),
    })
    .unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let folder = PathBuf::from(std::env::var_os(LOG_CHILD_UNITS).unwrap());
    let owners: Vec<u32> = std::env::var(LOG_CHILD_OWNERS)
        .unwrap()
        .split(',')
        .map(|owner| owner.parse().unwrap())
        .collect();
    runtime.block_on(async {
        let (_link, mut statuses) = Statuses::link(
            Bus::Address(address.to_owned()),
            check_trusting(
                &folder,
                &owners,
                my_drive_ipc::SystemBus::at(
                    std::env::var(LOG_CHILD_SYSTEM).unwrap(),
                    [rustix::process::geteuid().as_raw()],
                ),
            ),
        );
        statuses.until(Phase::NotAnswering).await;
    });
}

/// ARCHITECTURE §4, DESIGN §4.5: the owner of the daemon's name runs outside `my-drived.service`.
/// The window shows "Not our service" with the reason and sends it nothing at all: not even the
/// start (which goes to the bus) or a read of its version. Try again checks again; once the
/// check passes, the window reads from it.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_outside_the_unit_is_not_our_service_and_is_sent_nothing() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    systemd.fake.set(SystemdAnswer::Unit(FakeUnit {
        id: "app-org.example.Terminal-1234.scope".to_owned(),
        ..systemd.unit()
    }));
    let fake = FakeDaemon::start(bus.address(), Answer::Text("6.6.6".to_owned()))
        .await
        .unwrap();
    let (link, mut statuses) = Statuses::link(address(&bus), systemd.check());
    let refused = statuses.until(Phase::NotOurService).await;
    assert_eq!(
        refused.problem,
        Some(Problem::NotOurs(Distrust::NotOurUnit))
    );
    assert_eq!(refused.daemon_version, None);
    // Every status before it was Connecting: the check came before anything was shown.
    for status in &statuses.seen[..statuses.seen.len() - 1] {
        assert_eq!(status.phase, Phase::Connecting, "{:#?}", statuses.seen);
    }
    assert_eq!(fake.calls().await, 0);
    assert_eq!(systemd.fake.asked().len(), 1);

    // Try again while it still fails: checked again, still nothing sent.
    link.start_again();
    statuses
        .until_matching("retrying", |status| status.retrying)
        .await;
    let again = statuses
        .until_matching("not retrying", |status| !status.retrying)
        .await;
    assert_eq!(again.phase, Phase::NotOurService);
    assert_eq!(systemd.fake.asked().len(), 2);
    assert_eq!(fake.calls().await, 0);

    // The owner is in its unit now (as after the unit file was fixed): Try again checks it, it
    // passes, and only then is it read, once.
    systemd.fake.set(SystemdAnswer::Unit(systemd.unit()));
    link.start_again();
    let running = statuses.until(Phase::Running).await;
    assert_eq!(running.daemon_version.as_deref(), Some("6.6.6"));
    assert_eq!(systemd.fake.asked().len(), 3);
    assert_eq!(fake.calls().await, 1);
}

/// A program of ours that owns `org.freedesktop.systemd1` on the session bus, which the system
/// manager does not vouch for, is not asked anything about the daemon, and the daemon's name's
/// owner is sent nothing: "my-drive couldn't check it".
#[tokio::test(flavor = "multi_thread")]
async fn a_user_manager_the_system_does_not_vouch_for_is_not_believed() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    systemd.system.fake.set(SystemdAnswer::Unit(FakeUnit {
        id: "session-2.scope".to_owned(),
        ..FakeUnit::user_manager()
    }));
    let fake = FakeDaemon::start(bus.address(), Answer::Text("6.6.6".to_owned()))
        .await
        .unwrap();
    let (_link, mut statuses) = Statuses::link(address(&bus), systemd.check());
    let refused = statuses.until(Phase::NotOurService).await;
    assert_eq!(
        refused.problem,
        Some(Problem::NotOurs(Distrust::ManagerNotVouched))
    );
    assert_eq!(systemd.fake.asked(), Vec::<i32>::new());
    assert_eq!(fake.calls().await, 0);
}

/// Each reason the check fails for reads as DESIGN §4.5's detail line.
#[tokio::test(flavor = "multi_thread")]
async fn every_failed_check_says_why() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    let fake = FakeDaemon::start(bus.address(), Answer::Text("1.0".to_owned()))
        .await
        .unwrap();
    let outside = std::env::temp_dir().join("my-drived.service");
    let cases = [
        (
            SystemdAnswer::Unit(FakeUnit {
                transient: true,
                ..systemd.unit()
            }),
            Distrust::NotOurUnit,
        ),
        (SystemdAnswer::NoUnit, Distrust::NotOurUnit),
        (SystemdAnswer::UnitGone, Distrust::NotOurUnit),
        (
            SystemdAnswer::Unit(FakeUnit {
                active_state: "deactivating".to_owned(),
                ..systemd.unit()
            }),
            Distrust::not_active("deactivating"),
        ),
        (
            // PID 1 is never the fake daemon: inside the unit, but not its main process.
            SystemdAnswer::Unit(FakeUnit {
                main_pid: Some(1),
                ..systemd.unit()
            }),
            Distrust::NotMainProcess,
        ),
        (SystemdAnswer::TooOld, Distrust::OldSystemd),
        (
            SystemdAnswer::Unit(FakeUnit::daemon(outside.to_string_lossy())),
            Distrust::untrusted_file(&outside.to_string_lossy()),
        ),
    ];
    for (answer, expected) in cases {
        systemd.fake.set(answer.clone());
        let (_link, mut statuses) = Statuses::link(address(&bus), systemd.check());
        let refused = statuses.until(Phase::NotOurService).await;
        assert_eq!(
            refused.problem,
            Some(Problem::NotOurs(expected)),
            "{answer:?}"
        );
    }
    assert_eq!(fake.calls().await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_systemd_that_does_not_answer_is_told_in_time() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    systemd.fake.set(SystemdAnswer::Silent);
    let fake = FakeDaemon::start(bus.address(), Answer::Text("1.0".to_owned()))
        .await
        .unwrap();
    let check = systemd.check().with_timeout(Duration::from_millis(300));
    let (_link, mut statuses) = Statuses::link(address(&bus), check);
    let refused = statuses.until(Phase::NotOurService).await;
    assert_eq!(refused.problem, Some(Problem::NotOurs(Distrust::TimedOut)));
    assert_eq!(fake.calls().await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_without_systemd_is_not_our_service() {
    let bus = TestBus::builder().start_or_fail();
    let fake = FakeDaemon::start(bus.address(), Answer::Text("1.0".to_owned()))
        .await
        .unwrap();
    let units = UnitFolder::new_in(Path::new(env!("CARGO_TARGET_TMPDIR"))).unwrap();
    let system = SystemManager::start().await;
    let (_link, mut statuses) = Statuses::link(
        address(&bus),
        check_trusting(units.path(), units.owners(), system.system_bus()),
    );
    let refused = statuses.until(Phase::NotOurService).await;
    assert_eq!(refused.problem, Some(Problem::NotOurs(Distrust::NoSystemd)));
    assert_eq!(fake.calls().await, 0);
}

/// A new owner is checked again, and Connecting shows until it passes: our daemon stops, a
/// program outside the unit takes the name, the window refuses it; it goes, and the window is
/// back on "my-drive stopped".
#[tokio::test(flavor = "multi_thread")]
async fn a_new_owner_is_checked_again() {
    let bus = bus_with_daemon();
    let systemd = systemd(&bus).await;
    let client = bus.connect().await.unwrap();
    let (_link, mut statuses) = Statuses::link(address(&bus), systemd.check());
    statuses.until(Phase::Running).await;
    let asked = systemd.fake.asked().len();
    terminate(owner_pid(&client).await);
    statuses.until(Phase::Stopped).await;
    wait_until_unowned(&client, BUS_NAME, TIMEOUT)
        .await
        .unwrap();

    systemd.fake.set(SystemdAnswer::Unit(FakeUnit {
        id: "app-org.example.Terminal-1234.scope".to_owned(),
        ..systemd.unit()
    }));
    let by_hand = ByHand::start(&bus);
    let connecting = statuses.until(Phase::Connecting).await;
    assert_eq!(connecting.daemon_version, None);
    let refused = statuses.until(Phase::NotOurService).await;
    assert_eq!(
        refused.problem,
        Some(Problem::NotOurs(Distrust::NotOurUnit))
    );
    assert_eq!(
        systemd.fake.asked().last().copied(),
        Some(i32::try_from(by_hand.0.id()).unwrap())
    );
    assert!(systemd.fake.asked().len() > asked);

    drop(by_hand);
    let stopped = statuses.until(Phase::Stopped).await;
    assert_eq!(stopped.problem, None);
}

/// A debug build may skip the check (`MY_DRIVE_DEV_UNCHECKED_DAEMON=1`, ARCHITECTURE §4): a
/// daemon started by hand on a bus with no systemd at all is then read.
#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread")]
async fn a_development_build_can_use_a_daemon_started_by_hand() {
    let bus = TestBus::builder().start_or_fail();
    let client = bus.connect().await.unwrap();
    let by_hand = ByHand::start(&bus);
    assert_eq!(owner_pid(&client).await, by_hand.0.id());
    let (_link, mut statuses) =
        Statuses::link(address(&bus), OwnerCheck::unchecked_for_development());
    let running = statuses.until(Phase::Running).await;
    assert_eq!(running.daemon_version.as_deref(), Some(my_drived::VERSION));
}
