//! The window's link to the daemon as a state machine: what the window shows, and what it asks
//! the bus to do next, for each thing that happens.
//!
//! It does no I/O: [`super::Link`] runs the [`Effect`]s it returns and feeds back their results
//! as [`Input`]s. That keeps every rule of DESIGN §4.5 testable without a bus:
//!
//! - the daemon is **activated once**, when the window starts (the first [`Effect::Activate`]
//!   follows a successful [`Input::Connected`]), and afterwards **only when the user asks**
//!   ([`Input::StartRequested`] on the "my-drive stopped" page);
//! - everything else reads without activation ([`Effect::ReadVersion`] is sent with the bus's
//!   "no auto-start" flag);
//! - when the daemon's name loses its owner the window shows [`Phase::Stopped`], and leaves it
//!   by itself when the name has an owner again;
//! - a daemon that owns its name but does not answer is [`Phase::NotAnswering`], left by itself
//!   on the next good answer or when the name changes owner;
//! - every read first checks who owns the daemon's name (ARCHITECTURE §4, "Trusting the name's
//!   owner"); until the check passes the window shows [`Phase::Connecting`], and an owner that
//!   fails it is [`Phase::NotOurService`] and is sent nothing; that page is left by itself when
//!   the name changes owner, or on **Try again** once the check passes;
//! - every answer carries the id of the request it answers, and only the newest request's answer
//!   counts, so a late answer from before a restart or a reconnection changes nothing;
//!   [`Machine::outstanding`] names the requests still awaited, and the link aborts any other
//!   work still under way.
//!
//! Every text from outside that a [`Status`] carries (the version, the bus's messages) is cut
//! to [`crate::text::OUTSIDE_TEXT_LIMIT`] characters and escaped for display (DESIGN §14)
//! before it is stored, by [`Problem`]'s constructors and here.

pub(crate) use my_drive_ipc::Started;

use crate::text::{escape_for_display, from_outside, is_valid_version};

/// What the window shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Connecting to the session bus, or starting the daemon when the window starts.
    Connecting,
    /// The daemon runs and answered; its version is known.
    Running,
    /// The daemon is not running: the "my-drive stopped" page with **Start again**.
    Stopped,
    /// The user pressed **Start again** and the bus is starting the daemon.
    Starting,
    /// The session bus cannot be reached at all; **Try again** connects again.
    NoBus,
    /// The daemon owns its name but does not answer: "my-drive isn't answering", with **Try
    /// again**, which asks again without starting anything.
    NotAnswering,
    /// "Not our service" (DESIGN §4.5): a program owns the daemon's name but failed the owner
    /// check; the window sends it nothing and says why. **Try again** checks again, without
    /// starting anything.
    NotOurService,
}

/// Everything the window shows about the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// Which page the window shows.
    pub phase: Phase,
    /// The daemon's version, set exactly when [`Phase::Running`]. Checked with
    /// [`is_valid_version`].
    pub daemon_version: Option<String>,
    /// Why the daemon is not running or not answering, when the window knows more than "it
    /// stopped". Set whenever [`Phase::NotAnswering`], and to a [`Problem::NotOurs`] exactly
    /// when [`Phase::NotOurService`].
    pub problem: Option<Problem>,
    /// The user pressed **Try again** on [`Phase::NotAnswering`] or [`Phase::NotOurService`] and
    /// the answer has not come yet.
    pub retrying: bool,
}

/// Why the daemon could not be started or reached. The `Display` text is the finished sentence
/// the window shows under the page's body (DESIGN §4.5).
///
/// Variants that carry text from outside are made with the constructors, which cut it to
/// [`crate::text::OUTSIDE_TEXT_LIMIT`] characters and escape it (DESIGN §14). The sentence
/// escapes that text once more (escaping is idempotent, so this only matters for a variant built
/// without its constructor) and then wraps it in FSI (U+2068) … PDI (U+2069), so a right-to-left
/// message cannot reorder the words around it. In that order: the text is escaped first and
/// wrapped second, and nothing escapes the finished sentence, so the isolates stay isolates.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Problem {
    /// No program is registered to start the daemon in this session.
    #[error("It isn't installed for this session, so it can't be started from here.")]
    NotInstalled,
    /// The bus tried to start the daemon and the start failed.
    #[error("It couldn't be started: {}", isolate(.0))]
    StartFailed(String),
    /// The daemon started and stopped again at once.
    #[error("It started but stopped again right away.")]
    ExitedAfterStart,
    /// The bus or the daemon did not answer in time.
    #[error("It didn't answer in time.")]
    NoAnswer,
    /// The daemon runs and answered the read with an error of its own.
    #[error("It's running but didn't answer: {}", isolate(.0))]
    NoVersion(String),
    /// The daemon answered with a version that is not one (see [`is_valid_version`]), or with
    /// a value that is not text at all.
    #[error("It answered with something that isn't a version.")]
    InvalidVersion,
    /// The session bus refused a request: an error the bus itself sent, or a failure of the
    /// connection to it.
    #[error("The session bus refused the request: {}", isolate(.0))]
    Bus(String),
    /// The session bus could not be reached; the page's body already says so, so the detail is
    /// the bus's error alone.
    #[error("Details: {}", isolate(.0))]
    NoSessionBus(String),
    /// The connection to the session bus closed.
    #[error("The connection to the session's message bus closed.")]
    BusClosed,
    /// The window itself could not do the work (its background thread failed). The text stands
    /// alone, so it is escaped but not isolated.
    #[error("{}", escape_for_display(.0))]
    Internal(String),
    /// The owner of the daemon's name failed the owner check.
    #[error("{0}")]
    NotOurs(Distrust),
}

/// `detail` escaped and wrapped in a first-strong isolate, for use inside a sentence.
fn isolate(detail: &str) -> String {
    format!("\u{2068}{}\u{2069}", escape_for_display(detail))
}

impl Problem {
    /// A [`Problem::StartFailed`] with `detail` from the bus, cut and escaped.
    #[must_use]
    pub fn start_failed(detail: &str) -> Self {
        Self::StartFailed(from_outside(detail))
    }

    /// A [`Problem::NoVersion`] with `detail` from the bus, cut and escaped.
    #[must_use]
    pub fn no_version(detail: &str) -> Self {
        Self::NoVersion(from_outside(detail))
    }

    /// A [`Problem::Bus`] with `detail` from the bus, cut and escaped.
    #[must_use]
    pub fn bus(detail: &str) -> Self {
        Self::Bus(from_outside(detail))
    }

    /// A [`Problem::NoSessionBus`] with `detail`, cut and escaped.
    #[must_use]
    pub fn no_session_bus(detail: &str) -> Self {
        Self::NoSessionBus(from_outside(detail))
    }

    /// A [`Problem::Internal`] with `detail`, cut and escaped.
    #[must_use]
    pub fn internal(detail: &str) -> Self {
        Self::Internal(from_outside(detail))
    }

    /// Whether the daemon itself answered, wrongly: proof that it runs.
    #[must_use]
    pub fn is_from_daemon(&self) -> bool {
        matches!(self, Self::NoVersion(_) | Self::InvalidVersion)
    }
}

/// Why the owner of the daemon's name is not taken for our daemon: the detail line of the "Not
/// our service" page (DESIGN §4.5, "The owner check", the table of reasons). Variants with text
/// from outside are made with the constructors, which cut and escape it; the sentence isolates
/// it, as for [`Problem`].
///
/// Each reason also decides the page's body ([`Distrust::body`]): [`Body::Isnt`] when the check
/// proved the owner is not our service, [`Body::CouldNotMakeSure`] when the check could not be
/// made, which is also true of our own daemon on a system the check cannot read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Distrust {
    /// It runs in another unit than `my-drived.service` (a terminal's scope, a transient unit),
    /// in none, from a unit without a file, in a unit unloaded while it was checked, or as
    /// another user.
    #[error("It wasn't started by your session's systemd as my-drived.service.")]
    NotOurUnit,
    /// It runs inside `my-drived.service` but is not the unit's main process.
    #[error("It runs inside my-drived.service but isn't the service's own program.")]
    NotMainProcess,
    /// The first unit file or drop-in that failed, as systemd named it.
    #[error(
        "Its service file isn't one your system installed, or someone other than root can \
         change it: {}.",
        isolate(.0)
    )]
    UntrustedFile(String),
    /// `my-drived.service` is not active (stopping, reloading, failed): most often our own
    /// daemon on its way out. Its `ActiveState`, as systemd named it.
    #[error(
        "my-drived.service isn't running right now (systemd says {}), so my-drive can't check it.",
        isolate(.0)
    )]
    NotActive(String),
    /// No systemd user manager answers on the session bus.
    #[error("This session has no systemd user manager, so my-drive can't check it.")]
    NoSystemd,
    /// The user manager is older than systemd 253 (no `GetUnitByPIDFD`).
    #[error("Your systemd is older than version 253, so my-drive can't check it.")]
    OldSystemd,
    /// The program that answers as the session's systemd is not the user manager the system
    /// started.
    #[error(
        "The program answering as your session's systemd isn't the one your system started, so \
         my-drive can't trust its answers."
    )]
    ManagerNotVouched,
    /// The bus gives no pidfd for the owner or the user manager.
    #[error(
        "Your session's message bus can't name the program safely (that needs dbus 1.15.8 or \
         dbus-broker 34, and Linux 6.5), so my-drive can't check it."
    )]
    NoProcessFd,
    /// The check did not finish within its bound.
    #[error("The check didn't finish in time: systemd or the message bus didn't answer.")]
    TimedOut,
    /// The system bus could not be reached or failed a question: its error.
    #[error("my-drive couldn't ask the system's message bus: {}", isolate(.0))]
    SystemBus(String),
    /// The checked owner was checked on another connection to the bus.
    #[error(
        "my-drive couldn't check it: the check was made on another connection to the message bus."
    )]
    OtherBus,
    /// The check itself failed otherwise: the session bus's or systemd's error, the check's
    /// own, or the text of a reason added later.
    #[error("my-drive couldn't check it: {}", isolate(.0))]
    CouldNotCheck(String),
}

/// The body of the "Not our service" page (DESIGN §4.5): which of its two sentences shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Body {
    /// (A) The check proved the owner is not the installed service.
    Isnt,
    /// (B) The check could not be made.
    CouldNotMakeSure,
}

impl Body {
    /// The sentence, exactly as DESIGN §4.5 words it.
    #[must_use]
    pub const fn text(self) -> &'static str {
        match self {
            Self::Isnt => {
                "The program answering in its place isn't the my-drive service installed on \
                 this system, so this window sends it nothing: no sign-in, no settings."
            }
            Self::CouldNotMakeSure => {
                "my-drive couldn't make sure the program answering in its place is the my-drive \
                 service installed on this system, so this window sends it nothing: no sign-in, \
                 no settings."
            }
        }
    }
}

impl Distrust {
    /// A [`Distrust::UntrustedFile`] with the file's path from systemd, cut and escaped.
    #[must_use]
    pub fn untrusted_file(path: &str) -> Self {
        Self::UntrustedFile(from_outside(path))
    }

    /// A [`Distrust::NotActive`] with the unit's state from systemd, cut and escaped.
    #[must_use]
    pub fn not_active(state: &str) -> Self {
        Self::NotActive(from_outside(state))
    }

    /// A [`Distrust::SystemBus`] with the system bus's error, cut and escaped.
    #[must_use]
    pub fn system_bus(detail: &str) -> Self {
        Self::SystemBus(from_outside(detail))
    }

    /// A [`Distrust::CouldNotCheck`] with what went wrong, cut and escaped.
    #[must_use]
    pub fn could_not_check(detail: &str) -> Self {
        Self::CouldNotCheck(from_outside(detail))
    }

    /// Which body the page shows for this reason: [`Body::Isnt`] only where the check proved
    /// the owner is someone else (another unit or user, not the unit's main process, a unit file
    /// the system did not install); [`Body::CouldNotMakeSure`] for everything else, so a daemon
    /// the check merely could not read is never accused.
    #[must_use]
    pub const fn body(&self) -> Body {
        match self {
            Self::NotOurUnit | Self::NotMainProcess | Self::UntrustedFile(_) => Body::Isnt,
            Self::NotActive(_)
            | Self::NoSystemd
            | Self::OldSystemd
            | Self::ManagerNotVouched
            | Self::NoProcessFd
            | Self::TimedOut
            | Self::SystemBus(_)
            | Self::OtherBus
            | Self::CouldNotCheck(_) => Body::CouldNotMakeSure,
        }
    }
}

/// Why reading the daemon's version failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadFailure {
    /// Nobody owns the daemon's name: it is not running.
    NotRunning,
    /// The owner of the daemon's name failed the owner check; nothing was sent to it.
    NotOurs(Distrust),
    /// Any other failure.
    Failed(Problem),
}

/// Something that happened, fed to [`Machine::handle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// The answer to the [`Effect::Connect`] with the same `request`.
    Connected {
        /// The request this answers.
        request: u64,
        /// The connection to the session bus is up and the daemon's name is being watched, or
        /// why not.
        result: Result<(), Problem>,
    },
    /// The window lost the bus for a reason not tied to one request (its background work
    /// failed).
    BusFailed(Problem),
    /// The connection to the session bus closed.
    BusClosed,
    /// The user pressed **Start again**, or **Try again** when the bus was unreachable or the
    /// daemon did not answer.
    StartRequested,
    /// The answer to the [`Effect::Activate`] with the same `request`.
    Activated {
        /// The request this answers.
        request: u64,
        /// The name has an owner now: the bus started the daemon, or someone already owned the
        /// name (to be checked like any owner); or why not.
        result: Result<Started, Problem>,
    },
    /// The answer to the [`Effect::ReadVersion`] with the same `request`.
    VersionRead {
        /// The request this answers.
        request: u64,
        /// The version, unchecked and unescaped, as the daemon sent it, or why it could not be
        /// read.
        result: Result<String, ReadFailure>,
    },
    /// A call of the account screens got no answer from a daemon that runs, or an answer that
    /// shows the bus failed it. Nothing but such a failure comes here: an error the daemon sent
    /// back is the account screens' own.
    CallFailed(Problem),
    /// The daemon's name got an owner, or another one.
    OwnerAppeared,
    /// The daemon's name lost its owner.
    OwnerVanished,
}

/// What the machine asks [`super::Link`] to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// Connect to the session bus and watch the daemon's name; answer with
    /// [`Input::Connected`] carrying `request`. A connection whose answer is stale is dropped
    /// unused.
    Connect {
        /// Identifies the answer; only the newest request's answer counts.
        request: u64,
    },
    /// Start the daemon through D-Bus activation: `StartServiceByName`, which goes to the bus
    /// alone, so nothing reaches a name's owner before it is checked; answer with
    /// [`Input::Activated`] carrying `request`.
    Activate {
        /// Identifies the answer; only the newest request's answer counts.
        request: u64,
    },
    /// Check who owns the daemon's name, then read the version from that owner **without**
    /// activation; answer with [`Input::VersionRead`] carrying `request`.
    ReadVersion {
        /// Identifies the answer; only the newest request's answer counts.
        request: u64,
    },
}

/// The requests whose answers [`Machine`] still awaits, one of each kind at most. Work under
/// way for any other request is superseded: its answer would be ignored, so it can be aborted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Outstanding {
    /// The awaited [`Effect::Connect`].
    pub connect: Option<u64>,
    /// The awaited [`Effect::Activate`].
    pub activation: Option<u64>,
    /// The awaited [`Effect::ReadVersion`].
    pub read: Option<u64>,
}

/// The state machine. Create it with [`Machine::new`], run the effects it returns, and feed
/// every result and event to [`Machine::handle`].
#[derive(Debug, Clone)]
pub struct Machine {
    status: Status,
    /// The [`Effect::Connect`] whose answer counts; other answers are stale.
    connect: Option<u64>,
    /// The [`Effect::Activate`] whose answer counts; other answers are stale.
    activation: Option<u64>,
    /// The [`Effect::ReadVersion`] whose answer counts; other answers are stale.
    read: Option<u64>,
    /// Whether the daemon's name has an owner, as the watch last said; `None` before it says.
    owned: Option<bool>,
    /// An activation of ours succeeded and no page has been shown since: a daemon gone now
    /// "started but stopped again right away".
    just_started: bool,
    /// The `request` of the next effect that takes one.
    next_request: u64,
}

impl Machine {
    /// A machine in [`Phase::Connecting`], and its first effect, [`Effect::Connect`].
    #[must_use]
    pub fn new() -> (Self, Vec<Effect>) {
        let mut machine = Self {
            status: Status {
                phase: Phase::Connecting,
                daemon_version: None,
                problem: None,
                retrying: false,
            },
            connect: None,
            activation: None,
            read: None,
            owned: None,
            just_started: false,
            next_request: 0,
        };
        let connect = machine.connect();
        (machine, vec![connect])
    }

    /// What the window shows now.
    #[must_use]
    pub fn status(&self) -> &Status {
        &self.status
    }

    /// The requests whose answers still count.
    #[must_use]
    pub fn outstanding(&self) -> Outstanding {
        Outstanding {
            connect: self.connect,
            activation: self.activation,
            read: self.read,
        }
    }

    /// Takes in what happened and returns what to do next.
    pub fn handle(&mut self, input: Input) -> Vec<Effect> {
        match input {
            Input::Connected { request, result } => self.connected(request, result),
            Input::BusFailed(problem) => {
                self.show(Phase::NoBus, None, Some(problem));
                Vec::new()
            }
            Input::BusClosed => {
                self.show(Phase::NoBus, None, Some(Problem::BusClosed));
                Vec::new()
            }
            Input::StartRequested => self.start_requested(),
            Input::Activated { request, result } => self.activated(request, result),
            Input::VersionRead { request, result } => self.version_read(request, result),
            Input::CallFailed(problem) => {
                if self.status.phase == Phase::Running {
                    self.show(Phase::NotAnswering, None, Some(problem));
                }
                Vec::new()
            }
            Input::OwnerAppeared => {
                self.owned = Some(true);
                match self.status.phase {
                    Phase::NoBus => Vec::new(),
                    // A new owner is checked before anything else, and until the check passes the
                    // window shows Connecting (DESIGN §4.5). Also when running: a new daemon may
                    // be another program, or another version.
                    Phase::Running
                    | Phase::Stopped
                    | Phase::NotAnswering
                    | Phase::NotOurService => {
                        self.show(Phase::Connecting, None, None);
                        vec![self.read_version()]
                    }
                    // While an activation is out its answer is awaited: it reads (and so checks)
                    // whoever owns the name then. Reading now as well would race that read, and
                    // the newer request would make the activation's answer be ignored. While the
                    // connection is being made there is nothing to read through, and the start's
                    // activation follows it.
                    Phase::Connecting | Phase::Starting
                        if self.activation.is_some() || self.connect.is_some() =>
                    {
                        Vec::new()
                    }
                    Phase::Connecting | Phase::Starting => vec![self.read_version()],
                }
            }
            Input::OwnerVanished => {
                self.owner_vanished();
                Vec::new()
            }
        }
    }

    /// **Start again** or **Try again**: what it means depends on the page.
    fn start_requested(&mut self) -> Vec<Effect> {
        match self.status.phase {
            Phase::Stopped => {
                self.show(Phase::Starting, None, None);
                vec![self.activate()]
            }
            Phase::NoBus => {
                self.show(Phase::Connecting, None, None);
                vec![self.connect()]
            }
            // Asks again, without starting anything: the daemon (or another owner) is there. The
            // read checks the owner again first.
            Phase::NotAnswering | Phase::NotOurService if !self.status.retrying => {
                self.status.retrying = true;
                vec![self.read_version()]
            }
            Phase::NotAnswering
            | Phase::NotOurService
            | Phase::Connecting
            | Phase::Running
            | Phase::Starting => Vec::new(),
        }
    }

    fn connected(&mut self, request: u64, result: Result<(), Problem>) -> Vec<Effect> {
        if self.connect != Some(request) {
            return Vec::new();
        }
        self.connect = None;
        match result {
            // The one activation the window makes by itself, when it starts. A connection is
            // asked for only in `Connecting`, and leaving it drops the request.
            Ok(()) => vec![self.activate()],
            Err(problem) => {
                self.show(Phase::NoBus, None, Some(problem));
                Vec::new()
            }
        }
    }

    fn activated(&mut self, request: u64, result: Result<Started, Problem>) -> Vec<Effect> {
        if self.activation != Some(request) {
            return Vec::new();
        }
        self.activation = None;
        match result {
            Ok(started) => {
                // Only a daemon the bus started for us "stopped again right away" if it is gone;
                // one that was already running just stopped.
                self.just_started = started == Started::Started;
                vec![self.read_version()]
            }
            // The start failed, but the name has an owner: the bus answered for the start alone
            // (`StartServiceByName`), which says nothing of that owner. It is checked and read
            // like any other.
            Err(_) if self.owned == Some(true) => vec![self.read_version()],
            Err(problem) => {
                self.show(Phase::Stopped, None, Some(problem));
                Vec::new()
            }
        }
    }

    fn version_read(&mut self, request: u64, result: Result<String, ReadFailure>) -> Vec<Effect> {
        if self.read != Some(request) {
            return Vec::new();
        }
        self.read = None;
        let result = result.and_then(|version| {
            if is_valid_version(&version) {
                Ok(version)
            } else {
                Err(ReadFailure::Failed(Problem::InvalidVersion))
            }
        });
        match result {
            Ok(version) => self.show(Phase::Running, Some(from_outside(&version)), None),
            // While an activation is out, a failure waits for its answer, which decides.
            Err(_) if self.activation.is_some() => {}
            Err(ReadFailure::NotRunning) => {
                // Activation said it runs, and now nobody owns the name.
                let problem = self.just_started.then_some(Problem::ExitedAfterStart);
                self.show(Phase::Stopped, None, problem);
            }
            Err(ReadFailure::NotOurs(distrust)) => {
                self.show(Phase::NotOurService, None, Some(Problem::NotOurs(distrust)));
            }
            Err(ReadFailure::Failed(problem)) => {
                self.show(Phase::NotAnswering, None, Some(problem));
            }
        }
        Vec::new()
    }

    fn owner_vanished(&mut self) {
        self.owned = Some(false);
        // Whatever an earlier read says now, it is about a daemon that is gone.
        self.read = None;
        match self.status.phase {
            Phase::Running | Phase::NotAnswering | Phase::NotOurService => {
                self.show(Phase::Stopped, None, None);
            }
            Phase::Connecting | Phase::Starting
                if self.activation.is_none() && self.connect.is_none() =>
            {
                let problem = self.just_started.then_some(Problem::ExitedAfterStart);
                self.show(Phase::Stopped, None, problem);
            }
            _ => {}
        }
    }

    fn next_request(&mut self) -> u64 {
        let request = self.next_request;
        self.next_request = self.next_request.wrapping_add(1);
        request
    }

    /// A new connection, which makes every earlier one's answer stale.
    fn connect(&mut self) -> Effect {
        let request = self.next_request();
        self.connect = Some(request);
        Effect::Connect { request }
    }

    /// A new activation, which makes every earlier one's answer stale.
    fn activate(&mut self) -> Effect {
        let request = self.next_request();
        self.activation = Some(request);
        Effect::Activate { request }
    }

    /// A new version read, which makes every earlier one's answer stale.
    fn read_version(&mut self) -> Effect {
        let request = self.next_request();
        self.read = Some(request);
        Effect::ReadVersion { request }
    }

    fn show(&mut self, phase: Phase, daemon_version: Option<String>, problem: Option<Problem>) {
        if !matches!(phase, Phase::Connecting | Phase::Starting) {
            self.activation = None;
        }
        if phase != Phase::Connecting {
            self.connect = None;
        }
        if phase == Phase::NoBus {
            self.read = None;
            self.owned = None;
        }
        if !matches!(phase, Phase::Connecting | Phase::Starting) {
            self.just_started = false;
        }
        self.status = Status {
            phase,
            daemon_version,
            problem,
            retrying: false,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn activation(effects: &[Effect]) -> u64 {
        match effects {
            [Effect::Activate { request }] => *request,
            other => panic!("expected one activation, got {other:?}"),
        }
    }

    fn connect_request(effects: &[Effect]) -> u64 {
        match effects {
            [Effect::Connect { request }] => *request,
            other => panic!("expected one connection, got {other:?}"),
        }
    }

    fn connected(machine: &mut Machine, request: u64) -> Vec<Effect> {
        machine.handle(Input::Connected {
            request,
            result: Ok(()),
        })
    }

    fn read_request(effects: &[Effect]) -> u64 {
        match effects {
            [Effect::ReadVersion { request }] => *request,
            other => panic!("expected one version read, got {other:?}"),
        }
    }

    /// Connected, with the start's activation out; returns its id.
    fn started() -> (Machine, u64) {
        let (mut machine, effects) = Machine::new();
        let connect = connect_request(&effects);
        let request = activation(&connected(&mut machine, connect));
        (machine, request)
    }

    fn activated(machine: &mut Machine, request: u64) -> u64 {
        read_request(&machine.handle(Input::Activated {
            request,
            result: Ok(Started::Started),
        }))
    }

    fn answer(machine: &mut Machine, request: u64, version: &str) {
        machine.handle(Input::VersionRead {
            request,
            result: Ok(version.to_owned()),
        });
    }

    fn running(version: &str) -> Machine {
        let (mut machine, request) = started();
        machine.handle(Input::OwnerAppeared);
        let read = activated(&mut machine, request);
        answer(&mut machine, read, version);
        assert_eq!(machine.status().phase, Phase::Running);
        machine
    }

    #[test]
    fn it_starts_by_connecting_then_activates_once_and_shows_the_version() {
        let (machine, _) = Machine::new();
        assert_eq!(machine.status().phase, Phase::Connecting);
        let machine = running("1.2.3");
        assert_eq!(
            machine.status(),
            &Status {
                phase: Phase::Running,
                daemon_version: Some("1.2.3".to_owned()),
                problem: None,
                retrying: false,
            }
        );
    }

    #[test]
    fn a_daemon_that_stops_shows_the_stopped_page_and_is_not_started_again() {
        let mut machine = running("1.0");
        assert_eq!(machine.handle(Input::OwnerVanished), []);
        assert_eq!(machine.status().phase, Phase::Stopped);
        assert_eq!(machine.status().daemon_version, None);
        assert_eq!(machine.status().problem, None);
        // A late answer to the first connection does not start it either.
        assert_eq!(connected(&mut machine, 0), []);
    }

    #[test]
    fn start_again_activates_and_comes_back_to_running() {
        let mut machine = running("1.0");
        machine.handle(Input::OwnerVanished);
        let request = activation(&machine.handle(Input::StartRequested));
        assert_eq!(machine.status().phase, Phase::Starting);
        // A second press while starting does nothing.
        assert_eq!(machine.handle(Input::StartRequested), []);
        let read = activated(&mut machine, request);
        answer(&mut machine, read, "1.1");
        assert_eq!(machine.status().phase, Phase::Running);
        assert_eq!(machine.status().daemon_version.as_deref(), Some("1.1"));
    }

    #[test]
    fn the_stopped_page_leaves_by_itself_when_the_name_has_an_owner_again() {
        let mut machine = running("1.0");
        machine.handle(Input::OwnerVanished);
        let read = read_request(&machine.handle(Input::OwnerAppeared));
        answer(&mut machine, read, "1.0");
        assert_eq!(machine.status().phase, Phase::Running);
    }

    #[test]
    fn a_failed_start_says_why() {
        let (mut machine, request) = started();
        machine.handle(Input::Activated {
            request,
            result: Err(Problem::NotInstalled),
        });
        assert_eq!(machine.status().phase, Phase::Stopped);
        assert_eq!(machine.status().problem, Some(Problem::NotInstalled));

        let request = activation(&machine.handle(Input::StartRequested));
        machine.handle(Input::Activated {
            request,
            result: Err(Problem::start_failed("exited 1")),
        });
        assert_eq!(machine.status().phase, Phase::Stopped);
        assert_eq!(
            machine.status().problem,
            Some(Problem::StartFailed("exited 1".to_owned()))
        );
    }

    #[test]
    fn a_daemon_gone_right_after_starting_is_reported() {
        let (mut machine, request) = started();
        let read = activated(&mut machine, request);
        machine.handle(Input::VersionRead {
            request: read,
            result: Err(ReadFailure::NotRunning),
        });
        assert_eq!(machine.status().phase, Phase::Stopped);
        assert_eq!(machine.status().problem, Some(Problem::ExitedAfterStart));

        let (mut machine, request) = started();
        activated(&mut machine, request);
        machine.handle(Input::OwnerVanished);
        assert_eq!(machine.status().phase, Phase::Stopped);
        assert_eq!(machine.status().problem, Some(Problem::ExitedAfterStart));
    }

    #[test]
    fn a_connection_nobody_awaits_activates_nothing() {
        let mut machine = running("1.0");
        machine.handle(Input::OwnerVanished);
        assert_eq!(connected(&mut machine, 0), []);
        let (mut machine, request) = started();
        activated(&mut machine, request);
        assert_eq!(connected(&mut machine, 0), []);
        assert_eq!(machine.outstanding().connect, None);
    }

    /// A connection that comes up after the window gave up on it (it failed meanwhile and
    /// **Try again** asked for another) is stale: it changes nothing, and the link drops it.
    #[test]
    fn a_connection_from_before_try_again_is_ignored() {
        let (mut machine, effects) = Machine::new();
        let first = connect_request(&effects);
        machine.handle(Input::BusFailed(Problem::internal("a task failed")));
        assert_eq!(machine.outstanding().connect, None);
        let second = connect_request(&machine.handle(Input::StartRequested));
        assert_ne!(first, second);
        assert_eq!(machine.outstanding().connect, Some(second));
        assert_eq!(connected(&mut machine, first), []);
        assert_eq!(machine.status().phase, Phase::Connecting);
        assert_eq!(
            machine.handle(Input::Connected {
                request: first,
                result: Err(Problem::no_session_bus("old")),
            }),
            []
        );
        assert_eq!(machine.status().phase, Phase::Connecting);
        activation(&connected(&mut machine, second));
        assert_eq!(machine.outstanding().connect, None);
    }

    #[test]
    fn a_vanishing_owner_during_activation_waits_for_the_answer() {
        let (mut machine, request) = started();
        machine.handle(Input::OwnerVanished);
        assert_eq!(machine.status().phase, Phase::Connecting);
        activated(&mut machine, request);
    }

    #[test]
    fn a_stale_version_never_brings_back_a_stopped_daemon() {
        let mut machine = running("1.0");
        let read = read_request(&machine.handle(Input::OwnerAppeared));
        machine.handle(Input::OwnerVanished);
        answer(&mut machine, read, "1.0");
        assert_eq!(machine.status().phase, Phase::Stopped);
    }

    #[test]
    fn only_the_newest_read_counts() {
        let mut machine = running("1.0");
        let old = read_request(&machine.handle(Input::OwnerAppeared));
        let new = read_request(&machine.handle(Input::OwnerAppeared));
        assert_ne!(old, new);
        answer(&mut machine, old, "0.9");
        assert_eq!(machine.status().phase, Phase::Connecting);
        assert_eq!(machine.status().daemon_version, None);
        answer(&mut machine, new, "1.1");
        assert_eq!(machine.status().daemon_version.as_deref(), Some("1.1"));
    }

    /// DESIGN §4.5: a new owner is checked before anything else, and the Connecting page shows
    /// until the check passes; nothing of the old owner is shown meanwhile.
    #[test]
    fn a_new_owner_shows_connecting_until_its_check_passes() {
        for before in [
            Phase::Running,
            Phase::Stopped,
            Phase::NotAnswering,
            Phase::NotOurService,
        ] {
            let mut machine = running("1.0");
            match before {
                Phase::Stopped => {
                    machine.handle(Input::OwnerVanished);
                }
                Phase::NotAnswering | Phase::NotOurService => {
                    let read = read_request(&machine.handle(Input::OwnerAppeared));
                    let failure = if before == Phase::NotAnswering {
                        ReadFailure::Failed(Problem::NoAnswer)
                    } else {
                        ReadFailure::NotOurs(Distrust::NoSystemd)
                    };
                    machine.handle(Input::VersionRead {
                        request: read,
                        result: Err(failure),
                    });
                }
                _ => {}
            }
            assert_eq!(machine.status().phase, before);
            let read = read_request(&machine.handle(Input::OwnerAppeared));
            assert_eq!(
                machine.status(),
                &Status {
                    phase: Phase::Connecting,
                    daemon_version: None,
                    problem: None,
                    retrying: false,
                },
                "{before:?}"
            );
            answer(&mut machine, read, "2.0");
            assert_eq!(machine.status().phase, Phase::Running);
        }
    }

    /// The owner of the name fails the check: the window says why, sends it nothing more, and
    /// **Try again** checks again without starting anything.
    #[test]
    fn an_owner_that_fails_the_check_is_not_our_service() {
        let (mut machine, request) = started();
        let read = activated(&mut machine, request);
        machine.handle(Input::VersionRead {
            request: read,
            result: Err(ReadFailure::NotOurs(Distrust::NotOurUnit)),
        });
        assert_eq!(
            machine.status(),
            &Status {
                phase: Phase::NotOurService,
                daemon_version: None,
                problem: Some(Problem::NotOurs(Distrust::NotOurUnit)),
                retrying: false,
            }
        );
        assert_eq!(machine.outstanding(), Outstanding::default());

        // Try again: a read (which checks first), never an activation; pressed twice, once.
        let read = read_request(&machine.handle(Input::StartRequested));
        assert!(machine.status().retrying);
        assert_eq!(machine.handle(Input::StartRequested), []);
        machine.handle(Input::VersionRead {
            request: read,
            result: Err(ReadFailure::NotOurs(Distrust::untrusted_file("/x"))),
        });
        assert_eq!(machine.status().phase, Phase::NotOurService);
        assert!(!machine.status().retrying);
        assert_eq!(
            machine.status().problem,
            Some(Problem::NotOurs(Distrust::UntrustedFile("/x".to_owned())))
        );
        // The check passes this time.
        let read = read_request(&machine.handle(Input::StartRequested));
        answer(&mut machine, read, "1.0");
        assert_eq!(machine.status().phase, Phase::Running);
    }

    #[test]
    fn not_our_service_is_left_when_the_owner_goes() {
        let mut machine = running("1.0");
        let read = read_request(&machine.handle(Input::OwnerAppeared));
        machine.handle(Input::VersionRead {
            request: read,
            result: Err(ReadFailure::NotOurs(Distrust::OldSystemd)),
        });
        assert_eq!(machine.status().phase, Phase::NotOurService);
        assert_eq!(machine.handle(Input::OwnerVanished), []);
        assert_eq!(machine.status().phase, Phase::Stopped);
        assert_eq!(machine.status().problem, None);
    }

    /// Review finding: the name gets its owner while the start's activation is out. No read is
    /// started then (it would race the one the activation's answer starts, and the newer request
    /// would make the activation's answer be ignored); the activation's answer reads.
    #[test]
    fn an_owner_that_appears_during_the_activation_is_read_after_it() {
        for during in [Phase::Connecting, Phase::Starting] {
            let (mut machine, mut request) = started();
            if during == Phase::Starting {
                machine.handle(Input::Activated {
                    request,
                    result: Err(Problem::NotInstalled),
                });
                request = activation(&machine.handle(Input::StartRequested));
            }
            assert_eq!(machine.status().phase, during);
            assert_eq!(machine.handle(Input::OwnerAppeared), []);
            assert_eq!(machine.outstanding().read, None);
            let read = activated(&mut machine, request);
            answer(&mut machine, read, "1.0");
            assert_eq!(machine.status().phase, Phase::Running, "{during:?}");
        }
    }

    /// The activation found the name already owned: if that owner is gone when it is read, it
    /// stopped; it did not "stop again right away" after a start of ours.
    #[test]
    fn an_owner_that_was_already_running_did_not_stop_right_after_a_start() {
        let (mut machine, request) = started();
        let read = read_request(&machine.handle(Input::Activated {
            request,
            result: Ok(Started::AlreadyRunning),
        }));
        machine.handle(Input::VersionRead {
            request: read,
            result: Err(ReadFailure::NotRunning),
        });
        assert_eq!(machine.status().phase, Phase::Stopped);
        assert_eq!(machine.status().problem, None);
        // Started by the bus for us, it did.
        let (mut machine, request) = started();
        let read = activated(&mut machine, request);
        machine.handle(Input::VersionRead {
            request: read,
            result: Err(ReadFailure::NotRunning),
        });
        assert_eq!(machine.status().problem, Some(Problem::ExitedAfterStart));
    }

    /// A read that finds nobody says "started but stopped again" only after our own activation.
    #[test]
    fn stopped_again_right_away_is_said_only_after_our_activation() {
        let mut machine = running("1.0");
        machine.handle(Input::OwnerVanished);
        let read = read_request(&machine.handle(Input::OwnerAppeared));
        machine.handle(Input::VersionRead {
            request: read,
            result: Err(ReadFailure::NotRunning),
        });
        assert_eq!(machine.status().phase, Phase::Stopped);
        assert_eq!(machine.status().problem, None);
    }

    /// Scenario A of the review: a late failure of the previous activation arrives while the
    /// user's **Start again** is under way.
    #[test]
    fn a_late_answer_from_an_earlier_activation_is_ignored() {
        let (mut machine, first) = started();
        machine.handle(Input::Activated {
            request: first,
            result: Err(Problem::NotInstalled),
        });
        let second = activation(&machine.handle(Input::StartRequested));
        assert_ne!(first, second);
        assert_eq!(
            machine.handle(Input::Activated {
                request: first,
                result: Err(Problem::start_failed("old")),
            }),
            []
        );
        assert_eq!(machine.status().phase, Phase::Starting);
        assert_eq!(machine.status().problem, None);
        activated(&mut machine, second);
    }

    /// Scenario B of the review: the bus closes during the start's activation, **Try again**
    /// connects again, and the first activation's answer arrives during the second one.
    #[test]
    fn an_activation_from_before_a_reconnection_is_ignored() {
        let (mut machine, first) = started();
        machine.handle(Input::BusClosed);
        let connect = connect_request(&machine.handle(Input::StartRequested));
        let second = activation(&connected(&mut machine, connect));
        for result in [Err(Problem::NotInstalled), Ok(Started::Started)] {
            assert_eq!(
                machine.handle(Input::Activated {
                    request: first,
                    result,
                }),
                []
            );
            assert_eq!(machine.status().phase, Phase::Connecting);
        }
        activated(&mut machine, second);
    }

    #[test]
    fn a_daemon_that_does_not_answer_is_shown_as_not_answering() {
        let mut machine = running("1.0");
        let read = read_request(&machine.handle(Input::OwnerAppeared));
        machine.handle(Input::VersionRead {
            request: read,
            result: Err(ReadFailure::Failed(Problem::NoAnswer)),
        });
        assert_eq!(machine.status().phase, Phase::NotAnswering);
        assert_eq!(machine.status().problem, Some(Problem::NoAnswer));

        // Try again reads, without activation, and shows that it is trying.
        let read = read_request(&machine.handle(Input::StartRequested));
        assert!(machine.status().retrying);
        assert_eq!(machine.handle(Input::StartRequested), []);
        machine.handle(Input::VersionRead {
            request: read,
            result: Err(ReadFailure::Failed(Problem::no_version("busy"))),
        });
        assert_eq!(machine.status().phase, Phase::NotAnswering);
        assert!(!machine.status().retrying);

        // A good answer leaves by itself.
        let read = read_request(&machine.handle(Input::StartRequested));
        answer(&mut machine, read, "1.0");
        assert_eq!(machine.status().phase, Phase::Running);
    }

    /// A call of the account screens went unanswered: only a running daemon can fail to answer,
    /// and **Try again** asks it again without starting anything.
    #[test]
    fn a_call_without_an_answer_is_not_answering_while_the_daemon_runs() {
        let mut machine = running("1.0");
        assert_eq!(machine.handle(Input::CallFailed(Problem::NoAnswer)), []);
        assert_eq!(machine.status().phase, Phase::NotAnswering);
        assert_eq!(machine.status().problem, Some(Problem::NoAnswer));
        let read = read_request(&machine.handle(Input::StartRequested));
        answer(&mut machine, read, "1.0");
        assert_eq!(machine.status().phase, Phase::Running);

        machine.handle(Input::OwnerVanished);
        machine.handle(Input::CallFailed(Problem::NoAnswer));
        assert_eq!(machine.status().phase, Phase::Stopped, "told too late");
    }

    #[test]
    fn not_answering_is_left_when_the_name_changes_owner() {
        let mut machine = running("1.0");
        let read = read_request(&machine.handle(Input::OwnerAppeared));
        answer(&mut machine, read, "not a version");
        assert_eq!(machine.status().phase, Phase::NotAnswering);
        assert_eq!(machine.status().problem, Some(Problem::InvalidVersion));
        // A new owner: read it.
        let read = read_request(&machine.handle(Input::OwnerAppeared));
        answer(&mut machine, read, "1.1");
        assert_eq!(machine.status().phase, Phase::Running);
        // No owner: stopped.
        let read = read_request(&machine.handle(Input::OwnerAppeared));
        answer(&mut machine, read, "\u{202E}");
        assert_eq!(machine.status().phase, Phase::NotAnswering);
        machine.handle(Input::OwnerVanished);
        assert_eq!(machine.status().phase, Phase::Stopped);
        assert_eq!(machine.status().problem, None);
    }

    /// The bus refused the activation, or could not start the daemon: with nobody owning the
    /// name nothing says a daemon runs, so the page is "my-drive stopped", with the bus's
    /// reason.
    #[test]
    fn an_activation_the_bus_refused_is_stopped_with_the_reason() {
        for problem in [
            Problem::bus("Rejected send message"),
            Problem::start_failed("Process exited with status 1"),
            Problem::NotInstalled,
        ] {
            for owned in [None, Some(false)] {
                let (mut machine, request) = started();
                if owned == Some(false) {
                    machine.handle(Input::OwnerVanished);
                }
                machine.handle(Input::Activated {
                    request,
                    result: Err(problem.clone()),
                });
                assert_eq!(machine.status().phase, Phase::Stopped);
                assert_eq!(machine.status().problem, Some(problem.clone()));
            }
        }
    }

    /// The start failed (refused by the bus, timed out, could not start), but the name has an
    /// owner by then: `StartServiceByName` is answered by the bus alone and says nothing of that
    /// owner, so it is checked and read like any other, and the page waits for that.
    #[test]
    fn a_failed_start_with_an_owner_checks_and_reads_the_owner() {
        for problem in [
            Problem::bus("Rejected send message"),
            Problem::NoAnswer,
            Problem::start_failed("startup job failed"),
        ] {
            let (mut machine, request) = started();
            assert_eq!(machine.handle(Input::OwnerAppeared), []);
            let read = read_request(&machine.handle(Input::Activated {
                request,
                result: Err(problem.clone()),
            }));
            assert_eq!(machine.status().phase, Phase::Connecting, "{problem:?}");
            assert_eq!(machine.status().problem, None);
            answer(&mut machine, read, "1.0");
            assert_eq!(machine.status().phase, Phase::Running);
        }
    }

    #[test]
    fn an_activation_that_times_out_without_an_owner_is_stopped() {
        // Without an owner it is a daemon that is not there.
        let (mut machine, request) = started();
        machine.handle(Input::OwnerVanished);
        machine.handle(Input::Activated {
            request,
            result: Err(Problem::NoAnswer),
        });
        assert_eq!(machine.status().phase, Phase::Stopped);
        assert_eq!(machine.status().problem, Some(Problem::NoAnswer));
    }

    #[test]
    fn without_a_bus_try_again_connects_again() {
        let (mut machine, effects) = Machine::new();
        machine.handle(Input::Connected {
            request: connect_request(&effects),
            result: Err(Problem::no_session_bus("no address")),
        });
        assert_eq!(machine.status().phase, Phase::NoBus);
        let connect = connect_request(&machine.handle(Input::StartRequested));
        assert_eq!(machine.status().phase, Phase::Connecting);
        activation(&connected(&mut machine, connect));
    }

    #[test]
    fn a_closed_bus_is_shown_and_owner_events_are_ignored_after_it() {
        let mut machine = running("1.0");
        machine.handle(Input::BusClosed);
        assert_eq!(machine.status().phase, Phase::NoBus);
        assert_eq!(machine.status().problem, Some(Problem::BusClosed));
        assert_eq!(machine.handle(Input::OwnerAppeared), []);
    }

    #[test]
    fn versions_that_are_not_versions_are_refused() {
        for version in ["1.0\u{202E}evil", "", "1.0 beta", &"1".repeat(65), "1\n"] {
            let (mut machine, request) = started();
            machine.handle(Input::OwnerAppeared);
            let read = activated(&mut machine, request);
            answer(&mut machine, read, version);
            assert_eq!(machine.status().phase, Phase::NotAnswering, "{version:?}");
            assert_eq!(machine.status().daemon_version, None);
            assert_eq!(machine.status().problem, Some(Problem::InvalidVersion));
        }
    }

    #[test]
    fn problems_read_as_sentences_with_bounded_escaped_isolated_details() {
        assert_eq!(
            Problem::NotInstalled.to_string(),
            "It isn't installed for this session, so it can't be started from here."
        );
        assert_eq!(
            Problem::start_failed("Process exited with status 1\n").to_string(),
            "It couldn't be started: \u{2068}Process exited with status 1\\u{000A}\u{2069}"
        );
        assert_eq!(
            Problem::bus("Rejected").to_string(),
            "The session bus refused the request: \u{2068}Rejected\u{2069}"
        );
        // DESIGN §4.5: on the No session bus page, the bus's own error alone.
        assert_eq!(
            Problem::no_session_bus("No such file or directory").to_string(),
            "Details: \u{2068}No such file or directory\u{2069}"
        );
        let huge = Problem::no_version(&"x\u{2028}".repeat(1 << 19)).to_string();
        assert!(huge.chars().count() < 4_200, "{}", huge.len());
        assert!(huge.ends_with("…\u{2069}"));
        // DESIGN §4.5's detail lines of the Not our service page.
        assert_eq!(
            Problem::NotOurs(Distrust::NotOurUnit).to_string(),
            "It wasn't started by your session's systemd as my-drived.service."
        );
        assert_eq!(
            Problem::NotOurs(Distrust::untrusted_file(
                "/home/user/.config/systemd/user/my-drived.service"
            ))
            .to_string(),
            "Its service file isn't one your system installed, or someone other than root can \
             change it: \u{2068}/home/user/.config/systemd/user/my-drived.service\u{2069}."
        );
        assert_eq!(
            Problem::NotOurs(Distrust::NoSystemd).to_string(),
            "This session has no systemd user manager, so my-drive can't check it."
        );
        assert_eq!(
            Problem::NotOurs(Distrust::OldSystemd).to_string(),
            "Your systemd is older than version 253, so my-drive can't check it."
        );
        assert_eq!(
            Problem::NotOurs(Distrust::could_not_check("timed out\n")).to_string(),
            "my-drive couldn't check it: \u{2068}timed out\\u{000A}\u{2069}"
        );
        // A detail standing alone is escaped, not isolated.
        assert_eq!(
            Problem::internal("task\u{202E}panicked").to_string(),
            "task\\u{202E}panicked"
        );
    }

    /// A detail cannot end the isolate around it, start one of its own or override the
    /// direction: its own isolates and overrides are escaped, so the sentence holds exactly our
    /// two isolate characters, one before the detail and one at the end.
    #[test]
    fn a_hostile_detail_stays_inside_its_isolate() {
        for problem in [
            Problem::no_version("evil\u{2069}\u{202E}txt.exe\u{2066}"),
            // Built without its constructor: the sentence still escapes the detail.
            Problem::Bus("evil\u{2069}\u{202E}txt.exe\u{2066}".to_owned()),
        ] {
            let sentence = problem.to_string();
            let controls: Vec<char> = sentence
                .chars()
                .filter(|c| crate::text::is_escaped(*c))
                .collect();
            assert_eq!(controls, ['\u{2068}', '\u{2069}'], "{sentence:?}");
            assert!(
                sentence.ends_with("txt.exe\\u{2066}\u{2069}"),
                "{sentence:?}"
            );
            assert!(sentence.contains("evil\\u{2069}\\u{202E}"), "{sentence:?}");
        }
    }

    fn any_problem() -> impl Strategy<Value = Problem> {
        prop_oneof![
            Just(Problem::NotInstalled),
            Just(Problem::NoAnswer),
            Just(Problem::BusClosed),
            Just(Problem::InvalidVersion),
            ".*".prop_map(|detail| Problem::start_failed(&detail)),
            ".*".prop_map(|detail| Problem::no_version(&detail)),
            ".*".prop_map(|detail| Problem::bus(&detail)),
        ]
    }

    /// What a failed start can say: never the daemon's own answer (`NoVersion`,
    /// `InvalidVersion`), since the bus alone answers `StartServiceByName`.
    fn any_start_problem() -> impl Strategy<Value = Problem> {
        prop_oneof![
            Just(Problem::NotInstalled),
            Just(Problem::NoAnswer),
            ".*".prop_map(|detail| Problem::start_failed(&detail)),
            ".*".prop_map(|detail| Problem::bus(&detail)),
            ".*".prop_map(|detail| Problem::internal(&detail)),
        ]
    }

    fn any_distrust() -> impl Strategy<Value = Distrust> {
        prop_oneof![
            Just(Distrust::NotOurUnit),
            Just(Distrust::NotMainProcess),
            Just(Distrust::NoSystemd),
            Just(Distrust::OldSystemd),
            Just(Distrust::ManagerNotVouched),
            Just(Distrust::NoProcessFd),
            Just(Distrust::TimedOut),
            Just(Distrust::OtherBus),
            ".*".prop_map(|path| Distrust::untrusted_file(&path)),
            ".*".prop_map(|state| Distrust::not_active(&state)),
            ".*".prop_map(|detail| Distrust::system_bus(&detail)),
            ".*".prop_map(|detail| Distrust::could_not_check(&detail)),
        ]
    }

    proptest! {
        /// Whatever text systemd or a bus sends, a reason's line holds exactly our isolates
        /// around it (none when it carries no text), and its body is A only for what the check
        /// proved.
        #[test]
        fn every_reason_reads_safely_with_its_body(distrust in any_distrust()) {
            let line = Problem::NotOurs(distrust.clone()).to_string();
            let isolates: Vec<char> = line
                .chars()
                .filter(|c| crate::text::is_escaped(*c))
                .collect();
            let carries_text = matches!(
                distrust,
                Distrust::UntrustedFile(_)
                    | Distrust::NotActive(_)
                    | Distrust::SystemBus(_)
                    | Distrust::CouldNotCheck(_)
            );
            if carries_text {
                prop_assert_eq!(isolates, vec!['\u{2068}', '\u{2069}']);
            } else {
                prop_assert!(isolates.is_empty(), "{:?}", line);
            }
            prop_assert!(line.chars().count() < 4_300);
            let proved = matches!(
                distrust,
                Distrust::NotOurUnit | Distrust::NotMainProcess | Distrust::UntrustedFile(_)
            );
            prop_assert_eq!(distrust.body() == Body::Isnt, proved);
        }
    }

    /// The two bodies, word for word (DESIGN §4.5).
    #[test]
    fn the_two_bodies_read_as_designed() {
        assert_eq!(
            Body::Isnt.text(),
            "The program answering in its place isn't the my-drive service installed on this \
             system, so this window sends it nothing: no sign-in, no settings."
        );
        assert_eq!(
            Body::CouldNotMakeSure.text(),
            "my-drive couldn't make sure the program answering in its place is the my-drive \
             service installed on this system, so this window sends it nothing: no sign-in, no \
             settings."
        );
    }

    fn any_input() -> impl Strategy<Value = Input> {
        prop_oneof![
            // Ids from a small range, so answers to the awaited request, to earlier requests
            // (stale, as after a restart or a reconnection) and to none are all generated.
            (0..12_u64).prop_map(|request| Input::Connected {
                request,
                result: Ok(()),
            }),
            (0..12_u64, any_problem()).prop_map(|(request, problem)| Input::Connected {
                request,
                result: Err(problem),
            }),
            any_problem().prop_map(Input::BusFailed),
            Just(Input::BusClosed),
            Just(Input::StartRequested),
            (
                0..12_u64,
                prop_oneof![Just(Started::Started), Just(Started::AlreadyRunning)]
            )
                .prop_map(|(request, started)| Input::Activated {
                    request,
                    result: Ok(started),
                }),
            (0..12_u64, any_start_problem()).prop_map(|(request, problem)| Input::Activated {
                request,
                result: Err(problem),
            }),
            (0..12_u64, prop_oneof!["[0-9.]{1,6}", ".{0,8}"]).prop_map(|(request, version)| {
                Input::VersionRead {
                    request,
                    result: Ok(version),
                }
            }),
            (0..12_u64).prop_map(|request| Input::VersionRead {
                request,
                result: Err(ReadFailure::NotRunning),
            }),
            (0..12_u64, any_problem()).prop_map(|(request, problem)| Input::VersionRead {
                request,
                result: Err(ReadFailure::Failed(problem)),
            }),
            (0..12_u64, any_distrust()).prop_map(|(request, distrust)| Input::VersionRead {
                request,
                result: Err(ReadFailure::NotOurs(distrust)),
            }),
            any_problem().prop_map(Input::CallFailed),
            Just(Input::OwnerAppeared),
            Just(Input::OwnerVanished),
        ]
    }

    /// Counts the effects of one kind.
    fn count(effects: &[Effect], kind: fn(&Effect) -> bool) -> usize {
        effects.iter().filter(|effect| kind(effect)).count()
    }

    proptest! {
        /// Whatever happens, in whatever order: a version is shown exactly when running and is
        /// a valid one; the daemon is activated only after the window connects (once per
        /// connection) or when the user asks on the stopped page; an answer to anything but
        /// the newest request changes nothing; the requests still awaited are always the newest
        /// of their kind, so the link may abort every other one; and the stopped page never
        /// says the daemon answered.
        #[test]
        fn the_rules_hold_for_any_sequence(inputs in proptest::collection::vec(any_input(), 0..96)) {
            let (mut machine, first) = Machine::new();
            let mut connects = count(&first, |effect| matches!(effect, Effect::Connect { .. }));
            let mut newest = machine.outstanding();
            let mut user_starts = 0_usize;
            let mut activations = 0_usize;
            for input in inputs {
                if input == Input::StartRequested && machine.status().phase == Phase::Stopped {
                    user_starts += 1;
                }
                let new_owner = input == Input::OwnerAppeared
                    && machine.status().phase != Phase::NoBus;
                let awaited = machine.outstanding();
                let stale = match &input {
                    Input::Connected { request, .. } => awaited.connect != Some(*request),
                    Input::Activated { request, .. } => awaited.activation != Some(*request),
                    Input::VersionRead { request, .. } => awaited.read != Some(*request),
                    _ => false,
                };
                let before = machine.status().clone();
                let effects = machine.handle(input);
                if stale {
                    prop_assert_eq!(&effects, &Vec::<Effect>::new());
                    prop_assert_eq!(machine.status(), &before);
                    prop_assert_eq!(machine.outstanding(), awaited);
                }
                for effect in &effects {
                    match *effect {
                        Effect::Connect { request } => newest.connect = Some(request),
                        Effect::Activate { request } => newest.activation = Some(request),
                        Effect::ReadVersion { request } => newest.read = Some(request),
                    }
                }
                let outstanding = machine.outstanding();
                for (now, latest) in [
                    (outstanding.connect, newest.connect),
                    (outstanding.activation, newest.activation),
                    (outstanding.read, newest.read),
                ] {
                    if now.is_some() {
                        prop_assert_eq!(now, latest);
                    }
                }
                connects += count(&effects, |effect| matches!(effect, Effect::Connect { .. }));
                activations += count(&effects, |effect| matches!(effect, Effect::Activate { .. }));
                let status = machine.status();
                prop_assert_eq!(status.phase == Phase::Running, status.daemon_version.is_some());
                if let Some(version) = &status.daemon_version {
                    prop_assert!(is_valid_version(version));
                }
                prop_assert!(activations <= connects + user_starts);
                if status.phase == Phase::Running {
                    prop_assert!(status.problem.is_none());
                }
                if status.phase == Phase::NotAnswering {
                    prop_assert!(status.problem.is_some());
                }
                if status.phase == Phase::Stopped {
                    prop_assert!(!status.problem.as_ref().is_some_and(Problem::is_from_daemon));
                }
                if status.retrying {
                    prop_assert!(matches!(status.phase, Phase::NotAnswering | Phase::NotOurService));
                }
                // "Not our service" exactly when the owner check failed, and its reason shown.
                prop_assert_eq!(
                    status.phase == Phase::NotOurService,
                    matches!(status.problem, Some(Problem::NotOurs(_)))
                );
                // A new owner is never shown as running (or as anything but connecting) before
                // its check and read answer; the read is out, or the activation whose answer
                // starts it, or the connection whose answer starts that activation.
                if new_owner {
                    prop_assert!(matches!(status.phase, Phase::Connecting | Phase::Starting));
                    prop_assert!(
                        outstanding.read.is_some()
                            || outstanding.activation.is_some()
                            || outstanding.connect.is_some()
                    );
                }
                // Never a read and an activation out at once: the activation's answer starts the
                // read, and a second one would make that answer be ignored.
                prop_assert!(outstanding.read.is_none() || outstanding.activation.is_none());
                if outstanding.connect.is_some() {
                    prop_assert_eq!(status.phase, Phase::Connecting);
                }
            }
        }
    }
}
