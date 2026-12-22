//! A programmable Secret Service for the tests in `service.rs`: what GNOME Keyring cannot be made
//! to do. It answers at the message level, so it can also answer with the wrong shape, answer
//! with an error, or not answer at all. It runs on a private bus (`my_drive_test_bus`) and never
//! reaches the user's session.
//!
//! Its key exchange is the server side of `dh-ietf1024-sha256-aes128-cbc-pkcs7`, written here
//! again from the specification rather than borrowed from the crate under test, so the two can
//! disagree when one is wrong.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard},
};

use aes::Aes128;
use cbc::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
use crypto_bigint::{
    Odd, U1024,
    modular::{FixedMontyForm, FixedMontyParams},
};
use futures_util::StreamExt;
use hkdf::Hkdf;
use my_drive_test_bus::TestBus;
use sha2::Sha256;
use zbus::{
    Connection, MessageStream, ObjectPath, OwnedObjectPath, OwnedVariant, Variant,
    message::{Message, Type as MessageType},
    names::OwnedUniqueName,
};

/// The Secret Service's paths and names.
pub(crate) const ROOT: &str = "/org/freedesktop/secrets";
const NAME: &str = "org.freedesktop.secrets";
const SERVICE: &str = "org.freedesktop.Secret.Service";
const COLLECTION: &str = "org.freedesktop.Secret.Collection";
const ITEM: &str = "org.freedesktop.Secret.Item";
const SESSION: &str = "org.freedesktop.Secret.Session";
const PROMPT: &str = "org.freedesktop.Secret.Prompt";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const ALGORITHM: &str = "dh-ietf1024-sha256-aes128-cbc-pkcs7";

/// The Second Oakley Group's prime (RFC 2409 §6.2).
const PRIME_HEX: &str = concat!(
    "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD1",
    "29024E088A67CC74020BBEA63B139B22514A08798E3404DD",
    "EF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245",
    "E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED",
    "EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE65381",
    "FFFFFFFFFFFFFFFF",
);

/// How the service answers `OpenSession`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SessionMode {
    /// The real key exchange.
    Exchange,
    /// `org.freedesktop.DBus.Error.NotSupported`, as a service without encrypted sessions.
    NotSupported,
    /// This public key, whatever the client sent.
    PublicKey(Vec<u8>),
    /// A string where the public key belongs.
    NotBytes,
}

/// How the service answers `Unlock`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnlockMode {
    /// A prompt that unlocks everything asked and completes.
    Prompt,
    /// A prompt that completes without being dismissed but unlocks nothing.
    PromptUnlockingNothing,
    /// A prompt the user dismisses.
    PromptDismissed,
    /// No prompt: unlocked at once.
    AtOnce,
    /// No prompt and nothing unlocked: the service unlocks in a window of its own, later
    /// ([`FakeService::unlock_everything`]).
    Elsewhere,
}

/// How the service answers a change (`CreateItem`, `Item.Delete`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChangeMode {
    /// Done at once, no prompt.
    AtOnce,
    /// A prompt that does the change and completes.
    Prompt,
    /// A prompt the user dismisses; nothing changes.
    PromptDismissed,
    /// A prompt that stays open; nothing changes until the user answers it
    /// ([`FakeService::answer_open_prompts`]).
    PromptHanging,
    /// A prompt that does the change but never completes.
    PromptDoingItAndHanging,
    /// `IsLocked`, from a collection that says it is unlocked.
    ClaimsLocked,
}

/// What the service does; tests change it at will through [`FakeService::behaviour`].
#[derive(Debug, Clone)]
pub(crate) struct Behaviour {
    pub(crate) session: SessionMode,
    /// Searches show nothing of a locked collection (KeePassXC).
    pub(crate) hide_locked: bool,
    pub(crate) unlock: UnlockMode,
    pub(crate) create_item: ChangeMode,
    pub(crate) delete: ChangeMode,
    /// Methods (by member name) the service never answers.
    pub(crate) silent: HashSet<&'static str>,
    /// Methods (by member name) answered with a string instead of their real reply.
    pub(crate) wrong_shape: HashSet<&'static str>,
    /// An item method (by member name) before which the item goes away, as if another program
    /// deleted it just then; once, for the first item the method is called on.
    pub(crate) vanish_before: Option<&'static str>,
    /// A method (by member name) before which every collection opens, without a signal; once.
    pub(crate) unlock_before: Option<&'static str>,
    /// The error name for an object that does not exist.
    pub(crate) gone_error: &'static str,
    /// Store a different secret than the one sent.
    pub(crate) corrupt_stored: bool,
    /// Announce changes with `CollectionChanged` signals.
    pub(crate) signals: bool,
}

impl Default for Behaviour {
    fn default() -> Self {
        Self {
            session: SessionMode::Exchange,
            hide_locked: false,
            unlock: UnlockMode::Prompt,
            create_item: ChangeMode::AtOnce,
            delete: ChangeMode::AtOnce,
            silent: HashSet::new(),
            wrong_shape: HashSet::new(),
            vanish_before: None,
            unlock_before: None,
            gone_error: "org.freedesktop.Secret.Error.NoSuchObject",
            corrupt_stored: false,
            signals: true,
        }
    }
}

/// One stored item.
#[derive(Debug, Clone)]
pub(crate) struct Item {
    pub(crate) path: String,
    pub(crate) collection: String,
    pub(crate) attributes: HashMap<String, String>,
    pub(crate) label: String,
    pub(crate) secret: Vec<u8>,
    pub(crate) locked: bool,
    pub(crate) modified: u64,
    /// What `Attributes` shows while the item is locked: `None` refuses to tell (`IsLocked`).
    pub(crate) shown_when_locked: Option<HashMap<String, String>>,
}

#[derive(Debug)]
struct Collection {
    path: String,
    locked: bool,
}

#[derive(Debug, Clone)]
enum Job {
    Unlock(Vec<String>, UnlockMode),
    CreateItem(Item, ChangeMode),
    Delete(String, ChangeMode),
    CreateCollection(String),
}

#[derive(Debug, Default)]
struct State {
    behaviour: Behaviour,
    collections: Vec<Collection>,
    aliases: HashMap<String, String>,
    items: Vec<Item>,
    sessions: HashMap<String, [u8; 16]>,
    prompts: HashMap<String, Job>,
    /// The hanging prompts shown and not answered yet, with their jobs, in order.
    open: Vec<(String, Job)>,
    calls: Vec<String>,
    next: u64,
    clock: u64,
}

impl State {
    fn next(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn collection_locked(&self, path: &str) -> bool {
        self.collections
            .iter()
            .any(|collection| collection.path == path && collection.locked)
    }

    fn item_locked(&self, item: &Item) -> bool {
        item.locked || self.collection_locked(&item.collection)
    }
}

/// The fake service, owning `org.freedesktop.secrets` on a test bus until it is dropped or
/// [`FakeService::quit`] is called.
pub(crate) struct FakeService {
    connection: Connection,
    state: Arc<Mutex<State>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeService {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FakeService {
    /// Serves on `bus` with `behaviour` and nothing stored: no collection at all.
    pub(crate) async fn serve(bus: &TestBus, behaviour: Behaviour) -> Self {
        let connection = bus.connect().await.unwrap();
        let state = Arc::new(Mutex::new(State {
            behaviour,
            ..State::default()
        }));
        let stream = MessageStream::from(&connection);
        let task = tokio::spawn(run(connection.clone(), stream, Arc::clone(&state)));
        connection.request_name(NAME).await.unwrap();
        Self {
            connection,
            state,
            task,
        }
    }

    /// Serves with an unlocked `login` collection that is the default.
    pub(crate) async fn with_default_keyring(bus: &TestBus, behaviour: Behaviour) -> Self {
        let service = Self::serve(bus, behaviour).await;
        let login = service.add_collection("login", false);
        service.set_alias("default", &login);
        service
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// The service's unique name on the bus.
    pub(crate) fn unique_name(&self) -> OwnedUniqueName {
        self.connection.unique_name().unwrap().clone()
    }

    /// Changes the behaviour.
    pub(crate) fn behaviour(&self, change: impl FnOnce(&mut Behaviour)) {
        change(&mut self.state().behaviour);
    }

    pub(crate) fn add_collection(&self, name: &str, locked: bool) -> String {
        let path = format!("{ROOT}/collection/{name}");
        self.state().collections.push(Collection {
            path: path.clone(),
            locked,
        });
        path
    }

    pub(crate) fn set_alias(&self, alias: &str, collection: &str) {
        self.state()
            .aliases
            .insert(alias.to_owned(), collection.to_owned());
    }

    pub(crate) fn set_collection_locked(&self, collection: &str, locked: bool) {
        let mut state = self.state();
        for found in &mut state.collections {
            if found.path == collection {
                found.locked = locked;
            }
        }
    }

    /// Adds an unlocked item to `collection` and returns its path. `modified` 0 takes the next
    /// tick of the service's clock.
    pub(crate) fn add_item(
        &self,
        collection: &str,
        attributes: &[(&str, &str)],
        secret: &[u8],
        modified: u64,
    ) -> String {
        let mut state = self.state();
        let number = state.next();
        let path = format!("{collection}/{number}");
        let modified = if modified == 0 {
            state.clock += 1;
            state.clock
        } else {
            modified
        };
        state.items.push(Item {
            path: path.clone(),
            collection: collection.to_owned(),
            attributes: attributes
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            label: "an item".to_owned(),
            secret: secret.to_vec(),
            locked: false,
            modified,
            shown_when_locked: None,
        });
        path
    }

    /// Locks or unlocks one item, and sets what its attributes show while locked.
    pub(crate) fn set_item_locked(
        &self,
        item: &str,
        locked: bool,
        shown_when_locked: Option<&[(&str, &str)]>,
    ) {
        let mut state = self.state();
        for found in &mut state.items {
            if found.path == item {
                found.locked = locked;
                found.shown_when_locked = shown_when_locked.map(|shown| {
                    shown
                        .iter()
                        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                        .collect()
                });
            }
        }
    }

    /// Unlocks every collection and item, as the user does in the service's own window, and
    /// announces it when the behaviour says so.
    pub(crate) async fn unlock_everything(&self) {
        {
            let mut state = self.state();
            for collection in &mut state.collections {
                collection.locked = false;
            }
            for item in &mut state.items {
                item.locked = false;
            }
        }
        self.announce().await;
    }

    /// The prompts shown that hang, waiting for the user.
    pub(crate) fn open_prompts(&self) -> usize {
        self.state().open.len()
    }

    /// Answers every hanging prompt as the user does at last, however long ago the client
    /// stopped waiting: accepted, its change is made; either way it completes.
    pub(crate) async fn answer_open_prompts(&self, accept: bool) {
        let open = std::mem::take(&mut self.state().open);
        self.answer(open, accept).await;
    }

    /// The same for the newest hanging prompt alone.
    pub(crate) async fn answer_newest_prompt(&self, accept: bool) {
        let newest = self.state().open.pop();
        self.answer(newest, accept).await;
    }

    async fn answer(&self, open: impl IntoIterator<Item = (String, Job)>, accept: bool) {
        for (prompt, job) in open {
            let mode = if accept {
                ChangeMode::Prompt
            } else {
                ChangeMode::PromptDismissed
            };
            let job = match job {
                Job::CreateItem(item, _) => Job::CreateItem(item, mode),
                Job::Delete(item, _) => Job::Delete(item, mode),
                other => other,
            };
            self.state().prompts.insert(prompt.clone(), job);
            run_prompt(&self.connection, &self.state, &prompt).await;
        }
    }

    /// Sends `CollectionChanged` when the behaviour says so.
    pub(crate) async fn announce(&self) {
        let signals = self.state().behaviour.signals;
        if signals {
            announce(&self.connection).await;
        }
    }

    pub(crate) fn items(&self) -> Vec<Item> {
        self.state().items.clone()
    }

    /// The secrets of the items whose attributes hold `account` = `key`.
    pub(crate) fn secrets_of(&self, key: &str) -> Vec<Vec<u8>> {
        self.state()
            .items
            .iter()
            .filter(|item| item.attributes.get("account").map(String::as_str) == Some(key))
            .map(|item| item.secret.clone())
            .collect()
    }

    /// Every call so far, as "Member path".
    pub(crate) fn calls(&self) -> Vec<String> {
        self.state().calls.clone()
    }

    /// How many calls of `member` were made.
    pub(crate) fn count(&self, member: &str) -> usize {
        self.state()
            .calls
            .iter()
            .filter(|call| call.split(' ').next() == Some(member))
            .count()
    }

    /// The sessions still open.
    pub(crate) fn open_sessions(&self) -> usize {
        self.state().sessions.len()
    }

    /// Disconnects from the bus.
    pub(crate) async fn quit(self) {
        self.connection.clone().close().await.ok();
    }
}

async fn announce(connection: &Connection) {
    let collection = ObjectPath::try_from(format!("{ROOT}/collection/login")).unwrap();
    connection
        .emit_signal(
            None::<&str>,
            ROOT,
            SERVICE,
            "CollectionChanged",
            &(collection,),
        )
        .await
        .ok();
}

/// Answers every method call that reaches the service's connection.
async fn run(connection: Connection, mut stream: MessageStream, state: Arc<Mutex<State>>) {
    while let Some(Ok(message)) = stream.next().await {
        if message.message_type() != MessageType::MethodCall {
            continue;
        }
        let header = message.header();
        let (Some(path), Some(member)) = (header.path(), header.member()) else {
            continue;
        };
        let path = path.to_string();
        let member = member.to_string();
        let interface = header
            .interface()
            .map(ToString::to_string)
            .unwrap_or_default();
        let (silent, wrong) = {
            let mut state = state.lock().unwrap();
            state.calls.push(format!("{member} {path}"));
            (
                state.behaviour.silent.contains(member.as_str()),
                state.behaviour.wrong_shape.contains(member.as_str()),
            )
        };
        if silent {
            continue;
        }
        if wrong {
            connection.reply(&header, &("unexpected",)).await.ok();
            continue;
        }
        let answer = answer(&state, &message, &path, &interface, &member);
        match answer {
            Answer::Reply(reply) => {
                connection
                    .send(&reply.build(&connection, &header))
                    .await
                    .ok();
            }
            Answer::Error(name) => {
                let error = Message::error(&header, name)
                    .build(&(format!("fake: {name}"),))
                    .unwrap();
                connection.send(&error).await.ok();
            }
            Answer::Prompted(prompt) => {
                connection.reply(&header, &()).await.ok();
                run_prompt(&connection, &state, &prompt).await;
            }
        }
    }
}

/// A reply body, built once the connection is known.
enum Body {
    Unit,
    Path(String),
    Paths(Vec<String>, Vec<String>),
    PathPair(String, String),
    PathsAndPath(Vec<String>, String),
    Value(OwnedVariant),
    Session(OwnedVariant, String),
    Secret(String, Vec<u8>, Vec<u8>),
}

impl Body {
    fn build(self, _connection: &Connection, header: &zbus::message::Header<'_>) -> Message {
        let reply = Message::method_return(header);
        let path = |text: String| OwnedObjectPath::try_from(text).unwrap();
        let paths = |list: Vec<String>| list.into_iter().map(path).collect::<Vec<_>>();
        match self {
            Self::Unit => reply.build(&()),
            Self::Path(one) => reply.build(&(path(one),)),
            Self::Paths(a, b) => reply.build(&(paths(a), paths(b))),
            Self::PathPair(a, b) => reply.build(&(path(a), path(b))),
            Self::PathsAndPath(a, b) => reply.build(&(paths(a), path(b))),
            Self::Value(value) => reply.build(&(value,)),
            Self::Session(value, session) => reply.build(&(value, path(session))),
            Self::Secret(session, iv, ciphertext) => {
                reply.build(&((path(session), iv, ciphertext, "text/plain"),))
            }
        }
        .unwrap()
    }
}

enum Answer {
    Reply(Body),
    Error(&'static str),
    /// `Prompt.Prompt` was called: answer it, then run the prompt's job.
    Prompted(String),
}

const IS_LOCKED: &str = "org.freedesktop.Secret.Error.IsLocked";
const INVALID_ARGS: &str = "org.freedesktop.DBus.Error.InvalidArgs";

#[allow(
    clippy::too_many_lines,
    reason = "one match over the whole interface reads better than a function per method"
)]
fn answer(
    state: &Arc<Mutex<State>>,
    message: &Message,
    path: &str,
    interface: &str,
    member: &str,
) -> Answer {
    let mut state = state.lock().unwrap();
    let gone = state.behaviour.gone_error;
    if state.behaviour.vanish_before == Some(member)
        && let Some(index) = state.items.iter().position(|item| item.path == path)
    {
        // Once: the next item answers normally.
        state.behaviour.vanish_before = None;
        state.items.remove(index);
    }
    if state.behaviour.unlock_before == Some(member) {
        state.behaviour.unlock_before = None;
        for collection in &mut state.collections {
            collection.locked = false;
        }
    }
    let body = message.body();
    match (interface, member) {
        (SERVICE, "ReadAlias") => {
            let Ok(name) = body.deserialize::<String>() else {
                return Answer::Error(INVALID_ARGS);
            };
            Answer::Reply(Body::Path(
                state
                    .aliases
                    .get(&name)
                    .cloned()
                    .unwrap_or_else(|| "/".to_owned()),
            ))
        }
        (SERVICE, "OpenSession") => {
            let Ok((algorithm, input)) = body.deserialize::<(String, OwnedVariant)>() else {
                return Answer::Error(INVALID_ARGS);
            };
            let number = state.next();
            let session = format!("{ROOT}/session/{number}");
            match state.behaviour.session.clone() {
                SessionMode::NotSupported => {
                    Answer::Error("org.freedesktop.DBus.Error.NotSupported")
                }
                SessionMode::PublicKey(key) => {
                    state.sessions.insert(session.clone(), [0; 16]);
                    Answer::Reply(Body::Session(
                        Variant::from(key).try_into().unwrap(),
                        session,
                    ))
                }
                SessionMode::NotBytes => {
                    state.sessions.insert(session.clone(), [0; 16]);
                    Answer::Reply(Body::Session(
                        Variant::from("text").try_into().unwrap(),
                        session,
                    ))
                }
                SessionMode::Exchange => {
                    if algorithm != ALGORITHM {
                        return Answer::Error("org.freedesktop.DBus.Error.NotSupported");
                    }
                    let Ok(peer) = Vec::<u8>::try_from(input) else {
                        return Answer::Error(INVALID_ARGS);
                    };
                    let (public, key) = exchange(&peer);
                    state.sessions.insert(session.clone(), key);
                    Answer::Reply(Body::Session(
                        Variant::from(public).try_into().unwrap(),
                        session,
                    ))
                }
            }
        }
        (SERVICE, "SearchItems") => {
            let Ok(wanted) = body.deserialize::<HashMap<String, String>>() else {
                return Answer::Error(INVALID_ARGS);
            };
            let mut unlocked = Vec::new();
            let mut locked = Vec::new();
            for item in &state.items {
                let matches = wanted
                    .iter()
                    .all(|(name, value)| item.attributes.get(name) == Some(value));
                if !matches {
                    continue;
                }
                if state.behaviour.hide_locked && state.collection_locked(&item.collection) {
                    continue;
                }
                if state.item_locked(item) {
                    locked.push(item.path.clone());
                } else {
                    unlocked.push(item.path.clone());
                }
            }
            Answer::Reply(Body::Paths(unlocked, locked))
        }
        (SERVICE, "Unlock") => {
            let Ok(objects) = body.deserialize::<Vec<OwnedObjectPath>>() else {
                return Answer::Error(INVALID_ARGS);
            };
            let targets: Vec<String> = objects.iter().map(ToString::to_string).collect();
            match state.behaviour.unlock {
                UnlockMode::AtOnce => {
                    unlock(&mut state, &targets);
                    Answer::Reply(Body::PathsAndPath(targets, "/".to_owned()))
                }
                UnlockMode::Elsewhere => {
                    Answer::Reply(Body::PathsAndPath(Vec::new(), "/".to_owned()))
                }
                mode => {
                    let prompt = new_prompt(&mut state, Job::Unlock(targets, mode));
                    Answer::Reply(Body::PathsAndPath(Vec::new(), prompt))
                }
            }
        }
        (SERVICE, "CreateCollection") => {
            let Ok((_, alias)) = body.deserialize::<(HashMap<String, OwnedVariant>, String)>()
            else {
                return Answer::Error(INVALID_ARGS);
            };
            let prompt = new_prompt(&mut state, Job::CreateCollection(alias));
            Answer::Reply(Body::PathPair("/".to_owned(), prompt))
        }
        (COLLECTION, "CreateItem") => {
            type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);
            let Ok((properties, (session, iv, ciphertext, _), replace)) =
                body.deserialize::<(HashMap<String, OwnedVariant>, Secret, bool)>()
            else {
                return Answer::Error(INVALID_ARGS);
            };
            if !state
                .collections
                .iter()
                .any(|collection| collection.path == path)
            {
                return Answer::Error(gone);
            }
            if state.collection_locked(path) {
                return Answer::Error(IS_LOCKED);
            }
            let Some(key) = state.sessions.get(session.as_str()).copied() else {
                return Answer::Error("org.freedesktop.Secret.Error.NoSession");
            };
            let Some(mut secret) = decrypt(&key, &iv, &ciphertext) else {
                return Answer::Error(INVALID_ARGS);
            };
            if state.behaviour.corrupt_stored {
                secret.push(b'!');
            }
            let attributes = properties
                .get("org.freedesktop.Secret.Item.Attributes")
                .and_then(|value| {
                    HashMap::<String, String>::try_from(value.try_clone().unwrap()).ok()
                })
                .unwrap_or_default();
            let label = properties
                .get("org.freedesktop.Secret.Item.Label")
                .and_then(|value| String::try_from(value.try_clone().unwrap()).ok())
                .unwrap_or_default();
            state.clock += 1;
            let modified = state.clock;
            let existing = replace
                .then(|| {
                    state
                        .items
                        .iter()
                        .position(|item| item.collection == path && item.attributes == attributes)
                })
                .flatten();
            let item_path = match existing {
                Some(index) => state.items[index].path.clone(),
                None => format!("{path}/{}", state.next()),
            };
            let item = Item {
                path: item_path.clone(),
                collection: path.to_owned(),
                attributes,
                label,
                secret,
                locked: false,
                modified,
                shown_when_locked: None,
            };
            match state.behaviour.create_item {
                ChangeMode::AtOnce => {
                    put(&mut state, item);
                    Answer::Reply(Body::PathPair(item_path, "/".to_owned()))
                }
                ChangeMode::ClaimsLocked => Answer::Error(IS_LOCKED),
                mode => {
                    let prompt = new_prompt(&mut state, Job::CreateItem(item, mode));
                    Answer::Reply(Body::PathPair("/".to_owned(), prompt))
                }
            }
        }
        (ITEM, "Delete") => {
            let Some(item) = state.items.iter().find(|item| item.path == path) else {
                return Answer::Error(gone);
            };
            if state.item_locked(item) {
                return Answer::Error(IS_LOCKED);
            }
            match state.behaviour.delete {
                ChangeMode::AtOnce => {
                    state.items.retain(|item| item.path != path);
                    Answer::Reply(Body::Path("/".to_owned()))
                }
                ChangeMode::ClaimsLocked => Answer::Error(IS_LOCKED),
                mode => {
                    let prompt = new_prompt(&mut state, Job::Delete(path.to_owned(), mode));
                    Answer::Reply(Body::Path(prompt))
                }
            }
        }
        (ITEM, "GetSecret") => {
            let Ok(session) = body.deserialize::<OwnedObjectPath>() else {
                return Answer::Error(INVALID_ARGS);
            };
            let Some(item) = state.items.iter().find(|item| item.path == path) else {
                return Answer::Error(gone);
            };
            if state.item_locked(item) {
                return Answer::Error(IS_LOCKED);
            }
            let Some(key) = state.sessions.get(session.as_str()) else {
                return Answer::Error("org.freedesktop.Secret.Error.NoSession");
            };
            let (iv, ciphertext) = encrypt(key, &item.secret);
            Answer::Reply(Body::Secret(session.to_string(), iv, ciphertext))
        }
        (SESSION, "Close") => {
            state.sessions.remove(path);
            Answer::Reply(Body::Unit)
        }
        (PROMPT, "Prompt") => {
            if state.prompts.contains_key(path) {
                Answer::Prompted(path.to_owned())
            } else {
                Answer::Error(gone)
            }
        }
        (PROMPT, "Dismiss") => Answer::Reply(Body::Unit),
        (PROPERTIES, "Get") => {
            let Ok((_, name)) = body.deserialize::<(String, String)>() else {
                return Answer::Error(INVALID_ARGS);
            };
            property(&state, path, &name).map_or(Answer::Error(gone), |value| match value {
                Ok(value) => Answer::Reply(Body::Value(value)),
                Err(error) => Answer::Error(error),
            })
        }
        _ => Answer::Error("org.freedesktop.DBus.Error.UnknownMethod"),
    }
}

/// A property of the object at `path`: `None` when there is no such object.
fn property(state: &State, path: &str, name: &str) -> Option<Result<OwnedVariant, &'static str>> {
    let value = |value: Variant<'_>| Some(Ok(value.try_into().unwrap()));
    if path == ROOT {
        return match name {
            "Collections" => {
                let paths: Vec<OwnedObjectPath> = state
                    .collections
                    .iter()
                    .map(|collection| OwnedObjectPath::try_from(collection.path.clone()).unwrap())
                    .collect();
                value(Variant::from(paths))
            }
            _ => Some(Err(INVALID_ARGS)),
        };
    }
    if let Some(collection) = state.collections.iter().find(|found| found.path == path) {
        return match name {
            "Locked" => value(Variant::from(collection.locked)),
            _ => Some(Err(INVALID_ARGS)),
        };
    }
    let item = state.items.iter().find(|item| item.path == path)?;
    let locked = state.item_locked(item);
    match name {
        "Locked" => value(Variant::from(locked)),
        "Modified" => value(Variant::from(item.modified)),
        "Label" => value(Variant::from(item.label.clone())),
        "Attributes" if !locked => value(Variant::from(item.attributes.clone())),
        "Attributes" => match &item.shown_when_locked {
            Some(shown) => value(Variant::from(shown.clone())),
            None => Some(Err(IS_LOCKED)),
        },
        _ => Some(Err(INVALID_ARGS)),
    }
}

fn new_prompt(state: &mut State, job: Job) -> String {
    let prompt = format!("{ROOT}/prompt/{}", state.next());
    state.prompts.insert(prompt.clone(), job);
    prompt
}

fn unlock(state: &mut State, targets: &[String]) {
    for collection in &mut state.collections {
        if targets.contains(&collection.path) {
            collection.locked = false;
        }
    }
    for item in &mut state.items {
        if targets.contains(&item.path) {
            item.locked = false;
        }
    }
}

fn put(state: &mut State, item: Item) {
    state.items.retain(|found| found.path != item.path);
    state.items.push(item);
}

/// Runs the job of the prompt at `prompt` and sends its `Completed` signal (unless it hangs).
async fn run_prompt(connection: &Connection, state: &Arc<Mutex<State>>, prompt: &str) {
    let completed = {
        let mut state = state.lock().unwrap();
        let Some(job) = state.prompts.remove(prompt) else {
            return;
        };
        if let Job::CreateItem(_, ChangeMode::PromptHanging)
        | Job::Delete(_, ChangeMode::PromptHanging) = &job
        {
            state.open.push((prompt.to_owned(), job));
            return;
        }
        let dismissed = || Some((true, Variant::from("").try_into().unwrap()));
        let done = |value: Variant<'_>| Some((false, value.try_into().unwrap()));
        match job {
            Job::Unlock(targets, UnlockMode::Prompt) => {
                unlock(&mut state, &targets);
                let paths: Vec<OwnedObjectPath> = targets
                    .into_iter()
                    .map(|target| OwnedObjectPath::try_from(target).unwrap())
                    .collect();
                done(Variant::from(paths))
            }
            Job::Unlock(_, UnlockMode::PromptDismissed) => dismissed(),
            Job::Unlock(..) => done(Variant::from(Vec::<OwnedObjectPath>::new())),
            Job::CreateCollection(alias) => {
                let number = state.next();
                let path = format!("{ROOT}/collection/created{number}");
                state.collections.push(Collection {
                    path: path.clone(),
                    locked: false,
                });
                if !alias.is_empty() {
                    state.aliases.insert(alias, path.clone());
                }
                done(Variant::from(OwnedObjectPath::try_from(path).unwrap()))
            }
            Job::CreateItem(item, mode) => {
                let path = OwnedObjectPath::try_from(item.path.clone()).unwrap();
                match mode {
                    ChangeMode::PromptDismissed => dismissed(),
                    ChangeMode::PromptHanging | ChangeMode::ClaimsLocked => None,
                    ChangeMode::PromptDoingItAndHanging => {
                        put(&mut state, item);
                        None
                    }
                    ChangeMode::AtOnce | ChangeMode::Prompt => {
                        put(&mut state, item);
                        done(Variant::from(path))
                    }
                }
            }
            Job::Delete(item, mode) => match mode {
                ChangeMode::PromptDismissed => dismissed(),
                ChangeMode::PromptHanging | ChangeMode::ClaimsLocked => None,
                ChangeMode::PromptDoingItAndHanging => {
                    state.items.retain(|found| found.path != item);
                    None
                }
                ChangeMode::AtOnce | ChangeMode::Prompt => {
                    state.items.retain(|found| found.path != item);
                    done(Variant::from(""))
                }
            },
        }
    };
    let Some((dismissed, result)) = completed else {
        return;
    };
    let result: OwnedVariant = result;
    connection
        .emit_signal(
            None::<&str>,
            prompt,
            PROMPT,
            "Completed",
            &(dismissed, result),
        )
        .await
        .ok();
    let signals = state.lock().unwrap().behaviour.signals;
    if signals {
        announce(connection).await;
    }
}

/// The server side of the key exchange: our public value and the session's AES key.
fn exchange(peer: &[u8]) -> (Vec<u8>, [u8; 16]) {
    let modulus = Odd::<U1024>::from_be_hex(PRIME_HEX);
    let params = FixedMontyParams::new_vartime(modulus);
    let mut private = [0_u8; 128];
    getrandom::fill(&mut private).unwrap();
    let private = U1024::from_be_slice(&private);
    let public = FixedMontyForm::new(&U1024::from_u8(2), &params)
        .pow(&private)
        .retrieve()
        .to_be_bytes();
    let mut padded = [0_u8; 128];
    padded[128 - peer.len()..].copy_from_slice(peer);
    let shared = FixedMontyForm::new(&U1024::from_be_slice(&padded), &params)
        .pow(&private)
        .retrieve()
        .to_be_bytes();
    let mut key = [0_u8; 16];
    Hkdf::<Sha256>::new(None, shared.as_ref())
        .expand(&[], &mut key)
        .unwrap();
    (public.as_ref().to_vec(), key)
}

fn encrypt(key: &[u8; 16], plaintext: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut iv = [0_u8; 16];
    getrandom::fill(&mut iv).unwrap();
    let mut buffer = vec![0_u8; (plaintext.len() / 16 + 1) * 16];
    buffer[..plaintext.len()].copy_from_slice(plaintext);
    let ciphertext = cbc::Encryptor::<Aes128>::new(key.into(), (&iv).into())
        .encrypt_padded::<Pkcs7>(&mut buffer, plaintext.len())
        .unwrap()
        .to_vec();
    (iv.to_vec(), ciphertext)
}

fn decrypt(key: &[u8; 16], iv: &[u8], ciphertext: &[u8]) -> Option<Vec<u8>> {
    let iv: [u8; 16] = iv.try_into().ok()?;
    let mut buffer = ciphertext.to_vec();
    cbc::Decryptor::<Aes128>::new(key.into(), (&iv).into())
        .decrypt_padded::<Pkcs7>(&mut buffer)
        .ok()
        .map(<[u8]>::to_vec)
}
