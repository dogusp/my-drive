//! One window per session (DESIGN §4.1, §15.9), with the real program on a private session
//! bus, offscreen: the first start holds the application id and serves
//! `org.freedesktop.Application`; a second start hands its launch ids over and exits 0, and
//! several at once leave exactly one window; an owner of the name that is not this program gets
//! nothing, and one that does not answer does not keep a start from opening its own window; a
//! signal closes the window the normal way, or ends it when its Qt thread hangs; a start while
//! it closes ends with a window that holds the application id, and so do several; and a program
//! that floods the window with requests shows it a few times a second at most. Also:
//! the size the window opens with is the remembered one, fitted to the screen. What a start
//! passes on and what an owner that is closing answers are tested in-process
//! (`single_instance`'s unit tests), where the owner can be made to misbehave.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

#[path = "support/stall.rs"]
mod stall;

use std::{
    collections::HashMap,
    io::{BufRead as _, BufReader},
    os::unix::process::ExitStatusExt as _,
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use futures_util::StreamExt as _;
use my_drive::{
    APP_ID,
    launch::{ACTIVATION_TOKEN_KEY, LIMIT, STARTUP_ID_KEY},
    signals::PATIENCE,
    single_instance::{INTERFACE, LOG_SPACING, OBJECT_PATH, SHOW_BURST, SHOW_SPACING},
};
use my_drive_test_bus::{TestBus, wait_for_owner};
use zbus::{Connection, OwnedVariant, Variant, fdo, interface};

/// How long a window may take to start or to say something.
const TIMEOUT: Duration = Duration::from_secs(30);

/// The windows of this test program that run now, for [`give_up`].
static RUNNING: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Fails the test that waited in vain, saying `why`, after saving what every running window and
/// this program itself were doing ([`stall`]).
fn give_up(why: &str) -> ! {
    let mut pids = RUNNING.lock().unwrap().clone();
    pids.push(std::process::id());
    panic!("{}", stall::save(why, &pids));
}

/// A window program, its log read line by line.
struct Window {
    child: Child,
    lines: mpsc::Receiver<String>,
    seen: Vec<String>,
}

impl Window {
    /// Starts the window on `bus`, offscreen, with its state in `state` and `environment` added.
    fn start(bus: &TestBus, state: &Path, environment: &[(&str, &str)]) -> Self {
        let mut command: Command = bus.command(env!("CARGO_BIN_EXE_my-drive"));
        command
            .env("QT_QPA_PLATFORM", "offscreen")
            .env("XDG_STATE_HOME", state)
            .env("XDG_CACHE_HOME", state.join("cache"))
            // Every `Activate` is logged at debug, the first of a burst also at info.
            .env("MY_DRIVE_LOG", "info,my_drive=debug")
            .env_remove("JOURNAL_STREAM")
            .env_remove("XDG_ACTIVATION_TOKEN")
            .env_remove("DESKTOP_STARTUP_ID")
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        for (name, value) in environment {
            command.env(name, value);
        }
        Self::run(command)
    }

    /// Starts `command` and reads its log.
    fn run(mut command: Command) -> Self {
        let mut child = command.spawn().unwrap();
        RUNNING.lock().unwrap().push(child.id());
        let stderr = child.stderr.take().unwrap();
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            lines,
            seen: Vec::new(),
        }
    }

    /// Waits for a log line containing `text` and returns it.
    fn until(&mut self, text: &str) -> String {
        if let Some(line) = self.seen.iter().find(|line| line.contains(text)) {
            return line.clone();
        }
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    self.seen.push(line.clone());
                    if line.contains(text) {
                        return line;
                    }
                }
                Err(error) => give_up(&format!(
                    "no line with {text:?} ({error}): {:#?}",
                    self.seen
                )),
            }
        }
    }

    /// Waits for the program to exit, and the rest of its log.
    fn exit(&mut self) -> ExitStatus {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                while let Ok(line) = self.lines.recv_timeout(Duration::from_millis(200)) {
                    self.seen.push(line);
                }
                return status;
            }
            if Instant::now() >= deadline {
                give_up(&format!("the program did not exit: {:#?}", self.seen));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn said(&self, text: &str) -> bool {
        self.seen.iter().any(|line| line.contains(text))
    }

    /// How many lines so far contain `text`.
    fn count(&self, text: &str) -> usize {
        self.seen.iter().filter(|line| line.contains(text)).count()
    }

    /// Reads every line that comes within `wait`.
    fn drain(&mut self, wait: Duration) {
        let deadline = Instant::now() + wait;
        while let Ok(line) = self
            .lines
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            self.seen.push(line);
        }
    }

    fn pid(&self) -> rustix::process::Pid {
        rustix::process::Pid::from_raw(i32::try_from(self.child.id()).unwrap()).unwrap()
    }

    fn signal(&self, signal: rustix::process::Signal) {
        rustix::process::kill_process(self.pid(), signal).unwrap();
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = rustix::process::kill_process(self.pid(), rustix::process::Signal::CONT);
        let _ = self.child.kill();
        RUNNING
            .lock()
            .unwrap()
            .retain(|pid| *pid != self.child.id());
        let _ = self.child.wait();
    }
}

/// A program that is not my-drive's window (this test binary) holding the application id: it
/// records every `Activate` and answers it.
struct ForeignWindow {
    received: Arc<Mutex<Vec<HashMap<String, OwnedVariant>>>>,
}

#[interface(name = "org.freedesktop.Application")]
impl ForeignWindow {
    fn activate(&self, platform_data: HashMap<String, OwnedVariant>) {
        self.received.lock().unwrap().push(platform_data);
    }
}

async fn foreign_window(
    bus: &TestBus,
) -> (Connection, Arc<Mutex<Vec<HashMap<String, OwnedVariant>>>>) {
    let received = Arc::new(Mutex::new(Vec::new()));
    let connection = zbus::connection::Builder::address(bus.address())
        .serve_at(
            OBJECT_PATH,
            ForeignWindow {
                received: Arc::clone(&received),
            },
        )
        .name(APP_ID)
        .build()
        .await
        .unwrap();
    (connection, received)
}

/// The handoff with two real windows: the second start passes its launch ids to the first and
/// exits 0 without starting Qt; the first says it was asked, with both ids, and shows itself.
/// Once the first is gone, a new start holds the name itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_start_hands_over_to_the_open_window_and_exits_0() {
    let bus = TestBus::builder().start_or_fail();
    let state = tempfile::tempdir().unwrap();
    let mut first = Window::start(&bus, state.path(), &[]);
    first.until("the window holds its application id");
    first.until("window started");
    let client = bus.connect().await.unwrap();
    wait_for_owner(&client, APP_ID, TIMEOUT).await.unwrap();

    let started = Instant::now();
    let mut second = Window::start(
        &bus,
        state.path(),
        &[
            ("XDG_ACTIVATION_TOKEN", "token-from-the-launcher"),
            ("DESKTOP_STARTUP_ID", "launcher-1_TIME4242"),
        ],
    );
    let status = second.exit();
    assert!(status.success(), "{status:?}: {:#?}", second.seen);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert!(second.said("the window that is already open was asked to show itself"));
    assert!(!second.said("window started"), "{:#?}", second.seen);

    let asked = first.until("another start asked to show the window");
    assert!(asked.contains(r#"activation_token="true""#), "{asked}");
    assert!(asked.contains(r#"startup_id="true""#), "{asked}");
    first.until("shown for another start");
    // A start without ids: asked all the same, with none.
    let mut third = Window::start(&bus, state.path(), &[]);
    assert!(third.exit().success());
    first.seen.clear();
    let asked = first.until("another start asked to show the window");
    assert!(asked.contains(r#"activation_token="false""#), "{asked}");
    assert!(asked.contains(r#"startup_id="false""#), "{asked}");

    // The first window ends: the next start holds the name.
    drop(first);
    my_drive_test_bus::wait_until_unowned(&client, APP_ID, TIMEOUT)
        .await
        .unwrap();
    let mut fourth = Window::start(&bus, state.path(), &[]);
    fourth.until("the window holds its application id");
    fourth.until("window started");
}

/// A running window takes from a caller only launch ids it could have been launched with; the
/// rest are dropped. `Open` and `ActivateAction` answer "not supported".
#[tokio::test(flavor = "multi_thread")]
async fn a_running_window_checks_what_a_caller_passes() {
    let bus = TestBus::builder().start_or_fail();
    let state = tempfile::tempdir().unwrap();
    let mut window = Window::start(&bus, state.path(), &[]);
    window.until("window started");
    let client = bus.connect().await.unwrap();
    wait_for_owner(&client, APP_ID, TIMEOUT).await.unwrap();

    let too_long = "x".repeat(LIMIT + 1);
    let mut data: HashMap<&str, Variant<'_>> = HashMap::new();
    data.insert(ACTIVATION_TOKEN_KEY, Variant::from(too_long.as_str()));
    data.insert(STARTUP_ID_KEY, Variant::from(7_u32));
    client
        .call_method(
            Some(APP_ID),
            OBJECT_PATH,
            Some(INTERFACE),
            "Activate",
            &(data,),
        )
        .await
        .unwrap();
    let asked = window.until("another start asked to show the window");
    assert!(asked.contains(r#"activation_token="false""#), "{asked}");
    assert!(asked.contains(r#"startup_id="false""#), "{asked}");

    let no_data: HashMap<&str, Variant<'_>> = HashMap::new();
    let open = client
        .call_method(
            Some(APP_ID),
            OBJECT_PATH,
            Some(INTERFACE),
            "Open",
            &(vec!["file:///etc/passwd"], &no_data),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&open, zbus::Error::FDO(error) if matches!(**error, fdo::Error::NotSupported(_))),
        "{open:?}"
    );
    let action = client
        .call_method(
            Some(APP_ID),
            OBJECT_PATH,
            Some(INTERFACE),
            "ActivateAction",
            &("quit", Vec::<Variant<'_>>::new(), &no_data),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&action, zbus::Error::FDO(error) if matches!(**error, fdo::Error::NotSupported(_))),
        "{action:?}"
    );
    // Still running.
    assert!(window.child.try_wait().unwrap().is_none());
}

/// A program that holds the name but is not this one (here: the test binary) gets nothing, not
/// even a launch token: the start opens its own window and logs who holds the name.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_that_is_not_this_program_gets_nothing() {
    let bus = TestBus::builder().start_or_fail();
    let state = tempfile::tempdir().unwrap();
    let (_connection, received) = foreign_window(&bus).await;
    let started = Instant::now();
    let mut start = Window::start(
        &bus,
        state.path(),
        &[
            ("XDG_ACTIVATION_TOKEN", "secret-token"),
            ("DESKTOP_STARTUP_ID", "secret_TIME1"),
        ],
    );
    let refused = start.until("is not my-drive's window; nothing is sent to it");
    let pid = format!(r#"pid="{}""#, std::process::id());
    assert!(refused.contains(&pid), "{refused}");
    assert!(refused.contains("cgroup="), "{refused}");
    assert!(
        refused.contains("another file than this program"),
        "{refused}"
    );
    let alone = start.until("opening a window of this start's own");
    assert!(alone.contains("not my-drive's window"), "{alone}");
    start.until("window started");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(received.lock().unwrap().is_empty());
    assert!(!start.seen.iter().any(|line| line.contains("secret")));
}

/// A window that holds the name and never answers (stopped with `SIGSTOP`): five seconds after
/// it started, the start opens its own window, without the name, and says why.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_that_does_not_answer_does_not_keep_the_window_from_opening() {
    let bus = TestBus::builder().start_or_fail();
    let state = tempfile::tempdir().unwrap();
    let mut first = Window::start(&bus, state.path(), &[]);
    first.until("window started");
    first.signal(rustix::process::Signal::STOP);
    let started = Instant::now();
    let mut start = Window::start(&bus, state.path(), &[("XDG_ACTIVATION_TOKEN", "t")]);
    let alone = start.until("opening a window of this start's own");
    assert!(alone.contains("doesn't answer"), "{alone}");
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(4900) && waited < Duration::from_secs(7),
        "{waited:?}"
    );
    start.until("window started");
    // Woken, the first window hears the request that waited and lives on.
    first.signal(rustix::process::Signal::CONT);
    first.until("another start asked to show the window");
    assert!(first.child.try_wait().unwrap().is_none());
}

/// Several starts at once: exactly one holds the name and opens the window; every other exits
/// 0, and the window hears each of them.
#[tokio::test(flavor = "multi_thread")]
async fn several_starts_at_once_leave_one_window() {
    const STARTS: usize = 5;
    let bus = TestBus::builder().start_or_fail();
    let state = tempfile::tempdir().unwrap();
    let mut starts: Vec<Window> = (0..STARTS)
        .map(|_| Window::start(&bus, state.path(), &[]))
        .collect();
    let deadline = Instant::now() + TIMEOUT;
    let mut exited = 0;
    let mut primary = None;
    while exited + usize::from(primary.is_some()) < STARTS {
        if Instant::now() >= deadline {
            give_up("the starts did not settle");
        }
        for (index, start) in starts.iter_mut().enumerate() {
            start.drain(Duration::from_millis(20));
            if start.said("the window holds its application id") && primary.is_none() {
                primary = Some(index);
            }
        }
        exited = starts
            .iter_mut()
            .filter_map(|start| start.child.try_wait().unwrap())
            .inspect(|status| assert!(status.success(), "{status:?}"))
            .count();
    }
    let primary = primary.unwrap();
    for (index, start) in starts.iter_mut().enumerate() {
        if index != primary {
            assert!(start.exit().success());
            assert!(start.said("the window that is already open was asked to show itself"));
            assert!(!start.said("window started"));
        }
    }
    let window = &mut starts[primary];
    window.until("window started");
    let deadline = Instant::now() + TIMEOUT;
    while window.count("another start asked to show the window") < STARTS - 1 {
        assert!(Instant::now() < deadline, "{:#?}", window.seen);
        window.drain(Duration::from_millis(100));
    }
    window.drain(Duration::from_millis(500));
    assert_eq!(
        window.count("another start asked to show the window"),
        STARTS - 1
    );
    assert!(window.child.try_wait().unwrap().is_none());
}

/// `Activate` the moment the name appears, before the window exists: answered, kept, and the
/// window shows itself for it once it is up.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_before_the_window_exists_is_shown_once_it_does() {
    let bus = TestBus::builder().start_or_fail();
    let state = tempfile::tempdir().unwrap();
    let client = bus.connect().await.unwrap();
    let dbus = zbus::fdo::DBusProxy::new(&client).await.unwrap();
    let mut changes = dbus
        .receive_name_owner_changed_with_args(&[(0, APP_ID)])
        .await
        .unwrap();
    let mut window = Window::start(&bus, state.path(), &[]);
    let owner = loop {
        let change = changes.next().await.unwrap();
        if let Some(owner) = change.args().unwrap().new_owner().as_ref() {
            break owner.to_owned();
        }
    };
    let mut data: HashMap<&str, Variant<'_>> = HashMap::new();
    data.insert(ACTIVATION_TOKEN_KEY, Variant::from("early"));
    client
        .call_method(
            Some(owner.as_ref()),
            OBJECT_PATH,
            Some(INTERFACE),
            "Activate",
            &(data,),
        )
        .await
        .unwrap();
    let asked = window.until("another start asked to show the window");
    assert!(asked.contains(r#"activation_token="true""#), "{asked}");
    window.until("window started");
    window.until("shown for another start");
    assert_eq!(window.count("shown for another start"), 1);
}

/// `SIGTERM` closes the window the normal way: it exits 0, gives the name up and remembers its
/// size. `SIGINT` does the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_signal_closes_the_window_and_its_size_is_remembered() {
    for signal in [rustix::process::Signal::TERM, rustix::process::Signal::INT] {
        let bus = TestBus::builder().start_or_fail();
        let state = tempfile::tempdir().unwrap();
        let client = bus.connect().await.unwrap();
        let mut window = Window::start(&bus, state.path(), &[]);
        window.until("window started");
        wait_for_owner(&client, APP_ID, TIMEOUT).await.unwrap();
        window.signal(signal);
        let status = window.exit();
        assert!(
            status.success(),
            "{signal:?}: {status:?} {:#?}",
            window.seen
        );
        assert!(window.said("asked to quit: closing the window"));
        // The name is given up right after the event loop ends, before anything else is done:
        // a start that finds it taken would otherwise wait for a window that is gone.
        let at = |text: &str| {
            window
                .seen
                .iter()
                .position(|line| line.contains(text))
                .unwrap_or_else(|| panic!("no line with {text:?}: {:#?}", window.seen))
        };
        let released = at("the window gave its application id up");
        assert!(released < at("window closed"));
        assert!(released < at("the window's size was remembered"));
        my_drive_test_bus::wait_until_unowned(&client, APP_ID, TIMEOUT)
            .await
            .unwrap();
        let saved = std::fs::read_to_string(state.path().join("my-drive/window.toml")).unwrap();
        // The default size, 820×600, opened fitted to the 800-pixel-wide screen and never
        // resized: what is remembered is still 820×600, not the fitted size.
        assert!(saved.contains("width = 820"), "{saved}");
        assert!(saved.contains("height = 600"), "{saved}");
    }
}

/// Once the window is closing, `Activate` answers an error at once: from the first refusal on,
/// every call is refused, and nothing is shown for them. A closing window lives only for some
/// tens of milliseconds, so on a busy machine every call may miss it: the test closes windows
/// until one was asked while it closed, which without the refusal never happens.
#[tokio::test(flavor = "multi_thread")]
async fn a_closing_window_refuses_requests() {
    const WINDOWS: usize = 20;
    for _ in 0..WINDOWS {
        if refusals_of_a_closing_window().await > 0 {
            return;
        }
    }
    panic!("none of {WINDOWS} closing windows refused a request");
}

/// Closes a window with `SIGTERM` while asking it to show itself again and again; how many of
/// the requests it refused.
async fn refusals_of_a_closing_window() -> usize {
    let bus = TestBus::builder().start_or_fail();
    let state = tempfile::tempdir().unwrap();
    let client = bus.connect().await.unwrap();
    let mut window = Window::start(&bus, state.path(), &[]);
    window.until("window started");
    let owner = wait_for_owner(&client, APP_ID, TIMEOUT).await.unwrap();
    let mut results = Vec::new();
    window.signal(rustix::process::Signal::TERM);
    for index in 0..10_000 {
        let mut data: HashMap<&str, Variant<'_>> = HashMap::new();
        let token = format!("t{index}");
        data.insert(ACTIVATION_TOKEN_KEY, Variant::from(token.as_str()));
        let call = client
            .call_method(
                Some(owner.as_ref()),
                OBJECT_PATH,
                Some(INTERFACE),
                "Activate",
                &(data,),
            )
            .await;
        match call {
            Ok(_) => results.push(true),
            Err(zbus::Error::FDO(error)) if matches!(*error, fdo::Error::Failed(_)) => {
                results.push(false);
            }
            // The window's connection is gone.
            Err(_) => break,
        }
    }
    assert!(window.exit().success());
    let first_refusal = results.iter().position(|accepted| !accepted);
    if let Some(first) = first_refusal {
        assert!(
            results[first..].iter().all(|accepted| !accepted),
            "{results:?}"
        );
    }
    // Every accepted request came before the window closed, and was shown.
    let accepted = results.iter().filter(|accepted| **accepted).count();
    if accepted > 0 {
        assert!(window.said("shown for another start"), "{:#?}", window.seen);
    }
    let closed = window
        .seen
        .iter()
        .position(|line| line.contains("window closed"))
        .unwrap();
    assert!(
        !window.seen[closed..]
            .iter()
            .any(|line| line.contains("shown for another start"))
    );
    results.len() - accepted
}

/// How many times the tests of starts while a window closes go through their delays: once, or
/// `MY_DRIVE_CLOSING_ROUNDS` times, to measure how often a race is lost.
fn closing_rounds() -> usize {
    std::env::var("MY_DRIVE_CLOSING_ROUNDS").map_or(1, |rounds| rounds.parse().unwrap())
}

/// How long after the signal that closes a window the next starts come, in milliseconds.
const CLOSING_DELAYS: [u64; 6] = [0, 1, 2, 5, 10, 20];

/// The process that holds the application id.
async fn holder(client: &Connection) -> u32 {
    let owner = wait_for_owner(client, APP_ID, TIMEOUT).await.unwrap();
    fdo::DBusProxy::new(client)
        .await
        .unwrap()
        .get_connection_unix_process_id(owner.into())
        .await
        .unwrap()
}

/// A start while the window closes ends with a window: either the closing window showed itself
/// for it before the quit (it asked first), or it opens its own, and that one holds the
/// application id: a window without it would let every later start open yet another.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_while_the_window_closes_ends_with_a_window() {
    let (mut opened, mut handed_over, mut nameless) = (0, 0, Vec::new());
    for delay in CLOSING_DELAYS.repeat(closing_rounds()) {
        let bus = TestBus::builder().start_or_fail();
        let state = tempfile::tempdir().unwrap();
        let mut first = Window::start(&bus, state.path(), &[]);
        first.until("window started");
        first.signal(rustix::process::Signal::TERM);
        std::thread::sleep(Duration::from_millis(delay));
        let mut second = Window::start(&bus, state.path(), &[]);
        assert!(first.exit().success());
        second.drain(Duration::from_millis(100));
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if second.said("window started") {
                opened += 1;
                if second.said("the window holds its application id") {
                    let client = bus.connect().await.unwrap();
                    assert_eq!(holder(&client).await, second.child.id());
                } else {
                    nameless.push((delay, std::mem::take(&mut second.seen)));
                }
                break;
            }
            if let Some(status) = second.child.try_wait().unwrap() {
                second.drain(Duration::from_millis(200));
                assert!(status.success());
                assert!(
                    second.said("the window that is already open was asked to show itself"),
                    "{:#?}",
                    second.seen
                );
                assert!(
                    first.said("shown for another start"),
                    "{delay} ms: handed over to a window that never showed: {:#?}",
                    first.seen
                );
                handed_over += 1;
                break;
            }
            if Instant::now() >= deadline {
                give_up(&format!(
                    "{delay} ms: the second start neither opened nor exited: {:#?}",
                    second.seen
                ));
            }
            second.drain(Duration::from_millis(50));
        }
    }
    println!(
        "{opened} opened a window, {} of them without the application id; {handed_over} handed over",
        nameless.len()
    );
    assert!(nameless.is_empty(), "{nameless:#?}");
}

/// Several starts while the window closes: all of them wait for the application id, one gets
/// it, and the others hand over to that one. Exactly one window is left.
#[tokio::test(flavor = "multi_thread")]
async fn several_starts_while_the_window_closes_leave_one_window() {
    const STARTS: usize = 3;
    for delay in CLOSING_DELAYS.repeat(closing_rounds()) {
        let bus = TestBus::builder().start_or_fail();
        let state = tempfile::tempdir().unwrap();
        let mut first = Window::start(&bus, state.path(), &[]);
        first.until("window started");
        first.signal(rustix::process::Signal::TERM);
        std::thread::sleep(Duration::from_millis(delay));
        let mut starts: Vec<Window> = (0..STARTS)
            .map(|_| Window::start(&bus, state.path(), &[]))
            .collect();
        assert!(first.exit().success());
        let deadline = Instant::now() + TIMEOUT;
        let running = loop {
            let mut running = Vec::new();
            let mut settled = true;
            for (index, start) in starts.iter_mut().enumerate() {
                start.drain(Duration::from_millis(20));
                if let Some(status) = start.child.try_wait().unwrap() {
                    assert!(status.success(), "{status:?}");
                } else {
                    running.push(index);
                    settled &= start.said("window started");
                }
            }
            if settled {
                break running;
            }
            if Instant::now() >= deadline {
                give_up(&format!("{delay} ms: the starts did not settle"));
            }
        };
        let logs: Vec<_> = starts.iter().map(|start| &start.seen).collect();
        // None at all only when every start asked before the quit, and was shown.
        if running.is_empty() {
            assert!(
                first.said("shown for another start"),
                "{delay} ms: {logs:#?}"
            );
            continue;
        }
        assert_eq!(running.len(), 1, "{delay} ms: {logs:#?}");
        let client = bus.connect().await.unwrap();
        assert_eq!(
            holder(&client).await,
            starts[running[0]].child.id(),
            "{delay} ms: {logs:#?}"
        );
    }
}

/// `Activate` on the window with `token`.
async fn activate(client: &Connection, token: &str) {
    let mut data: HashMap<&str, Variant<'_>> = HashMap::new();
    data.insert(ACTIVATION_TOKEN_KEY, Variant::from(token));
    client
        .call_method(
            Some(APP_ID),
            OBJECT_PATH,
            Some(INTERFACE),
            "Activate",
            &(data,),
        )
        .await
        .unwrap();
}

/// A program that asks the window to show itself in a loop, each time with another made-up
/// token, shows it a few times and then at the limit's pace; one that sends ids that are not
/// even usable writes one warning, not one per request. The window's own lines about both are
/// spaced out.
#[tokio::test(flavor = "multi_thread")]
async fn a_flood_of_made_up_ids_neither_raises_the_window_nor_fills_the_log() {
    let bus = TestBus::builder().start_or_fail();
    let state = tempfile::tempdir().unwrap();
    let mut window = Window::start(&bus, state.path(), &[]);
    window.until("window started");
    let client = bus.connect().await.unwrap();
    wait_for_owner(&client, APP_ID, TIMEOUT).await.unwrap();
    let times = |length: Duration, each: Duration| {
        usize::try_from(length.as_millis() / each.as_millis()).unwrap()
    };

    let started = Instant::now();
    let mut asked = 0;
    while started.elapsed() < Duration::from_secs(3) {
        activate(&client, &format!("junk{asked}")).await;
        asked += 1;
    }
    let took = started.elapsed();
    window.drain(Duration::from_millis(300));
    let shown = window.count("shown for another start");
    let most = usize::try_from(SHOW_BURST).unwrap() + times(took, SHOW_SPACING) + 1;
    assert!(shown <= most, "shown {shown} times in {took:?}");
    assert!(shown > usize::try_from(SHOW_BURST).unwrap(), "{shown}");

    for _ in 0..500 {
        activate(&client, "caf\u{e9}").await;
    }
    window.drain(Duration::from_millis(500));
    let most = 1 + times(started.elapsed(), LOG_SPACING);
    let at = |level: &str, text: &str| {
        window
            .seen
            .iter()
            .filter(|line| line.contains(&format!("{level} ")) && line.contains(text))
            .count()
    };
    assert_eq!(window.count("dropped a launch id"), 500);
    assert!(at("WARN", "dropped a launch id") <= most);
    assert!(at("INFO", "shown for another start") <= most);
    assert!(at("INFO", "another start asked") <= most);
}

/// Stops the main thread of `window`, the Qt thread, and only that one, as a hang does; it
/// stays stopped as long as the calling thread lives.
#[allow(
    unsafe_code,
    reason = "stopping one thread of another process takes ptrace, which no crate here wraps"
)]
fn hang_qt_thread(window: &Window) {
    const SEIZE: std::ffi::c_uint = 0x4206;
    const INTERRUPT: std::ffi::c_uint = 0x4207;
    unsafe extern "C" {
        fn ptrace(request: std::ffi::c_uint, ...) -> std::ffi::c_long;
    }
    let pid = window.pid();
    for request in [SEIZE, INTERRUPT] {
        let none = std::ptr::null_mut::<std::ffi::c_void>();
        // SAFETY: C's `ptrace` with its four arguments; neither request reads or writes memory
        // of this process or the window's.
        let result = unsafe { ptrace(request, pid.as_raw_nonzero().get(), none, none) };
        assert_eq!(result, 0, "{}", std::io::Error::last_os_error());
    }
    // The stop is reported once; taken here, or the next wait would read it as the exit.
    let (_, status) = rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::empty())
        .unwrap()
        .unwrap();
    assert!(status.stopped(), "{status:?}");
}

/// A window whose Qt thread hangs cannot close: signals leave it its time, and one after that
/// ends it, as the signal does by default. The thread is stopped wherever it is, at times while
/// it writes a line and so holds the log: what the log says about the signals is not asserted.
#[tokio::test(flavor = "multi_thread")]
async fn a_window_that_hangs_is_ended_by_a_later_signal() {
    let bus = TestBus::builder().start_or_fail();
    for signal in [rustix::process::Signal::TERM, rustix::process::Signal::INT] {
        let state = tempfile::tempdir().unwrap();
        let mut window = Window::start(&bus, state.path(), &[]);
        // `main` catches the signals before it says so.
        window.until("window started");
        hang_qt_thread(&window);
        let first = Instant::now();
        let deadline = first + TIMEOUT;
        let status = loop {
            window.signal(signal);
            window.drain(Duration::from_millis(300));
            if let Some(status) = window.child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                give_up(&format!(
                    "{signal:?} never ended the window: {:#?}",
                    window.seen
                ));
            }
        };
        assert!(first.elapsed() >= PATIENCE, "{:?}", first.elapsed());
        assert_eq!(status.signal(), Some(signal.as_raw()), "{status:?}");
    }
}

/// What a test saves before it gives up on a program: every thread's name, state and wait, and
/// the machine's pressure, in the text and in the file it names.
#[test]
fn giving_up_on_a_program_saves_what_its_threads_wait_for() {
    let mut child = Command::new("sleep").arg("60").spawn().unwrap();
    let pid = child.id();
    // Until the child runs `sleep`, its thread still has this test's name.
    let deadline = Instant::now() + TIMEOUT;
    while std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .unwrap()
        .trim()
        != "sleep"
    {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let text = stall::save("a test of the saving itself", &[pid]);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(text.starts_with("a test of the saving itself"), "{text}");
    for reading in ["== at once", "== a second later"] {
        assert!(text.contains(reading), "{text}");
    }
    assert_eq!(
        text.matches(&format!("/proc/{pid}/task/{pid}: sleep"))
            .count(),
        2,
        "{text}"
    );
    for name in ["wchan", "stat", "syscall"] {
        assert_eq!(text.matches(&format!("  {name}: ")).count(), 2, "{text}");
    }
    assert!(text.contains("/proc/pressure"), "{text}");
    let file = text.lines().last().unwrap().strip_prefix("== saved to ");
    let saved = std::fs::read_to_string(file.unwrap()).unwrap();
    assert!(text.starts_with(&saved));
    std::fs::remove_file(file.unwrap()).unwrap();
}

/// Without a session bus the window opens anyway (its link then shows the No session bus page).
#[test]
fn without_a_bus_the_window_opens_alone() {
    let state = tempfile::tempdir().unwrap();
    let missing = state.path().join("no-bus");
    let mut command = Command::new(env!("CARGO_BIN_EXE_my-drive"));
    command
        .env("QT_QPA_PLATFORM", "offscreen")
        .env("XDG_STATE_HOME", state.path())
        .env("XDG_CACHE_HOME", state.path().join("cache"))
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}", missing.display()),
        )
        .env("MY_DRIVE_LOG", "info")
        .env_remove("JOURNAL_STREAM")
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut window = Window::run(command);
    let alone = window.until("opening a window of this start's own");
    assert!(alone.contains("cannot be reached"), "{alone}");
    window.until("window started");
}

/// The size the window opens with: the remembered one, shrunk to the offscreen screen
/// (800×800), never below the minimum; the defaults (820×600, so 800×600) when the file is
/// broken or a value out of range.
#[tokio::test(flavor = "multi_thread")]
async fn the_window_opens_with_its_remembered_size_fitted_to_the_screen() {
    let cases = [
        (
            "width = 700\nheight = 500\nmaximized = true\n",
            700,
            500,
            true,
        ),
        ("width = 1500\nheight = 1000\n", 800, 800, false),
        ("width = [\n", 800, 600, false),
        ("width = 100\nheight = 100\n", 800, 600, false),
    ];
    for (file, width, height, maximized) in cases {
        let bus = TestBus::builder().start_or_fail();
        let state = tempfile::tempdir().unwrap();
        let folder = state.path().join("my-drive");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("window.toml"), file).unwrap();
        let mut window = Window::start(&bus, state.path(), &[]);
        let opened = window.until("the window opens with its remembered size");
        assert!(
            opened.contains(&format!(r#"width="{width}""#)),
            "{file}: {opened}"
        );
        assert!(
            opened.contains(&format!(r#"height="{height}""#)),
            "{file}: {opened}"
        );
        assert!(
            opened.contains(&format!(r#"maximized="{maximized}""#)),
            "{file}: {opened}"
        );
    }
}
