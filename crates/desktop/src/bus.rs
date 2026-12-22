//! What every desktop service here needs of the bus: calls that end in time, a typed reason when a
//! service is missing, its owner followed over restarts, and signals read without ever waiting.
//!
//! zbus hands every message to each stream it matches and waits for a stream whose queue is full,
//! so a stream nobody reads stops the whole connection. [`subscribe`] therefore reads in a task of
//! its own, and what it hands a message to may not wait.

use std::{num::NonZeroUsize, time::Duration};

use futures_util::StreamExt as _;
use tokio::{sync::watch, task::AbortHandle};
use zbus::{
    Connection, MatchRule, MessageStream, OwnedVariant,
    message::{Message, Type},
    names::OwnedUniqueName,
};

/// The bus itself.
const BUS_NAME: &str = "org.freedesktop.DBus";
const BUS_PATH: &str = "/org/freedesktop/DBus";
const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";

/// The bus's answer to a call whose destination quit or did not answer in the bus's own time.
pub(crate) const NO_REPLY: &str = "org.freedesktop.DBus.Error.NoReply";

/// Errors that mean the service, or the part of it asked for, is not there.
const MISSING: &[&str] = &[
    "org.freedesktop.DBus.Error.ServiceUnknown",
    "org.freedesktop.DBus.Error.NameHasNoOwner",
    "org.freedesktop.DBus.Error.UnknownMethod",
    "org.freedesktop.DBus.Error.UnknownInterface",
    "org.freedesktop.DBus.Error.UnknownObject",
    "org.freedesktop.DBus.Error.UnknownProperty",
];

/// Prefixes of the errors of a service that could not be started.
const START_FAILURES: &[&str] = &[
    "org.freedesktop.DBus.Error.Spawn.",
    "org.freedesktop.systemd1.",
];

/// The systemd manager's name, which its errors start with too.
const SYSTEMD: &str = "org.freedesktop.systemd1";

/// How many messages wait in a subscription's queue before the connection waits for its task.
const QUEUE: NonZeroUsize = match NonZeroUsize::new(64) {
    Some(queue) => queue,
    None => NonZeroUsize::MIN,
};

/// Why a service of the desktop cannot be used. `service` is its name on the bus.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Unavailable {
    /// Nothing provides it, or what does lacks this part of it.
    #[error("nothing here provides {service}")]
    Missing {
        /// The service's bus name.
        service: &'static str,
    },
    /// It did not answer in time, or quit while it was asked.
    #[error("{service} did not answer")]
    NotAnswering {
        /// The service's bus name.
        service: &'static str,
    },
    /// It answered with an error.
    #[error("{service} refused the request ({error})")]
    Refused {
        /// The service's bus name.
        service: &'static str,
        /// The D-Bus name of the error; its free text is left out.
        error: String,
    },
    /// It answered with something the standard does not allow.
    #[error("{service} gave an answer that makes no sense")]
    BadAnswer {
        /// The service's bus name.
        service: &'static str,
    },
    /// The connection to the bus is closed.
    #[error("the connection to the bus is closed")]
    BusClosed,
}

/// Whether a service that runs in the background here is of use at the moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    /// Not known yet.
    Starting,
    /// It works.
    Available,
    /// It does not, and why. It is used as soon as it appears.
    Unavailable(Unavailable),
}

/// The D-Bus name of the error a peer answered with; `None` for an error of our own side.
pub(crate) fn error_name(error: &zbus::Error) -> Option<String> {
    match error {
        zbus::Error::FDO(fdo_error) => match &**fdo_error {
            zbus::fdo::Error::ZBus(inner) => error_name(inner),
            other => Some(zbus::DBusError::name(other).to_string()),
        },
        zbus::Error::MethodError(name, _, _) => Some(name.to_string()),
        _ => None,
    }
}

/// Whether an error of this name says that the service is not there or cannot be started.
pub(crate) fn means_missing(name: &str) -> bool {
    MISSING.contains(&name) || START_FAILURES.iter().any(|prefix| name.starts_with(prefix))
}

/// One interface of one service.
#[derive(Debug, Clone)]
pub(crate) struct Service {
    pub(crate) connection: Connection,
    pub(crate) name: &'static str,
    pub(crate) path: &'static str,
    pub(crate) interface: &'static str,
    /// The longest one call may take.
    pub(crate) timeout: Duration,
}

impl Service {
    /// Calls `member` on the service's well-known name, which starts it if it can be started.
    pub(crate) async fn call<B>(&self, member: &str, body: &B) -> Result<Message, Unavailable>
    where
        B: zbus::export::serde::Serialize + zbus::DynamicType,
    {
        self.call_to(self.name, self.interface, member, body).await
    }

    /// Calls `member` on `owner`, the unique name the service had when it was looked up, so the
    /// answer cannot come from a successor.
    pub(crate) async fn call_owner<B>(
        &self,
        owner: &OwnedUniqueName,
        member: &str,
        body: &B,
    ) -> Result<Message, Unavailable>
    where
        B: zbus::export::serde::Serialize + zbus::DynamicType,
    {
        self.call_to(owner.as_str(), self.interface, member, body)
            .await
    }

    /// Reads the property `name` from `owner`.
    pub(crate) async fn property<T>(
        &self,
        owner: &OwnedUniqueName,
        name: &str,
    ) -> Result<T, Unavailable>
    where
        T: TryFrom<OwnedVariant>,
    {
        let reply = self
            .call_to(
                owner.as_str(),
                PROPERTIES_INTERFACE,
                "Get",
                &(self.interface, name),
            )
            .await?;
        let value: OwnedVariant = self.read(&reply)?;
        T::try_from(value).map_err(|_| self.bad_answer())
    }

    /// The body of `reply`, when it has the type the standard gives it.
    pub(crate) fn read<T>(&self, reply: &Message) -> Result<T, Unavailable>
    where
        T: for<'d> zbus::export::serde::Deserialize<'d> + zbus::Type,
    {
        reply.body().deserialize().map_err(|_| self.bad_answer())
    }

    pub(crate) fn bad_answer(&self) -> Unavailable {
        Unavailable::BadAnswer { service: self.name }
    }

    pub(crate) fn missing(&self) -> Unavailable {
        Unavailable::Missing { service: self.name }
    }

    async fn call_to<B>(
        &self,
        destination: &str,
        interface: &str,
        member: &str,
        body: &B,
    ) -> Result<Message, Unavailable>
    where
        B: zbus::export::serde::Serialize + zbus::DynamicType,
    {
        let call = self.connection.call_method(
            Some(destination),
            self.path,
            Some(interface),
            member,
            body,
        );
        match tokio::time::timeout(self.timeout, call).await {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(error)) => Err(self.reason(&error)),
            Err(_) => Err(Unavailable::NotAnswering { service: self.name }),
        }
    }

    fn reason(&self, error: &zbus::Error) -> Unavailable {
        let service = self.name;
        // systemd's own errors say that another service cannot be started, but from systemd itself
        // they are its answer.
        let missing =
            |name: &str| means_missing(name) && !(service == SYSTEMD && name.starts_with(SYSTEMD));
        match error_name(error) {
            Some(name) if name == NO_REPLY => Unavailable::NotAnswering { service },
            Some(name) if missing(&name) => Unavailable::Missing { service },
            Some(error) => Unavailable::Refused { service, error },
            None if self.connection.is_closed() => Unavailable::BusClosed,
            None => match error {
                zbus::Error::InputOutput(_) => Unavailable::BusClosed,
                _ => Unavailable::BadAnswer { service },
            },
        }
    }

    /// Asks the bus to start the service, and waits until `owners` shows it.
    pub(crate) async fn start(&self, owners: &mut Owners) -> Result<OwnedUniqueName, Unavailable> {
        if let Some(owner) = owners.current() {
            return Ok(owner);
        }
        let bus = Service {
            name: BUS_NAME,
            path: BUS_PATH,
            interface: BUS_NAME,
            ..self.clone()
        };
        bus.call("StartServiceByName", &(self.name, 0_u32))
            .await
            .map_err(|error| match error {
                Unavailable::BusClosed => error,
                Unavailable::NotAnswering { .. } => {
                    Unavailable::NotAnswering { service: self.name }
                }
                _ => self.missing(),
            })?;
        tokio::time::timeout(self.timeout, owners.present())
            .await
            .map_err(|_| self.missing())?
    }

    /// Follows who owns the service's name, starting nothing.
    pub(crate) async fn owners(&self) -> Result<Owners, Unavailable> {
        let (sender, receiver) = watch::channel(Owner::Unasked);
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(BUS_NAME)
            .interface(BUS_NAME)
            .member("NameOwnerChanged")
            .add_arg(self.name)
            .build()
            .map_err(|_| self.bad_answer())?;
        let name = self.name;
        let changes = sender.clone();
        let task = subscribe(&self.connection, rule, self.timeout, move |message| {
            // Any peer can send us a signal of this name; only the bus's own counts.
            if message
                .header()
                .sender()
                .map(zbus::names::UniqueName::as_str)
                != Some(BUS_NAME)
            {
                return;
            }
            let body = message.body();
            if let Ok((changed, _old, new)) = body.deserialize::<(&str, &str, &str)>()
                && changed == name
            {
                changes.send_replace(Owner::from(OwnedUniqueName::try_from(new).ok()));
            }
        })
        .await
        .map_err(|error| self.reason(&error))?;
        let bus = Service {
            name: BUS_NAME,
            path: BUS_PATH,
            interface: BUS_NAME,
            ..self.clone()
        };
        let owner = match bus.call("GetNameOwner", &(self.name,)).await {
            Ok(reply) => Some(self.read::<OwnedUniqueName>(&reply)?),
            Err(Unavailable::Missing { .. }) => None,
            Err(error) => return Err(error),
        };
        // A change that came meanwhile is newer than this answer.
        sender.send_if_modified(|known| {
            let first = *known == Owner::Unasked;
            if first {
                *known = Owner::from(owner);
            }
            first
        });
        Ok(Owners {
            receiver,
            _task: task,
        })
    }
}

/// Who owns a name.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Owner {
    /// The bus did not say yet.
    Unasked,
    Nobody,
    Is(OwnedUniqueName),
}

impl From<Option<OwnedUniqueName>> for Owner {
    fn from(owner: Option<OwnedUniqueName>) -> Self {
        owner.map_or(Self::Nobody, Self::Is)
    }
}

impl Owner {
    fn name(&self) -> Option<OwnedUniqueName> {
        match self {
            Self::Is(owner) => Some(owner.clone()),
            Self::Unasked | Self::Nobody => None,
        }
    }
}

/// Who owns a service's name, followed over restarts.
#[derive(Debug)]
pub(crate) struct Owners {
    receiver: watch::Receiver<Owner>,
    _task: Background,
}

impl Owners {
    /// The owner now.
    pub(crate) fn current(&self) -> Option<OwnedUniqueName> {
        self.receiver.borrow().name()
    }

    /// The owner now; [`Owners::changed`] then waits for the next one.
    pub(crate) fn seen(&mut self) -> Option<OwnedUniqueName> {
        self.receiver.borrow_and_update().name()
    }

    /// Waits until the owner changed since [`Owners::seen`]; never returns once the bus is gone.
    pub(crate) async fn changed(&mut self) {
        if self.receiver.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// Waits until `owner` is no longer the owner, for at most `limit`. The bus announces that a
    /// service quit before it refuses a call to it, but the announcement is read by another task.
    pub(crate) async fn gone(&mut self, owner: &OwnedUniqueName, limit: Duration) {
        let _ = tokio::time::timeout(limit, self.left(owner)).await;
    }

    /// Waits until `owner` is no longer the owner, or the bus is gone.
    pub(crate) async fn left(&mut self, owner: &OwnedUniqueName) {
        let other = |now: &Owner| now.name().as_ref() != Some(owner);
        let _ = self.receiver.wait_for(other).await;
    }

    async fn present(&mut self) -> Result<OwnedUniqueName, Unavailable> {
        let owner = self
            .receiver
            .wait_for(|owner| matches!(owner, Owner::Is(_)))
            .await
            .map_err(|_| Unavailable::BusClosed)?;
        owner.name().ok_or(Unavailable::BusClosed)
    }

    /// A check for signals: whether a message comes from the owner of the moment.
    pub(crate) fn sender_check(&self) -> impl Fn(&Message) -> bool + Send + 'static {
        let receiver = self.receiver.clone();
        move |message| {
            let owner = receiver.borrow();
            match (&*owner, message.header().sender()) {
                (Owner::Is(owner), Some(sender)) => owner.as_str() == sender.as_str(),
                _ => false,
            }
        }
    }
}

/// A task that ends when this is dropped.
#[derive(Debug)]
pub(crate) struct Background(AbortHandle);

impl Background {
    pub(crate) fn spawn(task: impl Future<Output = ()> + Send + 'static) -> Self {
        Self(tokio::spawn(task).abort_handle())
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Hands every message `rule` matches to `sink`, which must not wait, until the result is dropped.
/// Signals sent to us alone come whatever the rule asks of their sender: `sink` checks it.
pub(crate) async fn subscribe(
    connection: &Connection,
    rule: MatchRule<'_>,
    timeout: Duration,
    mut sink: impl FnMut(Message) + Send + 'static,
) -> zbus::Result<Background> {
    let stream = MessageStream::for_match_rule(rule.into_owned(), connection, Some(QUEUE));
    let mut stream = tokio::time::timeout(timeout, stream)
        .await
        .map_err(|_| zbus::Error::Failure("the bus did not answer in time".to_owned()))??;
    Ok(Background::spawn(async move {
        while let Some(message) = stream.next().await {
            if let Ok(message) = message {
                sink(message);
            }
        }
    }))
}

/// Waits for `delay`, or for ever without one.
pub(crate) async fn after(delay: Option<Duration>) {
    match delay {
        Some(delay) => tokio::time::sleep(delay).await,
        None => std::future::pending().await,
    }
}

/// The waits between attempts at a service that is there and does not work: doubling from five
/// seconds to five minutes.
#[derive(Debug, Default)]
pub(crate) struct Backoff {
    failures: u32,
}

impl Backoff {
    const FIRST: Duration = Duration::from_secs(5);
    const LONGEST: Duration = Duration::from_secs(300);

    pub(crate) fn next(&mut self) -> Duration {
        let wait = Self::FIRST.saturating_mul(1 << self.failures.min(10));
        self.failures = self.failures.saturating_add(1);
        wait.min(Self::LONGEST)
    }

    pub(crate) fn reset(&mut self) {
        self.failures = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_waits_double_up_to_five_minutes() {
        let mut backoff = Backoff::default();
        let waits: Vec<u64> = (0..8).map(|_| backoff.next().as_secs()).collect();
        assert_eq!(waits, [5, 10, 20, 40, 80, 160, 300, 300]);
        for _ in 0..100 {
            assert_eq!(backoff.next(), Backoff::LONGEST);
        }
        backoff.reset();
        assert_eq!(backoff.next(), Backoff::FIRST);
    }

    #[test]
    fn a_service_that_cannot_start_is_missing() {
        assert!(means_missing("org.freedesktop.DBus.Error.ServiceUnknown"));
        assert!(means_missing(
            "org.freedesktop.DBus.Error.Spawn.ChildExited"
        ));
        assert!(means_missing("org.freedesktop.systemd1.NoSuchUnit"));
        assert!(!means_missing("org.freedesktop.DBus.Error.AccessDenied"));
        assert!(!means_missing(NO_REPLY));
    }
}
