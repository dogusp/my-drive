//! The client side of the daemon's interface: the clients the window and the CLI call it
//! through, and a watch on whether it runs.

use std::{
    pin::Pin,
    task::{Context, Poll},
};

use futures_core::Stream;
use zbus::{
    Connection, OwnedVariant, Proxy,
    fdo::{self, DBusProxy, NameOwnerChangedStream},
    names::{BusName, OwnedUniqueName, WellKnownName},
    proxy,
    proxy::{CacheProperties, MethodFlags},
};

use crate::{
    BUS_NAME, Error, INTERFACE, OBJECT_PATH,
    error::{SERVICE_ANSWERS, error_name},
};

/// The standard interface every property read goes through.
const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";

/// The daemon's interface as its clients see it.
///
/// The `proxy` macro turns this trait into [`DaemonProxy`], a proxy with a property cache and
/// change streams whose calls always allow D-Bus activation; [`DaemonClient`] is the client that
/// can refuse it. The trait itself is not meant to be implemented.
#[proxy(
    interface = "io.github.dogusp.MyDrive.Daemon1",
    default_service = "io.github.dogusp.MyDrive.Daemon",
    default_path = "/io/github/dogusp/MyDrive/Daemon"
)]
pub trait Daemon {
    /// The daemon's version, as in its `Cargo.toml`. It never changes while a daemon runs.
    #[zbus(property(emits_changed_signal = "const"))]
    fn version(&self) -> zbus::Result<String>;
}

/// Whether a call may make the bus start the daemon through D-Bus activation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Activation {
    /// The bus starts the daemon if it is not running: the window and the CLI when the user
    /// asks for something.
    #[default]
    Allow,
    /// Every call and property read carries the `NO_AUTO_START` flag: when no daemon runs it
    /// fails with [`Error::NotRunning`] and nothing is started. For a window that only shows
    /// whether the daemon runs, and for checks that must not start it.
    Never,
}

impl Activation {
    fn flags(self) -> MethodFlags {
        match self {
            Self::Allow => MethodFlags::empty(),
            Self::Never => MethodFlags::NO_AUTO_START,
        }
    }
}

/// A client of the daemon that honours an [`Activation`] choice on every call.
///
/// Unlike [`DaemonProxy`], whose calls always allow activation, every call and property read
/// made through it carries the flags its [`Activation`] asks for, and its errors are typed:
/// [`Error::NotRunning`] when no daemon runs and none was started.
#[derive(Debug, Clone)]
pub struct DaemonClient {
    /// `org.freedesktop.DBus.Properties` on the daemon's object, without a cache, so every
    /// read is a call that carries our flags.
    properties: Proxy<'static>,
    activation: Activation,
}

impl DaemonClient {
    /// Creates a client on `connection`. Makes no call yet.
    ///
    /// # Errors
    ///
    /// [`Error::Proxy`] when the proxy cannot be created on the connection.
    pub async fn new(connection: &Connection, activation: Activation) -> Result<Self, Error> {
        let properties = zbus::proxy::Builder::<Proxy<'static>>::new(connection)
            .destination(BUS_NAME)
            .path(OBJECT_PATH)
            .interface(PROPERTIES_INTERFACE)
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .map_err(Error::Proxy)?;
        Ok(Self {
            properties,
            activation,
        })
    }

    /// The connection the client calls through.
    #[must_use]
    pub fn connection(&self) -> &Connection {
        self.properties.connection()
    }

    /// Whether the client's calls may start the daemon.
    #[must_use]
    pub fn activation(&self) -> Activation {
        self.activation
    }

    /// The daemon's version, as in its `Cargo.toml`.
    ///
    /// # Errors
    ///
    /// - [`Error::NotRunning`] when no daemon runs and the bus did not start one: with
    ///   [`Activation::Never`], or with [`Activation::Allow`] when no daemon is installed as a
    ///   D-Bus service.
    /// - [`Error::ActivationFailed`] when the bus tried to start the daemon and the start
    ///   failed.
    /// - [`Error::Refused`] when the bus refused or failed the call itself.
    /// - [`Error::Call`] when the daemon answered with an error or the call failed on our side.
    pub async fn version(&self) -> Result<String, Error> {
        self.property("Version").await
    }

    /// Reads a property of [`INTERFACE`] with the client's flags.
    async fn property<T>(&self, name: &str) -> Result<T, Error>
    where
        T: TryFrom<OwnedVariant>,
        T::Error: Into<zbus::Error>,
    {
        let reply: Option<OwnedVariant> = self
            .properties
            .call_with_flags("Get", self.activation.flags(), &(INTERFACE, name))
            .await
            .map_err(|error| call_error(error, self.activation))?;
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

/// Maps the error of a call made with `activation` to who answered and why.
///
/// zbus keeps the name of an error reply but, for the bus's own names, not the reply itself, so
/// the mapping goes by name; it holds because the daemon's own errors are named under
/// [`crate::ERROR_PREFIX`] (see the crate's "Error names"):
///
/// - `ServiceUnknown`: [`Error::NotRunning`]. The bus has no service file for the name, or,
///   with [`Activation::Never`], nobody owns it.
/// - `NameHasNoOwner`: [`Error::NotRunning`] with [`Activation::Never`]; with
///   [`Activation::Allow`], [`Error::ActivationFailed`], since dbus-broker answers a failed
///   activation that way.
/// - `Spawn.*` and `org.freedesktop.systemd1.*`: [`Error::ActivationFailed`].
/// - The answers of [`SERVICE_ANSWERS`] and `NoReply`: [`Error::Call`].
/// - Any other `org.freedesktop.DBus.Error.*`: [`Error::Refused`].
/// - Everything else (the daemon's own errors, local failures, timeouts): [`Error::Call`].
fn call_error(error: zbus::Error, activation: Activation) -> Error {
    let Some(name) = error_name(&error) else {
        return Error::Call(error);
    };
    match (name.as_str(), activation) {
        ("org.freedesktop.DBus.Error.ServiceUnknown", _)
        | ("org.freedesktop.DBus.Error.NameHasNoOwner", Activation::Never) => Error::NotRunning,
        ("org.freedesktop.DBus.Error.NameHasNoOwner", Activation::Allow) => {
            Error::ActivationFailed(error)
        }
        (name, _) if name.starts_with(SPAWN_ERRORS) || name.starts_with(SYSTEMD_ERRORS) => {
            Error::ActivationFailed(error)
        }
        (name, _) if name == NO_REPLY || SERVICE_ANSWERS.contains(&name) => Error::Call(error),
        (name, _) if name.starts_with(BUS_ERRORS) => Error::Refused(error),
        _ => Error::Call(error),
    }
}

/// Connects to the session bus and returns a client whose calls may start the daemon
/// ([`Activation::Allow`]).
///
/// # Errors
///
/// [`Error::SessionBus`] when the session bus cannot be reached, [`Error::Proxy`] when the
/// client cannot be created on the connection.
pub async fn connect() -> Result<DaemonClient, Error> {
    connect_with(Activation::Allow).await
}

/// Connects to the session bus and returns a client whose calls follow `activation`.
///
/// # Errors
///
/// [`Error::SessionBus`] when the session bus cannot be reached, [`Error::Proxy`] when the
/// client cannot be created on the connection.
pub async fn connect_with(activation: Activation) -> Result<DaemonClient, Error> {
    let connection = Connection::session().await.map_err(Error::SessionBus)?;
    DaemonClient::new(&connection, activation).await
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
    use super::{Activation, DaemonProxy, Error, call_error};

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

    /// Error names as the buses send them, the activation of the call, and what they map to.
    const CASES: &[(&str, Activation, &str)] = {
        use Activation::{Allow, Never};
        &[
            (
                "org.freedesktop.DBus.Error.ServiceUnknown",
                Allow,
                "NotRunning",
            ),
            (
                "org.freedesktop.DBus.Error.ServiceUnknown",
                Never,
                "NotRunning",
            ),
            (
                "org.freedesktop.DBus.Error.NameHasNoOwner",
                Never,
                "NotRunning",
            ),
            (
                "org.freedesktop.DBus.Error.NameHasNoOwner",
                Allow,
                "ActivationFailed",
            ),
            (
                "org.freedesktop.DBus.Error.Spawn.ChildExited",
                Allow,
                "ActivationFailed",
            ),
            (
                "org.freedesktop.DBus.Error.Spawn.ChildSignaled",
                Allow,
                "ActivationFailed",
            ),
            (
                "org.freedesktop.DBus.Error.Spawn.ExecFailed",
                Allow,
                "ActivationFailed",
            ),
            (
                "org.freedesktop.DBus.Error.Spawn.ServiceNotFound",
                Allow,
                "ActivationFailed",
            ),
            (
                "org.freedesktop.DBus.Error.Spawn.FailedToSetup",
                Allow,
                "ActivationFailed",
            ),
            (
                "org.freedesktop.systemd1.UnitMasked",
                Allow,
                "ActivationFailed",
            ),
            (
                "org.freedesktop.systemd1.NoSuchUnit",
                Allow,
                "ActivationFailed",
            ),
            (
                "org.freedesktop.systemd1.TransactionIsDestructive",
                Allow,
                "ActivationFailed",
            ),
            ("org.freedesktop.DBus.Error.AccessDenied", Allow, "Refused"),
            ("org.freedesktop.DBus.Error.AccessDenied", Never, "Refused"),
            (
                "org.freedesktop.DBus.Error.LimitsExceeded",
                Allow,
                "Refused",
            ),
            ("org.freedesktop.DBus.Error.NoMemory", Allow, "Refused"),
            ("org.freedesktop.DBus.Error.NoReply", Allow, "Call"),
            ("org.freedesktop.DBus.Error.NoReply", Never, "Call"),
            ("io.github.dogusp.MyDrive.Error.Unknown", Never, "Call"),
            ("org.freedesktop.DBus.Error.TimedOut", Allow, "Refused"),
            ("org.freedesktop.DBus.Error.Failed", Allow, "Refused"),
            ("org.freedesktop.DBus.Error.UnknownProperty", Allow, "Call"),
            ("org.freedesktop.DBus.Error.UnknownMethod", Never, "Call"),
            ("org.freedesktop.DBus.Error.UnknownObject", Allow, "Call"),
            ("org.freedesktop.DBus.Error.UnknownInterface", Allow, "Call"),
            ("org.freedesktop.DBus.Error.InvalidArgs", Allow, "Call"),
            ("io.github.dogusp.MyDrive.Error.Failed", Allow, "Call"),
        ]
    };

    #[test]
    fn bus_errors_map_to_typed_errors() {
        for &(name, activation, expected) in CASES {
            let mapped = call_error(reply(name), activation);
            let kind = match &mapped {
                Error::NotRunning => "NotRunning",
                Error::ActivationFailed(_) => "ActivationFailed",
                Error::Refused(_) => "Refused",
                Error::Call(_) => "Call",
                other => panic!("{name}: {other:?}"),
            };
            assert_eq!(kind, expected, "{name} with {activation:?}");
            // The bus's own message stays with the error.
            if let Error::ActivationFailed(source) | Error::Refused(source) | Error::Call(source) =
                &mapped
            {
                assert!(
                    source.to_string().contains("a message from the bus"),
                    "{name}: {source}"
                );
            }
        }
    }

    #[test]
    fn local_failures_are_call_errors() {
        assert!(matches!(
            call_error(zbus::Error::InvalidReply, Activation::Allow),
            Error::Call(_)
        ));
        assert!(matches!(
            call_error(
                zbus::Error::InputOutput(std::io::Error::from(std::io::ErrorKind::TimedOut).into()),
                Activation::Never
            ),
            Error::Call(_)
        ));
    }
    use zbus::proxy::Defaults;

    #[test]
    fn the_proxy_is_addressed_to_the_published_names() {
        let interface = DaemonProxy::INTERFACE.as_ref().map(ToString::to_string);
        let destination = DaemonProxy::DESTINATION.as_ref().map(ToString::to_string);
        let path = DaemonProxy::PATH.as_ref().map(ToString::to_string);

        assert_eq!(interface.as_deref(), Some(crate::INTERFACE));
        assert_eq!(destination.as_deref(), Some(crate::BUS_NAME));
        assert_eq!(path.as_deref(), Some(crate::OBJECT_PATH));
    }
}
