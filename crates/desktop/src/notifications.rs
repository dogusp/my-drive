//! Telling the user what needs them (`docs/DESIGN.md` §11.1): `org.freedesktop.Notifications`
//! natively, the Notification portal in the Flatpak.
//!
//! A notification has a [`NotificationKey`]; showing another one under the same key replaces it.
//! What the user answers comes back as an [`Activated`], only for a notification this daemon has
//! on the screen, only for something it offered, and only from the server (or portal) that owns the
//! name at that moment.
//!
//! One task speaks to the server, so what is shown, replaced and withdrawn stays in order. A
//! server that starts again has forgotten everything: the numbers of its predecessor are thrown
//! away, so they can never name another program's notification, and nothing is shown again by
//! itself, because the user may have closed it. The portal keeps our own keys, so there they stay.

use std::{collections::HashMap, fmt, time::Duration};

use tokio::sync::{mpsc, oneshot};
use zbus::{
    Connection, MatchRule, OwnedVariant, Variant,
    message::{Message, Sequence, Type},
    names::OwnedUniqueName,
};

use crate::{
    APPLICATION_ID, ActivationToken, Sentence, Surroundings, Unavailable,
    bus::{Background, Owners, Service, subscribe},
    portal::{PORTAL_NAME, PORTAL_PATH},
    text::escape_markup,
};

/// The longest one call may take, by default.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// The most characters of a title (DESIGN §11.1).
pub const TITLE_LIMIT: usize = 100;
/// The most characters of a body.
pub const BODY_LIMIT: usize = 500;
/// The most characters of a button.
pub const BUTTON_LIMIT: usize = 40;
/// The most notifications kept on the screen; the oldest is withdrawn for one more.
pub const MOST_SHOWN: usize = 64;

/// How many requests, signals and answers wait at most.
const QUEUE: usize = 64;
/// The most capabilities of a server that are looked at.
const MOST_CAPABILITIES: usize = 256;
/// How long the news that a server quit may take after a call to it failed.
const SUCCESSION: Duration = Duration::from_secs(1);
/// The name the standard gives the action of a click on the notification itself.
const DEFAULT_ACTION: &str = "default";
const BUTTON_ACTION: &str = "button";

/// Which notification: one per kind and account, for example `conflicts.3f2a`. 1 to 128 ASCII
/// letters, digits, `.`, `-` and `_`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NotificationKey(String);

impl NotificationKey {
    /// Checks `key`; `None` when it is empty, too long or holds another character.
    #[must_use]
    pub fn new(key: &str) -> Option<Self> {
        let allowed = |byte: u8| byte.is_ascii_alphanumeric() || b".-_".contains(&byte);
        let good = (1..=128).contains(&key.len()) && key.bytes().all(allowed);
        good.then(|| Self(key.to_owned()))
    }

    /// The key as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What a notification says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    /// The title, cut to [`TITLE_LIMIT`] characters.
    pub title: Sentence,
    /// The text below it, cut to [`BODY_LIMIT`] characters.
    pub body: Sentence,
    /// The one button, if any: "Review", "Sign in". A click on the notification itself is always
    /// an answer.
    pub button: Option<String>,
}

/// What the user pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pressed {
    /// The notification itself.
    Notification,
    /// Its button.
    Button,
}

/// The user answered a notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activated {
    /// Which one.
    pub key: NotificationKey,
    /// What they pressed.
    pub pressed: Pressed,
    /// What lets the window take the focus, when the desktop gave it.
    pub token: Option<ActivationToken>,
}

/// Shows notifications until it is dropped. Those on the screen then stay there, and pressing
/// them does nothing any more: call [`Notifications::withdraw_all`] before quitting.
#[derive(Debug)]
pub struct Notifications {
    requests: mpsc::Sender<Request>,
    _task: Background,
}

impl Notifications {
    /// Starts over `session`, the session bus. Nothing is asked of the desktop before the first
    /// notification. An answer that finds the receiver full is dropped.
    #[must_use]
    pub fn start(
        session: Connection,
        surroundings: Surroundings,
    ) -> (Self, mpsc::Receiver<Activated>) {
        Self::start_with(session, surroundings, CALL_TIMEOUT)
    }

    /// [`Notifications::start`] with another limit for one call.
    #[must_use]
    pub fn start_with(
        session: Connection,
        surroundings: Surroundings,
        call_timeout: Duration,
    ) -> (Self, mpsc::Receiver<Activated>) {
        let (requests, inbox) = mpsc::channel(QUEUE);
        let (answers, receiver) = mpsc::channel(QUEUE);
        let service = match surroundings {
            Surroundings::Native => Service {
                connection: session,
                name: "org.freedesktop.Notifications",
                path: "/org/freedesktop/Notifications",
                interface: "org.freedesktop.Notifications",
                timeout: call_timeout,
            },
            Surroundings::Flatpak => Service {
                connection: session,
                name: PORTAL_NAME,
                path: PORTAL_PATH,
                interface: "org.freedesktop.portal.Notification",
                timeout: call_timeout,
            },
        };
        let speaker = Speaker {
            service,
            portal: surroundings == Surroundings::Flatpak,
            answers,
            server: None,
            shown: Vec::new(),
        };
        let notifications = Self {
            requests,
            _task: Background::spawn(speaker.run(inbox)),
        };
        (notifications, receiver)
    }

    /// Shows `notification` under `key`, in place of the one shown there before.
    ///
    /// # Errors
    ///
    /// [`Unavailable`] when the desktop shows no notifications. The window shows everything too,
    /// so there is nothing else to try.
    pub async fn show(
        &self,
        key: NotificationKey,
        notification: Notification,
    ) -> Result<(), Unavailable> {
        self.ask(|reply| Request::Show(key, notification, reply))
            .await
    }

    /// Takes the notification under `key` off the screen, if it is there: what it says is settled.
    ///
    /// # Errors
    ///
    /// [`Unavailable`] when the server could not be asked. A server that is gone took its
    /// notifications with it, which is no error.
    pub async fn withdraw(&self, key: NotificationKey) -> Result<(), Unavailable> {
        self.ask(|reply| Request::Withdraw(key, reply)).await
    }

    /// Takes every notification off the screen, before the daemon quits.
    pub async fn withdraw_all(&self) {
        let _ = self.ask(Request::WithdrawAll).await;
    }

    async fn ask(
        &self,
        request: impl FnOnce(oneshot::Sender<Result<(), Unavailable>>) -> Request,
    ) -> Result<(), Unavailable> {
        let (reply, answer) = oneshot::channel();
        // The task ends early only with the bus.
        if self.requests.send(request(reply)).await.is_err() {
            return Err(Unavailable::BusClosed);
        }
        answer.await.unwrap_or(Err(Unavailable::BusClosed))
    }
}

enum Request {
    Show(
        NotificationKey,
        Notification,
        oneshot::Sender<Result<(), Unavailable>>,
    ),
    Withdraw(NotificationKey, oneshot::Sender<Result<(), Unavailable>>),
    WithdrawAll(oneshot::Sender<Result<(), Unavailable>>),
}

/// A notification on the screen.
struct Shown {
    key: NotificationKey,
    /// The server's number for it; the portal has none.
    id: u32,
    button: bool,
    /// When the server confirmed it. A signal older than that is about what it replaced.
    since: Sequence,
    /// The token the server sent ahead of the answer.
    token: Option<ActivationToken>,
}

/// The server, as of its last start.
struct Server {
    owner: OwnedUniqueName,
    /// Whether it can offer something to press.
    actions: bool,
    /// Whether it reads markup in the body.
    markup: bool,
}

struct Link {
    owners: Owners,
    signals: mpsc::Receiver<Message>,
    _subscription: Background,
}

struct Speaker {
    service: Service,
    portal: bool,
    answers: mpsc::Sender<Activated>,
    server: Option<Server>,
    /// Oldest first.
    shown: Vec<Shown>,
}

impl Speaker {
    async fn run(mut self, mut requests: mpsc::Receiver<Request>) {
        let connection = self.service.connection.clone();
        // Connected with the first request; a failure answers it, and the next one tries again.
        let mut link: Option<Link> = None;
        loop {
            let request = match &mut link {
                None => tokio::select! {
                    request = requests.recv() => request,
                    () = connection.closed() => return,
                },
                Some(link) => tokio::select! {
                    // What the user pressed comes before what replaces it.
                    biased;
                    signal = link.signals.recv() => {
                        let Some(signal) = signal else { return };
                        self.signal(&signal, &link.owners);
                        continue;
                    }
                    () = link.owners.changed() => {
                        self.owner_changed(&mut link.owners);
                        continue;
                    }
                    request = requests.recv() => request,
                    () = connection.closed() => return,
                },
            };
            let Some(request) = request else { return };
            if link.is_none() {
                match self.connect().await {
                    Ok(connected) => link = Some(connected),
                    Err(reason) => {
                        request.answer(Err(reason));
                        continue;
                    }
                }
            }
            let Some(link) = &mut link else { continue };
            match request {
                Request::Show(key, notification, reply) => {
                    let result = self.show(key, &notification, &mut link.owners).await;
                    if let Err(reason) = &result {
                        tracing::info!(%reason, "a notification could not be shown");
                    }
                    let _ = reply.send(result);
                }
                Request::Withdraw(key, reply) => {
                    let _ = reply.send(self.withdraw(&key, &link.owners).await);
                }
                Request::WithdrawAll(reply) => {
                    let mut result = Ok(());
                    while let Some(shown) = self.shown.first() {
                        let key = shown.key.clone();
                        result = self.withdraw(&key, &link.owners).await;
                        if result.is_err() {
                            // One that does not answer would not answer the others either.
                            self.shown.clear();
                        }
                    }
                    let _ = reply.send(result);
                }
            }
        }
    }

    async fn connect(&self) -> Result<Link, Unavailable> {
        let owners = self.service.owners().await?;
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(self.service.name)
            .path(self.service.path)
            .interface(self.service.interface)
            .build()
            .map_err(|_| self.service.bad_answer())?;
        let (sender, signals) = mpsc::channel(QUEUE);
        let from_owner = owners.sender_check();
        let subscription = subscribe(
            &self.service.connection,
            rule,
            self.service.timeout,
            move |message| {
                // Before it takes a place in the queue: another program must not fill it.
                if from_owner(&message) && sender.try_send(message).is_err() {
                    tracing::debug!("the notification server speaks faster than it can be heard");
                }
            },
        )
        .await
        .map_err(|_| Unavailable::NotAnswering {
            service: self.service.name,
        })?;
        Ok(Link {
            owners,
            signals,
            _subscription: subscription,
        })
    }

    /// Forgets a server that is gone, and what it showed.
    fn owner_changed(&mut self, owners: &mut Owners) {
        let owner = owners.seen();
        if let Some(server) = &self.server
            && owner.as_ref() != Some(&server.owner)
        {
            self.server = None;
            if !self.portal {
                self.shown.clear();
            }
        }
    }

    /// The server, started when it can be, and what it can do.
    async fn server(&mut self, owners: &mut Owners) -> Result<&Server, Unavailable> {
        self.owner_changed(owners);
        if self.server.is_none() {
            let owner = self.service.start(owners).await?;
            let (actions, markup) = if self.portal {
                (true, false)
            } else {
                let reply = self
                    .service
                    .call_owner(&owner, "GetCapabilities", &())
                    .await?;
                let capabilities: Vec<String> = self.service.read(&reply)?;
                let has = |name: &str| {
                    capabilities
                        .iter()
                        .take(MOST_CAPABILITIES)
                        .any(|capability| capability == name)
                };
                (has("actions"), has("body-markup"))
            };
            self.server = Some(Server {
                owner,
                actions,
                markup,
            });
        }
        self.server.as_ref().ok_or_else(|| self.service.missing())
    }

    async fn show(
        &mut self,
        key: NotificationKey,
        notification: &Notification,
        owners: &mut Owners,
    ) -> Result<(), Unavailable> {
        match self.show_once(&key, notification, owners).await {
            // The server quit since it was looked up: its successor is asked, once.
            Err(Unavailable::Missing { .. }) => {
                if let Some(server) = self.server.take() {
                    owners.gone(&server.owner, SUCCESSION).await;
                    if !self.portal {
                        self.shown.clear();
                    }
                }
                self.show_once(&key, notification, owners).await?;
            }
            other => other?,
        }
        if self.shown.len() > MOST_SHOWN {
            let oldest = self.shown[0].key.clone();
            if let Err(reason) = self.withdraw(&oldest, owners).await {
                tracing::debug!(%reason, "an old notification could not be withdrawn");
            }
        }
        Ok(())
    }

    async fn show_once(
        &mut self,
        key: &NotificationKey,
        notification: &Notification,
        owners: &mut Owners,
    ) -> Result<(), Unavailable> {
        let (owner, actions, markup) = {
            let server = self.server(owners).await?;
            (server.owner.clone(), server.actions, server.markup)
        };
        let title = notification.title.to_text(TITLE_LIMIT);
        let body = notification.body.to_text(BODY_LIMIT);
        let button = notification
            .button
            .as_deref()
            .map(|button| Sentence::from(button).to_text(BUTTON_LIMIT));
        let (id, since) = if self.portal {
            let message = portal_notification(&title, &body, button.as_deref());
            let reply = self
                .service
                .call_owner(&owner, "AddNotification", &(key.as_str(), message))
                .await?;
            (0, reply.recv_position())
        } else {
            let replaces = self
                .shown
                .iter()
                .find(|shown| shown.key == *key)
                .map_or(0, |shown| shown.id);
            let body = if markup { escape_markup(&body) } else { body };
            let mut offered = Vec::new();
            if actions {
                offered.extend([DEFAULT_ACTION, "Open my-drive"]);
                if let Some(button) = &button {
                    offered.extend([BUTTON_ACTION, button.as_str()]);
                }
            }
            let hints = HashMap::from([
                ("desktop-entry", Variant::from(APPLICATION_ID)),
                ("urgency", Variant::from(1_u8)),
            ]);
            // -1: the server decides how long it stays.
            let arguments = (
                "my-drive",
                replaces,
                APPLICATION_ID,
                title.as_str(),
                body.as_str(),
                offered,
                hints,
                -1_i32,
            );
            let reply = self
                .service
                .call_owner(&owner, "Notify", &arguments)
                .await?;
            let id: u32 = self.service.read(&reply)?;
            if id == 0 {
                return Err(self.service.bad_answer());
            }
            (id, reply.recv_position())
        };
        // Two of ours cannot have one number: the newer one has it.
        self.shown
            .retain(|shown| shown.key != *key && (self.portal || shown.id != id));
        self.shown.push(Shown {
            key: key.clone(),
            id,
            button: button.is_some(),
            since,
            token: None,
        });
        Ok(())
    }

    async fn withdraw(
        &mut self,
        key: &NotificationKey,
        owners: &Owners,
    ) -> Result<(), Unavailable> {
        let place = self.shown.iter().position(|shown| shown.key == *key);
        let shown = place.map(|place| self.shown.remove(place));
        let result = if self.portal {
            // Also one of an earlier run of the daemon, which only the portal still knows.
            self.service
                .call("RemoveNotification", &(key.as_str(),))
                .await
        } else {
            let (Some(shown), Some(owner)) = (shown, owners.current()) else {
                return Ok(());
            };
            if self.server.as_ref().map(|server| &server.owner) != Some(&owner) {
                return Ok(());
            }
            self.service
                .call_owner(&owner, "CloseNotification", &(shown.id,))
                .await
        };
        match result {
            // Gone already, by the user's hand or with its server.
            Ok(_) | Err(Unavailable::Refused { .. } | Unavailable::Missing { .. }) => Ok(()),
            Err(reason) => Err(reason),
        }
    }

    fn signal(&mut self, message: &Message, owners: &Owners) {
        let header = message.header();
        let owner = owners.current();
        let from_owner = match (&owner, header.sender()) {
            (Some(owner), Some(sender)) => owner.as_str() == sender.as_str(),
            _ => false,
        };
        let Some(member) = header.member().filter(|_| from_owner) else {
            return;
        };
        let body = message.body();
        if self.portal {
            if member == "ActionInvoked"
                && let Ok((key, action, parameters)) =
                    body.deserialize::<(String, String, Vec<OwnedVariant>)>()
            {
                let token = portal_token(&parameters);
                self.answer(|shown| shown.key.0 == key, &action, token);
            }
            return;
        }
        // The numbers of a server that is not the one asked last mean nothing.
        if self.server.as_ref().map(|server| &server.owner) != owner.as_ref() {
            return;
        }
        match member.as_str() {
            "ActivationToken" => {
                if let Ok((id, token)) = body.deserialize::<(u32, &str)>()
                    && let Some(shown) = self.shown.iter_mut().find(|shown| shown.id == id)
                {
                    shown.token = ActivationToken::new(token);
                }
            }
            "ActionInvoked" => {
                if let Ok((id, action)) = body.deserialize::<(u32, &str)>() {
                    self.answer(|shown| shown.id == id, action, None);
                }
            }
            "NotificationClosed" => {
                if let Ok((id, _reason)) = body.deserialize::<(u32, u32)>() {
                    let position = message.recv_position();
                    self.shown
                        .retain(|shown| shown.id != id || position < shown.since);
                }
            }
            _ => {}
        }
    }

    /// Hands on what the user pressed, when it was offered.
    fn answer(
        &mut self,
        which: impl Fn(&Shown) -> bool,
        action: &str,
        token: Option<ActivationToken>,
    ) {
        let Some(shown) = self.shown.iter_mut().find(|shown| which(shown)) else {
            return;
        };
        let pressed = match action {
            DEFAULT_ACTION => Pressed::Notification,
            BUTTON_ACTION if shown.button => Pressed::Button,
            _ => return,
        };
        let activated = Activated {
            key: shown.key.clone(),
            pressed,
            token: token.or(shown.token.take()),
        };
        if self.answers.try_send(activated).is_err() {
            tracing::warn!("nobody takes the answer to a notification");
        }
    }
}

impl Request {
    fn answer(self, result: Result<(), Unavailable>) {
        let (Self::Show(_, _, reply) | Self::Withdraw(_, reply) | Self::WithdrawAll(reply)) = self;
        let _ = reply.send(result);
    }
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Show(..) => "Show",
            Self::Withdraw(..) => "Withdraw",
            Self::WithdrawAll(_) => "WithdrawAll",
        })
    }
}

/// The portal's form of a notification. Its body is plain text, and actions that do not start with
/// `app.` come back as `ActionInvoked`.
fn portal_notification<'a>(
    title: &'a str,
    body: &'a str,
    button: Option<&'a str>,
) -> HashMap<&'static str, Variant<'a>> {
    let mut notification = HashMap::from([
        ("title", Variant::from(title)),
        ("body", Variant::from(body)),
        ("priority", Variant::from("normal")),
        ("default-action", Variant::from(DEFAULT_ACTION)),
    ]);
    if let Some(button) = button {
        let button = HashMap::from([
            ("label", Variant::from(button)),
            ("action", Variant::from(BUTTON_ACTION)),
        ]);
        notification.insert("buttons", Variant::from(vec![button]));
    }
    notification
}

/// The activation token in the portal's `ActionInvoked`: in the platform data, which is the first
/// parameter for an action without a target, as ours are.
fn portal_token(parameters: &[OwnedVariant]) -> Option<ActivationToken> {
    let Variant::Dict(platform_data) = &**parameters.first()? else {
        return None;
    };
    let token: Option<String> = platform_data.get(&"activation-token").ok()?;
    ActivationToken::new(&token?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn keys_are_short_and_plain() {
        assert!(NotificationKey::new("conflicts.3f2a-B_1").is_some());
        assert!(NotificationKey::new(&"k".repeat(128)).is_some());
        for bad in ["", "a b", "ü", "a/b", &"k".repeat(129)] {
            assert_eq!(NotificationKey::new(bad), None);
        }
    }

    #[test]
    fn the_token_is_found_in_the_platform_data() {
        let owned = |value: Variant<'static>| value.try_into_owned().unwrap();
        let data = |token: Variant<'static>| {
            owned(Variant::from(HashMap::from([("activation-token", token)])))
        };
        assert_eq!(
            portal_token(&[data("abc".into())]),
            ActivationToken::new("abc")
        );
        assert_eq!(portal_token(&[data(7_u32.into())]), None);
        assert_eq!(portal_token(&[data("a\nb".into())]), None);
        assert_eq!(portal_token(&[owned("abc".into())]), None);
        assert_eq!(portal_token(&[]), None);
    }

    proptest! {
        #[test]
        fn any_platform_data_is_survived(texts in proptest::collection::hash_map(".{0,12}", ".{0,600}", 0..5)) {
            let data = Variant::from(texts.clone()).try_into_owned().unwrap();
            // Texts as plain strings, not variants: the wrong shape.
            if let Some(token) = portal_token(&[data]) {
                prop_assert_eq!(texts.get("activation-token").map(String::as_str), Some(token.as_str()));
            }
        }
    }
}
