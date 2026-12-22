//! The account screens end to end but for QML: the window's link to the daemon and its account
//! link, on a private session bus, against a fake daemon that serves the real interface
//! (`support/fake_accounts.rs`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests and their helpers: a panic is how a test fails"
)]

mod support;

use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use my_drive::{
    accounts::{
        self, Limits, Report,
        format::{Clock, LocalTime},
        machine::Input,
        view::{Action, DialogKind, Screen, SignInStage, View},
    },
    connection::{Bus, Link as Connection, Phase, Sessions, Status, Timeouts},
};
use my_drive_test_bus::TestBus;
use support::{
    fake_accounts::{self, BUILT_IN, SECRET_STATE, Served},
    systemd::Systemd,
};
use tokio::sync::{mpsc, watch};
use zbus::{OwnedVariant, Variant, interface, object_server::SignalEmitter};

const TIMEOUT: Duration = Duration::from_secs(20);

/// Everything my-drive's own code logged in this program, at every level.
static LOGGED: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// Writes to [`LOGGED`].
struct ToMemory;

impl std::io::Write for ToMemory {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        LOGGED.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Records into [`LOGGED`] from now on, on every thread.
fn record_log() {
    use tracing_subscriber::{Layer as _, layer::SubscriberExt as _};
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let ours = tracing_subscriber::filter::filter_fn(|metadata| {
            metadata.target().starts_with("my_drive")
        });
        let layer = tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(|| ToMemory)
            .with_filter(ours);
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(layer))
            .unwrap();
    });
}

/// A clock that stands still.
#[derive(Debug)]
struct Noon;

impl Clock for Noon {
    fn now(&self) -> i64 {
        1_797_940_800
    }

    fn local(&self, _seconds: i64) -> LocalTime {
        LocalTime {
            year: 2026,
            month: 12,
            day: 22,
            hour: 12,
            minute: 0,
        }
    }

    fn twelve_hour(&self) -> bool {
        false
    }
}

/// A window without its QML: both links, and what they report.
struct Window {
    accounts: accounts::Link,
    connection: Connection,
    reports: mpsc::UnboundedReceiver<Report>,
    statuses: mpsc::UnboundedReceiver<Status>,
    view: View,
    /// Everything reported besides views.
    others: Vec<Report>,
}

impl Window {
    fn open(bus: &TestBus, systemd: &Systemd, limits: Limits, remembered: Option<String>) -> Self {
        let runtime = tokio::runtime::Handle::current();
        let sessions: Sessions = watch::Sender::new(None);
        let (sender, reports) = mpsc::unbounded_channel();
        let accounts = accounts::Link::spawn(
            &runtime,
            sessions.subscribe(),
            Arc::new(Noon),
            limits,
            remembered,
            move |report| {
                let _ = sender.send(report);
            },
        );
        let (sender, statuses) = mpsc::unbounded_channel();
        let connection = Connection::spawn_publishing(
            &runtime,
            Bus::Address(bus.address().to_owned()),
            systemd.check(),
            Timeouts::default(),
            sessions,
            move |status| {
                let _ = sender.send(status);
            },
        );
        Self {
            accounts,
            connection,
            reports,
            statuses,
            view: View::default(),
            others: Vec::new(),
        }
    }

    fn act(&self, action: Action) {
        self.accounts.send(Input::Act(action));
    }

    /// The first view `wanted` holds for.
    async fn until(&mut self, what: &str, wanted: impl Fn(&View) -> bool) -> &View {
        let outcome = tokio::time::timeout(TIMEOUT, async {
            while !wanted(&self.view) {
                match self.reports.recv().await.expect("the link ended") {
                    Report::View(view) => self.view = *view,
                    other => self.others.push(other),
                }
            }
        })
        .await;
        assert!(outcome.is_ok(), "no view with {what}: {:#?}", self.view);
        &self.view
    }

    /// The first report besides views that `wanted` holds for.
    async fn told(&mut self, what: &str, wanted: impl Fn(&Report) -> bool) {
        let outcome = tokio::time::timeout(TIMEOUT, async {
            while !self.others.iter().any(&wanted) {
                match self.reports.recv().await.expect("the link ended") {
                    Report::View(view) => self.view = *view,
                    other => self.others.push(other),
                }
            }
        })
        .await;
        assert!(outcome.is_ok(), "not told {what}: {:?}", self.others);
    }

    async fn phase(&mut self, phase: Phase) -> Status {
        tokio::time::timeout(TIMEOUT, async {
            loop {
                let status = self.statuses.recv().await.expect("the link ended");
                if status.phase == phase {
                    return status;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the connection never became {phase:?}"))
    }
}

/// A bus with a fake daemon that takes this test for the window.
async fn daemon(bus: &TestBus) -> Served {
    let connection = bus.connect().await.unwrap();
    fake_accounts::serve(connection, "0.0.1", [std::env::current_exe().unwrap()])
        .await
        .unwrap()
}

async fn systemd(bus: &TestBus) -> Systemd {
    Systemd::serve(bus, Path::new(env!("CARGO_TARGET_TMPDIR"))).await
}

fn say(daemon: &Served, line: &str) {
    daemon.backend.command(line).unwrap();
}

/// Waits until the fake was asked something `wanted` holds for.
async fn asked(daemon: &Served, what: &str, wanted: impl Fn(&str) -> bool) {
    tokio::time::timeout(TIMEOUT, async {
        while !daemon.backend.calls().iter().any(|call| wanted(call)) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("never asked {what}: {:?}", daemon.backend.calls()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_account_is_added_signed_in_again_renamed_and_signed_out() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    let daemon = daemon(&bus).await;
    let mut window = Window::open(&bus, &systemd, Limits::default(), None);
    window
        .until("the welcome page", |view| view.screen == Screen::Welcome)
        .await;

    // Adding: the steps arrive before the call has answered, and none is lost.
    window.act(Action::AddAccount);
    window
        .until("the flow", |view| view.screen == Screen::AddAccount)
        .await;
    window.act(Action::StartSignIn);
    window
        .until("the browser", |view| {
            view.sign_in.stage == SignInStage::Waiting
        })
        .await;
    window.act(Action::CopySignInAddress);
    window
        .told("the address", |report| {
            matches!(report, Report::CopyAddress(address) if address.as_str().contains(SECRET_STATE))
        })
        .await;
    say(&daemon, "sign-in ok");
    let view = window
        .until("the new account's page", |view| {
            view.screen == Screen::Account && view.account.ready
        })
        .await;
    assert_eq!(view.account.title, "Not syncing yet");
    assert_eq!(view.rows.len(), 1);
    // In order: what was said first is shown first.
    assert_eq!(view.toast.text, "Address copied");
    let shown = Input::ToastShown(view.toast.serial);
    window.accounts.send(shown);
    window
        .until("whose account it is", |view| {
            view.toast.text.starts_with("Signed in as ")
        })
        .await;

    // Microsoft ends the sign-in; the page follows by itself, and signing in again mends it.
    say(&daemon, "state 1 signed_out ended");
    window
        .until("signed out", |view| {
            view.account.title == "You're signed out" && !view.account.details.is_empty()
        })
        .await;
    say(&daemon, "sign-in waiting");
    window.act(Action::SignIn);
    window
        .until("the dialog", |view| {
            view.dialog.kind == DialogKind::SignIn && view.sign_in.stage == SignInStage::Waiting
        })
        .await;
    say(&daemon, "sign-in ok");
    window
        .until("signed in again", |view| {
            view.dialog.kind == DialogKind::None && view.account.title == "Not syncing yet"
        })
        .await;

    let id = window.view.rows[0].id.clone();
    window
        .accounts
        .send(Input::Rename(id.clone(), "  Home ".to_owned()));
    window
        .until("the new name", |view| view.rows[0].name.contains("Home"))
        .await;

    // Signing out, in Settings, waits for the keyring, then the account leaves.
    window.act(Action::OpenSettings);
    window
        .until("Settings", |view| view.screen == Screen::Settings)
        .await;
    say(&daemon, "sign-out keyring");
    window.accounts.send(Input::AskSignOut(id));
    window
        .until("the question", |view| {
            view.dialog.kind == DialogKind::SignOut
        })
        .await;
    window.act(Action::SignOut);
    window
        .until("the keyring", |view| {
            view.dialog.title == "Unlock your keyring"
        })
        .await;
    say(&daemon, "sign-out ok");
    let view = window
        .until("the welcome page again", |view| {
            view.screen == Screen::Welcome && view.dialog.kind == DialogKind::None
        })
        .await;
    assert_eq!(view.rows, []);
    window
        .told("to remember none", |report| {
            *report == Report::Remember(None)
        })
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_stops_the_sign_in_in_the_daemon() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    let daemon = daemon(&bus).await;
    let mut window = Window::open(&bus, &systemd, Limits::default(), None);
    window
        .until("the welcome page", |view| view.screen == Screen::Welcome)
        .await;
    window.act(Action::AddAccount);
    window
        .accounts
        .send(Input::TypeClientId(BUILT_IN.to_uppercase()));
    window.act(Action::StartSignIn);
    window
        .until("the browser", |view| {
            view.sign_in.stage == SignInStage::Waiting
        })
        .await;
    window.act(Action::CancelSetup);
    window
        .until("the welcome page", |view| view.screen == Screen::Welcome)
        .await;
    asked(&daemon, "to cancel", |call| {
        call.starts_with("CancelSignIn(")
    })
    .await;
    let calls = daemon.backend.calls();
    assert!(
        calls.contains(&format!("BeginSignIn(onedrive, {BUILT_IN})")),
        "{calls:?}"
    );
}

/// Each way the daemon refuses to start a sign-in, over the bus, has its page.
#[tokio::test(flavor = "multi_thread")]
async fn refusals_of_a_sign_in_have_their_pages() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    let daemon = daemon(&bus).await;
    let mut window = Window::open(&bus, &systemd, Limits::default(), None);
    window
        .until("the welcome page", |view| view.screen == Screen::Welcome)
        .await;
    window.act(Action::AddAccount);
    for (refusal, title) in [
        ("too_many_accounts", "my-drive can't add more accounts"),
        ("too_many_sign_ins", "Too many sign-ins at once"),
        ("refused_failed", "Sign-in couldn't start"),
    ] {
        say(&daemon, &format!("sign-in {refusal}"));
        window.act(Action::StartSignIn);
        window
            .until(refusal, |view| view.sign_in.title == title)
            .await;
    }
    say(&daemon, "sign-in not_allowed");
    window.act(Action::StartSignIn);
    window
        .until("the refusal's dialog", |view| {
            view.dialog.kind == DialogKind::Refused
        })
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn accounts_that_cannot_be_listed_never_show_the_welcome_page() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    let daemon = daemon(&bus).await;
    say(&daemon, "list-fails");
    let mut window = Window::open(&bus, &systemd, Limits::default(), None);
    let view = window
        .until("anything", |view| view.screen != Screen::Loading)
        .await;
    assert_eq!(view.screen, Screen::Unavailable);
    assert!(view.unavailable.detail.contains("cannot be read"));
    say(&daemon, "accounts Personal");
    say(&daemon, "list-works");
    window.act(Action::LoadAccounts);
    window
        .until("the account", |view| view.screen == Screen::Account)
        .await;
}

/// The daemon stops in the middle of a sign-in; another comes, and the window is back on the
/// account it showed, with nothing left of the attempt.
#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_lost_in_the_middle_leaves_nothing_behind() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    let first = daemon(&bus).await;
    say(&first, "accounts Personal Work");
    let mut window = Window::open(&bus, &systemd, Limits::default(), None);
    window.phase(Phase::Running).await;
    window
        .until("both accounts", |view| view.rows.len() == 2)
        .await;
    let second = window.view.rows[1].id.clone();
    window.accounts.send(Input::Show(second));
    window
        .until("the second", |view| view.current == Some(1))
        .await;
    say(&first, "state 2 signed_out ended");
    window
        .until("signed out", |view| {
            view.account.title == "You're signed out"
        })
        .await;
    window.act(Action::SignIn);
    window
        .until("the browser", |view| {
            view.sign_in.stage == SignInStage::Waiting
        })
        .await;

    drop(first);
    window.phase(Phase::Stopped).await;
    let second = daemon(&bus).await;
    say(&second, "accounts Personal Work");
    window.phase(Phase::Running).await;
    let view = window
        .until("the second account again", |view| {
            view.screen == Screen::Account
                && view.current == Some(1)
                && view.account.title == "Not syncing yet"
        })
        .await;
    assert_eq!(view.dialog.kind, DialogKind::None);
    assert_eq!(view.sign_in.stage, SignInStage::Ready);
}

/// A daemon that stops answering takes the window to "isn't answering", and **Try again** back.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_without_an_answer_shows_not_answering() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    let daemon = daemon(&bus).await;
    say(&daemon, "accounts Personal");
    let limits = Limits {
        read: Duration::from_millis(500),
        change: Duration::from_millis(500),
    };
    let mut window = Window::open(&bus, &systemd, limits, None);
    window
        .until("the account", |view| view.screen == Screen::Account)
        .await;
    say(&daemon, "hang CheckNow");
    window.act(Action::CheckNow);
    window.phase(Phase::NotAnswering).await;
    window.connection.start_again();
    window.phase(Phase::Running).await;
    window
        .until("the account again", |view| {
            view.screen == Screen::Account && view.account.ready
        })
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_daemon_hears_what_the_window_shows() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    let daemon = daemon(&bus).await;
    say(&daemon, "accounts Personal Work");
    let second = format!("{:032x}", 2);
    let mut window = Window::open(&bus, &systemd, Limits::default(), Some(second.clone()));
    window.accounts.send(Input::Focused(true));
    window
        .until("the remembered account", |view| view.current == Some(1))
        .await;
    let wanted = format!("ReportView({second}, Account, true)");
    tokio::time::timeout(TIMEOUT, async {
        while daemon.backend.view().as_ref() != Some(&wanted) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the daemon heard {:?}", daemon.backend.view()));
}

/// The sign-in address holds the attempt's `state`, and an account's address is the user's: at no
/// level does either reach the window's log, whatever the user does with them.
#[tokio::test(flavor = "multi_thread")]
async fn neither_the_sign_in_address_nor_an_email_is_logged() {
    record_log();
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    let daemon = daemon(&bus).await;
    let mut window = Window::open(&bus, &systemd, Limits::default(), None);
    window
        .until("the welcome page", |view| view.screen == Screen::Welcome)
        .await;
    window.act(Action::AddAccount);
    window.act(Action::StartSignIn);
    window
        .until("the browser", |view| {
            view.sign_in.stage == SignInStage::Waiting
        })
        .await;
    window.act(Action::CopySignInAddress);
    window
        .told("the address", |report| {
            matches!(report, Report::CopyAddress(_))
        })
        .await;
    say(&daemon, "sign-in ok");
    let identity = window
        .until("the account", |view| {
            view.screen == Screen::Account && view.account.ready
        })
        .await
        .account
        .identity
        .clone();
    let email = identity.split(' ').next().unwrap().to_owned();
    assert!(email.contains('@'), "{identity}");
    say(&daemon, "state 1 signed_out admin_consent_required");
    window
        .until("the state", |view| {
            view.account.secondary.action == Some(Action::CopyRequest)
        })
        .await;
    window.act(Action::CopyRequest);
    window
        .told("the request", |report| matches!(report, Report::Copy(..)))
        .await;

    let logged = String::from_utf8(LOGGED.lock().unwrap().clone()).unwrap();
    assert!(!logged.is_empty(), "nothing was recorded");
    for secret in [SECRET_STATE, email.as_str(), "login.microsoftonline.com"] {
        let line = logged.lines().find(|line| line.contains(secret));
        assert_eq!(line, None, "{secret} was logged");
    }
}

/// The OpenURI portal, which opens everything and keeps the addresses.
struct Portal {
    addresses: Arc<Mutex<Vec<String>>>,
}

#[interface(name = "org.freedesktop.portal.OpenURI")]
impl Portal {
    #[zbus(name = "OpenURI")]
    #[allow(
        clippy::needless_pass_by_value,
        clippy::unnecessary_wraps,
        reason = "zbus hands the arguments over by value, and the portal's method can fail"
    )]
    fn open_uri(
        &self,
        parent: &str,
        address: &str,
        options: HashMap<String, OwnedVariant>,
        #[zbus(connection)] connection: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<zbus::OwnedObjectPath> {
        assert_eq!(parent, "", "the window has no handle to give");
        self.addresses.lock().unwrap().push(address.to_owned());
        let token = options
            .get("handle_token")
            .and_then(|token| <&str>::try_from(token).ok())
            .unwrap_or("t")
            .to_owned();
        let sender = header.sender().unwrap().to_owned();
        let path = format!(
            "/org/freedesktop/portal/desktop/request/{}/{token}",
            sender.trim_start_matches(':').replace('.', "_")
        );
        let request = zbus::OwnedObjectPath::try_from(path.clone()).unwrap();
        let connection = connection.clone();
        tokio::spawn(async move {
            // After the reply, as the portal does.
            tokio::time::sleep(Duration::from_millis(50)).await;
            let emitter = SignalEmitter::new(&connection, path)
                .unwrap()
                .set_destination(sender.into());
            let nothing: HashMap<&str, Variant<'_>> = HashMap::new();
            emitter
                .emit(
                    "org.freedesktop.portal.Request",
                    "Response",
                    &(0_u32, nothing),
                )
                .await
                .unwrap();
        });
        Ok(request)
    }
}

/// Only two kinds of address ever reach a browser: the sign-in page the daemon gives, checked,
/// and the project's own.
#[tokio::test(flavor = "multi_thread")]
async fn addresses_open_through_the_portal() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    let addresses = Arc::new(Mutex::new(Vec::new()));
    let portal = bus.connect().await.unwrap();
    portal
        .object_server()
        .at(
            "/org/freedesktop/portal/desktop",
            Portal {
                addresses: Arc::clone(&addresses),
            },
        )
        .await
        .unwrap();
    portal
        .request_name("org.freedesktop.portal.Desktop")
        .await
        .unwrap();
    let _daemon = daemon(&bus).await;
    let mut window = Window::open(&bus, &systemd, Limits::default(), None);
    window
        .until("the welcome page", |view| view.screen == Screen::Welcome)
        .await;
    window.act(Action::OpenSource);
    window.act(Action::AddAccount);
    window.act(Action::StartSignIn);
    window
        .until("the browser", |view| {
            view.sign_in.stage == SignInStage::Waiting
        })
        .await;
    window.act(Action::OpenSignInAddress);
    tokio::time::timeout(TIMEOUT, async {
        while addresses.lock().unwrap().len() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("opened only {:?}", addresses.lock().unwrap()));
    let mut opened = addresses.lock().unwrap().clone();
    opened.sort();
    assert_eq!(opened[0], "https://github.com/dogusp/my-drive");
    assert!(opened[1].starts_with("https://login.microsoftonline.com/common/oauth2/"));
}

/// One call without an answer takes the page away, not the sign-in in the browser: finished
/// there meanwhile, it is said whose account was added.
#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_finished_while_the_window_reconnects_is_named() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    let daemon = daemon(&bus).await;
    say(&daemon, "accounts Personal");
    let limits = Limits {
        read: Duration::from_secs(5),
        change: Duration::from_millis(500),
    };
    let mut window = Window::open(&bus, &systemd, limits, None);
    window.until("the account", |view| view.account.ready).await;
    window.act(Action::CheckNow);
    asked(&daemon, "to check", |call| call.starts_with("CheckNow(")).await;
    window.act(Action::AddAccount);
    window.act(Action::StartSignIn);
    window
        .until("the browser", |view| {
            view.sign_in.stage == SignInStage::Waiting
        })
        .await;
    say(&daemon, "hang RenameAccount");
    let first = window.view.rows[0].id.clone();
    window
        .accounts
        .send(Input::Rename(first, "Home".to_owned()));
    window.phase(Phase::NotAnswering).await;
    say(&daemon, "sign-in ok");
    // Its end is on the bus before the window asks again.
    tokio::time::sleep(Duration::from_millis(200)).await;
    window.connection.start_again();
    let view = window
        .until("whose account it is", |view| {
            view.toast.text.starts_with("Signed in as ")
        })
        .await;
    assert!(view.toast.text.contains("sam@example.edu"));
    assert_eq!(view.current, Some(1));
    assert_eq!(view.screen, Screen::Account);
}

/// The page is replaced because a call went unanswered: the name in its field and the sentence on
/// screen are not lost with it.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_and_a_toast_outlive_the_page() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    let daemon = daemon(&bus).await;
    say(&daemon, "accounts Personal");
    let limits = Limits {
        read: Duration::from_secs(5),
        change: Duration::from_millis(500),
    };
    let mut window = Window::open(&bus, &systemd, limits, None);
    window.until("the account", |view| view.account.ready).await;
    say(&daemon, "sign-in ok");
    window.act(Action::AddAccount);
    window.act(Action::StartSignIn);
    let said = window
        .until("whose account it is", |view| view.toast.serial != 0)
        .await
        .toast
        .clone();
    window.act(Action::OpenSettings);
    let id = window.view.rows[0].id.clone();
    window
        .accounts
        .send(Input::TypeName(id.clone(), "Home".to_owned()));
    say(&daemon, "hang CheckNow");
    window.accounts.send(Input::CheckAccount(id.clone()));
    window.phase(Phase::NotAnswering).await;
    let renamed = format!("RenameAccount({id}, Home)");
    assert!(!daemon.backend.calls().contains(&renamed));
    say(&daemon, "answer CheckNow");
    window.connection.start_again();
    let view = window
        .until("the new name", |view| {
            view.rows.first().is_some_and(|row| row.name == "Home")
        })
        .await;
    assert_eq!(view.toast, said);
    let times = daemon.backend.calls();
    assert_eq!(times.iter().filter(|call| **call == renamed).count(), 1);
}

/// A name being typed as the window closes is with the daemon before the program ends.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_typed_last_is_saved_before_the_window_ends() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    let daemon = daemon(&bus).await;
    say(&daemon, "accounts Personal");
    let mut window = Window::open(&bus, &systemd, Limits::default(), None);
    window.until("the account", |view| view.account.ready).await;
    window.act(Action::OpenSettings);
    let id = window.view.rows[0].id.clone();
    window
        .accounts
        .send(Input::TypeName(id.clone(), "Home".to_owned()));
    let Window { accounts, .. } = window;
    let started = std::time::Instant::now();
    tokio::task::spawn_blocking(move || accounts.finish())
        .await
        .unwrap();
    let renamed = format!("RenameAccount({id}, Home)");
    assert!(daemon.backend.calls().contains(&renamed));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "it did not wait"
    );
}

/// A daemon that does not answer holds the window's end for two seconds, not longer.
#[tokio::test(flavor = "multi_thread")]
async fn a_silent_daemon_does_not_keep_the_window_from_ending() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus).await;
    let daemon = daemon(&bus).await;
    say(&daemon, "accounts Personal");
    say(&daemon, "hang RenameAccount");
    let mut window = Window::open(&bus, &systemd, Limits::default(), None);
    window.until("the account", |view| view.account.ready).await;
    let id = window.view.rows[0].id.clone();
    window.accounts.send(Input::Rename(id, "Home".to_owned()));
    let Window { accounts, .. } = window;
    let ended = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || accounts.finish()),
    );
    ended.await.expect("the end waits for ever").unwrap();
}
