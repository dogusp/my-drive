//! The client side of the daemon's interface: starting the daemon, the client the window and the
//! CLI call it through once its owner is checked ([`crate::OwnerCheck`]), and a watch on whether
//! it runs.

use std::{
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use futures_core::Stream;
use zbus::{
    Connection, OwnedVariant, Proxy,
    fdo::{self, DBusProxy, NameOwnerChangedStream, StartServiceReply},
    names::{BusName, OwnedUniqueName, WellKnownName},
    proxy,
    proxy::{CacheProperties, MethodFlags},
};

use crate::{
    BUS_NAME, CheckedOwner, Error, INTERFACE, OBJECT_PATH, OwnerCheck, OwnerError,
    error::{SERVICE_ANSWERS, error_name},
};

/// The standard interface every property read goes through.
const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";

/// The daemon's interface as its clients see it.
///
/// The `proxy` macro turns this trait into [`DaemonProxy`], a proxy with a property cache and
/// change streams. It has no default destination: [`DaemonClient::proxy`] addresses it to the
/// checked owner, and only the tests of the daemon itself address the well-known name. The trait
/// itself is not meant to be implemented.
#[proxy(
    interface = "io.github.dogusp.MyDrive.Daemon1",
    default_path = "/io/github/dogusp/MyDrive/Daemon"
)]
pub trait Daemon {
    /// The daemon's version, as in its `Cargo.toml`. It never changes while a daemon runs.
    #[zbus(property(emits_changed_signal = "const"))]
    fn version(&self) -> zbus::Result<String>;
}

/// Whether [`connect`] may make the bus start the daemon through D-Bus activation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Activation {
    /// The bus starts the daemon if it is not running ([`start_daemon`]): the window and the CLI
    /// when the user asks for something.
    #[default]
    Allow,
    /// Nothing is started: when no daemon runs, [`connect`] fails with [`Error::NotRunning`].
    Never,
}

/// What [`start_daemon`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Started {
    /// The bus started the daemon, which now owns its name.
    Started,
    /// A program already owned the daemon's name; nothing was started. Whether it is our
    /// daemon is for [`OwnerCheck::check`] to say.
    AlreadyRunning,
}

/// Asks the bus to start the daemon through D-Bus activation (`StartServiceByName`), and waits
/// until its name has an owner. The question goes to the bus alone: nothing is sent to whoever
/// owns the name, which has not been checked yet.
///
/// # Errors
///
/// - [`Error::NotRunning`] when the bus has nothing to start: no daemon is installed as a
///   D-Bus service for this session (`ServiceUnknown`, and the name is not among the bus's
///   activatable names) and nobody owns the name. A name owned without a service file (a daemon
///   started by hand) is [`Started::AlreadyRunning`].
/// - [`Error::ActivationFailed`] when the start failed: dbus-daemon's `Spawn.*`, a
///   `org.freedesktop.systemd1.*` error when systemd starts the service, dbus-broker's
///   `NameHasNoOwner` ("Could not activate remote peer …"), or `ServiceUnknown` for a name the
///   bus lists as activatable (dbus-broker's answer to `StartServiceByName` when the unit
///   fails).
/// - [`Error::Refused`] for the bus's other errors, [`Error::Call`] when the call failed on our
///   side.
pub async fn start_daemon(connection: &Connection) -> Result<Started, Error> {
    let bus = DBusProxy::builder(connection)
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(Error::Proxy)?;
    let name = WellKnownName::from_static_str_unchecked(BUS_NAME);
    match bus.start_service_by_name(name.clone(), 0).await {
        Ok(StartServiceReply::Success) => Ok(Started::Started),
        Ok(StartServiceReply::AlreadyRunning) => Ok(Started::AlreadyRunning),
        Err(error) => {
            let error = zbus::Error::from(error);
            if error_name(&error).is_none_or(|name| name.as_str() != SERVICE_UNKNOWN) {
                return Err(start_error(error));
            }
            // "Unknown" says too little on its own: dbus-daemon looks for a service file before
            // it looks at the name, so a daemon started by hand with none installed is unknown
            // to it; and dbus-broker answers a unit that failed to start the same way.
            let owned = bus
                .name_has_owner(BusName::from(name))
                .await
                .map_err(|error| start_error(error.into()))?;
            let activatable = !owned
                && bus
                    .list_activatable_names()
                    .await
                    .map_err(|error| start_error(error.into()))?
                    .iter()
                    .any(|activatable| activatable.as_str() == BUS_NAME);
            unknown_service(error, owned, activatable)
        }
    }
}

/// The error name of a `StartServiceByName` that found nothing to start, or a start that failed
/// (dbus-broker).
const SERVICE_UNKNOWN: &str = "org.freedesktop.DBus.Error.ServiceUnknown";

/// What a `ServiceUnknown` answer to `StartServiceByName` means, from whether the name has an
/// owner now and whether the bus lists it as activatable: a running owner is
/// [`Started::AlreadyRunning`], an activatable name a failed start, anything else nothing
/// installed.
fn unknown_service(error: zbus::Error, owned: bool, activatable: bool) -> Result<Started, Error> {
    if owned {
        Ok(Started::AlreadyRunning)
    } else if activatable {
        Err(Error::ActivationFailed(error))
    } else {
        Err(Error::NotRunning)
    }
}

/// Maps the error of `StartServiceByName`, which the bus itself answers, by name:
///
/// - `ServiceUnknown`: [`Error::NotRunning`], nothing to start;
/// - `NameHasNoOwner`, `Spawn.*` and `org.freedesktop.systemd1.*`: [`Error::ActivationFailed`];
/// - any other `org.freedesktop.DBus.Error.*`: [`Error::Refused`];
/// - everything else (local failures): [`Error::Call`].
fn start_error(error: zbus::Error) -> Error {
    let Some(name) = error_name(&error) else {
        return Error::Call(error);
    };
    match name.as_str() {
        "org.freedesktop.DBus.Error.ServiceUnknown" => Error::NotRunning,
        "org.freedesktop.DBus.Error.NameHasNoOwner" => Error::ActivationFailed(error),
        name if name.starts_with(SPAWN_ERRORS) || name.starts_with(SYSTEMD_ERRORS) => {
            Error::ActivationFailed(error)
        }
        name if name.starts_with(BUS_ERRORS) => Error::Refused(error),
        _ => Error::Call(error),
    }
}

/// A client of the daemon, pinned to an owner that passed an [`OwnerCheck`]: every call goes to
/// that owner's unique name, never to the well-known name, so a program that takes the name
/// later receives nothing. Calls to a unique name never start anything.
#[derive(Debug, Clone)]
pub struct DaemonClient {
    /// `org.freedesktop.DBus.Properties` on the daemon's object, without a cache, so every
    /// read is a call.
    properties: Proxy<'static>,
    owner: CheckedOwner,
}

impl DaemonClient {
    /// A client for `owner` on `connection`, which must be connected to the bus `owner` was
    /// checked on. Makes no call yet.
    ///
    /// # Errors
    ///
    /// [`Error::NotOurs`] with [`OwnerError::OtherBus`] when `owner` was checked on another
    /// bus; [`Error::Proxy`] when the proxy cannot be created on the connection.
    pub async fn new(connection: &Connection, owner: CheckedOwner) -> Result<Self, Error> {
        if !owner.is_on(connection) {
            return Err(Error::NotOurs(OwnerError::OtherBus));
        }
        let properties = zbus::proxy::Builder::<Proxy<'static>>::new(connection)
            .destination(owner.unique_name().to_owned())
            .path(OBJECT_PATH)
            .interface(PROPERTIES_INTERFACE)
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .map_err(Error::Proxy)?;
        Ok(Self { properties, owner })
    }

    /// The connection the client calls through.
    #[must_use]
    pub fn connection(&self) -> &Connection {
        self.properties.connection()
    }

    /// The checked owner every call goes to.
    #[must_use]
    pub fn owner(&self) -> &CheckedOwner {
        &self.owner
    }

    /// A [`DaemonProxy`] addressed to the checked owner, with zbus's property cache and change
    /// streams.
    ///
    /// # Errors
    ///
    /// [`Error::Proxy`] when the proxy cannot be created.
    pub async fn proxy(&self) -> Result<DaemonProxy<'static>, Error> {
        DaemonProxy::new(self.connection(), self.owner.unique_name().to_owned())
            .await
            .map_err(Error::Proxy)
    }

    /// The daemon's version, as in its `Cargo.toml`.
    ///
    /// # Errors
    ///
    /// - [`Error::NotRunning`] when the checked owner is gone.
    /// - [`Error::Refused`] when the bus refused or failed the call itself.
    /// - [`Error::Call`] when the daemon answered with an error or the call failed on our side.
    pub async fn version(&self) -> Result<String, Error> {
        self.property("Version").await
    }

    /// Reads a property of [`INTERFACE`]. A call to a unique name cannot start anything; the
    /// flag says so to the bus as well.
    async fn property<T>(&self, name: &str) -> Result<T, Error>
    where
        T: TryFrom<OwnedVariant>,
        T::Error: Into<zbus::Error>,
    {
        let reply: Option<OwnedVariant> = self
            .properties
            .call_with_flags("Get", MethodFlags::NO_AUTO_START, &(INTERFACE, name))
            .await
            .map_err(call_error)?;
        // `call_with_flags` returns `None` only for `NO_REPLY_EXPECTED`, which we never set.
        let value = reply.ok_or(Error::Call(zbus::Error::InvalidReply))?;
        T::try_from(value).map_err(|error| Error::Call(error.into()))
    }
}

/// The bus's error names, all under this prefix.
const BUS_ERRORS: &str = "org.freedesktop.DBus.Error.";

/// dbus-daemon's errors for a program it could not start.
const SPAWN_ERRORS: &str = "org.freedesktop.DBus.Error.Spawn.";

/// systemd's errors, which the bus passes on when it starts a service through systemd.
const SYSTEMD_ERRORS: &str = "org.freedesktop.systemd1.";

/// The bus's answer when the daemon disconnected during the call or did not answer in time:
/// about the daemon, not a refusal.
const NO_REPLY: &str = "org.freedesktop.DBus.Error.NoReply";

/// Maps the error of a call to the checked owner to who answered and why.
///
/// zbus keeps the name of an error reply but, for the bus's own names, not the reply itself, so
/// the mapping goes by name; it holds because the daemon's own errors are named under
/// [`crate::ERROR_PREFIX`] (see the crate's "Error names"):
///
/// - `ServiceUnknown` (dbus-daemon) and `NameHasNoOwner` (dbus-broker): [`Error::NotRunning`],
///   the owner's unique name is gone;
/// - [`crate::NOT_ALLOWED`]: [`Error::NotAllowed`], the daemon did not take us for its own;
/// - the answers of [`SERVICE_ANSWERS`] and `NoReply`: [`Error::Call`];
/// - any other `org.freedesktop.DBus.Error.*`: [`Error::Refused`];
/// - everything else (the daemon's own errors, local failures, timeouts): [`Error::Call`].
fn call_error(error: zbus::Error) -> Error {
    let Some(name) = error_name(&error) else {
        return Error::Call(error);
    };
    match name.as_str() {
        "org.freedesktop.DBus.Error.ServiceUnknown"
        | "org.freedesktop.DBus.Error.NameHasNoOwner" => Error::NotRunning,
        crate::NOT_ALLOWED => Error::NotAllowed(error),
        name if name == NO_REPLY || SERVICE_ANSWERS.contains(&name) => Error::Call(error),
        name if name.starts_with(BUS_ERRORS) => Error::Refused(error),
        _ => Error::Call(error),
    }
}

/// Connects to the session bus, starts the daemon when `activation` allows it, checks who owns
/// its name with `check` and returns a client pinned to that owner: what the CLI does before
/// anything else.
///
/// # Errors
///
/// [`Error::SessionBus`] when the session bus cannot be reached; the errors of [`start_daemon`]
/// with [`Activation::Allow`]; [`Error::NotRunning`] when nobody owns the name;
/// [`Error::NotOurs`] when its owner failed the check; [`Error::Proxy`] when the client cannot
/// be created; [`Error::TimedOut`] when all of it took more than 25 seconds.
pub async fn connect(check: &OwnerCheck, activation: Activation) -> Result<DaemonClient, Error> {
    tokio::time::timeout(CONNECT_TIMEOUT, async {
        let connection = Connection::session().await.map_err(Error::SessionBus)?;
        connect_unbounded(&connection, check, activation).await
    })
    .await
    .unwrap_or(Err(Error::TimedOut))
}

/// How long [`connect`] and [`connect_on`] may take as a whole: the bus's own activation
/// timeout, which bounds the start, and the owner check's five seconds well inside it.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(25);

/// [`connect`] on a connection already made, bounded the same way.
///
/// # Errors
///
/// As [`connect`], without [`Error::SessionBus`].
pub async fn connect_on(
    connection: &Connection,
    check: &OwnerCheck,
    activation: Activation,
) -> Result<DaemonClient, Error> {
    connect_on_within(connection, check, activation, CONNECT_TIMEOUT).await
}

/// [`connect_on`] within `limit`.
async fn connect_on_within(
    connection: &Connection,
    check: &OwnerCheck,
    activation: Activation,
    limit: Duration,
) -> Result<DaemonClient, Error> {
    tokio::time::timeout(limit, connect_unbounded(connection, check, activation))
        .await
        .unwrap_or(Err(Error::TimedOut))
}

async fn connect_unbounded(
    connection: &Connection,
    check: &OwnerCheck,
    activation: Activation,
) -> Result<DaemonClient, Error> {
    if activation == Activation::Allow {
        start_daemon(connection).await?;
    }
    let owner = check
        .check(connection, None)
        .await
        .map_err(|error| match error {
            OwnerError::NotRunning => Error::NotRunning,
            other => Error::NotOurs(other),
        })?;
    DaemonClient::new(connection, owner).await
}

/// Watches who owns [`BUS_NAME`] on the bus of `connection`: the stream yields the current
/// owner's unique name first (`None` when no daemon runs), then each change, and ends when the
/// connection closes. It never starts the daemon.
///
/// The bus's owner-change signal is subscribed to before the current owner is asked for, so
/// no change between the two is missed; a value equal to the previous one is not repeated.
///
/// # Errors
///
/// [`Error::Watch`] when the subscription or the question to the bus fails.
pub async fn watch_owner(connection: &Connection) -> Result<OwnerStream, Error> {
    let bus = DBusProxy::new(connection).await.map_err(Error::Watch)?;
    let changes = bus
        .receive_name_owner_changed_with_args(&[(0, BUS_NAME)])
        .await
        .map_err(Error::Watch)?;
    let name = BusName::from(WellKnownName::from_static_str_unchecked(BUS_NAME));
    let current = match bus.get_name_owner(name).await {
        Ok(owner) => Some(owner),
        Err(fdo::Error::NameHasNoOwner(_)) => None,
        Err(error) => return Err(Error::Watch(error.into())),
    };
    Ok(OwnerStream {
        first_pending: true,
        last: current,
        changes,
    })
}

/// The owners of [`BUS_NAME`] over time, from [`watch_owner`]: `Some(unique name)` while a
/// daemon owns the name, `None` while none does.
pub struct OwnerStream {
    /// Whether `last` still holds the owner found when the watch started, not yet yielded.
    first_pending: bool,
    /// The owner last yielded (or about to be, see `first_pending`), so repeats are skipped.
    last: Option<OwnedUniqueName>,
    changes: NameOwnerChangedStream,
}

impl std::fmt::Debug for OwnerStream {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OwnerStream")
            .field("last", &self.last)
            .finish_non_exhaustive()
    }
}

impl Stream for OwnerStream {
    type Item = Option<OwnedUniqueName>;

    fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.first_pending {
            this.first_pending = false;
            return Poll::Ready(Some(this.last.clone()));
        }
        loop {
            let Some(signal) = std::task::ready!(Pin::new(&mut this.changes).poll_next(context))
            else {
                return Poll::Ready(None);
            };
            // The match rule already filters on the name and the bus driver is the sender; a
            // signal whose arguments do not parse cannot come from the bus and is skipped.
            let Ok(arguments) = signal.args() else {
                continue;
            };
            if arguments.name().as_str() != BUS_NAME {
                continue;
            }
            let owner: Option<OwnedUniqueName> = arguments
                .new_owner()
                .as_ref()
                .map(|name| OwnedUniqueName::from(name.to_owned()));
            if this.last == owner {
                continue;
            }
            this.last.clone_from(&owner);
            return Poll::Ready(Some(owner));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{Error, SERVICE_UNKNOWN, Started, call_error, start_error, unknown_service};

    /// An error reply with `name`, as zbus gives it to a caller.
    fn reply(name: &str) -> zbus::Error {
        let call = zbus::message::Message::method_call("/", "Get")
            .destination("io.github.dogusp.MyDrive.Daemon")
            .build(&())
            .unwrap();
        let reply = zbus::message::Message::error(&call.header(), name)
            .build(&("a message from the bus",))
            .unwrap();
        zbus::Error::from(reply)
    }

    fn kind(error: &Error) -> &'static str {
        match error {
            Error::NotRunning => "NotRunning",
            Error::ActivationFailed(_) => "ActivationFailed",
            Error::Refused(_) => "Refused",
            Error::Call(_) => "Call",
            Error::NotAllowed(_) => "NotAllowed",
            other => panic!("{other:?}"),
        }
    }

    /// The bus's own message stays with the error.
    fn keeps_the_message(name: &str, error: &Error) {
        if let Error::ActivationFailed(source)
        | Error::Refused(source)
        | Error::Call(source)
        | Error::NotAllowed(source) = error
        {
            assert!(
                source.to_string().contains("a message from the bus"),
                "{name}: {source}"
            );
        }
    }

    /// Error names `StartServiceByName` is answered with, by dbus-daemon and dbus-broker, and
    /// what they map to.
    const START_CASES: &[(&str, &str)] = &[
        ("org.freedesktop.DBus.Error.ServiceUnknown", "NotRunning"),
        (
            "org.freedesktop.DBus.Error.NameHasNoOwner",
            "ActivationFailed",
        ),
        (
            "org.freedesktop.DBus.Error.Spawn.ChildExited",
            "ActivationFailed",
        ),
        (
            "org.freedesktop.DBus.Error.Spawn.ChildSignaled",
            "ActivationFailed",
        ),
        (
            "org.freedesktop.DBus.Error.Spawn.ExecFailed",
            "ActivationFailed",
        ),
        (
            "org.freedesktop.DBus.Error.Spawn.ServiceNotFound",
            "ActivationFailed",
        ),
        (
            "org.freedesktop.DBus.Error.Spawn.FailedToSetup",
            "ActivationFailed",
        ),
        ("org.freedesktop.systemd1.UnitMasked", "ActivationFailed"),
        ("org.freedesktop.systemd1.NoSuchUnit", "ActivationFailed"),
        (
            "org.freedesktop.systemd1.TransactionIsDestructive",
            "ActivationFailed",
        ),
        ("org.freedesktop.DBus.Error.AccessDenied", "Refused"),
        ("org.freedesktop.DBus.Error.LimitsExceeded", "Refused"),
        ("org.freedesktop.DBus.Error.NoMemory", "Refused"),
        ("org.freedesktop.DBus.Error.TimedOut", "Refused"),
        ("org.freedesktop.DBus.Error.Failed", "Refused"),
        // The bus answers StartServiceByName itself: even these are its own.
        ("org.freedesktop.DBus.Error.UnknownMethod", "Refused"),
        ("org.freedesktop.DBus.Error.InvalidArgs", "Refused"),
        ("io.github.dogusp.MyDrive.Error.Failed", "Call"),
    ];

    /// `connect_on` is bounded as a whole: here a system manager that never answers holds the
    /// owner check, whose own bound is set far beyond the connect's.
    #[tokio::test]
    async fn connecting_is_bounded_as_a_whole() {
        use my_drive_test_bus::{Answer, FakeSystemd, TestBus};

        use crate::{DaemonInterface, OwnerCheck, SystemBus, UnitFiles};

        let bus = TestBus::builder().start_or_fail();
        let system_bus = TestBus::builder().start_or_fail();
        let _user_manager = FakeSystemd::serve(&bus, Answer::NoUnit).await.unwrap();
        let _system_manager = FakeSystemd::serve(&system_bus, Answer::Silent)
            .await
            .unwrap();
        let daemon = bus.connect().await.unwrap();
        let _registration = crate::serve(&daemon, DaemonInterface::new("1.0.0"))
            .await
            .unwrap();
        let client = bus.connect().await.unwrap();
        let check = OwnerCheck::systemd_trusting(
            UnitFiles::trusting([], []),
            SystemBus::at(system_bus.address(), [rustix::process::geteuid().as_raw()]),
        )
        .with_timeout(Duration::from_secs(60));
        let started = std::time::Instant::now();
        let result = super::connect_on_within(
            &client,
            &check,
            super::Activation::Never,
            Duration::from_millis(300),
        )
        .await;
        assert!(matches!(result, Err(Error::TimedOut)), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(super::CONNECT_TIMEOUT, Duration::from_secs(25));
    }

    /// `ServiceUnknown` is decided by the name's owner and the bus's activatable names: an
    /// owner first (a daemon started by hand), then an activatable name (dbus-broker's answer
    /// for a unit that failed), then nothing installed.
    #[test]
    fn an_unknown_service_is_decided_by_owner_and_activatable_names() {
        let unknown = || reply(SERVICE_UNKNOWN);
        for activatable in [false, true] {
            assert!(matches!(
                unknown_service(unknown(), true, activatable),
                Ok(Started::AlreadyRunning)
            ));
        }
        let failed = unknown_service(unknown(), false, true).unwrap_err();
        assert_eq!(kind(&failed), "ActivationFailed");
        keeps_the_message(SERVICE_UNKNOWN, &failed);
        assert_eq!(
            kind(&unknown_service(unknown(), false, false).unwrap_err()),
            "NotRunning"
        );
    }

    #[test]
    fn start_errors_map_to_typed_errors() {
        for &(name, expected) in START_CASES {
            let mapped = start_error(reply(name));
            assert_eq!(kind(&mapped), expected, "{name}");
            keeps_the_message(name, &mapped);
        }
    }

    /// Error names a call to the checked owner is answered with, and what they map to.
    const CALL_CASES: &[(&str, &str)] = &[
        // The owner's unique name is gone: dbus-daemon, dbus-broker.
        ("org.freedesktop.DBus.Error.ServiceUnknown", "NotRunning"),
        ("org.freedesktop.DBus.Error.NameHasNoOwner", "NotRunning"),
        ("org.freedesktop.DBus.Error.AccessDenied", "Refused"),
        ("org.freedesktop.DBus.Error.LimitsExceeded", "Refused"),
        ("org.freedesktop.DBus.Error.NoMemory", "Refused"),
        ("org.freedesktop.DBus.Error.TimedOut", "Refused"),
        ("org.freedesktop.DBus.Error.Failed", "Refused"),
        ("org.freedesktop.DBus.Error.Spawn.ChildExited", "Refused"),
        ("org.freedesktop.DBus.Error.NoReply", "Call"),
        ("org.freedesktop.DBus.Error.UnknownProperty", "Call"),
        ("org.freedesktop.DBus.Error.UnknownMethod", "Call"),
        ("org.freedesktop.DBus.Error.UnknownObject", "Call"),
        ("org.freedesktop.DBus.Error.UnknownInterface", "Call"),
        ("org.freedesktop.DBus.Error.InvalidArgs", "Call"),
        ("io.github.dogusp.MyDrive.Error.Unknown", "Call"),
        ("io.github.dogusp.MyDrive.Error.Failed", "Call"),
        ("io.github.dogusp.MyDrive.Error.NotAllowed", "NotAllowed"),
        ("org.freedesktop.systemd1.NoSuchUnit", "Call"),
    ];

    #[test]
    fn call_errors_map_to_typed_errors() {
        for &(name, expected) in CALL_CASES {
            let mapped = call_error(reply(name));
            assert_eq!(kind(&mapped), expected, "{name}");
            keeps_the_message(name, &mapped);
        }
    }

    #[test]
    fn local_failures_are_call_errors() {
        assert!(matches!(
            call_error(zbus::Error::InvalidReply),
            Error::Call(_)
        ));
        assert!(matches!(
            start_error(zbus::Error::InputOutput(
                std::io::Error::from(std::io::ErrorKind::TimedOut).into()
            )),
            Error::Call(_)
        ));
    }

    use zbus::proxy::Defaults;

    /// The generated proxy has the published interface and path, and no destination of its own:
    /// it is addressed to a checked owner or, in the daemon's tests, explicitly.
    #[test]
    fn the_proxy_has_the_published_names_and_no_default_destination() {
        use super::DaemonProxy;
        let interface = DaemonProxy::INTERFACE.as_ref().map(ToString::to_string);
        let path = DaemonProxy::PATH.as_ref().map(ToString::to_string);

        assert_eq!(interface.as_deref(), Some(crate::INTERFACE));
        assert_eq!(DaemonProxy::DESTINATION, &None);
        assert_eq!(path.as_deref(), Some(crate::OBJECT_PATH));
    }
}
