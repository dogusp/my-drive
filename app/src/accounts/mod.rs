//! The account screens (DESIGN §15): the accounts in the sidebar and their pages, adding an
//! account, signing in again and out, and Settings.
//!
//! A [`machine::Machine`] decides what the window shows and asks for; [`Link`] runs it on the
//! Tokio runtime against the [`Session`] the window's connection publishes
//! ([`crate::connection`]). Nothing here waits on the Qt thread: the bridge sends what the user
//! does with [`Link::send`] and draws every [`Report`] it gets back.
//!
//! For each session the link subscribes to the daemon's signals **before** it asks anything, so
//! no change and no step of a sign-in is missed, and reads all of them from one stream, so they
//! are taken in the order the daemon sent them. When the session ends, every call under way is
//! dropped with it; the signals of the same owner on the same connection are followed on, since a
//! sign-in goes on in the daemon when only one call was not answered.
//!
//! - [`view`]: what the window draws, as plain values.
//! - [`rows`]: the accounts as a list model's changes.
//! - [`words`]: the texts of every state, reason, error and result.
//! - [`mod@format`]: sizes and times.
//! - [`open`]: the browser: a sign-in's page once more, and the project's own pages.
//!
//! A sign-in's address is taken from the daemon only when it is Microsoft's sign-in page
//! (`SignInAddress`), whose `Debug` leaves out its secrets; it is never logged.

pub mod format;
pub mod machine;
pub mod open;
pub mod rows;
pub mod view;
pub mod words;

use std::{
    sync::{Arc, mpsc as blocking},
    time::Duration,
};

use futures_util::StreamExt as _;
use my_drive_desktop::SignInAddress;
use my_drive_ipc::{
    DaemonClient, Error,
    types::{SignInStep, SignOutData, SignOutStep, StepData},
};
use tokio::{
    runtime::Handle,
    sync::{mpsc, watch},
    task::{JoinHandle, JoinSet},
};
use tracing::{debug, warn};
use zbus::Message;

use crate::connection::Session;
use format::Clock;
use machine::{Call, CallError, Effect, Input, Machine, ProjectPage, Reply};
use my_drive_log::chain;
use view::View;

/// The provider accounts are added for: the only one there is (DESIGN §7.2).
const PROVIDER: &str = "onedrive";

/// How long the window's end waits for a name on its way to the daemon. Shorter than the time
/// after which a signal to quit ends a window that hangs (`crate::signals::PATIENCE`).
const LAST_WORDS: Duration = Duration::from_secs(2);

/// How often a line that says how long ago something was is drawn anew.
const TICK: Duration = Duration::from_secs(30);

/// How long a call may take before the window says the daemon isn't answering. Every method
/// answers at once and does its work afterwards (its progress comes as signals), except the ones
/// that write the daemon's files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Calls that only read.
    pub read: Duration,
    /// Calls that start or change something.
    pub change: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            read: Duration::from_secs(10),
            change: Duration::from_secs(30),
        }
    }
}

/// What the link tells the window.
#[derive(Debug, Clone, PartialEq)]
pub enum Report {
    /// The window shows this now.
    View(Box<View>),
    /// This text goes on the clipboard.
    Copy(String),
    /// This address goes on the clipboard, marked as a secret for clipboard managers.
    CopyAddress(SignInAddress),
    /// The window asks for the desktop's attention.
    Alert,
    /// The account to remember.
    Remember(Option<String>),
}

/// The running account screens. Dropping it stops them, and every call under way.
#[derive(Debug)]
pub struct Link {
    inputs: mpsc::UnboundedSender<Told>,
    task: JoinHandle<()>,
}

/// What the window tells its link.
#[derive(Debug)]
enum Told {
    /// Something the user did.
    Input(Box<Input>),
    /// The window is closing; the answer says that nothing is left to save.
    Closing(blocking::Sender<()>),
}

impl Link {
    /// Starts on `runtime`, following `sessions`. `remembered` is the account shown last time;
    /// `report` is called with every [`Report`], on the runtime's thread.
    pub fn spawn<F>(
        runtime: &Handle,
        sessions: watch::Receiver<Option<Session>>,
        clock: Arc<dyn Clock>,
        limits: Limits,
        remembered: Option<String>,
        report: F,
    ) -> Self
    where
        F: Fn(Report) + Send + Sync + 'static,
    {
        let (inputs, received) = mpsc::unbounded_channel();
        let screens = Screens {
            machine: Machine::new(remembered),
            clock,
            limits,
            shown: View::default(),
            session: None,
            signals: None,
            closing: None,
            work: JoinSet::new(),
            report,
        };
        let task = runtime.spawn(screens.run(sessions, received));
        Self { inputs, task }
    }

    /// Something the user did. Never blocks.
    pub fn send(&self, input: Input) {
        // The task ends only when the link is dropped.
        let _ = self.inputs.send(Told::Input(Box::new(input)));
    }

    /// The end of the window: saves what was typed, and waits until the daemon has it, two seconds
    /// at most. Blocks, so it is for the moment after the window has left the screen.
    pub fn finish(&self) {
        let (done, saved) = blocking::channel();
        if self.inputs.send(Told::Closing(done)).is_ok()
            && saved.recv_timeout(LAST_WORDS) == Err(blocking::RecvTimeoutError::Timeout)
        {
            warn!("the daemon did not take a name in time as the window closed");
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Screens<F> {
    machine: Machine,
    clock: Arc<dyn Clock>,
    limits: Limits,
    /// The last view reported.
    shown: View,
    session: Option<Session>,
    /// The daemon's signals, still followed after the session has ended.
    signals: Option<Signals>,
    /// Who waits for the last name to be saved.
    closing: Option<blocking::Sender<()>>,
    /// The calls under way, each giving the input its answer is.
    work: JoinSet<Option<Input>>,
    report: F,
}

impl<F: Fn(Report) + Send + Sync + 'static> Screens<F> {
    async fn run(
        mut self,
        mut sessions: watch::Receiver<Option<Session>>,
        mut received: mpsc::UnboundedReceiver<Told>,
    ) {
        let first = sessions.borrow_and_update().clone();
        self.open(first).await;
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            if !self.machine.saving()
                && let Some(closing) = self.closing.take()
            {
                // Nobody waits any more when this fails.
                let _ = closing.send(());
            }
            tokio::select! {
                // The session first: an answer or a signal of one that has ended is dropped.
                biased;
                changed = sessions.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let session = sessions.borrow_and_update().clone();
                    self.open(session).await;
                }
                signal = next(&mut self.signals) => match signal {
                    Some(message) => {
                        if let Some(input) = read_signal(&message) {
                            self.handle(input);
                        }
                    }
                    // The connection closed; its own watch says so, and the session ends.
                    None => self.signals = None,
                },
                Some(done) = self.work.join_next() => match done {
                    Ok(Some(input)) => self.handle(input),
                    Ok(None) => {}
                    Err(error) if error.is_cancelled() => {}
                    Err(error) => {
                        warn!(error = %chain(&error), "a call of the account screens failed to finish");
                        if let Some(session) = &self.session {
                            session.timed_out();
                        }
                    }
                },
                input = received.recv() => match input {
                    Some(Told::Input(input)) => self.handle(*input),
                    Some(Told::Closing(closing)) => {
                        self.handle(Input::Closing);
                        self.closing = Some(closing);
                    }
                    None => return,
                },
                _ = tick.tick(), if self.machine.follows_time() => self.draw(),
            }
        }
    }

    /// Ends the session before and starts `session`: listens first, asks second.
    async fn open(&mut self, session: Option<Session>) {
        self.work.abort_all();
        // Finished calls that were not taken yet are dropped too: they answered the old session.
        while self.work.join_next().await.is_some() {}
        self.session = None;
        self.handle(Input::Disconnected);
        let Some(session) = session else { return };
        let from = Source::of(session.client());
        // The same daemon on the same connection: what it said since the session before is still
        // to be read, and nothing of it may be read twice.
        if self
            .signals
            .as_ref()
            .is_none_or(|signals| signals.from != from)
        {
            self.signals = None;
            let listening = tokio::time::timeout(self.limits.read, listen(session.client())).await;
            let stream = match listening {
                Ok(Ok(stream)) => stream,
                Ok(Err(error)) => {
                    warn!(error = %chain(&error), "cannot listen to the daemon's signals");
                    session.failed(&error);
                    return;
                }
                Err(_) => {
                    session.timed_out();
                    return;
                }
            };
            self.signals = Some(Signals { from, stream });
        }
        let version = session.version().to_owned();
        self.session = Some(session);
        self.handle(Input::Connected(version));
    }

    fn handle(&mut self, input: Input) {
        debug!(kind = input_kind(&input), "account screens input");
        for effect in self.machine.handle(input) {
            self.carry_out(effect);
        }
        self.draw();
    }

    fn draw(&mut self) {
        let view = self.machine.view(self.clock.as_ref());
        if view != self.shown {
            self.shown = view.clone();
            (self.report)(Report::View(Box::new(view)));
        }
    }

    fn carry_out(&mut self, effect: Effect) {
        let Some(session) = &self.session else {
            // Nothing is asked without a session; what needs none is still done.
            match effect {
                Effect::Copy(text) => (self.report)(Report::Copy(text)),
                Effect::Remember(account) => (self.report)(Report::Remember(account)),
                _ => {}
            }
            return;
        };
        match effect {
            Effect::Call(request, call) => {
                let session = session.clone();
                let limits = self.limits;
                self.work.spawn(async move {
                    let result = answer(&session, call, limits).await;
                    Some(Input::Answered(request, result))
                });
            }
            Effect::Copy(text) => (self.report)(Report::Copy(text)),
            Effect::CopyAddress(address) => (self.report)(Report::CopyAddress(address)),
            Effect::OpenAddress(id, address) => {
                let connection = session.client().connection().clone();
                self.work.spawn(async move {
                    open::sign_in(connection, &address)
                        .await
                        .map(|opened| Input::AddressOpened(id, opened))
                });
            }
            Effect::OpenPage(page) => self.open_page(page),
            Effect::Alert => (self.report)(Report::Alert),
            Effect::Remember(account) => (self.report)(Report::Remember(account)),
        }
    }

    fn open_page(&mut self, page: ProjectPage) {
        let Some(session) = &self.session else { return };
        let connection = session.client().connection().clone();
        self.work.spawn(async move {
            (!open::project(&connection, page).await).then_some(Input::PageNotOpened(page))
        });
    }
}

/// The daemon's signals, and whose they are.
struct Signals {
    from: Source,
    stream: zbus::proxy::SignalStream<'static>,
}

/// A daemon as one connection of the window sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Source {
    /// The window's connection.
    connection: Option<String>,
    /// The daemon's.
    owner: String,
}

impl Source {
    fn of(client: &DaemonClient) -> Self {
        Self {
            connection: client.connection().unique_name().map(ToString::to_string),
            owner: client.owner().unique_name().to_string(),
        }
    }
}

/// The next signal; never ready without a stream.
async fn next(signals: &mut Option<Signals>) -> Option<Message> {
    match signals {
        Some(signals) => signals.stream.next().await,
        None => std::future::pending().await,
    }
}

/// Every signal of the daemon's interface from the checked owner, in one stream.
async fn listen(client: &DaemonClient) -> Result<zbus::proxy::SignalStream<'static>, Error> {
    let proxy = client.proxy().await?;
    proxy
        .inner()
        .receive_all_signals()
        .await
        .map_err(Error::Watch)
}

/// What a signal says; `None` for one this version does not know, or whose arguments it cannot
/// read.
fn read_signal(message: &Message) -> Option<Input> {
    let header = message.header();
    let member = header.member()?.as_str();
    let body = message.body();
    let input = match member {
        "AccountsChanged" => Ok(Input::AccountsChanged),
        "AccountChanged" => body.deserialize::<String>().map(Input::AccountChanged),
        "SignInProgress" => body
            .deserialize::<(String, String, StepData)>()
            .map(|(id, step, data)| Input::SignIn(id, SignInStep::from_wire(&step, data))),
        "SignOutProgress" => body
            .deserialize::<(String, String, SignOutData)>()
            .map(|(id, step, data)| Input::SignOut(id, SignOutStep::from_wire(&step, data))),
        _ => return None,
    };
    input
        .inspect_err(|error| warn!(member, %error, "a signal of the daemon cannot be read"))
        .ok()
}

/// Calls the daemon and says what it answered; a call without an answer is told to the
/// connection, whose page takes the window over.
async fn answer(session: &Session, call: Call, limits: Limits) -> Result<Reply, CallError> {
    let limit = match call {
        Call::Accounts
        | Call::RedirectUri
        | Call::Status(_)
        | Call::Problem(_)
        | Call::Storage(_)
        | Call::Details(_)
        | Call::CopyAddress(_)
        | Call::OpenAddress(_) => limits.read,
        _ => limits.change,
    };
    let member = member(&call);
    let outcome = tokio::time::timeout(limit, ask(session.client(), call)).await;
    match outcome {
        Ok(Ok(reply)) => Ok(reply),
        Ok(Err(error)) => {
            let sorted = sort(&error);
            // Every message of the daemon's own is written for its user; what Microsoft said
            // stays out of the log (it is in the details).
            match &sorted {
                CallError::Refused(_) => debug!(member, "the daemon refused a call"),
                CallError::Unsupported => {
                    warn!(member, error = %chain(&error), "the daemon does not know a call");
                }
                CallError::Lost if gone(&error) => {}
                CallError::Lost => {
                    warn!(member, error = %chain(&error), "a call to the daemon failed");
                    session.failed(&error);
                }
            }
            Err(sorted)
        }
        Err(_) => {
            warn!(member, "the daemon did not answer a call in time");
            session.timed_out();
            Err(CallError::Lost)
        }
    }
}

/// The daemon left the bus during the call: the watch on its name says so, better.
fn gone(error: &Error) -> bool {
    matches!(error, Error::NotRunning)
        || matches!(error, Error::Call(zbus::Error::FDO(fdo))
            if matches!(**fdo, zbus::fdo::Error::NoReply(_)))
        || matches!(error, Error::Call(zbus::Error::MethodError(name, _, _))
            if name.as_str() == "org.freedesktop.DBus.Error.NoReply")
}

/// Whose failure it is: the daemon's own answer, a daemon of another version, or no answer.
fn sort(error: &Error) -> CallError {
    if let Some(refused) = error.daemon_error() {
        return CallError::Refused(refused);
    }
    if gone(error) {
        return CallError::Lost;
    }
    match error {
        // Error replies the client counts as the service's (an unknown method), and answers of
        // another type than this version's.
        Error::Call(
            zbus::Error::MethodError(..)
            | zbus::Error::FDO(_)
            | zbus::Error::IncorrectType
            | zbus::Error::SignatureMismatch(..)
            | zbus::Error::MissingField
            | zbus::Error::InvalidReply
            // What the values' own readers say of a field they cannot take.
            | zbus::Error::Failure(_),
        ) => CallError::Unsupported,
        _ => CallError::Lost,
    }
}

async fn ask(client: &DaemonClient, call: Call) -> Result<Reply, Error> {
    Ok(match call {
        Call::Accounts => Reply::Accounts(client.list_accounts().await?),
        Call::RedirectUri => Reply::RedirectUri(client.redirect_uri().await?),
        Call::Status(id) => Reply::Status(client.account_status(&id).await?),
        Call::Problem(id) => Reply::Problem(client.account_problem(&id).await?),
        Call::Storage(id) => Reply::Storage(client.account_storage(&id).await?),
        Call::Details(id) => Reply::Details(client.account_details(&id).await?),
        Call::CheckNow(id) => {
            client.check_now(&id).await?;
            Reply::Done
        }
        Call::Unlock => {
            client.unlock_keyring().await?;
            Reply::Done
        }
        Call::BeginSignIn(client_id) => {
            Reply::Started(client.begin_sign_in(PROVIDER, client_id.as_deref()).await?)
        }
        Call::SignInAgain(id) => Reply::Started(client.reauthenticate_account(&id).await?),
        Call::SetClientId(id, client_id) => {
            Reply::Started(client.set_client_id(&id, client_id.as_deref()).await?)
        }
        Call::CancelSignIn(id) => {
            client.cancel_sign_in(&id).await?;
            Reply::Done
        }
        Call::CopyAddress(id) | Call::OpenAddress(id) => {
            let address = client.sign_in_address(&id).await?;
            // Why it was refused is said, never the address.
            SignInAddress::new(&address)
                .map(Reply::Address)
                .map_err(|error| {
                    warn!(%error, "the daemon's sign-in address is not used");
                    Error::Call(zbus::Error::InvalidReply)
                })?
        }
        Call::Rename(id, name) => Reply::Renamed(client.rename_account(&id, &name).await?),
        Call::SignOut(id, defer) => {
            Reply::Started(client.sign_out(&id, Call::when_unreachable(defer)).await?)
        }
        Call::CancelSignOut(id) => {
            client.cancel_sign_out(&id).await?;
            Reply::Done
        }
        Call::Report(shown) => {
            client
                .report_view(shown.account.as_deref(), shown.page, shown.focused)
                .await?;
            Reply::Done
        }
    })
}

/// The member a call goes to, for the log: arguments can hold names.
fn member(call: &Call) -> &'static str {
    match call {
        Call::Accounts => "ListAccounts",
        Call::RedirectUri => "RedirectUri",
        Call::Status(_) => "AccountStatus",
        Call::Problem(_) => "AccountProblem",
        Call::Storage(_) => "AccountStorage",
        Call::Details(_) => "AccountDetails",
        Call::CheckNow(_) => "CheckNow",
        Call::Unlock => "UnlockKeyring",
        Call::BeginSignIn(_) => "BeginSignIn",
        Call::SignInAgain(_) => "ReauthenticateAccount",
        Call::SetClientId(..) => "SetClientId",
        Call::CancelSignIn(_) => "CancelSignIn",
        Call::CopyAddress(_) | Call::OpenAddress(_) => "SignInAddress",
        Call::Rename(..) => "RenameAccount",
        Call::SignOut(..) => "SignOut",
        Call::CancelSignOut(_) => "CancelSignOut",
        Call::Report(_) => "ReportView",
    }
}

/// An input for the log: its kind only, since names, addresses and typed text are private.
fn input_kind(input: &Input) -> &'static str {
    match input {
        Input::Connected(_) => "connected",
        Input::Disconnected => "disconnected",
        Input::Answered(_, Ok(_)) => "answered",
        Input::Answered(_, Err(_)) => "refused",
        Input::AccountsChanged => "accounts changed",
        Input::AccountChanged(_) => "account changed",
        Input::SignIn(..) => "sign-in step",
        Input::SignOut(..) => "sign-out step",
        Input::AddressOpened(..) => "address opened",
        Input::PageNotOpened(_) => "page not opened",
        Input::Focused(_) => "focus",
        _ => "user",
    }
}
