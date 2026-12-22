//! Who owns the daemon's name: the check the window and the CLI make before they send the daemon
//! anything, and the checked unique name every later call goes to (ARCHITECTURE §4, "Trusting
//! the name's owner").
//!
//! The daemon is not dumpable, so its `/proc/<pid>` cannot be read even by its own user. The
//! check asks the user's systemd manager instead, which knows every process it started:
//!
//! 1. the bus names the owner of [`crate::BUS_NAME`] (its unique name) and that connection's
//!    credentials: its user, which must be ours, and a pidfd (`ProcessFD`) that pins its
//!    process;
//! 2. the user manager is found the same way: the owner of `org.freedesktop.systemd1` on the
//!    session bus, our user, with a pidfd. Anyone of our user could own that name, so the
//!    **system** manager vouches for it: on the system bus, where only root can own
//!    `org.freedesktop.systemd1` (its owner must be root), `GetUnitByPIDFD` must name
//!    `user@<uid>.service` and that unit's `MainPID` must be the session manager's process.
//!    Every later question goes to that checked unique name, which is kept per bus;
//! 3. `GetUnitByPIDFD` on the user manager names the owner's unit, which must be [`UNIT`];
//! 4. the unit's properties: `Id` is [`UNIT`], `Transient` is false, `ActiveState` is `active`,
//!    its `MainPID` is the owner's process (membership of its cgroup is not enough: a process
//!    of ours may move itself into it), and its `FragmentPath` and every one of its
//!    `DropInPaths` are files only root can change, in the system's unit folders ([`files`]).
//!
//! Every failure means "not ours": a bus or a systemd that does not answer, an answer of the
//! wrong shape, a file that cannot be read. The whole check is bounded in time
//! ([`OwnerCheck::check`]). A passed check yields a [`CheckedOwner`], tied to its bus; unique
//! names are never reused on a bus, so the window may call that name without checking again
//! until the name's owner changes.
//!
//! A daemon started by hand at a terminal (`target/debug/my-drived`) runs in the terminal's
//! scope, not in [`UNIT`], and is refused. Development builds alone have a way around that,
//! [`OwnerCheck::for_this_program`] with [`DEVELOPMENT_VARIABLE`]: it exists only in a debug
//! build made with the `dev-unchecked-daemon` feature.

mod files;
mod unit;

pub use files::{FileDistrust, SYSTEM_UNIT_FOLDERS, UnitFiles};

use std::{os::fd::AsFd as _, path::PathBuf, time::Duration};

use zbus::{
    Connection, Fd, OwnedObjectPath, OwnedVariant, Proxy,
    fdo::{self, DBusProxy},
    names::{BusName, OwnedUniqueName, UniqueName, WellKnownName},
    proxy::{CacheProperties, MethodFlags},
};

use crate::{BUS_NAME, error::error_name};

/// The systemd user unit the daemon must run in, as packages install it.
pub const UNIT: &str = "my-drived.service";

/// Set to `1` in the window's or the CLI's environment to accept a daemon without checking its
/// unit: one started by hand from a build tree. Only a debug build made with the
/// `dev-unchecked-daemon` feature reads it; every other build ignores it and says so in its
/// log. See [`OwnerCheck::for_this_program`].
pub const DEVELOPMENT_VARIABLE: &str = "MY_DRIVE_DEV_UNCHECKED_DAEMON";

/// The name of systemd's managers, the user's on the session bus and the system's on the
/// system bus.
const SYSTEMD: &str = "org.freedesktop.systemd1";
const SYSTEMD_PATH: &str = "/org/freedesktop/systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const UNIT_INTERFACE: &str = "org.freedesktop.systemd1.Unit";
const SERVICE_INTERFACE: &str = "org.freedesktop.systemd1.Service";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// How long the whole check may take: far beyond a healthy one (a few milliseconds), and
/// separate from the time the window gives the read that follows it.
const CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// How often a unit that is still `activating` is asked again: the bus answers
/// `StartServiceByName` when the daemon takes its name, which is also what makes systemd
/// mark a `Type=dbus` unit active, so the two may cross by a moment.
const ACTIVATING_POLL: Duration = Duration::from_millis(50);

/// How the owner of the daemon's name is checked.
#[derive(Debug, Clone)]
pub struct OwnerCheck {
    how: How,
    timeout: Duration,
}

#[derive(Debug, Clone)]
enum How {
    /// Through the user's systemd manager, vouched for by the system's.
    Systemd(Systemd),
    /// Not at all: a developer's own daemon. Never in a release build.
    #[cfg(all(debug_assertions, feature = "dev-unchecked-daemon"))]
    Unchecked,
}

/// The rules of the systemd check.
#[derive(Debug, Clone)]
struct Systemd {
    files: UnitFiles,
    system: SystemBus,
}

/// The bus the system's systemd manager answers on, and who may own its name there.
///
/// [`SystemBus::system`] is the rule of every installed program: the system bus, where the
/// name's owner must be root. Tests use another bus with `SystemBus::at` (feature
/// `test-support`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemBus {
    /// `None` for the system bus itself.
    address: Option<String>,
    owners: Vec<u32>,
}

impl SystemBus {
    /// The system bus, with `org.freedesktop.systemd1` owned by root.
    #[must_use]
    pub fn system() -> Self {
        Self {
            address: None,
            owners: vec![0],
        }
    }

    /// The bus at `address`, with `org.freedesktop.systemd1` owned by one of `owners`. For
    /// tests, which cannot own a name as root.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn at(address: impl Into<String>, owners: impl IntoIterator<Item = u32>) -> Self {
        Self {
            address: Some(address.into()),
            owners: owners.into_iter().collect(),
        }
    }

    async fn connect(&self) -> Result<Connection, OwnerError> {
        let connection = match &self.address {
            None => Connection::system().await,
            Some(address) => {
                zbus::connection::Builder::address(address.as_str())
                    .build()
                    .await
            }
        };
        connection.map_err(OwnerError::SystemBus)
    }
}

/// How a [`CheckedOwner`] was accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verification {
    /// Its process is the main process of [`UNIT`], loaded from files only root can change.
    SystemdUnit,
    /// Not checked: a development build asked to accept any owner ([`DEVELOPMENT_VARIABLE`]).
    UncheckedForDevelopment,
}

/// An owner of [`BUS_NAME`] that passed an [`OwnerCheck`] on one bus: its unique name, which
/// every call is sent to from then on, and the bus it is valid on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedOwner {
    name: OwnedUniqueName,
    verification: Verification,
    /// The bus's id: a unique name means nothing on another bus.
    bus: zbus::OwnedGuid,
    /// The user manager's unique name the check asked, vouched for by the system manager.
    manager: Option<OwnedUniqueName>,
}

impl CheckedOwner {
    /// The owner's unique name on the bus.
    #[must_use]
    pub fn unique_name(&self) -> &UniqueName<'static> {
        &self.name
    }

    /// How it was accepted.
    #[must_use]
    pub fn verification(&self) -> Verification {
        self.verification
    }

    /// Whether it was checked on the bus `connection` is connected to.
    #[must_use]
    pub fn is_on(&self, connection: &Connection) -> bool {
        &self.bus == connection.server_guid()
    }
}

/// Why the owner of the daemon's name is not taken for our daemon. Every variant means the same
/// to the caller, "send it nothing"; they differ in what the user is told.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum OwnerError {
    /// Nobody owns the name (any more), or its process is gone.
    #[error("the my-drive daemon is not running")]
    NotRunning,
    /// The bus failed a question about the owner.
    #[error("the session bus did not say who owns the daemon's name")]
    Bus(#[source] zbus::Error),
    /// The owner runs as another user, or the bus did not say which.
    #[error("the owner of the daemon's name runs as another user")]
    OtherUser {
        /// The owner's user id, when the bus gave one.
        uid: Option<u32>,
    },
    /// The bus gave no pidfd for the owner or for the user manager (`ProcessFD`): dbus-daemon
    /// before 1.15.8 or dbus-broker before 34, or a kernel before 6.5. A bare process id could
    /// name another process by the time systemd reads it, so it is not used.
    #[error("the session bus gives no pidfd for the owner of the daemon's name")]
    NoProcessFd,
    /// No systemd user manager answers on the session bus.
    #[error("no systemd user manager on the session bus")]
    NoSystemd,
    /// The program that owns `org.freedesktop.systemd1` on the session bus is not the user
    /// manager the system's systemd started for this user (`user@<uid>.service`), or the system
    /// manager could not say so.
    #[error("the systemd user manager on the session bus is not the one the system started")]
    ManagerNotVouched,
    /// The system bus could not be reached, or failed a question.
    #[error("the system bus did not answer the check's questions")]
    SystemBus(#[source] zbus::Error),
    /// A manager does not know `GetUnitByPIDFD`: systemd before 253.
    #[error("systemd is older than 253")]
    SystemdTooOld,
    /// The check did not finish in time: systemd or a bus did not answer.
    #[error("the check of the daemon's owner did not finish in time")]
    TimedOut,
    /// systemd answered with an error or with something of the wrong shape.
    #[error("the systemd user manager could not name the owner's unit")]
    Systemd(#[source] zbus::Error),
    /// The owner's process is in no unit systemd knows.
    #[error("the owner of the daemon's name is in no systemd unit")]
    NoUnit,
    /// The owner runs in another unit than [`UNIT`].
    #[error("the owner of the daemon's name runs in another unit")]
    WrongUnit {
        /// The unit systemd named, as it named it.
        unit: String,
    },
    /// The owner runs in a transient [`UNIT`], made at run time (`systemd-run`), not from a
    /// unit file.
    #[error("the owner of the daemon's name runs in a transient unit")]
    Transient,
    /// The unit is not active (it is stopping, failed or reloading).
    #[error("the daemon's unit is not active")]
    NotActive {
        /// Its `ActiveState`, as systemd named it.
        state: String,
    },
    /// The owner is in the unit but is not its main process.
    #[error("the owner of the daemon's name is not its unit's main process")]
    NotMainProcess,
    /// The unit is loaded from no file.
    #[error("the daemon's unit has no unit file")]
    NoUnitFile,
    /// The unit was unloaded while it was checked.
    #[error("the daemon's unit is gone")]
    UnitGone,
    /// The unit file or one of its drop-ins could be changed by others than root, or is
    /// outside the system's unit folders.
    #[error("the daemon's unit is set up by a file only the system should be able to change")]
    UntrustedFile {
        /// The file systemd named.
        path: PathBuf,
        /// What is wrong with it.
        #[source]
        reason: FileDistrust,
    },
    /// A [`CheckedOwner`] was used on another bus than the one it was checked on.
    #[error("the owner was checked on another bus")]
    OtherBus,
    /// The check itself failed: a blocking task, or `/proc` could not be read.
    #[error("the owner of the daemon's name could not be checked: {0}")]
    Internal(String),
}

impl OwnerCheck {
    /// The check of every installed program: through the user's systemd manager, vouched for
    /// by the system's on the system bus, with the system's unit folders
    /// ([`UnitFiles::system`]).
    #[must_use]
    pub fn systemd() -> Self {
        Self::from_rules(UnitFiles::system(), SystemBus::system())
    }

    fn from_rules(files: UnitFiles, system: SystemBus) -> Self {
        Self {
            how: How::Systemd(Systemd { files, system }),
            timeout: CHECK_TIMEOUT,
        }
    }

    /// The systemd check with other unit folders and owners, and another bus for the system
    /// manager. For tests.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn systemd_trusting(files: UnitFiles, system: SystemBus) -> Self {
        Self::from_rules(files, system)
    }

    /// The same check with another bound on the whole of it. For tests.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// No check at all, for a developer's own daemon. Exists only in a debug build made with
    /// the `dev-unchecked-daemon` feature.
    #[cfg(all(debug_assertions, feature = "dev-unchecked-daemon"))]
    #[must_use]
    pub fn unchecked_for_development() -> Self {
        Self {
            how: How::Unchecked,
            timeout: CHECK_TIMEOUT,
        }
    }

    /// The check this program makes: [`OwnerCheck::systemd`], unless this is a debug build
    /// made with the `dev-unchecked-daemon` feature and its environment has
    /// [`DEVELOPMENT_VARIABLE`] set to `1`, which accepts any owner and logs a warning saying
    /// so. Read it once, when the program starts.
    ///
    /// Why that is safe: no package contains a way to skip the check, whatever its
    /// environment. Packages are built without the feature (it is not a default one), and a
    /// packager who turns debug assertions on in a release build still gets no bypass. A
    /// development build is one a developer compiled from source, asking for the feature; its
    /// environment is set by whoever started it, and no other program on the bus can change a
    /// running program's environment.
    #[must_use]
    pub fn for_this_program() -> Self {
        Self::from_environment(std::env::var_os(DEVELOPMENT_VARIABLE).as_deref())
    }

    /// [`OwnerCheck::for_this_program`] with the variable's value given.
    fn from_environment(value: Option<&std::ffi::OsStr>) -> Self {
        let asked = value.is_some_and(|value| value == "1");
        #[cfg(all(debug_assertions, feature = "dev-unchecked-daemon"))]
        if asked {
            tracing::warn!(
                variable = DEVELOPMENT_VARIABLE,
                "development build: the owner of the daemon's name is not checked"
            );
            return Self::unchecked_for_development();
        }
        if asked {
            tracing::warn!(
                variable = DEVELOPMENT_VARIABLE,
                "ignored: only development builds can skip the check of the daemon's owner"
            );
        }
        Self::systemd()
    }

    /// Whether this check checks anything ([`OwnerCheck::for_this_program`] in a development
    /// build may not).
    #[must_use]
    pub fn is_checked(&self) -> bool {
        matches!(self.how, How::Systemd(_))
    }

    /// Checks who owns [`BUS_NAME`] on `connection`'s bus. The whole check, every question to
    /// the bus and to systemd and the walk of the unit files, is bounded (five seconds); past
    /// that it fails with [`OwnerError::TimedOut`].
    ///
    /// When `known` was checked on this bus and is the current owner, it is returned again
    /// without asking systemd: a unique name is never reused on a bus, so it names the process
    /// that passed the check. A `known` from another bus is not used.
    ///
    /// # Errors
    ///
    /// An [`OwnerError`] when nobody owns the name or its owner is not taken for our daemon.
    pub async fn check(
        &self,
        connection: &Connection,
        known: Option<&CheckedOwner>,
    ) -> Result<CheckedOwner, OwnerError> {
        let known = known.filter(|known| known.is_on(connection));
        tokio::time::timeout(self.timeout, self.check_unbounded(connection, known))
            .await
            .unwrap_or(Err(OwnerError::TimedOut))
    }

    async fn check_unbounded(
        &self,
        connection: &Connection,
        known: Option<&CheckedOwner>,
    ) -> Result<CheckedOwner, OwnerError> {
        let bus = bus_proxy(connection).await.map_err(OwnerError::Bus)?;
        let owner = name_owner(&bus, BUS_NAME)
            .await
            .map_err(OwnerError::Bus)?
            .ok_or(OwnerError::NotRunning)?;
        if let Some(known) = known.filter(|known| known.name == owner) {
            return Ok(known.clone());
        }
        let bus_id = connection.server_guid().clone();
        #[cfg_attr(
            not(all(debug_assertions, feature = "dev-unchecked-daemon")),
            expect(
                clippy::infallible_destructuring_match,
                reason = "the other variant exists only in development builds"
            )
        )]
        let systemd = match &self.how {
            How::Systemd(systemd) => systemd,
            #[cfg(all(debug_assertions, feature = "dev-unchecked-daemon"))]
            How::Unchecked => {
                tracing::warn!(
                    owner = %owner,
                    "development build: accepting the owner of the daemon's name unchecked"
                );
                return Ok(CheckedOwner {
                    name: owner,
                    verification: Verification::UncheckedForDevelopment,
                    bus: bus_id,
                    manager: None,
                });
            }
        };
        let ours = rustix::process::geteuid().as_raw();

        // The owner's process.
        let credentials = credentials(&bus, &owner, OwnerError::Bus)
            .await?
            .ok_or(OwnerError::NotRunning)?;
        let pidfd = owner_process(credentials, ours)?;
        let pid = pidfd_pid(&pidfd).await?.ok_or(OwnerError::NotRunning)?;

        // The user manager, vouched for once per bus connection and manager.
        let manager = name_owner(&bus, SYSTEMD)
            .await
            .map_err(OwnerError::Bus)?
            .ok_or(OwnerError::NoSystemd)?;
        if known.and_then(|known| known.manager.as_ref()) != Some(&manager) {
            systemd.vouch_for(&bus, &manager, ours).await?;
        }

        // The owner's unit, from the vouched-for manager only.
        let (unit_path, unit_id) =
            unit_of(connection, &manager, &pidfd)
                .await
                .map_err(|error| match error_name(&error).as_deref() {
                    Some("org.freedesktop.systemd1.NoUnitForPID") => OwnerError::NoUnit,
                    Some("org.freedesktop.systemd1.NoSuchProcess") => OwnerError::NotRunning,
                    Some("org.freedesktop.DBus.Error.UnknownMethod") => OwnerError::SystemdTooOld,
                    Some(
                        "org.freedesktop.DBus.Error.ServiceUnknown"
                        | "org.freedesktop.DBus.Error.NameHasNoOwner",
                    ) => OwnerError::NoSystemd,
                    _ => OwnerError::Systemd(error),
                })?;
        let properties = loop {
            let mut properties = unit_properties(connection, &manager, &unit_path).await?;
            if properties.active_state.as_deref() == Some("activating") {
                tokio::time::sleep(ACTIVATING_POLL).await;
                continue;
            }
            properties.main_pid = main_pid(connection, &manager, &unit_path)
                .await
                .map_err(unit_error)?;
            break properties;
        };
        let paths = unit::judge(&unit_id, &properties, pid)?;
        check_files(systemd.files.clone(), paths).await?;
        Ok(CheckedOwner {
            name: owner,
            verification: Verification::SystemdUnit,
            bus: bus_id,
            manager: Some(manager),
        })
    }
}

impl Systemd {
    /// Makes sure `manager`, the owner of `org.freedesktop.systemd1` on the session bus, is the
    /// user manager the system's systemd runs for user `ours`: our user, and the main process
    /// of `user@<ours>.service` as the system manager (root, on the system bus) names it.
    async fn vouch_for(
        &self,
        bus: &DBusProxy<'_>,
        manager: &OwnedUniqueName,
        ours: u32,
    ) -> Result<(), OwnerError> {
        let manager_credentials = credentials(bus, manager, OwnerError::Bus)
            .await?
            .ok_or(OwnerError::NoSystemd)?;
        let pidfd = match owner_process(manager_credentials, ours) {
            Ok(pidfd) => pidfd,
            Err(OwnerError::OtherUser { .. }) => return Err(OwnerError::ManagerNotVouched),
            Err(error) => return Err(error),
        };
        let pid = pidfd_pid(&pidfd).await?.ok_or(OwnerError::NoSystemd)?;

        let system = self.system.connect().await?;
        let system_bus = bus_proxy(&system).await.map_err(OwnerError::SystemBus)?;
        let system_manager = name_owner(&system_bus, SYSTEMD)
            .await
            .map_err(OwnerError::SystemBus)?
            .ok_or(OwnerError::ManagerNotVouched)?;
        let root = credentials(&system_bus, &system_manager, OwnerError::SystemBus)
            .await?
            .and_then(|credentials| credentials.unix_user_id())
            .is_some_and(|uid| self.system.owners.contains(&uid));
        if !root {
            return Err(OwnerError::ManagerNotVouched);
        }
        let (path, id) = unit_of(&system, &system_manager, &pidfd)
            .await
            .map_err(|error| match error_name(&error).as_deref() {
                Some("org.freedesktop.DBus.Error.UnknownMethod") => OwnerError::SystemdTooOld,
                Some(_) => OwnerError::ManagerNotVouched,
                None => OwnerError::SystemBus(error),
            })?;
        if id != format!("user@{ours}.service") {
            return Err(OwnerError::ManagerNotVouched);
        }
        let main =
            main_pid(&system, &system_manager, &path)
                .await
                .map_err(|error| match error_name(&error) {
                    Some(_) => OwnerError::ManagerNotVouched,
                    None => OwnerError::SystemBus(error),
                })?;
        if main != Some(pid) {
            return Err(OwnerError::ManagerNotVouched);
        }
        Ok(())
    }
}

/// The bus's own interface, without a cache.
async fn bus_proxy(connection: &Connection) -> zbus::Result<DBusProxy<'static>> {
    DBusProxy::builder(connection)
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

/// The unique name that owns `name`, or `None` when nobody does.
async fn name_owner(
    bus: &DBusProxy<'_>,
    name: &'static str,
) -> zbus::Result<Option<OwnedUniqueName>> {
    let name = BusName::from(WellKnownName::from_static_str_unchecked(name));
    match bus.get_name_owner(name).await {
        Ok(owner) => Ok(Some(owner)),
        Err(fdo::Error::NameHasNoOwner(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The bus credentials of `name`, or `None` when it is gone (it left, or the bus no longer
/// knows its process). Other failures are wrapped with `failed`.
async fn credentials(
    bus: &DBusProxy<'_>,
    name: &OwnedUniqueName,
    failed: fn(zbus::Error) -> OwnerError,
) -> Result<Option<fdo::ConnectionCredentials>, OwnerError> {
    match bus
        .get_connection_credentials(BusName::from(name.as_ref()))
        .await
    {
        Ok(credentials) => Ok(Some(credentials)),
        Err(fdo::Error::NameHasNoOwner(_) | fdo::Error::UnixProcessIdUnknown(_)) => Ok(None),
        Err(error) => Err(failed(error.into())),
    }
}

/// The pidfd of the owner whose bus `credentials` these are, when it runs as user `ours`.
///
/// # Errors
///
/// [`OwnerError::OtherUser`] when the bus names another user or none, [`OwnerError::NoProcessFd`]
/// when it gives no pidfd.
fn owner_process(
    credentials: fdo::ConnectionCredentials,
    ours: u32,
) -> Result<zbus::OwnedFd, OwnerError> {
    if credentials.unix_user_id() != Some(ours) {
        return Err(OwnerError::OtherUser {
            uid: credentials.unix_user_id(),
        });
    }
    credentials.into_process_fd().ok_or(OwnerError::NoProcessFd)
}

/// The process id `pidfd` pins, in our pid namespace, from `/proc/self/fdinfo` (read on a
/// blocking thread); `None` when the process is gone.
async fn pidfd_pid(pidfd: &zbus::OwnedFd) -> Result<Option<u32>, OwnerError> {
    let fd = pidfd
        .as_fd()
        .try_clone_to_owned()
        .map_err(|error| OwnerError::Internal(error.to_string()))?;
    tokio::task::spawn_blocking(move || {
        use std::os::fd::AsRawFd as _;
        let text = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", fd.as_raw_fd()))
            .map_err(|error| OwnerError::Internal(format!("/proc/self/fdinfo: {error}")))?;
        parse_fdinfo_pid(&text)
    })
    .await
    .map_err(|error| OwnerError::Internal(error.to_string()))?
}

/// The `Pid:` of a pidfd's fdinfo: `Some` for a live process, `None` for one that is gone
/// (`-1`).
fn parse_fdinfo_pid(text: &str) -> Result<Option<u32>, OwnerError> {
    let value = text
        .lines()
        .find_map(|line| line.strip_prefix("Pid:"))
        .ok_or_else(|| OwnerError::Internal("the bus's ProcessFD is not a pidfd".to_owned()))?
        .trim();
    if value == "-1" || value == "0" {
        return Ok(None);
    }
    value
        .parse::<u32>()
        .map(Some)
        .map_err(|_| OwnerError::Internal("a pidfd's fdinfo has no process id".to_owned()))
}

/// The unit of the process `pidfd` pins, as the manager at `destination` names it: its object
/// path and id.
async fn unit_of(
    connection: &Connection,
    destination: &OwnedUniqueName,
    pidfd: &zbus::OwnedFd,
) -> zbus::Result<(OwnedObjectPath, String)> {
    let manager = systemd_proxy(connection, destination, SYSTEMD_PATH, MANAGER).await?;
    let reply: Option<(OwnedObjectPath, String, Vec<u8>)> = manager
        .call_with_flags(
            "GetUnitByPIDFD",
            MethodFlags::NO_AUTO_START,
            &(Fd::from(pidfd.as_fd()),),
        )
        .await?;
    // `call_with_flags` returns `None` only for `NO_REPLY_EXPECTED`, which is not set.
    let (path, id, _invocation) = reply.ok_or(zbus::Error::InvalidReply)?;
    Ok((path, id))
}

/// What a failed read of the daemon's unit means.
fn unit_error(error: zbus::Error) -> OwnerError {
    match error_name(&error).as_deref() {
        Some(
            "org.freedesktop.DBus.Error.UnknownObject" | "org.freedesktop.systemd1.NoSuchUnit",
        ) => OwnerError::UnitGone,
        Some(
            "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner",
        ) => OwnerError::NoSystemd,
        _ => OwnerError::Systemd(error),
    }
}

/// The unit properties of the unit at `path` that the check reads (all but `MainPID`).
async fn unit_properties(
    connection: &Connection,
    destination: &OwnedUniqueName,
    path: &OwnedObjectPath,
) -> Result<unit::Properties, OwnerError> {
    let properties = systemd_proxy(connection, destination, path.clone(), PROPERTIES)
        .await
        .map_err(OwnerError::Systemd)?;
    let reply: Option<std::collections::HashMap<String, OwnedVariant>> = properties
        .call_with_flags("GetAll", MethodFlags::NO_AUTO_START, &(UNIT_INTERFACE,))
        .await
        .map_err(unit_error)?;
    let reply = reply.ok_or(OwnerError::Systemd(zbus::Error::InvalidReply))?;
    Ok(unit::Properties::from_map(reply))
}

/// The `MainPID` of the service unit at `path`; `None` when it is of the wrong type, and for
/// `0`, systemd's "no main process".
async fn main_pid(
    connection: &Connection,
    destination: &OwnedUniqueName,
    path: &OwnedObjectPath,
) -> zbus::Result<Option<u32>> {
    let properties = systemd_proxy(connection, destination, path.clone(), PROPERTIES).await?;
    let reply: Option<OwnedVariant> = properties
        .call_with_flags(
            "Get",
            MethodFlags::NO_AUTO_START,
            &(SERVICE_INTERFACE, "MainPID"),
        )
        .await?;
    Ok(reply
        .and_then(|value| u32::try_from(value).ok())
        .filter(|&pid| pid != 0))
}

/// A proxy to a manager's object at `path`, addressed to its checked unique name, without a
/// cache, so every read is a call.
async fn systemd_proxy<'p>(
    connection: &Connection,
    destination: &OwnedUniqueName,
    path: impl TryInto<zbus::ObjectPath<'p>, Error: Into<zbus::Error>>,
    interface: &'static str,
) -> zbus::Result<Proxy<'p>> {
    zbus::proxy::Builder::<Proxy<'p>>::new(connection)
        .destination(destination.to_owned())
        .path(path)
        .interface(interface)
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

/// Checks every unit file in `paths` against `files`, on a blocking thread.
async fn check_files(files: UnitFiles, paths: Vec<String>) -> Result<(), OwnerError> {
    tokio::task::spawn_blocking(move || {
        for path in paths {
            if let Err(reason) = files::check_unit_file(&files::RealFs, &files, &path) {
                tracing::debug!(path, reason = %reason, "a unit file of the daemon is not trusted");
                return Err(OwnerError::UntrustedFile {
                    path: PathBuf::from(path),
                    reason,
                });
            }
        }
        Ok(())
    })
    .await
    .map_err(|error| OwnerError::Internal(error.to_string()))?
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    #[test]
    fn the_development_variable_is_read_only_when_it_is_exactly_1() {
        for value in [
            None,
            Some("0"),
            Some(""),
            Some("yes"),
            Some("1 "),
            Some("true"),
        ] {
            assert!(
                OwnerCheck::from_environment(value.map(OsStr::new)).is_checked(),
                "{value:?}"
            );
        }
    }

    #[cfg(all(debug_assertions, feature = "dev-unchecked-daemon"))]
    #[test]
    fn a_development_build_skips_the_check_when_asked() {
        assert!(!OwnerCheck::from_environment(Some(OsStr::new("1"))).is_checked());
        assert!(!OwnerCheck::unchecked_for_development().is_checked());
    }

    /// A release build, and a debug build without the `dev-unchecked-daemon` feature (or a
    /// release build a packager gave debug assertions), never skip it.
    #[cfg(not(all(debug_assertions, feature = "dev-unchecked-daemon")))]
    #[test]
    fn a_build_without_the_development_feature_never_skips_the_check() {
        assert!(OwnerCheck::from_environment(Some(OsStr::new("1"))).is_checked());
    }

    #[test]
    fn an_owner_without_a_pidfd_fails_closed() {
        // A bus that knows the user but gives no `ProcessFD` (dbus-daemon before 1.15.8, a
        // kernel before 6.5): no bare process id is used instead.
        let credentials = fdo::ConnectionCredentials::default()
            .set_unix_user_id(1000)
            .set_process_id(4242);
        assert!(matches!(
            owner_process(credentials, 1000),
            Err(OwnerError::NoProcessFd)
        ));
    }

    #[test]
    fn an_owner_of_another_user_or_none_fails_closed() {
        let pidfd = || {
            let pid = rustix::process::getpid();
            zbus::OwnedFd::from(
                rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty()).unwrap(),
            )
        };
        let other = fdo::ConnectionCredentials::default()
            .set_unix_user_id(0)
            .set_process_fd(pidfd());
        assert!(matches!(
            owner_process(other, 1000),
            Err(OwnerError::OtherUser { uid: Some(0) })
        ));
        let unknown = fdo::ConnectionCredentials::default().set_process_fd(pidfd());
        assert!(matches!(
            owner_process(unknown, 1000),
            Err(OwnerError::OtherUser { uid: None })
        ));
        let ours = fdo::ConnectionCredentials::default()
            .set_unix_user_id(1000)
            .set_process_fd(pidfd());
        assert!(owner_process(ours, 1000).is_ok());
    }

    #[test]
    fn a_pidfds_process_id_comes_from_its_fdinfo() {
        let live = "pos:\t0\nflags:\t02000002\nmnt_id:\t15\nino:\t1057\nPid:\t4242\nNSpid:\t4242\n";
        assert_eq!(parse_fdinfo_pid(live).unwrap(), Some(4242));
        // The process is gone (Linux writes -1; 0 when it is in no namespace of ours).
        assert_eq!(parse_fdinfo_pid("Pid:\t-1\nNSpid:\t-1\n").unwrap(), None);
        assert_eq!(parse_fdinfo_pid("Pid:\t0\n").unwrap(), None);
        // Not a pidfd, or a value of the wrong shape: the check could not be made.
        for text in ["pos:\t0\nflags:\t02\n", "Pid:\tx\n", "Pid:\t-2\n", ""] {
            assert!(
                matches!(parse_fdinfo_pid(text), Err(OwnerError::Internal(_))),
                "{text:?}"
            );
        }
    }

    #[tokio::test]
    async fn our_own_pidfd_names_our_process() {
        let pid = rustix::process::getpid();
        let pidfd = zbus::OwnedFd::from(
            rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty()).unwrap(),
        );
        assert_eq!(
            pidfd_pid(&pidfd).await.unwrap(),
            Some(pid.as_raw_nonzero().get().unsigned_abs())
        );
    }

    #[test]
    fn the_system_rules_are_the_system_folders_and_root() {
        assert_eq!(SystemBus::system().owners, [0]);
        assert_eq!(SystemBus::system().address, None);
        let files = UnitFiles::system();
        assert_eq!(files.owners(), [0]);
        assert_eq!(
            files.folders(),
            [
                PathBuf::from("/etc/systemd/user"),
                PathBuf::from("/usr/local/lib/systemd/user"),
                PathBuf::from("/usr/lib/systemd/user"),
            ]
        );
        assert!(OwnerCheck::systemd().is_checked());
    }
}
