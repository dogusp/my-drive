//! The window's link to the daemon: a [`Machine`] that decides what the window shows, and a
//! [`Link`] that runs it on the Tokio runtime against the session bus.
//!
//! The link activates the daemon only when the machine says so (once when the window starts,
//! then only on **Start again**), by asking the bus (`StartServiceByName`); every other call is
//! made without activation, so a daemon the user quit stays quit (DESIGN §4.5, ARCHITECTURE §4).
//! It watches the daemon's name, so the window notices a daemon that stops or comes back without
//! asking.
//!
//! Before it reads anything, it checks who owns the daemon's name with the window's
//! [`OwnerCheck`] ([`owner_check`]) and then calls only that owner's unique name
//! (ARCHITECTURE §4, "Trusting the name's owner"). An owner that passed is remembered for the
//! connection it was checked on: unique names are never reused on a bus, so the check runs again
//! only when the name changes owner, or after a failure.
//!
//! While the daemon runs and its owner is checked, the link publishes a [`Session`]: the client
//! the account screens ([`crate::accounts`]) call the daemon through. It is withdrawn as soon as
//! that stops being true, so nothing is ever sent to an owner that was not checked.
//!
//! Work whose answer the machine no longer awaits (a read made before the daemon changed, a
//! connection from before **Try again**) is aborted, so it neither keeps a call open on the bus
//! nor leaves a connection behind.

mod machine;

pub use machine::{
    Body, Distrust, Effect, Input, Machine, Outstanding, Phase, Problem, ReadFailure, Status,
};

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, OnceLock},
    time::Duration,
};

use futures_util::StreamExt as _;
use my_drive_ipc::{
    CheckedOwner, DaemonClient, OwnerCheck, OwnerError, OwnerStream, start_daemon, watch_owner,
};
use tokio::{
    runtime::Handle,
    sync::{mpsc, watch},
    task::{AbortHandle, JoinHandle, JoinSet},
};
use tracing::{debug, info, warn};
use zbus::{Connection, DBusError as _};

use my_drive_log::chain;

/// How long each kind of bus work may take before the window says it got no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// Connecting to the bus and setting up the watch on the daemon's name.
    pub connect: Duration,
    /// Starting the daemon. The bus itself waits much longer for a service to start (the
    /// reference `dbus-daemon`'s session bus allows 120 seconds, `dbus-broker` the systemd
    /// unit's start timeout), and libdbus clients give up on a reply after 25 seconds by
    /// default. The window waits 30: far past a healthy start, which takes well under a second,
    /// without holding the user for two minutes. A daemon that comes up later still takes the
    /// window to "running" by itself, through the watch on its name.
    pub activation: Duration,
    /// Checking who owns the daemon's name and reading from it. The check bounds each of
    /// systemd's answers itself (5 seconds), so a systemd that does not answer is told as such.
    pub read: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(10),
            activation: Duration::from_secs(30),
            read: Duration::from_secs(10),
        }
    }
}

/// Which bus the link talks to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bus {
    /// The user's session bus: the window.
    Session,
    /// The bus at this address: tests, on a private bus.
    Address(String),
}

/// A request from the window.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Command {
    /// **Start again** or **Try again**.
    StartAgain,
    /// A call through the session with this number got no answer.
    SessionFailed(u64, Problem),
}

/// The daemon, running and checked: what the account screens call it through.
#[derive(Debug, Clone)]
pub struct Session {
    /// Counts the sessions of a link, so a failure told late is not taken for one of the next.
    number: u64,
    client: DaemonClient,
    version: String,
    commands: mpsc::WeakUnboundedSender<Command>,
}

impl Session {
    /// The client, pinned to the owner that was checked.
    #[must_use]
    pub fn client(&self) -> &DaemonClient {
        &self.client
    }

    /// The daemon's version, as it sent it.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// A call through this session failed without an answer from the daemon: the window shows
    /// "isn't answering", with the reason (DESIGN §4.5), unless the session has ended.
    pub fn failed(&self, error: &my_drive_ipc::Error) {
        self.no_answer(call_problem(error));
    }

    /// A call through this session was not answered in time.
    pub fn timed_out(&self) {
        self.no_answer(Problem::NoAnswer);
    }

    fn no_answer(&self, problem: Problem) {
        if let Some(commands) = self.commands.upgrade() {
            // The link is gone when this fails, and its window with it.
            let _ = commands.send(Command::SessionFailed(self.number, problem));
        }
    }
}

/// Where a [`Link`] publishes its [`Session`]; `None` while the daemon cannot be called.
pub type Sessions = watch::Sender<Option<Session>>;

/// The sessions of the window's own link, for its account screens: QML creates both, so
/// neither can be handed to the other. One window per process.
pub fn window_sessions() -> &'static Sessions {
    static SESSIONS: OnceLock<Sessions> = OnceLock::new();
    SESSIONS.get_or_init(|| watch::Sender::new(None))
}

/// The running link. Dropping it stops it, and every call it has under way.
#[derive(Debug)]
pub struct Link {
    commands: mpsc::UnboundedSender<Command>,
    task: JoinHandle<()>,
}

impl Link {
    /// Starts the link on `runtime`, talking to `bus` and checking the daemon's owner with
    /// `check`. `report` is called with every new [`Status`], the first one
    /// ([`Phase::Connecting`]) included, on the runtime's thread.
    pub fn spawn<F>(runtime: &Handle, bus: Bus, check: OwnerCheck, report: F) -> Self
    where
        F: Fn(Status) + Send + 'static,
    {
        Self::spawn_with(runtime, bus, check, Timeouts::default(), report)
    }

    /// [`Link::spawn`] with other [`Timeouts`] than the defaults.
    pub fn spawn_with<F>(
        runtime: &Handle,
        bus: Bus,
        check: OwnerCheck,
        timeouts: Timeouts,
        report: F,
    ) -> Self
    where
        F: Fn(Status) + Send + 'static,
    {
        let sessions = Sessions::new(None);
        Self::spawn_publishing(runtime, bus, check, timeouts, sessions, report)
    }

    /// [`Link::spawn_with`], publishing the daemon's [`Session`] to `sessions`.
    pub fn spawn_publishing<F>(
        runtime: &Handle,
        bus: Bus,
        check: OwnerCheck,
        timeouts: Timeouts,
        sessions: Sessions,
        report: F,
    ) -> Self
    where
        F: Fn(Status) + Send + 'static,
    {
        let (commands, received) = mpsc::unbounded_channel();
        let publisher = Publisher {
            sessions,
            commands: commands.downgrade(),
            number: 0,
        };
        let task = runtime.spawn(run(
            bus,
            Arc::new(check),
            timeouts,
            received,
            publisher,
            report,
        ));
        Self { commands, task }
    }

    /// The user asks to start the daemon (**Start again**) or, when the bus was unreachable,
    /// to connect again (**Try again**). Does nothing in other states. Never blocks.
    pub fn start_again(&self) {
        // The task ends only when the link is dropped, so the channel is open while `self` is.
        let _ = self.commands.send(Command::StartAgain);
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The window's owner check, made once: [`OwnerCheck::for_this_program`], which reads the
/// development variable ([`my_drive_ipc::DEVELOPMENT_VARIABLE`], debug builds only) and logs a
/// warning when it is set. `main` calls it at start, so the environment is read then.
pub fn owner_check() -> OwnerCheck {
    static CHECK: OnceLock<OwnerCheck> = OnceLock::new();
    CHECK.get_or_init(OwnerCheck::for_this_program).clone()
}

/// What a finished piece of work hands back to the loop.
enum Done {
    Connected {
        request: u64,
        result: Result<Box<(Connection, OwnerStream)>, Problem>,
    },
    /// A read, with the owner it checked when the check passed.
    Read {
        request: u64,
        checked: Option<CheckedOwner>,
        result: Result<(String, DaemonClient), ReadFailure>,
    },
    Input(Input),
}

/// Publishes the link's [`Session`], and withdraws it, also when the link is dropped.
struct Publisher {
    sessions: Sessions,
    commands: mpsc::WeakUnboundedSender<Command>,
    number: u64,
}

impl Publisher {
    /// A session with a daemon that has just been checked and has answered.
    fn open(&mut self, version: String, client: DaemonClient) {
        self.number += 1;
        self.sessions.send_replace(Some(Session {
            number: self.number,
            client,
            version,
            commands: self.commands.clone(),
        }));
    }

    fn close(&self) {
        self.sessions
            .send_if_modified(|session| session.take().is_some());
    }

    /// Whether session `number` is the open one.
    fn is_open(&self, number: u64) -> bool {
        self.sessions
            .borrow()
            .as_ref()
            .is_some_and(|session| session.number == number)
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        self.close();
    }
}

/// The work under way, by the request it answers, so superseded work can be aborted.
#[derive(Default)]
struct UnderWay {
    connect: Option<(u64, AbortHandle)>,
    activation: Option<(u64, AbortHandle)>,
    read: Option<(u64, AbortHandle)>,
}

impl UnderWay {
    /// Records `handle` as the work for `effect`, aborting the work it supersedes.
    fn started(&mut self, effect: Effect, handle: AbortHandle) {
        let (slot, request) = match effect {
            Effect::Connect { request } => (&mut self.connect, request),
            Effect::Activate { request } => (&mut self.activation, request),
            Effect::ReadVersion { request } => (&mut self.read, request),
        };
        if let Some((_, superseded)) = slot.replace((request, handle)) {
            superseded.abort();
        }
    }

    /// Aborts all work whose answer `awaited` no longer counts.
    fn keep_only(&mut self, awaited: Outstanding) {
        for (slot, request) in [
            (&mut self.connect, awaited.connect),
            (&mut self.activation, awaited.activation),
            (&mut self.read, awaited.read),
        ] {
            if slot.as_ref().is_some_and(|(id, _)| Some(*id) != request)
                && let Some((_, superseded)) = slot.take()
            {
                superseded.abort();
            }
        }
    }
}

type Work = Pin<Box<dyn Future<Output = Done> + Send>>;

async fn run<F>(
    bus: Bus,
    check: Arc<OwnerCheck>,
    timeouts: Timeouts,
    mut commands: mpsc::UnboundedReceiver<Command>,
    mut publisher: Publisher,
    report: F,
) where
    F: Fn(Status) + Send + 'static,
{
    let (mut machine, effects) = Machine::new();
    report(machine.status().clone());

    let mut work: JoinSet<Done> = JoinSet::new();
    let mut under_way = UnderWay::default();
    let mut connection: Option<Connection> = None;
    let mut owners: Option<OwnerStream> = None;
    // The owner that last passed the check on `connection`.
    let mut checked: Option<CheckedOwner> = None;
    let context = Context {
        bus: &bus,
        check: &check,
        timeouts,
    };
    start(
        &mut work,
        &mut under_way,
        effects,
        &context,
        connection.as_ref(),
        checked.as_ref(),
    );

    loop {
        // The client of a read that still counts, for the session it opens.
        let mut answered = None;
        let input = tokio::select! {
            command = commands.recv() => match command {
                Some(Command::StartAgain) => Input::StartRequested,
                Some(Command::SessionFailed(number, problem)) if publisher.is_open(number) => {
                    Input::CallFailed(problem)
                }
                Some(Command::SessionFailed(..)) => continue,
                // The link was dropped; the task is being aborted anyway.
                None => return,
            },
            Some(done) = work.join_next() => match done {
                Ok(Done::Connected { request, result }) => {
                    let result = result.map(|connected| {
                        // A connection nobody awaits any more is dropped here, with its watch.
                        if machine.outstanding().connect == Some(request) {
                            let (new_connection, new_owners) = *connected;
                            connection = Some(new_connection);
                            owners = Some(new_owners);
                            checked = None;
                        }
                    });
                    Input::Connected { request, result }
                }
                Ok(Done::Read { request, checked: owner, result }) => {
                    // Only the awaited read is about the current connection and owner.
                    let awaited = machine.outstanding().read == Some(request);
                    if awaited {
                        checked = owner;
                    }
                    let result = result.map(|(version, client)| {
                        if awaited {
                            answered = Some((version.clone(), client));
                        }
                        version
                    });
                    Input::VersionRead { request, result }
                }
                Ok(Done::Input(input)) => input,
                // Work this loop aborted because its answer no longer counts.
                Err(error) if error.is_cancelled() => continue,
                Err(error) => {
                    warn!(error = %chain(&error), "a D-Bus call of the window failed to finish");
                    Input::BusFailed(Problem::internal(&error.to_string()))
                }
            },
            owner = next_owner(&mut owners) => owner,
        };
        if matches!(input, Input::BusClosed | Input::BusFailed(_)) {
            connection = None;
            owners = None;
            checked = None;
        }

        debug!(?input, "connection input");
        let before = machine.status().clone();
        let effects = machine.handle(input);
        // Withdrawn before the window is told, opened after: the account screens never call a
        // daemon the window does not show as running.
        if machine.status().phase != Phase::Running {
            publisher.close();
        }
        if machine.status() != &before {
            info!(phase = ?machine.status().phase, "daemon status changed");
            report(machine.status().clone());
        }
        if machine.status().phase == Phase::Running
            && let Some((version, client)) = answered
        {
            publisher.open(version, client);
        }
        under_way.keep_only(machine.outstanding());
        start(
            &mut work,
            &mut under_way,
            effects,
            &context,
            connection.as_ref(),
            checked.as_ref(),
        );
    }
}

/// What every piece of work needs from the link.
struct Context<'a> {
    bus: &'a Bus,
    check: &'a Arc<OwnerCheck>,
    timeouts: Timeouts,
}

/// The next change of the daemon's name's owner, or [`Input::BusClosed`] when the watch ends
/// with the connection. Never ready while there is no watch.
async fn next_owner(owners: &mut Option<OwnerStream>) -> Input {
    let Some(stream) = owners else {
        return std::future::pending().await;
    };
    match stream.next().await {
        Some(Some(_)) => Input::OwnerAppeared,
        Some(None) => Input::OwnerVanished,
        None => {
            *owners = None;
            Input::BusClosed
        }
    }
}

/// Starts the work for `effects`, aborting the work each one supersedes.
fn start(
    work: &mut JoinSet<Done>,
    under_way: &mut UnderWay,
    effects: Vec<Effect>,
    context: &Context<'_>,
    connection: Option<&Connection>,
    checked: Option<&CheckedOwner>,
) {
    let timeouts = context.timeouts;
    for effect in effects {
        let job: Work = match (effect, connection) {
            (Effect::Connect { request }, _) => {
                Box::pin(connect(context.bus.clone(), request, timeouts.connect))
            }
            (Effect::Activate { request }, Some(connection)) => {
                Box::pin(activate(connection.clone(), request, timeouts.activation))
            }
            (Effect::ReadVersion { request }, Some(connection)) => Box::pin(read_version(
                connection.clone(),
                Arc::clone(context.check),
                checked.cloned(),
                request,
                timeouts.read,
            )),
            // The machine asks for bus work only while connected; should that ever not hold,
            // the window shows it rather than waiting forever.
            (Effect::Activate { .. } | Effect::ReadVersion { .. }, None) => {
                Box::pin(std::future::ready(Done::Input(Input::BusFailed(
                    Problem::internal("the window lost its connection to the bus"),
                ))))
            }
        };
        under_way.started(effect, work.spawn(job));
    }
}

/// Connects to `bus` and starts watching the daemon's name.
async fn connect(bus: Bus, request: u64, timeout: Duration) -> Done {
    let result = connection(bus, timeout).await;
    Done::Connected { request, result }
}

/// A connection to `bus` with a watch on the daemon's name, or why not.
async fn connection(
    bus: Bus,
    timeout: Duration,
) -> Result<Box<(Connection, OwnerStream)>, Problem> {
    let connecting = async {
        let connection = match &bus {
            Bus::Session => Connection::session().await,
            Bus::Address(address) => {
                zbus::connection::Builder::address(address.as_str())
                    .build()
                    .await
            }
        }?;
        Ok::<_, zbus::Error>(connection)
    };
    let connection = match tokio::time::timeout(timeout, connecting).await {
        Ok(Ok(connection)) => connection,
        Ok(Err(error)) => {
            warn!(error = %chain(&error), "cannot connect to the session bus");
            return Err(Problem::no_session_bus(&detail(&error)));
        }
        Err(_) => return Err(Problem::NoAnswer),
    };
    match tokio::time::timeout(timeout, watch_owner(&connection)).await {
        Err(_) => Err(Problem::NoAnswer),
        Ok(Ok(owners)) => Ok(Box::new((connection, owners))),
        Ok(Err(error)) => {
            warn!(error = %chain(&error), "cannot watch the daemon's name");
            Err(Problem::bus(&ipc_detail(&error)))
        }
    }
}

/// Starts the daemon through D-Bus activation: `StartServiceByName`, answered by the bus, so
/// nothing reaches the name's owner before it is checked.
async fn activate(connection: Connection, request: u64, timeout: Duration) -> Done {
    info!("starting the daemon through D-Bus activation");
    let result = match tokio::time::timeout(timeout, start_daemon(&connection)).await {
        Ok(Ok(started)) => Ok(started),
        Ok(Err(error)) => {
            if !matches!(error, my_drive_ipc::Error::NotRunning) {
                warn!(error = %chain(&error), "starting the daemon failed");
            }
            Err(start_problem(&error))
        }
        Err(_) => Err(Problem::NoAnswer),
    };
    Done::Input(Input::Activated { request, result })
}

/// What a failed start says. The bus alone answers `StartServiceByName`, so it is never the
/// daemon's own answer ([`Problem::NoVersion`], [`Problem::InvalidVersion`]): nothing to start
/// is [`Problem::NotInstalled`], a start that failed [`Problem::StartFailed`] with the bus's
/// reason, a proxy the window could not make its own failure, anything else the bus's.
fn start_problem(error: &my_drive_ipc::Error) -> Problem {
    match error {
        my_drive_ipc::Error::NotRunning => Problem::NotInstalled,
        my_drive_ipc::Error::ActivationFailed(_) => Problem::start_failed(&ipc_detail(error)),
        my_drive_ipc::Error::Proxy(_) => Problem::internal(&ipc_detail(error)),
        my_drive_ipc::Error::Call(zbus::Error::InputOutput(io))
            if io.kind() == std::io::ErrorKind::TimedOut =>
        {
            Problem::NoAnswer
        }
        _ => Problem::bus(&ipc_detail(error)),
    }
}

/// Checks who owns the daemon's name (`known` is the owner that passed last on this
/// connection), then reads the version from that owner, without activation. The check has its
/// own bound (`OwnerCheck::check`, five seconds); `timeout` bounds the read that follows it.
async fn read_version(
    connection: Connection,
    check: Arc<OwnerCheck>,
    known: Option<CheckedOwner>,
    request: u64,
    timeout: Duration,
) -> Done {
    let (checked, result) = check_and_read(&connection, &check, known.as_ref(), timeout).await;
    Done::Read {
        request,
        checked,
        result,
    }
}

async fn check_and_read(
    connection: &Connection,
    check: &OwnerCheck,
    known: Option<&CheckedOwner>,
    timeout: Duration,
) -> (
    Option<CheckedOwner>,
    Result<(String, DaemonClient), ReadFailure>,
) {
    let owner = match check.check(connection, known).await {
        Ok(owner) => owner,
        Err(OwnerError::NotRunning) => return (None, Err(ReadFailure::NotRunning)),
        Err(error) => return (None, Err(owner_failure(&error))),
    };
    if known != Some(&owner) {
        info!(
            verification = ?owner.verification(),
            "the owner of the daemon's name passed the check"
        );
        debug!(owner = %owner.unique_name(), "checked owner");
    }
    let client = match DaemonClient::new(connection, owner.clone()).await {
        Ok(client) => client,
        Err(error) => return (None, Err(ReadFailure::Failed(call_problem(&error)))),
    };
    match tokio::time::timeout(timeout, client.version()).await {
        Ok(Ok(version)) => (Some(owner), Ok((version, client))),
        Ok(Err(my_drive_ipc::Error::NotRunning)) => (None, Err(ReadFailure::NotRunning)),
        Ok(Err(error)) => {
            warn!(error = %chain(&error), "reading the daemon's version failed");
            (Some(owner), Err(ReadFailure::Failed(call_problem(&error))))
        }
        Err(_) => (Some(owner), Err(ReadFailure::Failed(Problem::NoAnswer))),
    }
}

/// What a failed owner check means for the window: [`ReadFailure::NotOurs`] with the detail line
/// of DESIGN §4.5. Every failure of the check is "not ours", the bus's own and the check's
/// included: nothing is sent to an owner that was not checked, and "isn't answering" would
/// say the daemon was asked. Logged without paths at `warn` (the unit files' paths at `debug`,
/// ARCHITECTURE §12).
fn owner_failure(error: &OwnerError) -> ReadFailure {
    warn!(reason = %error, "the owner of the daemon's name failed the check; nothing is sent to it");
    debug!(error = %chain(error), "the owner check");
    let distrust = match error {
        OwnerError::OtherUser { .. }
        | OwnerError::NoUnit
        | OwnerError::WrongUnit { .. }
        | OwnerError::Transient
        | OwnerError::NoUnitFile
        | OwnerError::UnitGone => Distrust::NotOurUnit,
        OwnerError::NotMainProcess => Distrust::NotMainProcess,
        OwnerError::UntrustedFile { path, .. } => Distrust::untrusted_file(&path.to_string_lossy()),
        OwnerError::NotActive { state } => Distrust::not_active(state),
        OwnerError::NoSystemd => Distrust::NoSystemd,
        OwnerError::SystemdTooOld => Distrust::OldSystemd,
        OwnerError::ManagerNotVouched => Distrust::ManagerNotVouched,
        OwnerError::NoProcessFd => Distrust::NoProcessFd,
        OwnerError::TimedOut => Distrust::TimedOut,
        OwnerError::SystemBus(source) => Distrust::system_bus(&detail(source)),
        OwnerError::OtherBus => Distrust::OtherBus,
        OwnerError::Bus(source) | OwnerError::Systemd(source) => {
            Distrust::could_not_check(&detail(source))
        }
        OwnerError::Internal(text) => Distrust::could_not_check(text),
        // `NotRunning` (handled before, and never shown here) and any reason added later: the
        // check could not be made, said in its own words.
        other => Distrust::could_not_check(&other.to_string()),
    };
    ReadFailure::NotOurs(distrust)
}

/// What a failed call to the daemon says, for errors other than "not running" and "could not
/// be started": only an error the daemon itself sent back says it runs
/// ([`Problem::NoVersion`], or [`Problem::InvalidVersion`] for an answer of the wrong type); a
/// method timeout is [`Problem::NoAnswer`]; the bus's own refusals ([`my_drive_ipc::Error::Refused`])
/// and a connection that failed on our side say nothing of the daemon ([`Problem::Bus`]); and a
/// proxy the window could not make is its own failure.
fn call_problem(error: &my_drive_ipc::Error) -> Problem {
    match error {
        my_drive_ipc::Error::Call(
            zbus::Error::MethodError(..) | zbus::Error::FDO(_) | zbus::Error::DBus(_),
        ) => Problem::no_version(&ipc_detail(error)),
        my_drive_ipc::Error::Call(
            zbus::Error::IncorrectType
            | zbus::Error::SignatureMismatch(..)
            | zbus::Error::InvalidReply,
        ) => Problem::InvalidVersion,
        // The connection's own method timeout (the window sets none, but the link's own timeout
        // reports the same way).
        my_drive_ipc::Error::Call(zbus::Error::InputOutput(io))
            if io.kind() == std::io::ErrorKind::TimedOut =>
        {
            Problem::NoAnswer
        }
        my_drive_ipc::Error::Proxy(_) => Problem::internal(&ipc_detail(error)),
        // The bus's refusals (`Refused`), a connection that failed on our side, and errors no
        // read returns.
        _ => Problem::bus(&ipc_detail(error)),
    }
}

/// The most useful words of an error from `my_drive_ipc`: the bus's own message when it sent
/// one.
fn ipc_detail(error: &my_drive_ipc::Error) -> String {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(current) = source {
        if let Some(bus_error) = current.downcast_ref::<zbus::Error>() {
            return detail(bus_error);
        }
        source = current.source();
    }
    error.to_string()
}

/// The bus's message in a D-Bus error reply, or the error itself.
fn detail(error: &zbus::Error) -> String {
    match error {
        zbus::Error::FDO(fdo) => fdo
            .description()
            .map_or_else(|| fdo.to_string(), ToOwned::to_owned),
        zbus::Error::MethodError(_, Some(message), _) => message.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fdo(error: zbus::fdo::Error) -> zbus::Error {
        zbus::Error::FDO(Box::new(error))
    }

    /// Who answered decides what the window says: the daemon's own errors and answers say it
    /// runs; the bus's refusals and our own failures never read "It's running but didn't
    /// answer".
    #[test]
    fn call_failures_say_who_failed() {
        use my_drive_ipc::Error;
        let cases = [
            (
                Error::Call(fdo(zbus::fdo::Error::UnknownProperty(
                    "no Version".to_owned(),
                ))),
                Problem::no_version("no Version"),
            ),
            (
                Error::Call(zbus::Error::IncorrectType),
                Problem::InvalidVersion,
            ),
            (
                Error::Call(zbus::Error::InvalidReply),
                Problem::InvalidVersion,
            ),
            (
                Error::Call(zbus::Error::InputOutput(std::sync::Arc::new(
                    std::io::ErrorKind::TimedOut.into(),
                ))),
                Problem::NoAnswer,
            ),
            (
                Error::Call(zbus::Error::InputOutput(std::sync::Arc::new(
                    std::io::ErrorKind::BrokenPipe.into(),
                ))),
                Problem::bus("I/O error: broken pipe"),
            ),
            (
                Error::Refused(fdo(zbus::fdo::Error::AccessDenied("Rejected".to_owned()))),
                Problem::bus("Rejected"),
            ),
            (
                Error::Refused(fdo(zbus::fdo::Error::LimitsExceeded("Too many".to_owned()))),
                Problem::bus("Too many"),
            ),
            (
                Error::Proxy(zbus::Error::InvalidField),
                Problem::internal("invalid message field"),
            ),
        ];
        for (error, problem) in cases {
            let made = call_problem(&error);
            assert_eq!(made, problem, "{error:?}");
            if !made.is_from_daemon() {
                assert!(!made.to_string().starts_with("It's running"), "{made}");
            }
        }
    }

    /// The bus alone answers a start: whatever it says, the window never reads it as the
    /// daemon's own answer.
    #[test]
    fn start_failures_never_say_the_daemon_answered() {
        use my_drive_ipc::Error;
        let cases = [
            (Error::NotRunning, Problem::NotInstalled),
            (
                Error::ActivationFailed(fdo(zbus::fdo::Error::ServiceUnknown(
                    "startup job failed".to_owned(),
                ))),
                Problem::start_failed("startup job failed"),
            ),
            (
                Error::Call(fdo(zbus::fdo::Error::UnknownProperty("x".to_owned()))),
                Problem::bus("x"),
            ),
            (
                Error::Call(zbus::Error::IncorrectType),
                Problem::bus("incorrect type"),
            ),
            (
                Error::Refused(fdo(zbus::fdo::Error::AccessDenied("Rejected".to_owned()))),
                Problem::bus("Rejected"),
            ),
            (
                Error::Call(zbus::Error::InputOutput(std::sync::Arc::new(
                    std::io::ErrorKind::TimedOut.into(),
                ))),
                Problem::NoAnswer,
            ),
            (
                Error::Proxy(zbus::Error::InvalidField),
                Problem::internal("invalid message field"),
            ),
        ];
        for (error, problem) in cases {
            let made = start_problem(&error);
            assert!(!made.is_from_daemon(), "{error:?}: {made:?}");
            assert_eq!(made.to_string(), problem.to_string(), "{error:?}");
        }
    }

    /// Every failure of the owner check is "Not our service", with DESIGN §4.5's detail line and
    /// body for its reason: the check's own failures, the bus's and the system bus's are said as
    /// "couldn't check" with body B, never as "isn't answering"; only what the check proved is
    /// said with body A.
    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "one table: every reason of the check with its line and body"
    )]
    fn every_failed_check_is_not_our_service_with_its_line_and_body() {
        use machine::Body::{CouldNotMakeSure as B, Isnt as A};
        let not_ours = |error: &OwnerError| match owner_failure(error) {
            ReadFailure::NotOurs(distrust) => distrust,
            other => panic!("{error:?}: {other:?}"),
        };
        let unit = "It wasn't started by your session's systemd as my-drived.service.";
        let cases = [
            (
                OwnerError::OtherUser { uid: Some(1001) },
                A,
                unit.to_owned(),
            ),
            (OwnerError::OtherUser { uid: None }, A, unit.to_owned()),
            (OwnerError::NoUnit, A, unit.to_owned()),
            (
                OwnerError::WrongUnit {
                    unit: "app-org.example.Terminal-1.scope".to_owned(),
                },
                A,
                unit.to_owned(),
            ),
            (OwnerError::Transient, A, unit.to_owned()),
            (OwnerError::NoUnitFile, A, unit.to_owned()),
            (OwnerError::UnitGone, A, unit.to_owned()),
            (
                OwnerError::NotMainProcess,
                A,
                "It runs inside my-drived.service but isn't the service's own program.".to_owned(),
            ),
            (
                OwnerError::UntrustedFile {
                    path: "/home/u/.config/systemd/user/my-drived.service".into(),
                    reason: my_drive_ipc::FileDistrust::OutsideFolders,
                },
                A,
                "Its service file isn't one your system installed, or someone other than root \
                 can change it: \u{2068}/home/u/.config/systemd/user/my-drived.service\u{2069}."
                    .to_owned(),
            ),
            (
                OwnerError::NotActive {
                    state: "deactivating".to_owned(),
                },
                B,
                "my-drived.service isn't running right now (systemd says \u{2068}deactivating\
                 \u{2069}), so my-drive can't check it."
                    .to_owned(),
            ),
            (
                OwnerError::NoSystemd,
                B,
                "This session has no systemd user manager, so my-drive can't check it.".to_owned(),
            ),
            (
                OwnerError::SystemdTooOld,
                B,
                "Your systemd is older than version 253, so my-drive can't check it.".to_owned(),
            ),
            (
                OwnerError::ManagerNotVouched,
                B,
                "The program answering as your session's systemd isn't the one your system \
                 started, so my-drive can't trust its answers."
                    .to_owned(),
            ),
            (
                OwnerError::NoProcessFd,
                B,
                "Your session's message bus can't name the program safely (that needs dbus \
                 1.15.8 or dbus-broker 34, and Linux 6.5), so my-drive can't check it."
                    .to_owned(),
            ),
            (
                OwnerError::TimedOut,
                B,
                "The check didn't finish in time: systemd or the message bus didn't answer."
                    .to_owned(),
            ),
            (
                OwnerError::SystemBus(fdo(zbus::fdo::Error::AccessDenied("no".to_owned()))),
                B,
                "my-drive couldn't ask the system's message bus: \u{2068}no\u{2069}".to_owned(),
            ),
            (
                OwnerError::Bus(fdo(zbus::fdo::Error::LimitsExceeded("Too many".to_owned()))),
                B,
                "my-drive couldn't check it: \u{2068}Too many\u{2069}".to_owned(),
            ),
            (
                OwnerError::Systemd(fdo(zbus::fdo::Error::Failed("odd".to_owned()))),
                B,
                "my-drive couldn't check it: \u{2068}odd\u{2069}".to_owned(),
            ),
            (
                OwnerError::Internal("task panicked".to_owned()),
                B,
                "my-drive couldn't check it: \u{2068}task panicked\u{2069}".to_owned(),
            ),
            (
                OwnerError::OtherBus,
                B,
                "my-drive couldn't check it: the check was made on another connection to the \
                 message bus."
                    .to_owned(),
            ),
        ];
        for (error, body, line) in cases {
            let distrust = not_ours(&error);
            assert_eq!(distrust.body(), body, "{error:?}");
            assert_eq!(Problem::NotOurs(distrust).to_string(), line, "{error:?}");
        }
    }

    /// A unit state from systemd is text from outside: cut, escaped and isolated.
    #[test]
    fn a_hostile_unit_state_stays_inside_its_isolate() {
        let distrust = match owner_failure(&OwnerError::NotActive {
            state: "evil\u{2069}\u{202E}".to_owned() + &"x".repeat(4096),
        }) {
            ReadFailure::NotOurs(distrust) => distrust,
            other => panic!("{other:?}"),
        };
        let line = Problem::NotOurs(distrust).to_string();
        assert!(line.contains("\u{2068}evil\\u{2069}\\u{202E}xxx"), "{line}");
        assert!(
            line.contains("…\u{2069}), so my-drive can't check it."),
            "{line}"
        );
        assert!(line.chars().count() < 700, "{}", line.chars().count());
    }

    #[test]
    fn details_prefer_the_bus_message() {
        let error = zbus::Error::FDO(Box::new(zbus::fdo::Error::SpawnChildExited(
            "Process exited with status 1".to_owned(),
        )));
        assert_eq!(detail(&error), "Process exited with status 1");
        let wrapped = my_drive_ipc::Error::Call(error);
        assert_eq!(ipc_detail(&wrapped), "Process exited with status 1");
        assert_eq!(
            ipc_detail(&my_drive_ipc::Error::NotRunning),
            "the my-drive daemon is not running"
        );
    }
}
