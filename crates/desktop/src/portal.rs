//! Requests to the desktop portal that answer later, on a request object of their own
//! (`org.freedesktop.portal.Request`), because the user may be asked in between.

use std::{collections::HashMap, num::NonZeroUsize, pin::pin, time::Duration};

use futures_util::StreamExt as _;
use tokio::sync::oneshot;
use zbus::{
    Connection, MessageStream, OwnedObjectPath, OwnedVariant, Variant,
    message::{Message, Type as MessageType},
    names::OwnedUniqueName,
};

use crate::bus::{NO_REPLY, Owners, Service, error_name, means_missing};

pub(crate) const PORTAL_NAME: &str = "org.freedesktop.portal.Desktop";
pub(crate) const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const REQUEST_INTERFACE: &str = "org.freedesktop.portal.Request";

/// How many responses of each kind are kept while the portal's reply is on its way; what goes
/// beyond is dropped, not waited for.
const EARLY_RESPONSES: usize = 64;

/// Why the desktop portal did not do what it was asked.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PortalFailure {
    /// No portal answers on the bus, or the one there lacks this part.
    #[error("no desktop portal for this is available")]
    Absent(#[source] Box<zbus::Error>),
    /// The portal refused the request with an error.
    #[error("the desktop portal refused the request")]
    Refused(#[source] Box<zbus::Error>),
    /// The portal tried and failed (its response code 2, or another it does not define).
    #[error("the desktop portal could not do it (response {0})")]
    Failed(u32),
    /// The portal did not return from the call within the call timeout: it never got as far as
    /// showing anything.
    #[error("the desktop portal did not answer the call")]
    NotAnswered,
    /// The request could not be sent or followed (our bus connection failed).
    #[error("the request to the desktop portal failed")]
    Bus(#[source] Box<zbus::Error>),
}

/// How a portal request ended, when it did not succeed.
#[derive(Debug)]
pub(crate) enum PortalOutcome {
    /// The user closed what the portal showed.
    Cancelled,
    /// The portal took the request and did not answer in time; something may still be open.
    TimedOut,
    Failed(PortalFailure),
}

/// The desktop portal, and how long it may take.
#[derive(Debug, Clone)]
pub(crate) struct Portal {
    pub(crate) connection: Connection,
    /// The longest a call may take.
    pub(crate) call_timeout: Duration,
    /// The longest a request it accepted may take: the user may be reading a question.
    pub(crate) response_timeout: Duration,
}

/// How long an answer is waited for.
#[derive(Debug)]
enum Patience {
    /// For the portal's timeouts.
    Limited,
    /// For as long as the portal that has the request is on the bus. The sender says when the
    /// portal has it.
    Endless(oneshot::Sender<()>, Owners),
}

/// The options of a portal request.
pub(crate) type Options<'a> = HashMap<&'static str, Variant<'a>>;

impl Portal {
    /// Calls `member` of `interface` with the body `arguments` makes of the request's options,
    /// and waits for the response; returns its results.
    pub(crate) async fn request<'a, B>(
        &self,
        interface: &str,
        member: &str,
        options: Options<'a>,
        arguments: impl FnOnce(Options<'a>) -> B,
    ) -> Result<HashMap<String, OwnedVariant>, PortalOutcome>
    where
        B: zbus::export::serde::Serialize + zbus::DynamicType,
    {
        self.ask(interface, member, options, arguments, Patience::Limited)
            .await
    }

    /// [`Portal::request`] without a limit: the portal cannot take back what it asks the user
    /// (its `Close` waits for the same answer), so whoever must know the answer keeps listening.
    /// `accepted` is told when the portal has the request.
    pub(crate) async fn request_until_answered<'a, B>(
        &self,
        interface: &str,
        member: &str,
        options: Options<'a>,
        arguments: impl FnOnce(Options<'a>) -> B,
        accepted: oneshot::Sender<()>,
    ) -> Result<HashMap<String, OwnedVariant>, PortalOutcome>
    where
        B: zbus::export::serde::Serialize + zbus::DynamicType,
    {
        let service = Service {
            connection: self.connection.clone(),
            name: PORTAL_NAME,
            path: PORTAL_PATH,
            interface: REQUEST_INTERFACE,
            timeout: self.call_timeout,
        };
        let owners = service.owners().await.map_err(|reason| {
            bus_error(zbus::Error::Failure(format!(
                "the portal could not be followed: {reason}"
            )))
        })?;
        let patience = Patience::Endless(accepted, owners);
        self.ask(interface, member, options, arguments, patience)
            .await
    }

    async fn ask<'a, B>(
        &self,
        interface: &str,
        member: &str,
        mut options: Options<'a>,
        arguments: impl FnOnce(Options<'a>) -> B,
        mut patience: Patience,
    ) -> Result<HashMap<String, OwnedVariant>, PortalOutcome>
    where
        B: zbus::export::serde::Serialize + zbus::DynamicType,
    {
        let token = random_hex().map_err(|()| {
            bus_error(zbus::Error::Failure(
                "the system's random number generator failed".to_owned(),
            ))
        })?;
        let token = format!("my_drive_{token}");
        let expected = self.request_path(&token).map_err(bus_error)?;
        options.insert("handle_token", Variant::from(token));
        // Subscribe before asking, so the response cannot come first (the portal's own
        // documentation for `handle_token`). The subscription is not tied to a path: a portal
        // older than `handle_token` (before version 0.9) picks its own, and may respond before
        // its reply has been read. Responses are taken only from the portal that answered the
        // call, and only on the path it returned.
        let mut responses = self.responses().await.map_err(bus_error)?;
        let body = arguments(options);
        let limit = match patience {
            Patience::Limited => Some(self.call_timeout),
            Patience::Endless(..) => None,
        };
        let call = self.connection.call_method(
            Some(PORTAL_NAME),
            PORTAL_PATH,
            Some(interface),
            member,
            &body,
        );
        let (reply, early) = early_responses(limited(limit, call), &mut responses, &expected).await;
        let (portal, handle) = match reply {
            Some(Ok(reply)) => {
                let portal = reply
                    .header()
                    .sender()
                    .map(|sender| OwnedUniqueName::from(sender.to_owned()))
                    .ok_or_else(|| bus_error(zbus::Error::InvalidReply))?;
                let handle = reply.body().deserialize().map_err(bus_error)?;
                (portal, handle)
            }
            // The portal quit, or the bus gave up, while it held the request: something may
            // have been shown. The answer can only come from a portal that is still there.
            Some(Err(error)) if error_name(&error).as_deref() == Some(NO_REPLY) => {
                match &patience {
                    Patience::Endless(_, owners) => match owners.current() {
                        Some(owner) => (owner, expected),
                        None => return Err(PortalOutcome::TimedOut),
                    },
                    Patience::Limited => return Err(PortalOutcome::TimedOut),
                }
            }
            Some(Err(error)) => return Err(PortalOutcome::Failed(call_failure(error))),
            None => return Err(PortalOutcome::Failed(PortalFailure::NotAnswered)),
        };
        let ours = |message: &Message| {
            let header = message.header();
            header
                .sender()
                .is_some_and(|sender| sender.as_str() == portal.as_str())
                && header.path().is_some_and(|path| *path == *handle)
        };
        let message = if let Some(message) = early.take(ours) {
            message
        } else {
            let response = async {
                loop {
                    match responses.next().await {
                        Some(Ok(message)) if ours(&message) => return Some(message),
                        Some(_) => {}
                        None => return None,
                    }
                }
            };
            let waited = match &mut patience {
                Patience::Limited => tokio::time::timeout(self.response_timeout, response)
                    .await
                    .ok(),
                Patience::Endless(accepted, owners) => {
                    let (nobody, _) = oneshot::channel();
                    // Whoever asked may have stopped waiting.
                    let _ = std::mem::replace(accepted, nobody).send(());
                    tokio::select! {
                        biased;
                        message = response => Some(message),
                        () = owners.left(&portal) => None,
                    }
                }
            };
            waited
                .ok_or(PortalOutcome::TimedOut)?
                .ok_or_else(|| bus_error(zbus::Error::InvalidReply))?
        };
        let (code, results): (u32, HashMap<String, OwnedVariant>) =
            message.body().deserialize().map_err(bus_error)?;
        match code {
            0 => Ok(results),
            1 => Err(PortalOutcome::Cancelled),
            other => Err(PortalOutcome::Failed(PortalFailure::Failed(other))),
        }
    }

    /// Where the portal puts a request of ours with this `handle_token`.
    fn request_path(&self, token: &str) -> zbus::Result<OwnedObjectPath> {
        let name = self
            .connection
            .unique_name()
            .ok_or(zbus::Error::InvalidReply)?;
        let sender = name.as_str().trim_start_matches(':').replace('.', "_");
        OwnedObjectPath::try_from(format!("{PORTAL_PATH}/request/{sender}/{token}"))
    }

    /// Every portal `Response` signal that reaches us, adding the match within the call timeout.
    async fn responses(&self) -> zbus::Result<MessageStream> {
        let rule = zbus::MatchRule::builder()
            .msg_type(MessageType::Signal)
            .interface(REQUEST_INTERFACE)
            .member("Response")
            .build()?;
        let stream = MessageStream::for_match_rule(rule, &self.connection, NonZeroUsize::new(16));
        tokio::time::timeout(self.call_timeout, stream)
            .await
            .map_err(|_| zbus::Error::Failure("the bus did not answer in time".to_owned()))?
    }
}

/// Responses that came before the portal's reply.
///
/// Any program may send us some, so those on the path we expect, which nobody else knows, are kept
/// apart: the others, which only a portal older than `handle_token` needs, cannot crowd them out.
#[derive(Default)]
struct Early {
    expected: Vec<Message>,
    others: Vec<Message>,
}

impl Early {
    fn keep(&mut self, message: Message, expected: &OwnedObjectPath) {
        let here = message
            .header()
            .path()
            .is_some_and(|path| *path == **expected);
        let kept = if here {
            &mut self.expected
        } else {
            &mut self.others
        };
        if kept.len() < EARLY_RESPONSES {
            kept.push(message);
        }
    }

    fn take(self, ours: impl Fn(&Message) -> bool) -> Option<Message> {
        let mut all = self.expected.into_iter().chain(self.others);
        all.find(|message| ours(message))
    }
}

/// What `call` gives, and the responses that came meanwhile. They are read while the call is out: a
/// full queue would hold back its reply.
async fn early_responses<T>(
    call: impl Future<Output = T>,
    responses: &mut MessageStream,
    expected: &OwnedObjectPath,
) -> (T, Early) {
    let mut early = Early::default();
    let mut call = pin!(call);
    loop {
        tokio::select! {
            biased;
            Some(message) = responses.next() => {
                if let Ok(message) = message {
                    early.keep(message, expected);
                }
            }
            reply = &mut call => return (reply, early),
        }
    }
}

/// What `future` gives within `limit`, or whenever without one.
async fn limited<T>(limit: Option<Duration>, future: impl Future<Output = T>) -> Option<T> {
    match limit {
        Some(limit) => tokio::time::timeout(limit, future).await.ok(),
        None => Some(future.await),
    }
}

fn bus_error(error: zbus::Error) -> PortalOutcome {
    PortalOutcome::Failed(PortalFailure::Bus(Box::new(error)))
}

fn call_failure(error: zbus::Error) -> PortalFailure {
    match error_name(&error) {
        Some(name) if means_missing(&name) => PortalFailure::Absent(Box::new(error)),
        Some(_) => PortalFailure::Refused(Box::new(error)),
        None => PortalFailure::Bus(Box::new(error)),
    }
}

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// 16 random bytes as 32 lowercase hex digits.
pub(crate) fn random_hex() -> Result<String, ()> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| ())?;
    let mut hex = String::with_capacity(32);
    for byte in bytes {
        hex.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
        hex.push(char::from(HEX_DIGITS[usize::from(byte & 0x0F)]));
    }
    Ok(hex)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_are_sorted() {
        let error = |name: &str| {
            zbus::Error::MethodError(
                zbus::names::OwnedErrorName::try_from(name).unwrap(),
                None,
                Message::method_call("/", "Ping").build(&()).unwrap(),
            )
        };
        for absent in [
            "org.freedesktop.DBus.Error.ServiceUnknown",
            "org.freedesktop.DBus.Error.NameHasNoOwner",
            "org.freedesktop.DBus.Error.UnknownMethod",
            "org.freedesktop.DBus.Error.UnknownInterface",
            "org.freedesktop.DBus.Error.UnknownObject",
            "org.freedesktop.DBus.Error.Spawn.ChildExited",
        ] {
            let failure = call_failure(error(absent));
            assert!(matches!(failure, PortalFailure::Absent(_)), "{absent}");
        }
        assert!(matches!(
            call_failure(error("org.freedesktop.portal.Error.NotAllowed")),
            PortalFailure::Refused(_)
        ));
        assert!(matches!(
            call_failure(zbus::Error::InvalidReply),
            PortalFailure::Bus(_)
        ));
    }

    #[test]
    fn random_tokens_are_valid_in_object_paths_and_unit_names() {
        let token = random_hex().unwrap();
        assert_eq!(token.len(), 32);
        assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(token, random_hex().unwrap());
    }
}
