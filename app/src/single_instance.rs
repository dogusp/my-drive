//! One window per session (DESIGN §4.1, §15.9; ARCHITECTURE §4): the window owns the
//! application id [`crate::APP_ID`] on the session bus and serves `org.freedesktop.Application`
//! at [`OBJECT_PATH`]; a second start finds the name taken, asks the running window to show
//! itself (`Activate`, passing on its launch ids) and exits.
//!
//! [`claim`] does both halves, all of it within one deadline ([`ANSWER_TIMEOUT`]):
//!
//! 1. It connects to the bus and serves the object, then asks for the name without queueing
//!    and without allowing replacement. Serving first means an `Activate` that arrives the
//!    moment the name is ours is answered.
//! 2. Name ours: [`Claim::Primary`], whose connection must live as long as the window. Every
//!    `Activate` hands its checked launch ids ([`LaunchIds::from_platform_data`]) to the
//!    `activated` callback, on the bus's thread, and is answered once the window has taken them
//!    to show itself ([`Answer`]); once the window is closing, or when it closes first, it is
//!    refused ([`Closing`]) and `Activate` answers with an error, so the caller opens a window
//!    of its own instead of exiting on a promise nobody keeps.
//! 3. Name taken: the owner is **checked** before anything is sent to it
//!    ([`check_owner`]): it must be this very program (the same executable file), run by the
//!    same user, unsandboxed, outside any container, under the same security label. A launch
//!    token lets its holder take the focus, so it goes only to our own window. Then `Activate`
//!    on the owner's unique name (so a new owner cannot slip in between), with this start's
//!    launch ids, not allowing the bus to start anything. An answer is [`Claim::HandedOver`]:
//!    the caller exits with status 0 and shows nothing. An owner that is not ours, does not
//!    answer, or answers with an error: the name is asked for once more (the owner may just
//!    have quit) and, still taken, [`Claim::Alone`]: the caller opens its own window and the log
//!    names the reason.
//!
//! Without a session bus, or when the bus does not answer, the result is [`Claim::Alone`] too:
//! the window opens and its own link shows the No session bus page.
//!
//! `Open` and `ActivateAction` answer `org.freedesktop.DBus.Error.NotSupported`: the window
//! opens no files and has no actions (its desktop entry lists none and has no `MimeType`).

use std::{
    collections::HashMap,
    io,
    os::fd::{AsFd as _, AsRawFd as _, OwnedFd},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use my_drive_ipc::CallerPolicy;
use tokio::{sync::oneshot, time::timeout_at};
use tracing::{debug, info, warn};
use zbus::{
    Connection, OwnedVariant, Proxy, fdo,
    fdo::{DBusProxy, RequestNameFlags, RequestNameReply},
    interface,
    names::{BusName, OwnedUniqueName, WellKnownName},
    proxy::{CacheProperties, MethodFlags},
};

use crate::{APP_ID, connection::Bus, launch::LaunchIds};

/// Where the window serves `org.freedesktop.Application`: the application id as a path, as the
/// specification asks.
pub const OBJECT_PATH: &str = "/io/github/dogusp/MyDrive";

/// The interface the window serves.
pub const INTERFACE: &str = "org.freedesktop.Application";

/// How long the whole claim may take, from connecting to the running window's answer to
/// `Activate` (DESIGN §4.1).
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);

/// How long giving the name back may take when the window closes.
pub const RELEASE_TIMEOUT: Duration = Duration::from_secs(1);

/// The least time between two requests without a launch id that the window acts on: a burst of
/// starts from a terminal shows the window once (DESIGN §4.1).
pub const TOKENLESS_SPACING: Duration = Duration::from_secs(1);

/// The least time between two info lines about other starts; those in between are counted in
/// the next line (each is also logged at debug).
pub const LOG_SPACING: Duration = Duration::from_secs(10);

/// What a start does after [`claim`].
#[derive(Debug)]
pub enum Claim {
    /// This start owns the name: it opens the window. Keep the value as long as the window
    /// lives; [`Primary::release`] gives the name up when the window closes.
    Primary(Primary),
    /// The running window answered `Activate`: this start exits with status 0.
    HandedOver,
    /// This start opens its own window without the name, for the reason given (logged by
    /// [`claim`]).
    Alone(Alone),
}

/// The connection that holds the name and serves the object.
#[derive(Debug)]
pub struct Primary {
    connection: Connection,
}

impl Primary {
    /// The connection that holds the name.
    #[must_use]
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Gives the name up, so a start from now on opens its own window instead of asking this
    /// one; waits at most [`RELEASE_TIMEOUT`]. The object stays served, refusing every
    /// `Activate` that still reaches the connection by its unique name.
    pub async fn release(&self) {
        match tokio::time::timeout(RELEASE_TIMEOUT, self.connection.release_name(APP_ID)).await {
            Ok(Ok(_)) => debug!("the window gave its application id up"),
            Ok(Err(error)) => warn!(%error, "cannot give the application id up"),
            Err(_) => warn!("the bus did not answer the release of the application id"),
        }
    }
}

/// Why a start opens its own window without the name.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Alone {
    /// The session bus could not be reached, or did not answer in time.
    #[error("the session bus cannot be reached: {0}")]
    NoBus(String),
    /// The bus failed the request for the name, or serving the object failed.
    #[error("the session bus refused the application id: {0}")]
    Refused(String),
    /// The name is held by a program that is not this window (see [`check_owner`]); nothing
    /// was sent to it.
    #[error("the application id is held by a program that is not my-drive's window: {0}")]
    NotOurs(String),
    /// The name is held by a program that did not answer `Activate` in time.
    #[error("the application id is held by a program that doesn't answer")]
    NoAnswer,
    /// The name is held by a program that answered `Activate` with an error (a window that is
    /// closing answers so).
    #[error("the application id is held by a program that answered with an error: {0}")]
    Failed(String),
}

/// The running window refuses requests: it is closing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the window is closing")]
pub struct Closing;

/// When another start's request is answered: at once, or once the window has taken it to show
/// itself ([`Deliveries::take`]); refused ([`Closing`]) when the window closes before.
#[derive(Debug)]
#[must_use = "the request is answered when the answer is awaited"]
pub struct Answer(Option<oneshot::Receiver<()>>);

impl Answer {
    /// Answered at once.
    pub const fn now() -> Self {
        Self(None)
    }

    /// Waits for the answer.
    ///
    /// # Errors
    ///
    /// [`Closing`] when the window closed before it took the request.
    pub async fn wait(self) -> Result<(), Closing> {
        match self.0 {
            None => Ok(()),
            Some(taken) => taken.await.map_err(|_| Closing),
        }
    }
}

/// The callback that hands another start's launch ids to the window.
type Activated = Arc<dyn Fn(LaunchIds) -> Result<Answer, Closing> + Send + Sync>;

/// The object a running window serves.
struct Application {
    activated: Activated,
    log: Mutex<LogSpacing>,
}

/// Spaces out the info lines about other starts.
#[derive(Debug, Default)]
struct LogSpacing {
    last: Option<Instant>,
    skipped: u64,
}

impl LogSpacing {
    /// Whether a line may be written at `now`; `Some(count)` of the requests since the last one,
    /// `None` when this one is only counted.
    fn line(&mut self, now: Instant) -> Option<u64> {
        if self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) < LOG_SPACING)
        {
            self.skipped += 1;
            return None;
        }
        self.last = Some(now);
        Some(std::mem::take(&mut self.skipped))
    }
}

impl Application {
    fn new(activated: Activated) -> Self {
        Self {
            activated,
            log: Mutex::new(LogSpacing::default()),
        }
    }
}

#[allow(
    clippy::unused_self,
    clippy::needless_pass_by_value,
    reason = "zbus calls the methods of an interface on its object, with owned arguments"
)]
#[interface(name = "org.freedesktop.Application")]
impl Application {
    /// Shows the window and asks for the focus with the launch ids received; answers once the
    /// window has taken them. Answers `org.freedesktop.DBus.Error.Failed` when the window is
    /// closing, or closes before it takes them.
    async fn activate(&self, platform_data: HashMap<String, OwnedVariant>) -> fdo::Result<()> {
        let ids = LaunchIds::from_platform_data(&platform_data);
        let (token, startup_id) = (ids.activation_token.is_some(), ids.startup_id.is_some());
        let line = self
            .log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .line(Instant::now());
        if let Some(skipped) = line {
            info!(
                activation_token = token,
                startup_id,
                earlier_not_logged = skipped,
                "another start asked to show the window"
            );
        } else {
            debug!(
                activation_token = token,
                startup_id, "another start asked to show the window"
            );
        }
        let refused = |closing: Closing| fdo::Error::Failed(closing.to_string());
        (self.activated)(ids)
            .map_err(refused)?
            .wait()
            .await
            .map_err(refused)
    }

    /// The window opens no files.
    fn open(
        &self,
        uris: Vec<String>,
        platform_data: HashMap<String, OwnedVariant>,
    ) -> fdo::Result<()> {
        let _ = (uris, platform_data);
        Err(fdo::Error::NotSupported(
            "my-drive opens no files".to_owned(),
        ))
    }

    /// The window has no actions.
    fn activate_action(
        &self,
        action_name: String,
        parameter: Vec<OwnedVariant>,
        platform_data: HashMap<String, OwnedVariant>,
    ) -> fdo::Result<()> {
        let _ = (action_name, parameter, platform_data);
        Err(fdo::Error::NotSupported(
            "my-drive has no actions".to_owned(),
        ))
    }
}

/// Claims the window's application id on `bus`, or hands this start over to the window that
/// holds it (see the module's documentation). `ids` are this start's launch ids, passed on to a
/// running window that passed [`check_owner`]; `activated` is called with the launch ids of
/// every later start while this one holds the name. Everything happens within `timeout` from
/// the call ([`ANSWER_TIMEOUT`] for the window).
pub async fn claim<F>(bus: &Bus, ids: &LaunchIds, timeout: Duration, activated: F) -> Claim
where
    F: Fn(LaunchIds) -> Result<Answer, Closing> + Send + Sync + 'static,
{
    let deadline = tokio::time::Instant::now() + timeout;
    let claim = claim_on(bus, ids, deadline, Arc::new(activated)).await;
    match &claim {
        Claim::Primary(_) => info!("the window holds its application id"),
        Claim::HandedOver => info!("the window that is already open was asked to show itself"),
        Claim::Alone(reason) => warn!(
            reason = %reason,
            "opening a window of this start's own, without the application id"
        ),
    }
    claim
}

fn late() -> Alone {
    Alone::NoBus("no answer in time".to_owned())
}

async fn claim_on(
    bus: &Bus,
    ids: &LaunchIds,
    deadline: tokio::time::Instant,
    activated: Activated,
) -> Claim {
    let connecting = async {
        match bus {
            Bus::Session => Connection::session().await,
            Bus::Address(address) => {
                zbus::connection::Builder::address(address.as_str())
                    .build()
                    .await
            }
        }
    };
    let connection = match timeout_at(deadline, connecting).await {
        Ok(Ok(connection)) => connection,
        Ok(Err(error)) => return Claim::Alone(Alone::NoBus(error.to_string())),
        Err(_) => return Claim::Alone(late()),
    };
    let serving = connection
        .object_server()
        .at(OBJECT_PATH, Application::new(activated));
    match timeout_at(deadline, serving).await {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => return Claim::Alone(Alone::Refused(error.to_string())),
        Err(_) => return Claim::Alone(late()),
    }
    match request_name(&connection, deadline).await {
        Ok(true) => return Claim::Primary(Primary { connection }),
        Ok(false) => {}
        Err(reason) => return Claim::Alone(reason),
    }
    let answer = hand_over(&connection, ids, deadline).await;
    let Err(reason) = answer else {
        return Claim::HandedOver;
    };
    // Not ours, no answer, or an error: the owner may just have quit. Ask once more.
    match request_name(&connection, deadline).await {
        Ok(true) => Claim::Primary(Primary { connection }),
        Ok(false) | Err(_) => Claim::Alone(reason),
    }
}

/// Asks for the application id without queueing: `Ok(true)` when it is ours, `Ok(false)` when
/// another connection holds it.
async fn request_name(
    connection: &Connection,
    deadline: tokio::time::Instant,
) -> Result<bool, Alone> {
    let request = connection.request_name_with_flags(APP_ID, RequestNameFlags::DO_NOT_QUEUE);
    match timeout_at(deadline, request).await {
        Ok(Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner)) => Ok(true),
        // zbus turns the bus's `Exists` into `Err(NameTaken)`; both mean taken.
        Ok(Err(zbus::Error::NameTaken) | Ok(RequestNameReply::Exists)) => Ok(false),
        // With `DO_NOT_QUEUE` the bus never queues; should one do it anyway, leave the queue
        // (within the same deadline), or this start would take the name when the window closes,
        // without a window of its own.
        Ok(Ok(RequestNameReply::InQueue)) => {
            if timeout_at(deadline, connection.release_name(APP_ID))
                .await
                .is_err()
            {
                warn!("the bus did not answer leaving the queue for the application id");
            }
            Ok(false)
        }
        Ok(Err(error)) => Err(Alone::Refused(error.to_string())),
        Err(_) => Err(late()),
    }
}

/// The name's owner, checked, then `Activate` on it.
async fn hand_over(
    connection: &Connection,
    ids: &LaunchIds,
    deadline: tokio::time::Instant,
) -> Result<(), Alone> {
    let owner = match timeout_at(deadline, current_owner(connection)).await {
        Ok(Ok(Some(owner))) => owner,
        // Gone since it was taken: the caller asks for the name again.
        Ok(Ok(None)) => return Err(Alone::Failed("the owner quit".to_owned())),
        Ok(Err(error)) => return Err(Alone::Refused(error.to_string())),
        Err(_) => return Err(late()),
    };
    match timeout_at(deadline, check_owner(connection, &owner)).await {
        Ok(Ok(())) => {}
        Ok(Err(refusal)) => {
            warn!(
                owner = %refusal.owner,
                pid = refusal.pid,
                cgroup = refusal.cgroup.as_deref().unwrap_or(""),
                reason = %refusal.reason,
                "the application id is held by a program that is not my-drive's window; \
                 nothing is sent to it"
            );
            return Err(Alone::NotOurs(refusal.reason));
        }
        Err(_) => return Err(late()),
    }
    let call = async {
        // No property cache: the interface has none, and filling one would call the owner.
        let proxy = zbus::proxy::Builder::<Proxy<'_>>::new(connection)
            .destination(owner.clone())
            .path(OBJECT_PATH)
            .interface(INTERFACE)
            .cache_properties(CacheProperties::No)
            .build()
            .await?;
        proxy
            .call_with_flags::<_, _, ()>(
                "Activate",
                MethodFlags::NO_AUTO_START,
                &(ids.platform_data(),),
            )
            .await
            .map(|_| ())
    };
    match timeout_at(deadline, call).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(Alone::Failed(error.to_string())),
        Err(_) => Err(Alone::NoAnswer),
    }
}

/// The unique name that owns the application id now, if any.
async fn current_owner(connection: &Connection) -> Result<Option<OwnedUniqueName>, zbus::Error> {
    let bus = DBusProxy::builder(connection)
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    let name = BusName::from(WellKnownName::from_static_str_unchecked(APP_ID));
    match bus.get_name_owner(name).await {
        Ok(owner) => Ok(Some(owner)),
        Err(fdo::Error::NameHasNoOwner(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Why the owner of the name is not this window, with what identifies it for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotOurWindow {
    /// The owner's unique name.
    pub owner: String,
    /// Its process id, when the bus gave a pidfd for it.
    pub pid: Option<u32>,
    /// Its control group (`/proc/<pid>/cgroup`), when readable.
    pub cgroup: Option<String>,
    /// Why it is refused.
    pub reason: String,
}

/// Checks the owner `owner` of the application id before anything is sent to it: the daemon's
/// own check of its callers ([`CallerPolicy`]: the same user, a pidfd from the bus, the same
/// security label, the same pid, mount and user namespaces, no `/.flatpak-info`), and then that
/// its executable is the very file this start runs (`/proc/<pid>/exe` and `/proc/self/exe` on
/// the same device with the same inode). Everything that cannot be read refuses.
///
/// # Errors
///
/// [`NotOurWindow`] says why, with the owner's pid and control group where they are known.
pub async fn check_owner(
    connection: &Connection,
    owner: &OwnedUniqueName,
) -> Result<(), NotOurWindow> {
    let refuse = |pid, cgroup, reason: String| NotOurWindow {
        owner: owner.to_string(),
        pid,
        cgroup,
        reason,
    };
    let pidfd = match process_fd(connection, owner).await {
        Ok(pidfd) => pidfd,
        Err(reason) => return Err(refuse(None, None, reason)),
    };
    let facts = tokio::task::spawn_blocking(move || executable_facts(&pidfd))
        .await
        .unwrap_or_else(|_| Err("the check was stopped".to_owned()));
    let facts = match facts {
        Ok(facts) => facts,
        Err(reason) => return Err(refuse(None, None, reason)),
    };
    let policy = CallerPolicy::installed()
        .map_err(|error| refuse(Some(facts.pid), facts.cgroup.clone(), error.to_string()))?;
    if let Err(refusal) = policy.check(connection, &owner.as_ref()).await {
        return Err(refuse(
            Some(facts.pid),
            facts.cgroup,
            my_drive_log::chain(&refusal),
        ));
    }
    if !facts.same_executable {
        return Err(refuse(
            Some(facts.pid),
            facts.cgroup,
            "its executable is another file than this program's".to_owned(),
        ));
    }
    Ok(())
}

/// The pidfd the bus gives for `owner`.
async fn process_fd(connection: &Connection, owner: &OwnedUniqueName) -> Result<OwnedFd, String> {
    let bus = DBusProxy::builder(connection)
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|error| error.to_string())?;
    let credentials = bus
        .get_connection_credentials(BusName::from(owner.as_ref()))
        .await
        .map_err(|error| error.to_string())?;
    credentials
        .into_process_fd()
        .map(OwnedFd::from)
        .ok_or_else(|| "the bus gives no pidfd for it".to_owned())
}

/// What [`check_owner`] reads about the owner's process.
#[derive(Debug)]
struct ExecutableFacts {
    pid: u32,
    cgroup: Option<String>,
    same_executable: bool,
}

/// Reads the process `pidfd` pins: its pid, control group and whether its executable is this
/// program's file; then makes sure the pid still names that process. Blocking.
fn executable_facts(pidfd: &OwnedFd) -> Result<ExecutableFacts, String> {
    let fdinfo = format!("/proc/self/fdinfo/{}", pidfd.as_fd().as_raw_fd());
    let pid = pid_of(&fdinfo)?;
    let identity = |path: &str| {
        std::fs::metadata(path).map(|metadata| {
            use std::os::unix::fs::MetadataExt as _;
            (metadata.dev(), metadata.ino())
        })
    };
    let unreadable = |error: io::Error| format!("its executable cannot be read: {error}");
    let theirs = Executable {
        identity: identity(&format!("/proc/{pid}/exe")).map_err(unreadable)?,
        path: std::fs::read_link(format!("/proc/{pid}/exe")).map_err(unreadable)?,
    };
    let unreadable =
        |error: io::Error| format!("this program's executable cannot be read: {error}");
    let ours = Executable {
        identity: identity("/proc/self/exe").map_err(unreadable)?,
        path: std::fs::read_link("/proc/self/exe").map_err(unreadable)?,
    };
    let cgroup = std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .ok()
        .map(|text| text.trim().chars().take(512).collect());
    if pid_of(&fdinfo)? != pid {
        return Err("its process ended while it was checked".to_owned());
    }
    Ok(ExecutableFacts {
        pid,
        cgroup,
        same_executable: same_program(&theirs, &ours),
    })
}

/// An executable as `/proc/<pid>/exe` shows it: the file's (device, inode) and the link's text.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Executable {
    identity: (u64, u64),
    path: std::path::PathBuf,
}

/// Whether the owner's executable `theirs` is this program `ours`: the same file (device and
/// inode); or, after an upgrade replaced the file while the window ran, the file that was at
/// this program's own path (the kernel shows the replaced file as `<path> (deleted)`, and only a
/// process that ran the file at that path shows that text).
fn same_program(theirs: &Executable, ours: &Executable) -> bool {
    if theirs.identity == ours.identity {
        return true;
    }
    theirs
        .path
        .to_str()
        .and_then(|path| path.strip_suffix(" (deleted)"))
        .is_some_and(|path| std::path::Path::new(path) == ours.path)
}

/// The `Pid:` of a pidfd's fdinfo.
fn pid_of(fdinfo: &str) -> Result<u32, String> {
    let text = std::fs::read_to_string(fdinfo)
        .map_err(|error| format!("its process cannot be read: {error}"))?;
    text.lines()
        .find_map(|line| line.strip_prefix("Pid:"))
        .and_then(|value| value.trim().parse::<i64>().ok())
        .filter(|&pid| pid > 0)
        .and_then(|pid| u32::try_from(pid).ok())
        .ok_or_else(|| {
            io::Error::other("its process ended, or is outside this pid namespace").to_string()
        })
}

/// Hands the launch ids of later starts to the window, once it can take them.
///
/// `Activate` may arrive before the window exists (the name is claimed before Qt starts) or
/// once it is closing. Until [`Deliveries::open`] the requests wait, merged into one, and are
/// answered at once: the window is starting and shows itself. After [`Deliveries::close`] they
/// are refused with [`Closing`]. While the window is open, at most one showing is queued on the
/// Qt thread: requests that arrive meanwhile are merged into it (the newest launch ids win), the
/// queued call takes the result ([`Deliveries::take`]), and only then are they answered. A
/// request queued but not taken when the window closes is refused, so no start exits trusting a
/// window that never showed itself for it. Requests without any launch id are acted on at most
/// once per [`TOKENLESS_SPACING`]. Queueing runs with the lock held, so `close` returns only
/// once none is under way: the application can then be destroyed safely.
#[derive(Debug)]
pub struct Deliveries {
    state: Mutex<Delivery>,
}

#[derive(Debug)]
enum Delivery {
    /// No window yet; the requests so far, merged.
    Waiting(Option<LaunchIds>),
    /// The window takes requests.
    Open {
        /// The request a queued showing will take; `None` when none is queued.
        pending: Option<LaunchIds>,
        /// The starts whose requests the queued showing answers when it takes them.
        answers: Vec<oneshot::Sender<()>>,
        /// When a request without launch ids was last acted on.
        last_tokenless: Option<Instant>,
    },
    /// The window is closing or gone.
    Closed,
}

impl Default for Deliveries {
    fn default() -> Self {
        Self::new()
    }
}

/// `newer` with what it lacks taken from `older`.
fn merge(older: Option<LaunchIds>, newer: LaunchIds) -> LaunchIds {
    let Some(older) = older else {
        return newer;
    };
    LaunchIds {
        activation_token: newer.activation_token.or(older.activation_token),
        startup_id: newer.startup_id.or(older.startup_id),
    }
}

impl Deliveries {
    /// No window yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: Mutex::new(Delivery::Waiting(None)),
        }
    }

    fn state(&self) -> MutexGuard<'_, Delivery> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A request from another start at `now`. Kept (merged) until the window takes requests,
    /// and answered at once; while it does, merged into the queued showing, or queued with
    /// `post` when none is, and answered when the showing takes it.
    ///
    /// # Errors
    ///
    /// [`Closing`] once the window is closing.
    pub fn deliver(
        &self,
        ids: LaunchIds,
        now: Instant,
        post: impl FnOnce(),
    ) -> Result<Answer, Closing> {
        let mut state = self.state();
        match &mut *state {
            Delivery::Waiting(waiting) => {
                *waiting = Some(merge(waiting.take(), ids));
                Ok(Answer::now())
            }
            Delivery::Open {
                pending,
                answers,
                last_tokenless,
            } => {
                let tokenless = ids.activation_token.is_none() && ids.startup_id.is_none();
                if tokenless
                    && last_tokenless
                        .is_some_and(|last| now.saturating_duration_since(last) < TOKENLESS_SPACING)
                {
                    // The window was asked a moment ago; this asks for nothing more, and is
                    // answered with the showing that is queued, if one is.
                    if pending.is_none() {
                        return Ok(Answer::now());
                    }
                } else {
                    if tokenless {
                        *last_tokenless = Some(now);
                    }
                    if pending.is_some() {
                        *pending = Some(merge(pending.take(), ids));
                    } else {
                        *pending = Some(ids);
                        post();
                    }
                }
                let (answer, taken) = oneshot::channel();
                answers.push(answer);
                Ok(Answer(Some(taken)))
            }
            Delivery::Closed => Err(Closing),
        }
    }

    /// The window can show itself: a request that waited for it is queued with `post`.
    pub fn open(&self, post: impl FnOnce()) {
        let mut state = self.state();
        if let Delivery::Waiting(waiting) = &mut *state {
            let pending = waiting.take();
            let queue = pending.is_some();
            *state = Delivery::Open {
                pending,
                answers: Vec::new(),
                last_tokenless: None,
            };
            if queue {
                post();
            }
        }
    }

    /// For the queued showing, on the Qt thread: the merged request it shows the window with,
    /// `None` when there is none (or the window is closing). The starts it came from are
    /// answered now: nothing can come between this and the showing on that thread.
    pub fn take(&self) -> Option<LaunchIds> {
        match &mut *self.state() {
            Delivery::Open {
                pending, answers, ..
            } => {
                let taken = pending.take();
                for answer in answers.drain(..) {
                    // A start that gave up waiting has nobody to tell.
                    let _ = answer.send(());
                }
                taken
            }
            Delivery::Waiting(_) | Delivery::Closed => None,
        }
    }

    /// The window is closing: later requests are refused, and so is one queued but not yet
    /// taken. Returns once no request is being queued.
    pub fn close(&self) {
        // Dropping the queued requests' answers refuses them.
        *self.state() = Delivery::Closed;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    use futures_util::StreamExt as _;
    use proptest::prelude::*;

    use super::*;

    fn token(token: &str) -> LaunchIds {
        LaunchIds {
            activation_token: Some(token.to_owned()),
            startup_id: None,
        }
    }

    fn startup(id: &str) -> LaunchIds {
        LaunchIds {
            activation_token: None,
            startup_id: Some(id.to_owned()),
        }
    }

    fn counter() -> (Arc<AtomicUsize>, impl Fn() -> Box<dyn FnOnce()>) {
        let posts = Arc::new(AtomicUsize::new(0));
        let make = {
            let posts = Arc::clone(&posts);
            move || -> Box<dyn FnOnce()> {
                let posts = Arc::clone(&posts);
                Box::new(move || {
                    posts.fetch_add(1, Ordering::SeqCst);
                })
            }
        };
        (posts, make)
    }

    #[test]
    fn requests_wait_for_the_window_merged_and_are_refused_once_it_closes() {
        let deliveries = Deliveries::new();
        let (posts, post) = counter();
        let now = Instant::now();
        // Before the window: kept, merged, nothing queued.
        let _answer = deliveries.deliver(token("first"), now, post()).unwrap();
        let _answer = deliveries.deliver(startup("x11"), now, post()).unwrap();
        let _answer = deliveries.deliver(token("second"), now, post()).unwrap();
        assert_eq!(posts.load(Ordering::SeqCst), 0);
        assert_eq!(deliveries.take(), None);
        deliveries.open(post());
        assert_eq!(posts.load(Ordering::SeqCst), 1);
        assert_eq!(
            deliveries.take(),
            Some(LaunchIds {
                activation_token: Some("second".to_owned()),
                startup_id: Some("x11".to_owned()),
            })
        );
        assert_eq!(deliveries.take(), None);
        // Opening again changes nothing.
        deliveries.open(post());
        assert_eq!(posts.load(Ordering::SeqCst), 1);
        deliveries.close();
        assert!(matches!(
            deliveries.deliver(token("late"), now, post()),
            Err(Closing)
        ));
        deliveries.open(post());
        assert!(matches!(
            deliveries.deliver(token("later"), now, post()),
            Err(Closing)
        ));
        assert_eq!(posts.load(Ordering::SeqCst), 1);
        assert_eq!(deliveries.take(), None);
    }

    #[test]
    fn opening_with_nothing_waiting_queues_nothing() {
        let deliveries = Deliveries::default();
        deliveries.open(|| panic!("nothing waited"));
        assert_eq!(deliveries.take(), None);
        deliveries.close();
    }

    #[test]
    fn at_most_one_showing_is_queued_and_the_newest_ids_win() {
        let deliveries = Deliveries::new();
        let (posts, post) = counter();
        deliveries.open(post());
        let now = Instant::now();
        for index in 0..100 {
            let _answer = deliveries
                .deliver(token(&format!("t{index}")), now, post())
                .unwrap();
        }
        assert_eq!(posts.load(Ordering::SeqCst), 1);
        assert_eq!(deliveries.take(), Some(token("t99")));
        // Taken: the next request queues again.
        let _answer = deliveries.deliver(token("next"), now, post()).unwrap();
        assert_eq!(posts.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn requests_without_ids_are_acted_on_once_a_second() {
        let deliveries = Deliveries::new();
        let (posts, post) = counter();
        deliveries.open(post());
        let start = Instant::now();
        let _answer = deliveries
            .deliver(LaunchIds::default(), start, post())
            .unwrap();
        assert_eq!(deliveries.take(), Some(LaunchIds::default()));
        for offset in [10, 500, 999] {
            let _answer = deliveries
                .deliver(
                    LaunchIds::default(),
                    start + Duration::from_millis(offset),
                    post(),
                )
                .unwrap();
        }
        assert_eq!(posts.load(Ordering::SeqCst), 1);
        assert_eq!(deliveries.take(), None);
        // A request with a launch id is never held back.
        let _answer = deliveries
            .deliver(token("t"), start + Duration::from_millis(5), post())
            .unwrap();
        assert_eq!(posts.load(Ordering::SeqCst), 2);
        assert_eq!(deliveries.take(), Some(token("t")));
        let _answer = deliveries
            .deliver(LaunchIds::default(), start + TOKENLESS_SPACING, post())
            .unwrap();
        assert_eq!(posts.load(Ordering::SeqCst), 3);
    }

    /// The answer to a start: at once before the window exists; once the showing has taken the
    /// request while it is open; refused when the window closes first.
    #[tokio::test]
    async fn a_start_is_answered_only_once_the_window_has_taken_its_request() {
        let deliveries = Deliveries::new();
        let now = Instant::now();
        let early = deliveries.deliver(token("early"), now, || {}).unwrap();
        assert_eq!(early.wait().await, Ok(()));
        deliveries.open(|| {});
        assert_eq!(deliveries.take(), Some(token("early")));

        let first = deliveries.deliver(token("a"), now, || {}).unwrap();
        let second = deliveries.deliver(token("b"), now, || {}).unwrap();
        let mut first = tokio::spawn(first.wait());
        tokio::task::yield_now().await;
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut first)
                .await
                .is_err(),
            "answered before the window took the request"
        );
        assert_eq!(deliveries.take(), Some(token("b")));
        assert_eq!(first.await.unwrap(), Ok(()));
        assert_eq!(second.wait().await, Ok(()));

        // A request without ids, a moment after another: answered with the queued showing.
        let tokenless = deliveries
            .deliver(LaunchIds::default(), now, || {})
            .unwrap();
        let queued = deliveries.deliver(token("c"), now, || {}).unwrap();
        let again = deliveries
            .deliver(LaunchIds::default(), now, || {})
            .unwrap();
        assert_eq!(deliveries.take(), Some(token("c")));
        for answer in [tokenless, queued, again] {
            assert_eq!(answer.wait().await, Ok(()));
        }
        // With nothing queued, it asks for nothing and is answered at once.
        let alone = deliveries
            .deliver(LaunchIds::default(), now, || panic!("nothing to queue"))
            .unwrap();
        assert_eq!(alone.wait().await, Ok(()));

        // Queued but not taken when the window closes: refused.
        let late = deliveries.deliver(token("d"), now, || {}).unwrap();
        deliveries.close();
        assert_eq!(late.wait().await, Err(Closing));
        assert_eq!(deliveries.take(), None);
    }

    /// `close` waits for a request being queued on another thread.
    #[test]
    fn close_waits_for_a_request_being_queued() {
        let deliveries = Arc::new(Deliveries::new());
        deliveries.open(|| {});
        let (started, wait) = std::sync::mpsc::channel();
        let finished = Arc::new(AtomicBool::new(false));
        let thread = {
            let deliveries = Arc::clone(&deliveries);
            let finished = Arc::clone(&finished);
            std::thread::spawn(move || {
                let _answer = deliveries
                    .deliver(token("x"), Instant::now(), || {
                        started.send(()).unwrap();
                        std::thread::sleep(Duration::from_millis(200));
                        finished.store(true, Ordering::SeqCst);
                    })
                    .unwrap();
            })
        };
        wait.recv().unwrap();
        deliveries.close();
        assert!(finished.load(Ordering::SeqCst));
        thread.join().unwrap();
    }

    #[test]
    fn the_log_says_the_first_request_then_counts() {
        let mut spacing = LogSpacing::default();
        let start = Instant::now();
        assert_eq!(spacing.line(start), Some(0));
        for second in 1..10 {
            assert_eq!(spacing.line(start + Duration::from_secs(second)), None);
        }
        assert_eq!(spacing.line(start + LOG_SPACING), Some(9));
        assert_eq!(spacing.line(start + LOG_SPACING * 2), Some(0));
    }

    #[test]
    fn the_object_answers_open_and_actions_with_not_supported() {
        let application = Application::new(Arc::new(|_| Ok(Answer::now())));
        assert!(matches!(
            application.open(vec!["file:///x".to_owned()], HashMap::new()),
            Err(fdo::Error::NotSupported(_))
        ));
        assert!(matches!(
            application.activate_action("quit".to_owned(), Vec::new(), HashMap::new()),
            Err(fdo::Error::NotSupported(_))
        ));
    }

    #[tokio::test]
    async fn a_closing_window_answers_activate_with_an_error() {
        let application = Application::new(Arc::new(|_| Err(Closing)));
        assert!(matches!(
            application.activate(HashMap::new()).await,
            Err(fdo::Error::Failed(message)) if message == "the window is closing"
        ));
        let open = Application::new(Arc::new(|_| Ok(Answer::now())));
        assert!(open.activate(HashMap::new()).await.is_ok());
        // Closed before it took the request.
        let deliveries = Arc::new(Deliveries::new());
        deliveries.open(|| {});
        let closes = {
            let deliveries = Arc::clone(&deliveries);
            Application::new(Arc::new(move |ids| {
                let answer = deliveries.deliver(ids, Instant::now(), || {});
                deliveries.close();
                answer
            }))
        };
        assert!(matches!(
            closes.activate(HashMap::new()).await,
            Err(fdo::Error::Failed(message)) if message == "the window is closing"
        ));
    }

    #[test]
    fn this_process_is_its_own_executable() {
        let pidfd = rustix::process::pidfd_open(
            rustix::process::getpid(),
            rustix::process::PidfdFlags::empty(),
        )
        .unwrap();
        let facts = executable_facts(&pidfd).unwrap();
        assert!(facts.same_executable);
        assert_eq!(
            facts.pid,
            u32::try_from(rustix::process::getpid().as_raw_nonzero().get()).unwrap()
        );
        assert!(facts.cgroup.is_some());
    }

    #[test]
    fn another_program_is_not_this_executable() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = rustix::process::Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
        let pidfd = rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty()).unwrap();
        let facts = executable_facts(&pidfd);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!facts.unwrap().same_executable);
        // Reaped: refused.
        assert!(executable_facts(&pidfd).is_err());
    }

    #[test]
    fn the_same_file_or_the_file_an_upgrade_replaced_is_this_program() {
        let ours = Executable {
            identity: (1, 10),
            path: "/usr/bin/my-drive".into(),
        };
        let same = |identity, path: &str| Executable {
            identity,
            path: path.into(),
        };
        assert!(same_program(&same((1, 10), "/usr/bin/my-drive"), &ours));
        // Hard link elsewhere: the same file.
        assert!(same_program(&same((1, 10), "/opt/x"), &ours));
        // Replaced by an upgrade while running.
        assert!(same_program(
            &same((1, 9), "/usr/bin/my-drive (deleted)"),
            &ours
        ));
        // Another file, at our path or elsewhere, deleted or not.
        assert!(!same_program(&same((1, 9), "/usr/bin/my-drive"), &ours));
        assert!(!same_program(&same((2, 10), "/tmp/my-drive"), &ours));
        assert!(!same_program(
            &same((1, 9), "/tmp/my-drive (deleted)"),
            &ours
        ));
        assert!(!same_program(
            &same((1, 9), "/usr/bin/my-drive-cli (deleted)"),
            &ours
        ));
    }

    /// What an owner served by this very process does with `Activate`; the owner check passes,
    /// since it is the same program.
    #[derive(Clone, Copy)]
    enum Owner {
        /// The real object, handing the ids on.
        Answers,
        /// The real object of a window that is closing.
        Closing,
        /// Never answers.
        Silent,
    }

    struct SilentWindow;

    #[interface(name = "org.freedesktop.Application")]
    impl SilentWindow {
        async fn activate(&self, platform_data: HashMap<String, OwnedVariant>) -> fdo::Result<()> {
            let _ = platform_data;
            std::future::pending().await
        }
    }

    /// An owner of the application id on `bus`, and the ids it received.
    async fn owner(
        bus: &my_drive_test_bus::TestBus,
        behaviour: Owner,
    ) -> (Connection, Arc<Mutex<Vec<LaunchIds>>>) {
        let received = Arc::new(Mutex::new(Vec::new()));
        let builder = zbus::connection::Builder::address(bus.address());
        let builder = match behaviour {
            Owner::Answers | Owner::Closing => {
                let received = Arc::clone(&received);
                let closing = matches!(behaviour, Owner::Closing);
                builder.serve_at(
                    OBJECT_PATH,
                    Application::new(Arc::new(move |ids| {
                        if closing {
                            return Err(Closing);
                        }
                        received.lock().unwrap().push(ids);
                        Ok(Answer::now())
                    })),
                )
            }
            Owner::Silent => builder.serve_at(OBJECT_PATH, SilentWindow),
        };
        let connection = builder.name(APP_ID).build().await.unwrap();
        (connection, received)
    }

    fn address(bus: &my_drive_test_bus::TestBus) -> Bus {
        Bus::Address(bus.address().to_owned())
    }

    /// A start's token and startup id as raw bytes, and what the window should receive.
    type Case<'a> = (Option<&'a [u8]>, Option<&'a [u8]>, LaunchIds);

    #[tokio::test(flavor = "multi_thread")]
    async fn a_start_hands_its_usable_ids_to_the_window_it_checked() {
        let bus = my_drive_test_bus::TestBus::builder().start_or_fail();
        let (_owner, received) = owner(&bus, Owner::Answers).await;
        let longest = "t".repeat(crate::launch::LIMIT);
        let too_long = "t".repeat(crate::launch::LIMIT + 1);
        let cases: [Case<'_>; 4] = [
            (
                Some(longest.as_bytes()),
                Some(b"a b_TIME1"),
                LaunchIds {
                    activation_token: Some(longest.clone()),
                    startup_id: Some("a b_TIME1".to_owned()),
                },
            ),
            (Some(too_long.as_bytes()), None, LaunchIds::default()),
            (Some(b"tab\there"), Some(b"new\nline"), LaunchIds::default()),
            (
                Some(b""),
                Some("caf\u{e9}".as_bytes()),
                LaunchIds::default(),
            ),
        ];
        for (token, startup_id, expected) in cases {
            let ids = LaunchIds::from_environment(token, startup_id);
            let claim = claim(&address(&bus), &ids, ANSWER_TIMEOUT, |_| Ok(Answer::now())).await;
            assert!(matches!(claim, Claim::HandedOver), "{claim:?}");
            assert_eq!(received.lock().unwrap().pop(), Some(expected));
        }
    }

    /// `Activate` is addressed to the unique name that was checked, not to the application id,
    /// which another program could own by the time the call arrives.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_request_goes_to_the_checked_connection_by_its_unique_name() {
        let bus = my_drive_test_bus::TestBus::builder().start_or_fail();
        let (owner, _) = owner(&bus, Owner::Answers).await;
        let mut incoming = zbus::MessageStream::from(&owner);
        let handed = claim(
            &address(&bus),
            &LaunchIds::default(),
            ANSWER_TIMEOUT,
            |_| Ok(Answer::now()),
        )
        .await;
        assert!(matches!(handed, Claim::HandedOver), "{handed:?}");
        let sent_to = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let message = incoming.next().await.unwrap().unwrap();
                let header = message.header();
                if header.member().is_some_and(|member| member == "Activate") {
                    return header.destination().unwrap().to_string();
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(sent_to, owner.unique_name().unwrap().to_string());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_closing_window_is_not_handed_over_to() {
        let bus = my_drive_test_bus::TestBus::builder().start_or_fail();
        let (owner, _) = owner(&bus, Owner::Closing).await;
        let started = Instant::now();
        let claim = claim(
            &address(&bus),
            &LaunchIds::default(),
            ANSWER_TIMEOUT,
            |_| Ok(Answer::now()),
        )
        .await;
        assert!(
            matches!(&claim, Claim::Alone(Alone::Failed(message)) if message.contains("the window is closing")),
            "{claim:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(owner);
    }

    /// The whole claim takes at most its one deadline, however the time is spent.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_silent_owner_costs_one_deadline_in_all() {
        let bus = my_drive_test_bus::TestBus::builder().start_or_fail();
        let (_owner, _) = owner(&bus, Owner::Silent).await;
        let deadline = Duration::from_millis(1500);
        let started = Instant::now();
        let claim = claim(&address(&bus), &LaunchIds::default(), deadline, |_| {
            Ok(Answer::now())
        })
        .await;
        let took = started.elapsed();
        assert!(matches!(claim, Claim::Alone(Alone::NoAnswer)), "{claim:?}");
        assert!(
            took >= deadline && took < deadline + Duration::from_millis(500),
            "{took:?}"
        );
    }

    /// A window that holds the name answers until it closes, then refuses; once it gives the
    /// name up, the next start holds it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_window_refuses_once_closed_and_gives_the_name_up() {
        let bus = my_drive_test_bus::TestBus::builder().start_or_fail();
        let deliveries = Arc::new(Deliveries::new());
        deliveries.open(|| {});
        let first = {
            let deliveries = Arc::clone(&deliveries);
            claim(
                &address(&bus),
                &LaunchIds::default(),
                ANSWER_TIMEOUT,
                move |ids| deliveries.deliver(ids, Instant::now(), || {}),
            )
            .await
        };
        let Claim::Primary(primary) = first else {
            panic!("{first:?}");
        };
        let ids = LaunchIds::from_environment(Some(b"t"), None);
        // The window's Qt thread, taking the request to show itself.
        let shows = {
            let deliveries = Arc::clone(&deliveries);
            std::thread::spawn(move || {
                loop {
                    if let Some(taken) = deliveries.take() {
                        return taken;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            })
        };
        let second = claim(&address(&bus), &ids, ANSWER_TIMEOUT, |_| Ok(Answer::now())).await;
        assert!(matches!(second, Claim::HandedOver), "{second:?}");
        assert_eq!(shows.join().unwrap(), ids);
        deliveries.close();
        let third = claim(&address(&bus), &ids, ANSWER_TIMEOUT, |_| Ok(Answer::now())).await;
        assert!(matches!(third, Claim::Alone(Alone::Failed(_))), "{third:?}");
        primary.release().await;
        let fourth = claim(&address(&bus), &ids, ANSWER_TIMEOUT, |_| Ok(Answer::now())).await;
        assert!(matches!(fourth, Claim::Primary(_)), "{fourth:?}");
    }

    /// A start's answer, whether a take and a close came after its request, and what it heard
    /// once it did.
    type Heard = (Answer, bool, bool, Option<Result<(), Closing>>);

    /// What a start has heard so far.
    fn heard(answer: &mut Answer) -> Option<Result<(), Closing>> {
        match &mut answer.0 {
            None => Some(Ok(())),
            Some(taken) => match taken.try_recv() {
                Ok(()) => Some(Ok(())),
                Err(oneshot::error::TryRecvError::Empty) => None,
                Err(oneshot::error::TryRecvError::Closed) => Some(Err(Closing)),
            },
        }
    }

    proptest! {
        /// Whatever arrives in whatever order, at most one showing is queued at a time, a queued
        /// one always has a request to take, and nothing is queued once the window closes. A
        /// start is told its request was taken only when the window took it (or at once, before
        /// the window exists or with nothing to ask), refused only when the window closed, and
        /// once the window has closed no start is left waiting.
        #[test]
        fn deliveries_never_queue_twice(
            steps in proptest::collection::vec(0_u8..6, 0..60),
        ) {
            let deliveries = Deliveries::new();
            let queued = Arc::new(AtomicUsize::new(0));
            let mut closed = false;
            let mut now = Instant::now();
            // Each start's answer, whether a take or a close came after its request, and what
            // it heard once it did.
            let mut answers: Vec<Heard> = Vec::new();
            for step in steps {
                now += Duration::from_millis(300);
                let post = {
                    let queued = Arc::clone(&queued);
                    move || { queued.fetch_add(1, Ordering::SeqCst); }
                };
                let delivered = match step {
                    0 => Some(deliveries.deliver(token("t"), now, post)),
                    1 => Some(deliveries.deliver(LaunchIds::default(), now, post)),
                    2 => { deliveries.open(post); None }
                    3 => {
                        if deliveries.take().is_some() {
                            prop_assert_eq!(queued.fetch_sub(1, Ordering::SeqCst), 1);
                        }
                        for (_, taken, _, _) in &mut answers {
                            *taken = true;
                        }
                        None
                    }
                    4 => Some(deliveries.deliver(startup("s"), now, post)),
                    _ => {
                        deliveries.close();
                        closed = true;
                        for (_, _, after_close, _) in &mut answers {
                            *after_close = true;
                        }
                        None
                    }
                };
                if let Some(Ok(answer)) = delivered {
                    answers.push((answer, false, false, None));
                }
                prop_assert!(queued.load(Ordering::SeqCst) <= 1);
                for (answer, taken, after_close, result) in &mut answers {
                    if result.is_none() {
                        *result = heard(answer);
                        match result {
                            Some(Ok(())) if answer.0.is_some() => prop_assert!(*taken),
                            Some(Err(Closing)) => prop_assert!(*after_close),
                            None => prop_assert!(!*after_close),
                            Some(Ok(())) => {}
                        }
                    }
                }
                if closed {
                    let refused = matches!(deliveries.deliver(token("t"), now, || ()), Err(Closing));
                    prop_assert!(refused);
                }
            }
        }
    }
}
