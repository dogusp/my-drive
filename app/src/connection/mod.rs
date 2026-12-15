//! The window's link to the daemon: a [`Machine`] that decides what the window shows, and a
//! [`Link`] that runs it on the Tokio runtime against the session bus.
//!
//! The link activates the daemon only when the machine says so (once when the window starts,
//! then only on **Start again**); every other call is made with [`Activation::Never`], so a
//! daemon the user quit stays quit (DESIGN §4.5, ARCHITECTURE §4). It watches the daemon's
//! name, so the window notices a daemon that stops or comes back without asking.
//!
//! Work whose answer the machine no longer awaits (a read made before the daemon changed, a
//! connection from before **Try again**) is aborted, so it neither keeps a call open on the bus
//! nor leaves a connection behind.

mod machine;

pub use machine::{Effect, Input, Machine, Outstanding, Phase, Problem, ReadFailure, Status};

use std::{future::Future, pin::Pin, time::Duration};

use futures_util::StreamExt as _;
use my_drive_ipc::{Activation, DaemonClient, OwnerStream, watch_owner};
use tokio::{
    runtime::Handle,
    sync::mpsc,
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
    /// A running daemon answering a read.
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    /// **Start again** or **Try again**.
    StartAgain,
}

/// The running link. Dropping it stops it, and every call it has under way.
#[derive(Debug)]
pub struct Link {
    commands: mpsc::UnboundedSender<Command>,
    task: JoinHandle<()>,
}

impl Link {
    /// Starts the link on `runtime`, talking to `bus`. `report` is called with every new
    /// [`Status`], the first one ([`Phase::Connecting`]) included, on the runtime's thread.
    pub fn spawn<F>(runtime: &Handle, bus: Bus, report: F) -> Self
    where
        F: Fn(Status) + Send + 'static,
    {
        Self::spawn_with(runtime, bus, Timeouts::default(), report)
    }

    /// [`Link::spawn`] with other [`Timeouts`] than the defaults.
    pub fn spawn_with<F>(runtime: &Handle, bus: Bus, timeouts: Timeouts, report: F) -> Self
    where
        F: Fn(Status) + Send + 'static,
    {
        let (commands, received) = mpsc::unbounded_channel();
        let task = runtime.spawn(run(bus, timeouts, received, report));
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

/// What a finished piece of work hands back to the loop.
enum Done {
    Connected {
        request: u64,
        result: Result<Box<(Connection, OwnerStream)>, Problem>,
    },
    Input(Input),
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
    timeouts: Timeouts,
    mut commands: mpsc::UnboundedReceiver<Command>,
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
    start(
        &mut work,
        &mut under_way,
        effects,
        &bus,
        timeouts,
        connection.as_ref(),
    );

    loop {
        let input = tokio::select! {
            command = commands.recv() => match command {
                Some(Command::StartAgain) => Input::StartRequested,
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
                        }
                    });
                    Input::Connected { request, result }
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
        }

        debug!(?input, "connection input");
        let before = machine.status().clone();
        let effects = machine.handle(input);
        if machine.status() != &before {
            info!(phase = ?machine.status().phase, "daemon status changed");
            report(machine.status().clone());
        }
        under_way.keep_only(machine.outstanding());
        start(
            &mut work,
            &mut under_way,
            effects,
            &bus,
            timeouts,
            connection.as_ref(),
        );
    }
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
    bus: &Bus,
    timeouts: Timeouts,
    connection: Option<&Connection>,
) {
    for effect in effects {
        let job: Work = match (effect, connection) {
            (Effect::Connect { request }, _) => {
                Box::pin(connect(bus.clone(), request, timeouts.connect))
            }
            (Effect::Activate { request }, Some(connection)) => {
                Box::pin(activate(connection.clone(), request, timeouts.activation))
            }
            (Effect::ReadVersion { request }, Some(connection)) => {
                Box::pin(read_version(connection.clone(), request, timeouts.read))
            }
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

/// Starts the daemon through D-Bus activation: a read made with [`Activation::Allow`], which
/// the bus answers by starting the daemon when it is not running.
async fn activate(connection: Connection, request: u64, timeout: Duration) -> Done {
    info!("starting the daemon through D-Bus activation");
    let call = async {
        let client = DaemonClient::new(&connection, Activation::Allow).await?;
        client.version().await
    };
    let result = match tokio::time::timeout(timeout, call).await {
        Ok(Ok(_)) => Ok(()),
        // With activation allowed, "nobody owns the name" means the bus had nothing to start.
        Ok(Err(my_drive_ipc::Error::NotRunning)) => Err(Problem::NotInstalled),
        Ok(Err(error @ my_drive_ipc::Error::ActivationFailed(_))) => {
            warn!(error = %chain(&error), "starting the daemon failed");
            Err(Problem::start_failed(&ipc_detail(&error)))
        }
        Ok(Err(error)) => {
            warn!(error = %chain(&error), "starting the daemon failed");
            Err(call_problem(&error))
        }
        Err(_) => Err(Problem::NoAnswer),
    };
    Done::Input(Input::Activated { request, result })
}

/// Reads the daemon's version without activating it.
async fn read_version(connection: Connection, request: u64, timeout: Duration) -> Done {
    let call = async {
        let client = DaemonClient::new(&connection, Activation::Never).await?;
        client.version().await
    };
    let result = match tokio::time::timeout(timeout, call).await {
        Ok(Ok(version)) => Ok(version),
        Ok(Err(my_drive_ipc::Error::NotRunning)) => Err(ReadFailure::NotRunning),
        Ok(Err(error)) => {
            warn!(error = %chain(&error), "reading the daemon's version failed");
            Err(ReadFailure::Failed(call_problem(&error)))
        }
        Err(_) => Err(ReadFailure::Failed(Problem::NoAnswer)),
    };
    Done::Input(Input::VersionRead { request, result })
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
