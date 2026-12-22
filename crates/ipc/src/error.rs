//! The errors of this crate's own functions. Calls made through the generated
//! [`crate::DaemonProxy`] return [`zbus::Error`] instead, as zbus generates them.

/// What can go wrong when connecting to the daemon or serving its interface.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The D-Bus session bus could not be reached: `DBUS_SESSION_BUS_ADDRESS` is unset or wrong,
    /// or no bus runs in this session.
    #[error("cannot connect to the D-Bus session bus")]
    SessionBus(#[source] zbus::Error),

    /// The proxy for the daemon's interface could not be created on the connection.
    #[error("cannot create a proxy for the my-drive daemon")]
    Proxy(#[source] zbus::Error),

    /// Another process already owns [`crate::BUS_NAME`]: a daemon already runs in this session.
    #[error("the my-drive daemon is already running in this session")]
    AlreadyRunning,

    /// The daemon's object could not be registered at [`crate::OBJECT_PATH`].
    #[error("cannot register the daemon's D-Bus object")]
    Register(#[source] zbus::Error),

    /// The bus refused or failed the request for [`crate::BUS_NAME`] for a reason other than
    /// another owner.
    #[error("cannot request the daemon's bus name")]
    RequestName(#[source] zbus::Error),

    /// Releasing [`crate::BUS_NAME`] or removing the daemon's object failed.
    #[error("cannot release the daemon's bus name")]
    Release(#[source] zbus::Error),

    /// The bus says this connection did not own [`crate::BUS_NAME`] when it released it: the
    /// name was lost or released earlier, so it was not this release that freed it.
    #[error("the daemon's bus name was not owned by this connection when it was released")]
    NotOwner,

    /// No daemon runs and the bus did not start one: nobody owns [`crate::BUS_NAME`] (or the
    /// checked owner is gone), or [`crate::start_daemon`] was answered
    /// `org.freedesktop.DBus.Error.ServiceUnknown`: no daemon is installed as a D-Bus service
    /// (the bus has no service file for the name).
    #[error("the my-drive daemon is not running")]
    NotRunning,

    /// [`crate::start_daemon`] asked the bus to start the daemon and the start failed: the
    /// program could not be executed, or it exited or crashed before taking its name. The
    /// source is the bus's answer, with its message: dbus-daemon's
    /// `org.freedesktop.DBus.Error.Spawn.*`, a `org.freedesktop.systemd1.*` error when systemd
    /// starts the service, or dbus-broker's `org.freedesktop.DBus.Error.NameHasNoOwner`
    /// ("Could not activate remote peer …"), which is how it reports every failed activation.
    #[error("the bus could not start the my-drive daemon")]
    ActivationFailed(#[source] zbus::Error),

    /// The daemon refused a call that only our own window and CLI may make
    /// ([`crate::NOT_ALLOWED`]): it did not take the caller for ours (ARCHITECTURE §4, "Who may
    /// call"). The window says so in a dialog (DESIGN §4.5); the source carries the daemon's
    /// message.
    #[error("the my-drive daemon accepts this call only from its own window and CLI")]
    NotAllowed(#[source] zbus::Error),

    /// The owner of [`crate::BUS_NAME`] did not pass the [`crate::OwnerCheck`]: nothing is
    /// sent to it.
    #[error("the program that owns the daemon's name is not taken for the my-drive daemon")]
    NotOurs(#[source] crate::OwnerError),

    /// The bus refused or failed the call before the daemon saw it: an
    /// `org.freedesktop.DBus.Error.*` answer such as `AccessDenied` (its policy),
    /// `LimitsExceeded`, `NoMemory`, `TimedOut` or `Failed`. The answers a service's object
    /// server gives to a call it does not understand (`UnknownMethod`, `UnknownObject`,
    /// `UnknownInterface`, `UnknownProperty`, `PropertyReadOnly`, `InvalidArgs`,
    /// `InvalidSignature`, `NotSupported`) and `NoReply`, the bus's answer when the daemon
    /// disconnected during the call or did not answer in time, are [`Error::Call`] instead.
    #[error("the session bus refused the call to the my-drive daemon")]
    Refused(#[source] zbus::Error),

    /// The call reached the daemon and failed there, or failed on our side: the daemon's own
    /// error (named under [`crate::ERROR_PREFIX`]), an answer it gives to a call it does not
    /// understand (a daemon older than the client), the bus's `NoReply` (the daemon
    /// disconnected during the call or did not answer in time), a reply that does not match,
    /// the connection's method timeout, or the connection closing.
    #[error("a call to the my-drive daemon failed")]
    Call(#[source] zbus::Error),

    /// [`crate::connect`] or [`crate::connect_on`] did not finish within their 25 seconds: the
    /// bus or the daemon did not answer.
    #[error("connecting to the my-drive daemon took too long")]
    TimedOut,

    /// Watching who owns [`crate::BUS_NAME`] could not be set up.
    #[error("cannot watch the daemon's bus name")]
    Watch(#[source] zbus::Error),
}

/// The daemon's own answers to calls it refuses or cannot carry out, each named under
/// [`crate::ERROR_PREFIX`] (`io.github.dogusp.MyDrive.Error.<variant>`). The text is for logs
/// and people; clients decide by the name.
#[derive(Debug, Clone, PartialEq, Eq, zbus::DBusError)]
#[zbus(prefix = "io.github.dogusp.MyDrive.Error")]
#[non_exhaustive]
pub enum DaemonError {
    /// The caller is not admitted (another user, a sandbox or container, a process the daemon
    /// cannot read), or the call is one only our own window and CLI may make and the caller is
    /// not one of them (ARCHITECTURE §4, "Who may call"). [`crate::NOT_ALLOWED`].
    NotAllowed(String),
    /// No account has this id (or the id does not have an id's shape).
    UnknownAccount(String),
    /// No sign-in has this id, or it belongs to another connection.
    UnknownSignIn(String),
    /// No sign-out has this id, or it belongs to another connection.
    UnknownSignOut(String),
    /// An argument is out of its bounds: a malformed client id, an unknown provider, page or
    /// choice, a text too long.
    InvalidArgument(String),
    /// The account is signing in or signing out already; or the sign-in's page is not ready
    /// yet (`SignInAddress`); or the folder tree is being written on a disk that does not let it
    /// be read meanwhile (a home folder on a network): ask again in a moment.
    Busy(String),
    /// `BeginSignIn`: my-drive keeps as many accounts as it can (1,000); one has to be removed
    /// first (DESIGN §7.3).
    TooManyAccounts(String),
    /// `BeginSignIn`, `ReauthenticateAccount`, `SetClientId`: as many sign-ins run at once as
    /// my-drive allows (4), for all windows and the command line together; one has to end first
    /// (DESIGN §7.3).
    TooManySignIns(String),
    /// The account's tree has no folder with this id: it was deleted, it is not a folder, or it
    /// never existed.
    UnknownFolder(String),
    /// Nothing of the account's folder tree was read yet: `FolderTreeStatus` says why.
    TreeNotReady(String),
    /// The account has no sync folder, and the call is about one.
    NoSyncRoot(String),
    /// `FinishSetup`: the account has a sync folder, and nothing asks for another setup.
    HasSyncRoot(String),
    /// `FinishSetup`, `UseSyncRoot`, `AdoptReplacedDrive`: no check gave this token to this
    /// connection, or it was used or is too old. Check again.
    UnknownCheck(String),
    /// `SafetyStopFiles`: the account has no such safety stop any more.
    UnknownStop(String),
    /// `PrepareAdoptDrive`, `AdoptReplacedDrive`: the account's drive was not replaced.
    NotReplaced(String),
    /// Something on the daemon's side failed (its account list could not be written).
    Failed(String),
}

impl DaemonError {
    /// The daemon's error a reply carries, read from its name and message; `None` for any other
    /// reply.
    #[must_use]
    pub fn from_reply(name: &str, message: &str) -> Option<Self> {
        let message = message.to_owned();
        let variant = name.strip_prefix(crate::ERROR_PREFIX)?;
        Some(match variant {
            "NotAllowed" => Self::NotAllowed(message),
            "UnknownAccount" => Self::UnknownAccount(message),
            "UnknownSignIn" => Self::UnknownSignIn(message),
            "UnknownSignOut" => Self::UnknownSignOut(message),
            "InvalidArgument" => Self::InvalidArgument(message),
            "Busy" => Self::Busy(message),
            "TooManyAccounts" => Self::TooManyAccounts(message),
            "TooManySignIns" => Self::TooManySignIns(message),
            "UnknownFolder" => Self::UnknownFolder(message),
            "TreeNotReady" => Self::TreeNotReady(message),
            "NoSyncRoot" => Self::NoSyncRoot(message),
            "HasSyncRoot" => Self::HasSyncRoot(message),
            "UnknownCheck" => Self::UnknownCheck(message),
            "UnknownStop" => Self::UnknownStop(message),
            "NotReplaced" => Self::NotReplaced(message),
            "Failed" => Self::Failed(message),
            _ => return None,
        })
    }
}

impl Error {
    /// The daemon's own error behind [`Error::Call`] or [`Error::NotAllowed`], when the daemon
    /// answered with one of [`DaemonError`]'s names.
    #[must_use]
    pub fn daemon_error(&self) -> Option<DaemonError> {
        let (Self::Call(error) | Self::NotAllowed(error)) = self else {
            return None;
        };
        let zbus::Error::MethodError(name, message, _) = error else {
            return None;
        };
        DaemonError::from_reply(name.as_str(), message.as_deref().unwrap_or_default())
    }
}

/// The `org.freedesktop.DBus.Error.*` answers a service's own object server gives to a call it
/// does not understand: they come from the daemon, not the bus.
pub(crate) const SERVICE_ANSWERS: &[&str] = &[
    "org.freedesktop.DBus.Error.UnknownMethod",
    "org.freedesktop.DBus.Error.UnknownObject",
    "org.freedesktop.DBus.Error.UnknownInterface",
    "org.freedesktop.DBus.Error.UnknownProperty",
    "org.freedesktop.DBus.Error.PropertyReadOnly",
    "org.freedesktop.DBus.Error.InvalidArgs",
    "org.freedesktop.DBus.Error.InvalidSignature",
    "org.freedesktop.DBus.Error.NotSupported",
];

/// The D-Bus error name of `error`, when it is an error reply.
pub(crate) fn error_name(error: &zbus::Error) -> Option<String> {
    match error {
        zbus::Error::FDO(fdo_error) => Some(zbus::DBusError::name(&**fdo_error).to_string()),
        zbus::Error::MethodError(name, _, _) => Some(name.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{DaemonError, Error};
    use std::error::Error as _;

    /// Each of the daemon's errors goes out under its own name and is read back as itself.
    #[test]
    fn every_daemon_error_has_a_name_of_its_own() {
        let text = || "why".to_owned();
        let errors = [
            DaemonError::NotAllowed(text()),
            DaemonError::UnknownAccount(text()),
            DaemonError::UnknownSignIn(text()),
            DaemonError::UnknownSignOut(text()),
            DaemonError::InvalidArgument(text()),
            DaemonError::Busy(text()),
            DaemonError::TooManyAccounts(text()),
            DaemonError::TooManySignIns(text()),
            DaemonError::UnknownFolder(text()),
            DaemonError::TreeNotReady(text()),
            DaemonError::NoSyncRoot(text()),
            DaemonError::HasSyncRoot(text()),
            DaemonError::UnknownCheck(text()),
            DaemonError::UnknownStop(text()),
            DaemonError::NotReplaced(text()),
            DaemonError::Failed(text()),
        ];
        let mut names = std::collections::HashSet::new();
        for error in errors {
            let name = zbus::DBusError::name(&error).to_string();
            assert!(name.starts_with(crate::ERROR_PREFIX), "{name}");
            assert_eq!(DaemonError::from_reply(&name, "why"), Some(error));
            assert!(names.insert(name));
        }
        assert_eq!(
            DaemonError::from_reply("io.github.dogusp.MyDrive.Error.FromTheFuture", ""),
            None
        );
    }

    #[test]
    fn messages_name_the_failure_and_keep_the_cause() {
        let error = Error::SessionBus(zbus::Error::InvalidReply);
        assert_eq!(error.to_string(), "cannot connect to the D-Bus session bus");
        assert!(error.source().is_some());

        let error = Error::AlreadyRunning;
        assert_eq!(
            error.to_string(),
            "the my-drive daemon is already running in this session"
        );
        assert!(error.source().is_none());

        let error = Error::Refused(zbus::Error::InvalidReply);
        assert_eq!(
            error.to_string(),
            "the session bus refused the call to the my-drive daemon"
        );
        assert!(error.source().is_some());

        let error = Error::ActivationFailed(zbus::Error::InvalidReply);
        assert_eq!(
            error.to_string(),
            "the bus could not start the my-drive daemon"
        );
        assert!(error.source().is_some());
    }
}
