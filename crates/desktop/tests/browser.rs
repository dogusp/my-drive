//! `Browser::open` against a fake OpenURI portal and a fake systemd user manager on a private
//! bus, with shell scripts standing in for `xdg-open`. Nothing here reaches the user's session:
//! the browser opener only uses the connection it is given. The fake manager handles
//! `ExecStart` and `ExecStartEx` as systemd 262 does (checked in a throw-away container, see
//! `expand`), so a launcher argument that systemd would rewrite shows up here too.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests and their helpers: a panic is how a test fails"
)]

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use my_drive_desktop::{
    Browser, FallbackFailure, Launcher, NotOpened, Opened, PortalFailure, SignInAddress,
};
use my_drive_test_bus::TestBus;
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Variant, fdo, interface, message::Header};

const ADDRESS: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/authorize?client_id=c&state=s&code_challenge=x";

fn address() -> SignInAddress {
    SignInAddress::new(ADDRESS).unwrap()
}

/// How the fake portal answers `OpenURI`.
#[derive(Debug, Clone)]
enum PortalAnswer {
    /// Returns the request path the caller expects and sends `Response(code)` on it.
    Respond(u32),
    /// Returns a path of its own choosing (a portal older than `handle_token`) and responds
    /// there.
    RespondElsewhere(u32),
    /// Like `RespondElsewhere`, but sends the response before the call returns.
    RespondElsewhereFirst(u32),
    /// Returns the expected path and responds after this many milliseconds.
    RespondAfter(u32, u64),
    /// Fails the call with this error name.
    Error(&'static str),
    /// Accepts the request and never responds.
    Silent,
    /// Never returns from the call.
    Hang,
}

#[derive(Debug, Default)]
struct PortalLog {
    calls: Vec<(String, String, HashMap<String, OwnedVariant>)>,
}

struct FakePortal {
    answer: PortalAnswer,
    log: Arc<Mutex<PortalLog>>,
}

#[interface(name = "org.freedesktop.portal.OpenURI")]
impl FakePortal {
    #[zbus(name = "OpenURI")]
    #[allow(
        clippy::needless_pass_by_value,
        reason = "zbus hands the message header over by value"
    )]
    async fn open_uri(
        &self,
        parent_window: String,
        uri: String,
        options: HashMap<String, OwnedVariant>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> fdo::Result<OwnedObjectPath> {
        let token = options
            .get("handle_token")
            .and_then(|value| String::try_from(value.try_clone().ok()?).ok())
            .unwrap_or_default();
        self.log
            .lock()
            .unwrap()
            .calls
            .push((parent_window, uri, options));
        let sender = header.sender().unwrap().to_string();
        let expected = format!(
            "/org/freedesktop/portal/desktop/request/{}/{token}",
            sender.trim_start_matches(':').replace('.', "_")
        );
        let elsewhere = "/org/freedesktop/portal/desktop/request/old/1".to_owned();
        let mut delay = 30;
        let (path, code) = match &self.answer {
            PortalAnswer::Respond(code) => (expected, Some(*code)),
            PortalAnswer::RespondElsewhere(code) => (elsewhere, Some(*code)),
            PortalAnswer::RespondAfter(code, after) => {
                delay = *after;
                (expected, Some(*code))
            }
            PortalAnswer::RespondElsewhereFirst(code) => {
                let results: HashMap<&str, Variant<'_>> = HashMap::new();
                connection
                    .emit_signal(
                        Some(sender.as_str()),
                        elsewhere.as_str(),
                        "org.freedesktop.portal.Request",
                        "Response",
                        &(*code, results),
                    )
                    .await
                    .unwrap();
                return Ok(OwnedObjectPath::try_from(elsewhere).unwrap());
            }
            PortalAnswer::Hang => std::future::pending().await,
            PortalAnswer::Error(name) => {
                return Err(fdo::Error::ZBus(zbus::Error::MethodError(
                    zbus::names::OwnedErrorName::try_from(*name).unwrap(),
                    Some("refused by the test".to_owned()),
                    zbus::message::Message::method_call("/", "Ping")
                        .build(&())
                        .unwrap(),
                )));
            }
            PortalAnswer::Silent => (expected, None),
        };
        if let Some(code) = code {
            let connection = connection.clone();
            let signal_path = path.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                let results: HashMap<&str, Variant<'_>> = HashMap::new();
                connection
                    .emit_signal(
                        Some(sender.as_str()),
                        signal_path.as_str(),
                        "org.freedesktop.portal.Request",
                        "Response",
                        &(code, results),
                    )
                    .await
                    .unwrap();
            });
        }
        Ok(OwnedObjectPath::try_from(path).unwrap())
    }
}

async fn serve_portal(bus: &TestBus, answer: PortalAnswer) -> (Connection, Arc<Mutex<PortalLog>>) {
    let connection = bus.connect().await.unwrap();
    let log = Arc::new(Mutex::new(PortalLog::default()));
    connection
        .object_server()
        .at(
            "/org/freedesktop/portal/desktop",
            FakePortal {
                answer,
                log: Arc::clone(&log),
            },
        )
        .await
        .unwrap();
    connection
        .request_name("org.freedesktop.portal.Desktop")
        .await
        .unwrap();
    (connection, log)
}

/// One transient unit the fake manager runs.
#[derive(Debug, Clone, Default)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "a record of what the fake manager saw, one flag per question a test asks"
)]
struct UnitState {
    name: String,
    mode: String,
    auxiliary: usize,
    /// The text properties, and the program of `ExecStart` or `ExecStartEx` under its name.
    properties: HashMap<String, String>,
    /// `ExecStart` or `ExecStartEx`.
    exec: String,
    flags: Vec<String>,
    environment: Vec<String>,
    add_ref: bool,
    /// The command line as given, and as the process got it.
    argv: Vec<String>,
    expanded: Vec<String>,
    /// `waitid` code of the main process: 0 running, 1 exited.
    code: i32,
    status: i32,
    referenced: bool,
    unreferenced: bool,
    collected: bool,
}

impl UnitState {
    /// Whether systemd would unload it now: it ended and nothing references it, and it either
    /// succeeded or is collected whatever its result.
    fn collectable(&self) -> bool {
        let ended = self.code != 0;
        let collect_failed =
            self.properties.get("CollectMode").map(String::as_str) == Some("inactive-or-failed");
        ended && !self.referenced && (self.status == 0 || collect_failed)
    }
}

#[derive(Debug, Default)]
struct ManagerLog {
    units: Vec<UnitState>,
}

/// A systemd user manager that runs a transient unit's command line as the real one would, and
/// reports its main process's exit the same way: a unit nothing references is unloaded when it
/// succeeds, or whatever its result with `CollectMode=inactive-or-failed`; one it cannot execute
/// exits with 203. With `old`, it is a manager without `ExecStartEx`.
struct FakeManager {
    log: Arc<Mutex<ManagerLog>>,
    old: bool,
}

fn unit_path(index: usize) -> String {
    format!("/org/freedesktop/systemd1/unit/u{index}")
}

fn method_error(name: &str, message: &str) -> fdo::Error {
    fdo::Error::ZBus(zbus::Error::MethodError(
        zbus::names::OwnedErrorName::try_from(name).unwrap(),
        Some(message.to_owned()),
        zbus::message::Message::method_call("/", "Ping")
            .build(&())
            .unwrap(),
    ))
}

/// What systemd 262 does to an `ExecStart` command line set over D-Bus (seen in a container):
/// `${NAME}` anywhere becomes the variable's value, a word that is exactly `$NAME` becomes the
/// value split at white space, `$$` becomes `$`; `$NAME` inside a word and `%` specifiers stay
/// as they are.
fn expand(argv: &[String], environment: &[String]) -> Vec<String> {
    let value = |name: &str| {
        environment
            .iter()
            .find_map(|entry| entry.strip_prefix(&format!("{name}=")))
            .unwrap_or_default()
            .to_owned()
    };
    let mut expanded = Vec::new();
    for argument in argv {
        if let Some(name) = argument.strip_prefix('$')
            && !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            expanded.extend(value(name).split_whitespace().map(ToOwned::to_owned));
            continue;
        }
        let mut out = String::new();
        let mut rest = argument.as_str();
        while let Some(index) = rest.find('$') {
            out.push_str(&rest[..index]);
            rest = &rest[index..];
            if let Some(after) = rest.strip_prefix("$$") {
                out.push('$');
                rest = after;
            } else if let Some(braced) = rest.strip_prefix("${")
                && let Some(end) = braced.find('}')
            {
                out.push_str(&value(&braced[..end]));
                rest = &braced[end + 1..];
            } else {
                out.push('$');
                rest = &rest[1..];
            }
        }
        out.push_str(rest);
        expanded.push(out);
    }
    expanded
}

#[test]
fn the_fake_manager_expands_like_systemd() {
    let argv = |list: &[&str]| {
        list.iter()
            .map(|text| (*text).to_owned())
            .collect::<Vec<_>>()
    };
    let environment = argv(&["MARK=expanded", "TWO=a b"]);
    assert_eq!(
        expand(
            &argv(&["a$MARK", "b${MARK}", "c%h$$", "$MARK", "$TWO", "${TWO}"]),
            &environment
        ),
        argv(&["a$MARK", "bexpanded", "c%h$", "expanded", "a", "b", "a b"])
    );
}

#[interface(name = "org.freedesktop.systemd1.Manager")]
impl FakeManager {
    #[allow(
        clippy::too_many_lines,
        reason = "one transient unit from its properties to its process, read top to bottom"
    )]
    async fn start_transient_unit(
        &self,
        name: String,
        mode: String,
        properties: Vec<(String, OwnedVariant)>,
        auxiliary: Vec<(String, Vec<(String, OwnedVariant)>)>,
        #[zbus(connection)] connection: &Connection,
    ) -> fdo::Result<OwnedObjectPath> {
        let mut unit = UnitState {
            name,
            mode,
            auxiliary: auxiliary.len(),
            ..UnitState::default()
        };
        for (key, value) in properties {
            match key.as_str() {
                "ExecStart" => {
                    let exec: Vec<(String, Vec<String>, bool)> = Vec::try_from(value)
                        .map_err(|error| fdo::Error::InvalidArgs(error.to_string()))?;
                    unit.argv.clone_from(&exec[0].1);
                    unit.exec.clone_from(&key);
                    unit.properties.insert(key, exec[0].0.clone());
                }
                "ExecStartEx" if self.old => {
                    return Err(method_error(
                        "org.freedesktop.DBus.Error.PropertyReadOnly",
                        "Cannot set property ExecStartEx, or unknown property.",
                    ));
                }
                "ExecStartEx" => {
                    let exec: Vec<(String, Vec<String>, Vec<String>)> = Vec::try_from(value)
                        .map_err(|error| fdo::Error::InvalidArgs(error.to_string()))?;
                    unit.argv.clone_from(&exec[0].1);
                    unit.flags.clone_from(&exec[0].2);
                    unit.exec.clone_from(&key);
                    unit.properties.insert(key, exec[0].0.clone());
                }
                "Environment" => {
                    unit.environment = Vec::try_from(value)
                        .map_err(|error| fdo::Error::InvalidArgs(error.to_string()))?;
                }
                "AddRef" => {
                    unit.add_ref = bool::try_from(value)
                        .map_err(|error| fdo::Error::InvalidArgs(error.to_string()))?;
                    unit.referenced = unit.add_ref;
                }
                _ => {
                    if let Ok(text) = String::try_from(value) {
                        unit.properties.insert(key, text);
                    }
                }
            }
        }
        unit.expanded = if unit.flags.iter().any(|flag| flag == "no-env-expand") {
            unit.argv.clone()
        } else {
            expand(&unit.argv, &unit.environment)
        };
        let index = {
            let mut log = self.log.lock().unwrap();
            log.units.push(unit.clone());
            log.units.len() - 1
        };
        let server = connection.object_server();
        let service = FakeService {
            log: Arc::clone(&self.log),
            index,
        };
        server
            .at(unit_path(index), service)
            .await
            .map_err(fdo::Error::ZBus)?;
        let unit_interface = FakeUnit {
            log: Arc::clone(&self.log),
            index,
        };
        server
            .at(unit_path(index), unit_interface)
            .await
            .map_err(fdo::Error::ZBus)?;
        let log = Arc::clone(&self.log);
        let program = unit.properties.get(&unit.exec).cloned().unwrap_or_default();
        let arguments = unit.expanded[1..].to_vec();
        let environment: Vec<(String, String)> = unit
            .environment
            .iter()
            .filter_map(|entry| entry.split_once('='))
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        tokio::spawn(async move {
            let status = match tokio::process::Command::new(&program)
                .args(&arguments)
                .env_remove("DISPLAY")
                .env_remove("WAYLAND_DISPLAY")
                .envs(environment)
                .status()
                .await
            {
                Ok(status) => status.code().unwrap_or(128),
                Err(_) => 203,
            };
            let mut log = log.lock().unwrap();
            let unit = &mut log.units[index];
            unit.code = 1;
            unit.status = status;
            if unit.collectable() {
                unit.collected = true;
            }
        });
        Ok(OwnedObjectPath::try_from(format!("/org/freedesktop/systemd1/job/{index}")).unwrap())
    }

    fn get_unit(&self, name: &str) -> zbus::fdo::Result<OwnedObjectPath> {
        let log = self.log.lock().unwrap();
        log.units
            .iter()
            .position(|unit| unit.name == name && !unit.collected)
            .map(|index| OwnedObjectPath::try_from(unit_path(index)).unwrap())
            .ok_or_else(|| {
                method_error(
                    "org.freedesktop.systemd1.NoSuchUnit",
                    &format!("Unit {name} not loaded."),
                )
            })
    }
}

struct FakeService {
    log: Arc<Mutex<ManagerLog>>,
    index: usize,
}

#[interface(name = "org.freedesktop.systemd1.Service")]
impl FakeService {
    #[zbus(property)]
    fn exec_main_code(&self) -> i32 {
        self.log.lock().unwrap().units[self.index].code
    }

    #[zbus(property)]
    fn exec_main_status(&self) -> i32 {
        self.log.lock().unwrap().units[self.index].status
    }
}

struct FakeUnit {
    log: Arc<Mutex<ManagerLog>>,
    index: usize,
}

#[interface(name = "org.freedesktop.systemd1.Unit")]
impl FakeUnit {
    fn unref(&self) -> fdo::Result<()> {
        let mut log = self.log.lock().unwrap();
        let unit = &mut log.units[self.index];
        if !unit.referenced {
            return Err(method_error(
                "org.freedesktop.systemd1.NotReferenced",
                "Unit has not been referenced yet.",
            ));
        }
        unit.referenced = false;
        unit.unreferenced = true;
        if unit.collectable() {
            unit.collected = true;
        }
        Ok(())
    }
}

async fn serve_manager(bus: &TestBus) -> (Connection, Arc<Mutex<ManagerLog>>) {
    serve_manager_as(bus, false).await
}

async fn serve_manager_as(bus: &TestBus, old: bool) -> (Connection, Arc<Mutex<ManagerLog>>) {
    let connection = bus.connect().await.unwrap();
    let log = Arc::new(Mutex::new(ManagerLog::default()));
    connection
        .object_server()
        .at(
            "/org/freedesktop/systemd1",
            FakeManager {
                log: Arc::clone(&log),
                old,
            },
        )
        .await
        .unwrap();
    connection
        .request_name("org.freedesktop.systemd1")
        .await
        .unwrap();
    (connection, log)
}

/// A stand-in for `xdg-open`: a shell script (run as an argument of `/bin/sh`, see
/// `my_drive_test_bus::Builder::activatable_with` for why) that writes its arguments to a file
/// and then runs `then`.
struct FakeXdgOpen {
    dir: tempfile::TempDir,
}

impl FakeXdgOpen {
    fn new(then: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        // The environment first: the arguments file appearing means both are written.
        let script = format!(
            "printf '%s\\n' \"DISPLAY=$DISPLAY\" \"WAYLAND_DISPLAY=$WAYLAND_DISPLAY\" > '{}'\n\
             printf '%s\\n' \"$@\" > '{}'\n{then}\n",
            dir.path().join("environment").display(),
            dir.path().join("arguments").display()
        );
        std::fs::write(dir.path().join("xdg-open.sh"), script).unwrap();
        Self { dir }
    }

    fn launcher(&self) -> Launcher {
        Launcher {
            program: PathBuf::from("/bin/sh"),
            arguments: vec![self.dir.path().join("xdg-open.sh").into_os_string()],
        }
    }

    /// The arguments it was given, once it ran.
    async fn arguments(&self) -> Option<Vec<String>> {
        let path = self.dir.path().join("arguments");
        for _ in 0..250 {
            if let Ok(text) = std::fs::read_to_string(&path)
                && text.ends_with('\n')
            {
                return Some(text.lines().map(ToOwned::to_owned).collect());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        None
    }

    /// The display variables it saw.
    fn environment(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("environment"))
            .unwrap()
            .lines()
            .map(ToOwned::to_owned)
            .collect()
    }

    fn ran(&self) -> bool {
        self.dir.path().join("arguments").exists()
    }
}

async fn browser(bus: &TestBus, fallback: Option<Launcher>) -> Browser {
    Browser::new(bus.connect().await.unwrap())
        .with_fallback(fallback)
        .with_portal_timeout(Duration::from_secs(2))
        .with_call_timeout(Duration::from_secs(5))
        .with_launch_grace(Duration::from_millis(500))
        .with_unit_environment(Vec::new())
}

/// Waits until `check` holds, for at most five seconds.
async fn eventually(mut check: impl FnMut() -> bool) {
    for _ in 0..250 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the condition did not hold within five seconds");
}

#[tokio::test]
async fn the_portal_opens_the_address() {
    let bus = TestBus::builder().start_or_fail();
    let (_portal, log) = serve_portal(&bus, PortalAnswer::Respond(0)).await;
    let xdg_open = FakeXdgOpen::new("exit 0");
    let browser = browser(&bus, Some(xdg_open.launcher())).await;
    assert_eq!(browser.open(&address()).await.unwrap(), Opened::Portal);

    let log = log.lock().unwrap();
    assert_eq!(log.calls.len(), 1);
    let (parent, uri, options) = &log.calls[0];
    assert_eq!(parent, "");
    assert_eq!(uri, ADDRESS);
    let token = String::try_from(options["handle_token"].try_clone().unwrap()).unwrap();
    assert!(token.starts_with("my_drive_"), "{token}");
    assert!(!bool::try_from(options["ask"].try_clone().unwrap()).unwrap());
    assert!(!xdg_open.ran());
}

#[tokio::test]
async fn an_old_portal_that_picks_its_own_request_path_works() {
    let bus = TestBus::builder().start_or_fail();
    let (_portal, _log) = serve_portal(&bus, PortalAnswer::RespondElsewhere(0)).await;
    let browser = browser(&bus, None).await;
    assert_eq!(browser.open(&address()).await.unwrap(), Opened::Portal);
}

#[tokio::test]
async fn a_closed_chooser_is_the_users_answer() {
    let bus = TestBus::builder().start_or_fail();
    let (_portal, _log) = serve_portal(&bus, PortalAnswer::Respond(1)).await;
    let (_manager, units) = serve_manager(&bus).await;
    let xdg_open = FakeXdgOpen::new("exit 0");
    let browser = browser(&bus, Some(xdg_open.launcher())).await;
    assert!(matches!(
        browser.open(&address()).await,
        Err(NotOpened::Cancelled)
    ));
    assert!(units.lock().unwrap().units.is_empty());
    assert!(!xdg_open.ran());
}

#[tokio::test]
async fn a_portal_that_never_answers_is_not_followed_by_a_second_browser() {
    let bus = TestBus::builder().start_or_fail();
    let (_portal, _log) = serve_portal(&bus, PortalAnswer::Silent).await;
    let xdg_open = FakeXdgOpen::new("exit 0");
    let browser = browser(&bus, Some(xdg_open.launcher())).await;
    assert!(matches!(
        browser.open(&address()).await,
        Err(NotOpened::PortalTimedOut)
    ));
    assert!(!xdg_open.ran());
}

#[tokio::test]
async fn a_failing_portal_falls_back_to_xdg_open_in_its_own_unit() {
    let bus = TestBus::builder().start_or_fail();
    let (_portal, _log) = serve_portal(&bus, PortalAnswer::Respond(2)).await;
    let (_manager, units) = serve_manager(&bus).await;
    let xdg_open = FakeXdgOpen::new("exit 0");
    let browser = browser(&bus, Some(xdg_open.launcher())).await;
    assert_eq!(browser.open(&address()).await.unwrap(), Opened::XdgOpenUnit);
    let arguments = xdg_open.arguments().await.unwrap();
    assert_eq!(arguments.last().map(String::as_str), Some(ADDRESS));

    let log = units.lock().unwrap();
    assert_eq!(log.units.len(), 1);
    let unit = &log.units[0];
    assert!(
        unit.name
            .starts_with("app-io.github.dogusp.MyDrive-xdg\\x2dopen@")
            && unit.name.ends_with(".service"),
        "{}",
        unit.name
    );
    assert_eq!(unit.mode, "fail");
    assert_eq!(unit.auxiliary, 0);
    assert_eq!(unit.properties["Type"], "exec");
    assert_eq!(unit.properties["ExitType"], "cgroup");
    assert_eq!(unit.properties["Slice"], "app.slice");
    assert_eq!(unit.properties["CollectMode"], "inactive-or-failed");
    assert!(unit.add_ref);
    assert_eq!(unit.exec, "ExecStartEx");
    assert_eq!(unit.flags, ["no-env-expand"]);
    assert_eq!(unit.properties["ExecStartEx"], "/bin/sh");
    assert_eq!(unit.argv.last().map(String::as_str), Some(ADDRESS));
    assert_eq!(unit.environment, Vec::<String>::new());
    // Watched, let go of, and unloaded.
    assert!(unit.unreferenced && unit.collected, "{unit:?}");
}

#[tokio::test]
async fn launcher_arguments_reach_xdg_open_as_they_are() {
    let bus = TestBus::builder().start_or_fail();
    let (_manager, units) = serve_manager(&bus).await;
    let xdg_open = FakeXdgOpen::new("exit 0");
    let mut launcher = xdg_open.launcher();
    // What systemd would rewrite in an `ExecStart` command line.
    launcher
        .arguments
        .extend(["${DISPLAY}", "$DISPLAY", "$$", "%h"].map(Into::into));
    let browser = browser(&bus, Some(launcher))
        .await
        .with_unit_environment(vec![("DISPLAY".to_owned(), ":5".to_owned())]);
    assert_eq!(browser.open(&address()).await.unwrap(), Opened::XdgOpenUnit);
    let arguments = xdg_open.arguments().await.unwrap();
    assert_eq!(arguments, ["${DISPLAY}", "$DISPLAY", "$$", "%h", ADDRESS]);
    assert_eq!(units.lock().unwrap().units[0].exec, "ExecStartEx");
}

#[tokio::test]
async fn a_manager_without_exec_start_ex_gets_exec_start() {
    let bus = TestBus::builder().start_or_fail();
    let (_manager, units) = serve_manager_as(&bus, true).await;
    let xdg_open = FakeXdgOpen::new("exit 0");
    let browser = browser(&bus, Some(xdg_open.launcher()))
        .await
        .with_unit_environment(vec![("DISPLAY".to_owned(), ":5".to_owned())]);
    assert_eq!(browser.open(&address()).await.unwrap(), Opened::XdgOpenUnit);
    // The address arrives whole: it can hold nothing systemd expands.
    let arguments = xdg_open.arguments().await.unwrap();
    assert_eq!(arguments.last().map(String::as_str), Some(ADDRESS));
    let log = units.lock().unwrap();
    assert_eq!(log.units.len(), 1);
    assert_eq!(log.units[0].exec, "ExecStart");
    assert_eq!(log.units[0].environment, ["DISPLAY=:5"]);
}

#[tokio::test]
async fn the_display_goes_with_xdg_open() {
    let bus = TestBus::builder().start_or_fail();
    let (_manager, units) = serve_manager(&bus).await;
    let xdg_open = FakeXdgOpen::new("exit 0");
    let browser = browser(&bus, Some(xdg_open.launcher()))
        .await
        .with_unit_environment(vec![
            ("DISPLAY".to_owned(), ":5".to_owned()),
            ("WAYLAND_DISPLAY".to_owned(), "wayland-7".to_owned()),
            // Left out: empty, not a name, a control character.
            ("EMPTY".to_owned(), String::new()),
            ("NOT-A-NAME".to_owned(), "x".to_owned()),
            ("LINES".to_owned(), "a\nb".to_owned()),
        ]);
    assert_eq!(browser.open(&address()).await.unwrap(), Opened::XdgOpenUnit);
    xdg_open.arguments().await.unwrap();
    assert_eq!(
        xdg_open.environment(),
        ["DISPLAY=:5", "WAYLAND_DISPLAY=wayland-7"]
    );
    assert_eq!(
        units.lock().unwrap().units[0].environment,
        ["DISPLAY=:5", "WAYLAND_DISPLAY=wayland-7"]
    );
}

#[tokio::test]
async fn a_portal_call_that_never_returns_falls_back() {
    let bus = TestBus::builder().start_or_fail();
    let (_portal, _log) = serve_portal(&bus, PortalAnswer::Hang).await;
    let (_manager, _units) = serve_manager(&bus).await;
    let xdg_open = FakeXdgOpen::new("exit 0");
    let browser = browser(&bus, Some(xdg_open.launcher()))
        .await
        .with_call_timeout(Duration::from_millis(300));
    assert_eq!(browser.open(&address()).await.unwrap(), Opened::XdgOpenUnit);
    assert!(xdg_open.arguments().await.is_some());
}

#[tokio::test]
async fn a_portal_that_quits_holding_the_request_is_not_followed_by_a_second_browser() {
    let bus = TestBus::builder().start_or_fail();
    let (portal, _log) = serve_portal(&bus, PortalAnswer::Hang).await;
    let (_manager, units) = serve_manager(&bus).await;
    let xdg_open = FakeXdgOpen::new("exit 0");
    let browser = browser(&bus, Some(xdg_open.launcher())).await;
    let quit = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        portal.close().await.unwrap();
    };
    let address = address();
    let (result, ()) = tokio::join!(browser.open(&address), quit);
    assert!(
        matches!(result, Err(NotOpened::PortalTimedOut)),
        "{result:?}"
    );
    assert!(units.lock().unwrap().units.is_empty());
    assert!(!xdg_open.ran());
}

#[tokio::test]
async fn a_response_from_anyone_but_the_portal_is_ignored() {
    let bus = TestBus::builder().start_or_fail();
    let (_portal, log) = serve_portal(&bus, PortalAnswer::RespondAfter(0, 600)).await;
    let connection = bus.connect().await.unwrap();
    let ours = connection.unique_name().unwrap().to_string();
    let browser = Browser::new(connection)
        .with_fallback(None)
        .with_portal_timeout(Duration::from_secs(5));
    let impostor = bus.connect().await.unwrap();
    let spoof = async {
        eventually(|| !log.lock().unwrap().calls.is_empty()).await;
        let token = {
            let log = log.lock().unwrap();
            String::try_from(log.calls[0].2["handle_token"].try_clone().unwrap()).unwrap()
        };
        let path = format!(
            "/org/freedesktop/portal/desktop/request/{}/{token}",
            ours.trim_start_matches(':').replace('.', "_")
        );
        let results: HashMap<&str, Variant<'_>> = HashMap::new();
        // "The user closed the chooser", from someone else: must not end the sign-in.
        impostor
            .emit_signal(
                Some(ours.as_str()),
                path.as_str(),
                "org.freedesktop.portal.Request",
                "Response",
                &(1_u32, results),
            )
            .await
            .unwrap();
    };
    let address = address();
    let (result, ()) = tokio::join!(browser.open(&address), spoof);
    assert_eq!(result.unwrap(), Opened::Portal);
}

#[tokio::test]
async fn an_old_portal_that_responds_before_its_reply_works() {
    let bus = TestBus::builder().start_or_fail();
    let (_portal, _log) = serve_portal(&bus, PortalAnswer::RespondElsewhereFirst(0)).await;
    let browser = browser(&bus, None).await;
    assert_eq!(browser.open(&address()).await.unwrap(), Opened::Portal);
}

#[tokio::test]
async fn a_portal_error_or_no_portal_falls_back_too() {
    for answer in [
        Some(PortalAnswer::Error("org.freedesktop.portal.Error.Failed")),
        Some(PortalAnswer::Error(
            "org.freedesktop.DBus.Error.UnknownMethod",
        )),
        None,
    ] {
        let bus = TestBus::builder().start_or_fail();
        let _portal = match answer {
            Some(answer) => Some(serve_portal(&bus, answer).await),
            None => None,
        };
        let (_manager, _units) = serve_manager(&bus).await;
        let xdg_open = FakeXdgOpen::new("exit 0");
        let browser = browser(&bus, Some(xdg_open.launcher())).await;
        assert_eq!(browser.open(&address()).await.unwrap(), Opened::XdgOpenUnit);
        assert!(xdg_open.arguments().await.is_some());
    }
}

#[tokio::test]
async fn an_xdg_open_that_fails_in_its_unit_is_reported_and_the_unit_removed() {
    let bus = TestBus::builder().start_or_fail();
    let (_manager, units) = serve_manager(&bus).await;
    let xdg_open = FakeXdgOpen::new("exit 3");
    let browser = browser(&bus, Some(xdg_open.launcher())).await;
    let result = browser.open(&address()).await;
    let Err(NotOpened::Failed {
        portal: PortalFailure::Absent(_),
        fallback: Some(FallbackFailure::Exited(3)),
    }) = result
    else {
        panic!("expected xdg-open's status 3, got {result:?}");
    };
    let log = units.lock().unwrap();
    assert!(log.units[0].unreferenced && log.units[0].collected);
}

#[tokio::test]
async fn a_unit_whose_program_cannot_run_counts_as_not_installed() {
    let bus = TestBus::builder().start_or_fail();
    let (_manager, units) = serve_manager(&bus).await;
    // An executable file that is not a program: execve fails, systemd reports 203.
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("xdg-open");
    std::fs::write(&program, [0_u8, 1, 2, 3]).unwrap();
    std::fs::set_permissions(
        &program,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let browser = browser(
        &bus,
        Some(Launcher {
            program,
            arguments: Vec::new(),
        }),
    )
    .await;
    let result = browser.open(&address()).await;
    assert!(
        matches!(
            result,
            Err(NotOpened::Failed {
                fallback: Some(FallbackFailure::NotInstalled),
                ..
            })
        ),
        "{result:?}"
    );
    let log = units.lock().unwrap();
    assert!(log.units[0].unreferenced && log.units[0].collected);
}

#[tokio::test]
async fn an_xdg_open_still_running_after_the_grace_counts_as_opened() {
    let bus = TestBus::builder().start_or_fail();
    let (_manager, units) = serve_manager(&bus).await;
    let xdg_open = FakeXdgOpen::new("exec sleep 1");
    let browser = browser(&bus, Some(xdg_open.launcher())).await;
    assert_eq!(browser.open(&address()).await.unwrap(), Opened::XdgOpenUnit);
    // Let go of while it runs; unloaded when it ends.
    assert!(units.lock().unwrap().units[0].unreferenced);
    eventually(|| units.lock().unwrap().units[0].collected).await;
}

#[tokio::test]
async fn without_systemd_xdg_open_runs_as_a_child() {
    let bus = TestBus::builder().start_or_fail();
    let xdg_open = FakeXdgOpen::new("exit 0");
    let browser = browser(&bus, Some(xdg_open.launcher())).await;
    assert_eq!(
        browser.open(&address()).await.unwrap(),
        Opened::XdgOpenProcess
    );
    let arguments = xdg_open.arguments().await.unwrap();
    assert_eq!(arguments.last().map(String::as_str), Some(ADDRESS));

    let failing = FakeXdgOpen::new("exit 4");
    let browser_failing = browser_with(&bus, failing.launcher()).await;
    assert!(matches!(
        browser_failing.open(&address()).await,
        Err(NotOpened::Failed {
            fallback: Some(FallbackFailure::Exited(4)),
            ..
        })
    ));

    let killed = FakeXdgOpen::new("kill -TERM $$");
    let browser_killed = browser_with(&bus, killed.launcher()).await;
    assert!(matches!(
        browser_killed.open(&address()).await,
        Err(NotOpened::Failed {
            fallback: Some(FallbackFailure::Killed(15)),
            ..
        })
    ));

    let hanging = FakeXdgOpen::new("exec sleep 30");
    let browser_hanging = browser_with(&bus, hanging.launcher()).await;
    assert_eq!(
        browser_hanging.open(&address()).await.unwrap(),
        Opened::XdgOpenProcess
    );
}

async fn browser_with(bus: &TestBus, launcher: Launcher) -> Browser {
    browser(bus, Some(launcher)).await
}

#[tokio::test]
async fn a_missing_xdg_open_is_reported() {
    let bus = TestBus::builder().start_or_fail();
    let browser = browser(
        &bus,
        Some(Launcher {
            program: Path::new("/nonexistent/xdg-open").to_owned(),
            arguments: Vec::new(),
        }),
    )
    .await;
    let result = browser.open(&address()).await;
    assert!(
        matches!(
            result,
            Err(NotOpened::Failed {
                portal: PortalFailure::Absent(_),
                fallback: Some(FallbackFailure::NotInstalled),
            })
        ),
        "{result:?}"
    );
}

#[tokio::test]
async fn without_a_fallback_only_the_portal_is_asked() {
    // As in the Flatpak, where `xdg-open` is a front for the same portal.
    let bus = TestBus::builder().start_or_fail();
    let (_manager, units) = serve_manager(&bus).await;
    let browser = browser(&bus, None).await;
    let result = browser.open(&address()).await;
    assert!(
        matches!(
            result,
            Err(NotOpened::Failed {
                portal: PortalFailure::Absent(_),
                fallback: None,
            })
        ),
        "{result:?}"
    );
    assert!(units.lock().unwrap().units.is_empty());
}
