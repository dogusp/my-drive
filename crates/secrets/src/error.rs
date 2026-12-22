//! What can go wrong between my-drive and the Secret Service.

use crate::crypto::CryptoError;

/// Why an operation on the Secret Service failed.
///
/// No variant carries a secret, and none of their messages contains one.
///
/// # What the daemon makes of each (ARCHITECTURE §8)
///
/// Signing in makes the store ready before any browser opens and stores the token
/// ([`crate::SecretStore::store`]); its failures are the `SignInError` codes of
/// `docs/DESIGN.md` §7.3. Signing out deletes it ([`crate::SecretStore::delete`]);
/// `SignOut(account, refuse)` ends with a `SignOutResult` (§9.4, §9.7), and
/// `SignOut(account, defer)` removes the account at once and queues the deletion for whenever
/// the store answers, whatever the error.
///
/// | Error | Signing in (code) | `SignOut(refuse)` (result) |
/// | --- | --- | --- |
/// | `Ok` | continues to the next step | `ok` |
/// | [`Error::Locked`] | the `waiting_for_keyring` step: [`crate::SecretStore::unlock`], then again; still locked: `keyring_still_locked` | the `waiting_for_keyring` step: `unlock`, then delete again; still locked: `keyring_still_locked` |
/// | [`Error::NoKeyring`] | [`crate::Availability::NoKeyring`]: the `creating_keyring` step, `unlock` creates one, then again; [`crate::Availability::NoDefaultKeyring`]: `no_default_keyring` | [`crate::Availability::NoKeyring`]: the `waiting_for_keyring` step, `unlock` asks the store to open one, then delete again; dismissed: `keyring_still_locked`; [`crate::Availability::NoDefaultKeyring`]: `no_default_keyring` |
/// | [`Error::Dismissed`] | `keyring_still_locked`; `no_keyring_open` when the store was asked to create its keyring | `keyring_still_locked` |
/// | [`Error::PromptNeeded`] | (never: signing in may prompt) | (never: signing out may prompt) |
/// | [`Error::Cancelled`] | `aborted`; a sign-in that was being stored is queued for deletion, in case the open dialog stores it later | `cancelled`: the account stays as it was |
/// | [`Error::NoService`] | `no_secret_store`, reason `not_running` | `no_secret_store`, reason `not_running` |
/// | [`Error::EncryptionUnsupported`] | `no_secret_store`, reason `no_encryption` | (`delete` opens no session) |
/// | [`Error::ServiceVanished`], [`Error::TimedOut`], [`Error::BusClosed`], [`Error::Refused`], [`Error::Protocol`], [`Error::Crypto`], [`Error::Bus`] | `no_secret_store`, reason `not_answering`, the cause in the details | `no_secret_store`, reason `not_answering` |
///
/// An account's own task makes the same errors its state when it loads the token (DESIGN §5.2):
/// [`Error::Locked`] and [`Error::NoKeyring`] with no keyring at all are `keyring_locked`, a store
/// without a default keyring `no_default_keyring`, and the rest `secret_store_missing` with the
/// reasons above; it then waits for an unlock, a keyring or a Secret Service to appear
/// ([`crate::SecretStore::watch`]), and never prompts on its own. Work the user did not
/// start (storing a rotated token, deleting a queued one) uses
/// [`crate::SecretStore::store_without_prompt`] and [`crate::SecretStore::delete_without_prompt`]:
/// [`Error::PromptNeeded`] shows the account as `keyring_locked` and waits for the user's own
/// next dealing with the store.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// No Secret Service runs in this session and the bus could not start one: nothing owns
    /// `org.freedesktop.secrets` and no installed service provides it, or the one that does
    /// failed to start.
    #[error("no Secret Service (password store) is running in this session")]
    NoService(#[source] zbus::Error),

    /// The keyring that holds, or would hold, the item is locked. Nothing was read or changed;
    /// [`crate::SecretStore::unlock`] asks the user to unlock it, and
    /// [`crate::SecretStore::wait_until_unlocked`] waits for them to do it some other way.
    #[error("the keyring is locked")]
    Locked,

    /// The service runs but has no default collection: nothing can be stored, and a read or a
    /// deletion that found nothing cannot tell "no item" from "an item in a keyring that is not
    /// open" (KeePassXC with its database closed, GNOME Keyring without its keyring file), so it
    /// says this instead of "none" or "deleted". [`crate::SecretStore::availability`] tells whether
    /// [`crate::SecretStore::unlock`] can create one ([`crate::Availability::NoKeyring`]) or
    /// the user has to choose a default in their password manager
    /// ([`crate::Availability::NoDefaultKeyring`], where `unlock` returns this error too).
    #[error("the password store has no default keyring")]
    NoKeyring,

    /// The service asked to show a prompt (to allow storing or deleting an item), and the call
    /// was one that never shows one ([`crate::SecretStore::store_without_prompt`],
    /// [`crate::SecretStore::delete_without_prompt`]): nothing was shown and nothing changed.
    /// The caller waits for the user to act (an unlock they asked for) and then uses the call
    /// that may prompt.
    #[error("the password store asked to show a prompt, which this call does not do")]
    PromptNeeded,

    /// The user dismissed the Secret Service's prompt (to unlock or create the keyring, or to
    /// allow the change): the service said so (`Completed` with `dismissed` true). What the
    /// call had done before the prompt stays done: a deletion of several items that was
    /// dismissed at the second keeps the first deleted.
    #[error("the keyring prompt was dismissed")]
    Dismissed,

    /// The caller's `cancel` future completed before the operation ended, at whatever step it
    /// was. A dialog the service had opened stays open (the store never closes one, see
    /// [`crate::SecretStore`]), and what the user answers there still applies: a keyring
    /// unlocked there stays unlocked, and a change the dialog was asking to allow can still
    /// happen. So after a cancelled `store` the token may still be stored later, for as long as the
    /// service runs ([`crate::SecretStore::store_telling`]): a caller that gives up on the account
    /// deletes its key again until then. A cancelled `delete` checks before it
    /// returns: it returns `Ok` when the items are gone after all, and this error only when one
    /// is still there.
    #[error("the operation was cancelled")]
    Cancelled,

    /// The Secret Service quit or was replaced while the operation ran: its bus name changed
    /// owner, or it disconnected before replying. Trying again talks to whatever owns the name
    /// then.
    #[error("the Secret Service went away during the operation")]
    ServiceVanished(#[source] Option<zbus::Error>),

    /// The Secret Service did not answer a call within the store's time limit
    /// ([`crate::CALL_TIMEOUT`] unless changed with [`crate::SecretStore::with_call_timeout`]).
    /// Waits for the user (prompts) have no time limit; they end with `cancel`.
    #[error("the Secret Service did not answer in time")]
    TimedOut,

    /// The store's own connection to the session bus closed (the bus or the session ended).
    /// Nothing more can be asked on it.
    #[error("the connection to the session bus closed")]
    BusClosed(#[source] Option<zbus::Error>),

    /// The service cannot encrypt secrets in transit (it refused the
    /// `dh-ietf1024-sha256-aes128-cbc-pkcs7` session). my-drive never sends a token in the clear,
    /// so it cannot use this service.
    #[error("the Secret Service does not support encrypted sessions")]
    EncryptionUnsupported(#[source] zbus::Error),

    /// The service answered something that breaks the Secret Service protocol: a reply of the
    /// wrong shape, a secret that does not decrypt, a stored token that is not UTF-8 text, or an
    /// item that does not hold what was just stored in it.
    #[error("the Secret Service broke the protocol: {0}")]
    Protocol(&'static str),

    /// The session's cryptography failed: an invalid public key from the service, a secret
    /// that does not decrypt, or the system's random number generator.
    #[error("the encrypted session with the Secret Service failed")]
    Crypto(#[source] CryptoFailure),

    /// The service refused the call with an error of its own (for example
    /// `org.freedesktop.DBus.Error.AccessDenied` from a service that refuses this app).
    #[error("the Secret Service refused the request")]
    Refused(#[source] zbus::Error),

    /// The bus refused the call itself, or another bus error that is none of the above.
    #[error("the D-Bus connection to the Secret Service failed")]
    Bus(#[source] zbus::Error),
}

/// A failure of the session's cryptography, without detail that could help an attacker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(transparent)]
pub struct CryptoFailure(#[from] pub(crate) CryptoError);

impl From<CryptoError> for Error {
    fn from(error: CryptoError) -> Self {
        Self::Crypto(CryptoFailure(error))
    }
}

/// The D-Bus error name of `error`, when it is an error reply.
pub(crate) fn error_name(error: &zbus::Error) -> Option<String> {
    match error {
        zbus::Error::FDO(fdo_error) => Some(zbus::DBusError::name(&**fdo_error).to_string()),
        zbus::Error::MethodError(name, _, _) => Some(name.to_string()),
        _ => None,
    }
}

/// The bus's answers for a name nobody owns and nobody could start.
const NOT_RUNNING: &[&str] = &[
    "org.freedesktop.DBus.Error.ServiceUnknown",
    "org.freedesktop.DBus.Error.NameHasNoOwner",
];

/// dbus-daemon's errors for a service it could not start, and systemd's when it starts it.
const START_FAILURES: &[&str] = &[
    "org.freedesktop.DBus.Error.Spawn.",
    "org.freedesktop.systemd1.",
];

/// The bus's answer when the service disconnected during the call or did not answer in time.
const NO_REPLY: &str = "org.freedesktop.DBus.Error.NoReply";

/// The answers for an object that went away between two calls: the Secret Service's own, and
/// those of the D-Bus libraries for a path or interface no longer there (older
/// releases of GNOME's D-Bus library answer `UnknownMethod`).
const GONE: &[&str] = &[
    "org.freedesktop.Secret.Error.NoSuchObject",
    "org.freedesktop.DBus.Error.UnknownObject",
    "org.freedesktop.DBus.Error.UnknownInterface",
    "org.freedesktop.DBus.Error.UnknownMethod",
];

/// Whether `error` says the object the call went to no longer exists.
pub(crate) fn is_gone(error: &Error) -> bool {
    matches!(error, Error::Refused(error)
        if error_name(error).is_some_and(|name| GONE.contains(&name.as_str())))
}

/// Where a call was sent, which decides what "nobody owns the name" means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target<'a> {
    /// `org.freedesktop.secrets`, which the bus may start: nobody there means no service.
    WellKnown,
    /// The unique name of the service that answered the operation's first call: nobody there
    /// means it went away in the middle.
    Owner(&'a zbus::names::OwnedUniqueName),
}

/// Maps the error of a call to the Secret Service.
pub(crate) fn classify(error: zbus::Error, target: Target<'_>) -> Error {
    // Our own connection failed: the bus, not the service.
    if let zbus::Error::InputOutput(_) = &error {
        return Error::BusClosed(Some(error));
    }
    let Some(name) = error_name(&error) else {
        return Error::Bus(error);
    };
    let name = name.as_str();
    if NOT_RUNNING.contains(&name) {
        return match target {
            Target::WellKnown => Error::NoService(error),
            Target::Owner(_) => Error::ServiceVanished(Some(error)),
        };
    }
    if START_FAILURES.iter().any(|prefix| name.starts_with(prefix)) {
        return Error::NoService(error);
    }
    if name == NO_REPLY {
        return Error::ServiceVanished(Some(error));
    }
    if name == "org.freedesktop.Secret.Error.IsLocked" {
        return Error::Locked;
    }
    Error::Refused(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error as _;

    fn method_error(name: &str) -> zbus::Error {
        zbus::Error::MethodError(
            zbus::names::OwnedErrorName::try_from(name).unwrap(),
            Some("message".to_owned()),
            zbus::message::Message::method_call("/", "Ping")
                .build(&())
                .unwrap(),
        )
    }

    #[test]
    fn bus_answers_are_sorted_by_who_gave_them() {
        let owner = zbus::names::OwnedUniqueName::try_from(":1.42").unwrap();
        let unknown = "org.freedesktop.DBus.Error.ServiceUnknown";
        assert!(matches!(
            classify(method_error(unknown), Target::WellKnown),
            Error::NoService(_)
        ));
        assert!(matches!(
            classify(method_error(unknown), Target::Owner(&owner)),
            Error::ServiceVanished(Some(_))
        ));
        assert!(matches!(
            classify(
                method_error("org.freedesktop.DBus.Error.Spawn.ExecFailed"),
                Target::WellKnown
            ),
            Error::NoService(_)
        ));
        assert!(matches!(
            classify(
                method_error("org.freedesktop.systemd1.UnitMasked"),
                Target::WellKnown
            ),
            Error::NoService(_)
        ));
        assert!(matches!(
            classify(method_error(NO_REPLY), Target::Owner(&owner)),
            Error::ServiceVanished(Some(_))
        ));
        assert!(matches!(
            classify(
                method_error("org.freedesktop.Secret.Error.IsLocked"),
                Target::Owner(&owner)
            ),
            Error::Locked
        ));
        assert!(matches!(
            classify(
                method_error("org.freedesktop.Secret.Error.NoSuchObject"),
                Target::Owner(&owner)
            ),
            Error::Refused(_)
        ));
        assert!(matches!(
            classify(zbus::Error::InvalidReply, Target::Owner(&owner)),
            Error::Bus(_)
        ));
        let broken = std::io::Error::from(std::io::ErrorKind::BrokenPipe);
        assert!(matches!(
            classify(
                zbus::Error::InputOutput(broken.into()),
                Target::Owner(&owner)
            ),
            Error::BusClosed(Some(_))
        ));
    }

    #[test]
    fn objects_that_went_away_are_told_from_other_refusals() {
        let owner = zbus::names::OwnedUniqueName::try_from(":1.42").unwrap();
        for name in GONE {
            assert!(
                is_gone(&classify(method_error(name), Target::Owner(&owner))),
                "{name}"
            );
        }
        for other in [
            "org.freedesktop.DBus.Error.AccessDenied",
            "org.freedesktop.DBus.Error.InvalidArgs",
        ] {
            assert!(
                !is_gone(&classify(method_error(other), Target::Owner(&owner))),
                "{other}"
            );
        }
        assert!(!is_gone(&Error::Locked));
    }

    #[test]
    fn messages_name_the_failure_and_keep_the_cause() {
        let error = Error::NoService(zbus::Error::InvalidReply);
        assert_eq!(
            error.to_string(),
            "no Secret Service (password store) is running in this session"
        );
        assert!(error.source().is_some());
        assert_eq!(Error::Locked.to_string(), "the keyring is locked");
        assert_eq!(
            Error::Protocol("a reply of the wrong shape").to_string(),
            "the Secret Service broke the protocol: a reply of the wrong shape"
        );
        let crypto = Error::from(CryptoError::BadPublicKey);
        assert_eq!(
            crypto.source().map(ToString::to_string).as_deref(),
            Some("the Secret Service sent an invalid public key")
        );
    }
}
