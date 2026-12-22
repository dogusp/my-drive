//! [`SecretStore`]: storing, reading and deleting refresh tokens through the Secret Service
//! D-Bus API (<https://specifications.freedesktop.org/secret-service-spec/latest/>).

use std::{
    cmp::Ordering,
    collections::HashMap,
    future::Future,
    num::NonZeroUsize,
    pin::pin,
    sync::atomic::{AtomicUsize, Ordering as AtomicOrdering},
    time::Duration,
};

use futures_util::StreamExt;
use secrecy::{ExposeSecret, SecretString};
use tokio::sync::watch;
use zbus::{
    Connection, MessageStream, OwnedObjectPath, OwnedVariant, Variant,
    message::{Message, Type as MessageType},
    names::{BusName, OwnedUniqueName},
};
use zeroize::Zeroizing;

use crate::{
    APPLICATION, AccountKey, Error, ItemLabel, SCHEMA,
    crypto::{self, KeyPair, Sealed, SessionKey},
    error::{Target, classify, error_name, is_gone},
};

/// The Secret Service's well-known bus name.
pub(crate) const SERVICE_NAME: &str = "org.freedesktop.secrets";
const SERVICE_PATH: &str = "/org/freedesktop/secrets";
const SERVICE_INTERFACE: &str = "org.freedesktop.Secret.Service";
const COLLECTION_INTERFACE: &str = "org.freedesktop.Secret.Collection";
const ITEM_INTERFACE: &str = "org.freedesktop.Secret.Item";
const PROMPT_INTERFACE: &str = "org.freedesktop.Secret.Prompt";
const SESSION_INTERFACE: &str = "org.freedesktop.Secret.Session";
const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";
const BUS_NAME: &str = "org.freedesktop.DBus";
const BUS_PATH: &str = "/org/freedesktop/DBus";

/// The alias of the collection new items go to.
const DEFAULT_ALIAS: &str = "default";
/// The alias of the collection that lives only as long as the session (libsecret's
/// `SECRET_COLLECTION_SESSION`; GNOME Keyring always has one). It does not count as a keyring.
const SESSION_ALIAS: &str = "session";
/// The label of a default collection we have to ask the service to create (libsecret's choice).
const DEFAULT_COLLECTION_LABEL: &str = "Default keyring";
/// The attribute that holds the account key.
const ACCOUNT_ATTRIBUTE: &str = "account";
/// The schema attribute, which GNOME Keyring shows as a generic schema on a locked item.
const SCHEMA_ATTRIBUTE: &str = "xdg:schema";
/// The content type of a stored token.
const CONTENT_TYPE: &str = "text/plain";

/// How long one call to the Secret Service or the bus may take by default; see
/// [`SecretStore::with_call_timeout`]. The same as the reference D-Bus implementation's default
/// reply timeout.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(25);

/// How often [`SecretStore::wait_until_unlocked`] looks again by default when the service sent
/// no signal: a backstop for services that do not announce an unlock.
const RECHECK: Duration = Duration::from_secs(30);

/// Whether the Secret Service can take a token right now; see [`SecretStore::availability`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    /// The default collection exists and is unlocked, and none of our items is locked.
    Unlocked,
    /// The default collection, or one of our items, is locked: [`SecretStore::unlock`] asks
    /// the user to unlock it.
    Locked,
    /// The service has no keyring at all (only the session's in-memory one, if any): a GNOME
    /// Keyring that never had a login keyring, a KWallet without a wallet, a password manager
    /// that shares no database. [`SecretStore::unlock`] asks the service to create a default
    /// one, which shows the service's own window.
    NoKeyring,
    /// The service has keyrings but none is its default: the user chooses one in their password
    /// manager. my-drive does not create another (it would be a second database next to the
    /// user's own); [`SecretStore::unlock`] returns [`Error::NoKeyring`].
    NoDefaultKeyring,
}

/// How [`SecretStore::unlock`] ended when it succeeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unlocked {
    /// Nothing was locked; no prompt was shown.
    AlreadyUnlocked,
    /// The default collection or our items were locked and now all are unlocked: through the
    /// service's prompt, at once without one, or (when the service gave no prompt and unlocks
    /// in a window of its own) after the user unlocked them there.
    Unlocked,
    /// There was no keyring; the service created the default one (usually after asking the
    /// user for its password).
    KeyringCreated,
}

/// A running watch of the Secret Service ([`SecretStore::watch`]): counts the service's signals
/// (a collection created, changed or deleted, an item changed, a keyring locked or unlocked)
/// and the changes of who owns `org.freedesktop.secrets` (a service starting, quitting or
/// replaced). Dropping it ends the watch.
#[derive(Debug)]
pub struct StoreWatch {
    changes: watch::Receiver<u64>,
    task: tokio::task::JoinHandle<()>,
}

impl StoreWatch {
    /// The changes from now on. Take it **before** looking at the store: a change between the
    /// look and the wait then ends the wait at once instead of being missed.
    #[must_use]
    pub fn changes(&self) -> StoreChanges {
        let mut changes = self.changes.clone();
        changes.mark_unchanged();
        StoreChanges { changes }
    }
}

impl Drop for StoreWatch {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The changes of the Secret Service since [`StoreWatch::changes`] gave it out.
#[derive(Debug)]
pub struct StoreChanges {
    changes: watch::Receiver<u64>,
}

impl StoreChanges {
    /// Waits until something about the Secret Service may have changed since this was given
    /// out, or since the last call returned; several changes at once count as one. Dropping
    /// the future loses nothing.
    ///
    /// # Errors
    ///
    /// [`Error::BusClosed`] when the session bus connection closed or the watch ended.
    pub async fn next(&mut self) -> Result<(), Error> {
        self.changes
            .changed()
            .await
            .map_err(|_| Error::BusClosed(None))
    }
}

/// The refresh tokens of my-drive's accounts in the user's Secret Service (GNOME Keyring,
/// KWallet, KeePassXC, oo7…), and nowhere else (ARCHITECTURE §8).
///
/// # Items
///
/// Each account has one item in the default collection, labelled for people
/// ([`ItemLabel::sign_in`]: "my-drive: OneDrive sign-in for ada@example.com") and carrying three
/// attributes: `xdg:schema` = [`SCHEMA`], `application` = [`APPLICATION`] and `account` = the
/// [`AccountKey`]. The token is only ever the item's secret, never an attribute or the label.
/// An unlocked item is ours only when its attributes, read back, hold all three (extra ones are
/// allowed: KeePassXC adds its own). After storing, the item is read back in the same session
/// and compared with the token; an item that does not hold it is deleted again and the call
/// fails with [`Error::Protocol`].
///
/// # Locked keyrings
///
/// Services show locked items differently: GNOME Keyring lists them as locked, and an item it
/// loaded from disk locked shows only hashed attributes and a generic schema; KeePassXC shows
/// nothing at all of a locked database. So a locked item counts as possibly ours unless its
/// `application` or `account` attribute is readable and different from ours (a look-alike that
/// matched the search loosely is ignored), and when nothing unlocked matches while the default
/// collection is locked, the answer is [`Error::Locked`], never "no token". Another program of
/// the same user can plant a locked item with exactly our attributes in a keyring the user
/// cannot unlock; nothing can tell that one from ours (ARCHITECTURE §8, "Who else can reach the
/// tokens").
///
/// # Prompts and cancellation
///
/// Reading never shows a prompt: a locked keyring is [`Error::Locked`], and the caller decides
/// whether to [`SecretStore::unlock`] (which asks the user) or to
/// [`SecretStore::wait_until_unlocked`] (which does not). Storing and deleting show a prompt only
/// when the service asks for one to allow the change.
///
/// Every operation that can wait for the user takes a `cancel` future, and callers must pass one
/// that completes when the wait is no longer wanted (the user's Cancel, the daemon shutting
/// down): a prompt has no time limit of its own. When `cancel` completes first, the operation
/// stops wherever it is and returns [`Error::Cancelled`]; dropping the operation's future stops
/// it the same way, and both release the store's one-prompt lock and close its session. Every
/// single call to the service or the bus is limited to the call timeout ([`CALL_TIMEOUT`]),
/// after which it fails with [`Error::TimedOut`].
///
/// Neither closes the desktop's dialog: the store never sends `Prompt.Dismiss` for a prompt it
/// showed, because GNOME Keyring before 51 aborts when an open unlock prompt is dismissed ("Fix
/// crash when prompt is dismissed \[!110, #37\]" in its 51.0 NEWS; Debian 13 ships 48), which
/// would take the user's whole keyring down. The dialog stays for the user to answer or close,
/// and what they answer still applies. At most one prompt of a store is open at a time (`docs/DESIGN.md` §4.5); a
/// second call waits for the first. GNOME Keyring itself also queues an unlock behind a dialog
/// left open (tested); other services may show a second dialog.
///
/// The one `Prompt.Dismiss` the store sends is for a prompt it never showed: a service that
/// wants permission for a change answers [`SecretStore::store_without_prompt`] or
/// [`SecretStore::delete_without_prompt`], or the clean-up after a store, with a prompt, and the
/// store hands it back, so the
/// service keeps neither the prompt nor the change waiting in it. GNOME Keyring never gives one
/// for these calls, in any state: its `CreateItem` and `Item.Delete` answer at once or refuse
/// with `IsLocked` (its source, and `tests/keyring.rs` run on releases 48 and 51, 2026-12-22).
/// The specification allows it, so other services may.
///
/// # What the daemon has to do
///
/// - Store and delete for one account one after the other, never at the same time: a store
///   that overlaps a delete can leave the token behind. When an account is being signed out,
///   the daemon drops any store still pending for it (a refresh that rotated the token) rather
///   than run it after the delete.
/// - Remember the prompts that a cancelled store leaves open ([`SecretStore::store_telling`]):
///   the user may accept one after the account was signed out and its token deleted, and the
///   service then stores the token. The daemon deletes again until no such prompt can be left.
/// - After every token it loads or refreshes, compare the identity the provider reports with the
///   one recorded for the account (ARCHITECTURE §8): the store cannot vouch for an item's origin.
///
/// # Transport
///
/// Secrets travel only in a `dh-ietf1024-sha256-aes128-cbc-pkcs7` session (the crate's
/// documentation says why), opened for each operation and closed after it, also when the
/// operation is cancelled or dropped. All calls of one operation go to the service that answered
/// its first call, so a service that restarts in the middle is reported as
/// [`Error::ServiceVanished`], never mixed with its successor.
///
/// The store never connects to a bus itself: it uses the connection it is given, so tests run it
/// on a private bus and can never reach the user's own keyring.
#[derive(Debug)]
pub struct SecretStore {
    connection: Connection,
    prompt: tokio::sync::Mutex<()>,
    call_timeout: Duration,
    recheck: Duration,
}

impl SecretStore {
    /// A store on `connection`, the session bus connection of the daemon. Makes no call yet.
    #[must_use]
    pub fn new(connection: Connection) -> Self {
        Self {
            connection,
            prompt: tokio::sync::Mutex::new(()),
            call_timeout: CALL_TIMEOUT,
            recheck: RECHECK,
        }
    }

    /// Limits each call to the service or the bus to `timeout` instead of [`CALL_TIMEOUT`].
    #[must_use]
    pub fn with_call_timeout(mut self, timeout: Duration) -> Self {
        self.call_timeout = timeout;
        self
    }

    /// Makes [`SecretStore::wait_until_unlocked`] look again every `interval` when the service
    /// sends no signal, instead of every 30 seconds.
    #[must_use]
    pub fn with_recheck_interval(mut self, interval: Duration) -> Self {
        self.recheck = interval;
        self
    }

    /// The connection the store calls through.
    #[must_use]
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Whether the service runs and a token can be stored and read now, without prompting.
    /// The bus may start an installed service to answer.
    ///
    /// # Errors
    ///
    /// [`Error::NoService`] when no Secret Service runs or can be started;
    /// [`Error::ServiceVanished`], [`Error::TimedOut`], [`Error::BusClosed`],
    /// [`Error::Refused`], [`Error::Protocol`] or [`Error::Bus`] when the service or the bus
    /// fails to answer.
    pub async fn availability(&self) -> Result<Availability, Error> {
        let (owner, default) = self.default_collection().await?;
        self.state(&owner, default.as_ref()).await
    }

    /// Makes the keyring usable: unlocks the default collection and those of our items that
    /// are locked, or asks the service to create a default collection when it has no keyring
    /// at all. The service shows its own prompt when it needs the user; the call waits for it
    /// until the user answers, `cancel` completes, or the service goes away.
    ///
    /// # Errors
    ///
    /// [`Error::Dismissed`] when the user dismissed the prompt; [`Error::Locked`] when the
    /// prompt ended without being dismissed and something is still locked;
    /// [`Error::NoKeyring`] when the service has keyrings but no default one
    /// ([`Availability::NoDefaultKeyring`]), or did not make the one it created the default;
    /// [`Error::Cancelled`] when `cancel` completed first; [`Error::NoService`],
    /// [`Error::ServiceVanished`], [`Error::TimedOut`], [`Error::BusClosed`],
    /// [`Error::Refused`], [`Error::Protocol`] or [`Error::Bus`] when the service or the bus
    /// fails.
    pub async fn unlock(&self, cancel: impl Future<Output = ()>) -> Result<Unlocked, Error> {
        cancellable(cancel, self.unlock_now()).await
    }

    async fn unlock_now(&self) -> Result<Unlocked, Error> {
        let _one_prompt = self.prompt.lock().await;
        let (owner, default) = self.default_collection().await?;
        let Some(default) = default else {
            if !self.keyrings(&owner).await?.is_empty() {
                return Err(Error::NoKeyring);
            }
            self.create_default_collection(&owner).await?;
            return Ok(Unlocked::KeyringCreated);
        };
        let mut targets = Vec::new();
        if self.is_locked(&owner, &default).await? {
            targets.push(default.clone());
        }
        let schema = schema_attributes();
        let (_, locked) = self.search(&owner, &schema).await?;
        targets.extend(self.sort(&owner, Vec::new(), locked, &schema).await?.locked);
        if targets.is_empty() {
            return Ok(Unlocked::AlreadyUnlocked);
        }
        let reply = self
            .call(
                Target::Owner(&owner),
                SERVICE_PATH,
                SERVICE_INTERFACE,
                "Unlock",
                &(targets,),
            )
            .await?;
        let (_unlocked, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) = body(&reply, "Unlock")?;
        if is_none(&prompt) {
            // Unlocked at once, or the service unlocks in a window of its own (it gave us no
            // prompt to follow): wait for that, until `cancel`.
            self.wait_unlocked(&owner).await?;
            return Ok(Unlocked::Unlocked);
        }
        self.run_prompt(&owner, &prompt).await?;
        // The prompt ended without being dismissed; only what is locked now counts.
        if self.state_of(&owner).await? == Availability::Unlocked {
            Ok(Unlocked::Unlocked)
        } else {
            Err(Error::Locked)
        }
    }

    /// Waits, without prompting, until a token can be stored and read: the default collection
    /// exists and it and our items are unlocked, because the user unlocked them some other way
    /// (logging in, their password manager's own button). Returns at once when that is so
    /// already.
    ///
    /// # Errors
    ///
    /// [`Error::Cancelled`] when `cancel` completed first; [`Error::ServiceVanished`] when the
    /// service quit or was replaced meanwhile; [`Error::BusClosed`] when the session bus
    /// connection closed; [`Error::NoService`], [`Error::TimedOut`], [`Error::Refused`],
    /// [`Error::Protocol`] or [`Error::Bus`] when the service or the bus fails.
    pub async fn wait_until_unlocked(&self, cancel: impl Future<Output = ()>) -> Result<(), Error> {
        cancellable(cancel, async {
            let (owner, _) = self.default_collection().await?;
            self.wait_unlocked(&owner).await
        })
        .await
    }

    /// Waits until the service at `owner` is [`Availability::Unlocked`]: on every signal it
    /// sends, and every [`RECHECK`] for services that send none.
    async fn wait_unlocked(&self, owner: &OwnedUniqueName) -> Result<(), Error> {
        // Subscribe before looking, so a change between the look and the wait is not missed.
        let rule = zbus::MatchRule::builder()
            .msg_type(MessageType::Signal)
            .sender(owner.as_str())
            .build()
            .map_err(Error::Bus)?;
        let mut signals = self.subscribe(rule, 64).await?;
        let mut owners = self.owner_changes().await?;
        loop {
            if self.state_of(owner).await? == Availability::Unlocked {
                return Ok(());
            }
            tokio::select! {
                signal = signals.next() => if signal.is_none() {
                    return Err(Error::BusClosed(None));
                },
                change = owners.next() => if let Some(error) = owner_event(change, owner) {
                    return Err(error);
                },
                () = tokio::time::sleep(self.recheck) => {}
            }
        }
    }

    /// Waits until some program owns `org.freedesktop.secrets`, without starting one. Returns
    /// at once when one does. For a daemon that found no Secret Service and wants to retry as
    /// soon as one appears (`docs/DESIGN.md` §5.2, §9.4).
    ///
    /// # Errors
    ///
    /// [`Error::Cancelled`] when `cancel` completed first; [`Error::BusClosed`] when the
    /// session bus connection closed; [`Error::TimedOut`] or [`Error::Bus`] when the bus cannot
    /// be asked.
    pub async fn wait_for_service(&self, cancel: impl Future<Output = ()>) -> Result<(), Error> {
        cancellable(cancel, async {
            let mut owners = self.owner_changes().await?;
            let reply = self.bus_call("NameHasOwner", &(SERVICE_NAME,)).await?;
            let owned: bool = body(&reply, "NameHasOwner")?;
            if owned {
                return Ok(());
            }
            loop {
                match owners.next().await {
                    Some(Ok(message)) => {
                        if let Ok((_, _, new)) =
                            message.body().deserialize::<(String, String, String)>()
                            && !new.is_empty()
                        {
                            return Ok(());
                        }
                    }
                    // A message we could not read; the stream goes on.
                    Some(Err(_)) => {}
                    None => return Err(Error::BusClosed(None)),
                }
            }
        })
        .await
    }

    /// Tells the service a prompt it returned will not be shown (`Prompt.Dismiss` before
    /// `Prompt.Prompt`, which shows nothing), so it does not keep it. Never for a prompt that was
    /// shown, nor for one of `Unlock` or `CreateCollection` (see the type's documentation).
    /// Best effort: a service that does not answer keeps it until it times it out itself.
    async fn forget_prompt(&self, owner: &OwnedUniqueName, prompt: &OwnedObjectPath) {
        if let Err(error) = self
            .call(
                Target::Owner(owner),
                prompt.as_str(),
                PROMPT_INTERFACE,
                "Dismiss",
                &(),
            )
            .await
        {
            tracing::debug!(%error, "the password store did not take back a prompt");
        }
    }

    /// Starts watching the Secret Service, without starting one: from this call's return on,
    /// every change is seen ([`StoreWatch`]). One watch serves any number of waits.
    ///
    /// # Errors
    ///
    /// [`Error::BusClosed`], [`Error::TimedOut`] or [`Error::Bus`] when the bus cannot be asked.
    pub async fn watch(&self) -> Result<StoreWatch, Error> {
        // Owner changes first, so a service that starts or goes between this and the
        // subscription to its signals is seen.
        let owners = self.owner_changes().await?;
        let signals = self.service_signals().await?;
        let (sender, changes) = watch::channel(0);
        let watcher = Self {
            connection: self.connection.clone(),
            prompt: tokio::sync::Mutex::new(()),
            call_timeout: self.call_timeout,
            recheck: self.recheck,
        };
        // A task of its own takes the signals as they come: a stream nobody reads would hold up
        // everything else on the connection once its queue is full.
        let task = tokio::spawn(watcher.count_changes(owners, signals, sender));
        Ok(StoreWatch { changes, task })
    }

    /// Every signal of the service that owns the name now; `None` when nobody does.
    async fn service_signals(&self) -> Result<Option<MessageStream>, Error> {
        let reply = match self.bus_call("GetNameOwner", &(SERVICE_NAME,)).await {
            Ok(reply) => reply,
            Err(Error::Bus(error))
                if error_name(&error).as_deref()
                    == Some("org.freedesktop.DBus.Error.NameHasNoOwner") =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let owner: String = body(&reply, "GetNameOwner")?;
        let rule = zbus::MatchRule::builder()
            .msg_type(MessageType::Signal)
            .sender(owner.as_str())
            .build()
            .map_err(Error::Bus)?;
        self.subscribe(rule, 64).await.map(Some)
    }

    /// Counts the changes of the service in `changes` until the connection closes.
    async fn count_changes(
        self,
        mut owners: MessageStream,
        mut signals: Option<MessageStream>,
        changes: watch::Sender<u64>,
    ) {
        loop {
            let signal = async {
                match signals.as_mut() {
                    Some(signals) => signals.next().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                signal = signal => if signal.is_none() {
                    return;
                },
                change = owners.next() => {
                    if change.is_none() {
                        return;
                    }
                    // Another service, or none: its signals from here on, and only then the
                    // count, so whoever looks because of it misses nothing after.
                    signals = loop {
                        match self.service_signals().await {
                            Ok(signals) => break signals,
                            Err(Error::BusClosed(_)) => return,
                            Err(error) => {
                                tracing::debug!(%error, "cannot follow the password store's signals yet");
                                tokio::time::sleep(self.recheck).await;
                            }
                        }
                    };
                }
            }
            changes.send_modify(|count| *count = count.wrapping_add(1));
        }
    }

    /// Stores `token` as the sign-in of `account`, replacing the one stored before.
    ///
    /// The item goes to the default collection with `label`, and is read back and compared
    /// with `token` before the call returns. When the service asks for a prompt to allow the
    /// change, the call waits for the user like [`SecretStore::unlock`]. Older copies for the
    /// same account (left by a crash between two stores) are removed.
    ///
    /// # Errors
    ///
    /// [`Error::Locked`] when the default collection is locked, [`Error::NoKeyring`] when there
    /// is none (see [`SecretStore::availability`]); [`Error::Dismissed`] when a prompt was
    /// needed and the user dismissed it; [`Error::Cancelled`] when `cancel` completed first
    /// (the token may still be stored if a prompt was open: see [`Error::Cancelled`]);
    /// [`Error::EncryptionUnsupported`] when the service cannot open an encrypted session;
    /// [`Error::Protocol`] when the item does not hold the token afterwards; [`Error::Crypto`]
    /// when the key exchange fails; [`Error::NoService`], [`Error::ServiceVanished`],
    /// [`Error::TimedOut`], [`Error::BusClosed`], [`Error::Refused`] or [`Error::Bus`] when the
    /// service or the bus fails.
    pub async fn store(
        &self,
        account: &AccountKey,
        label: &ItemLabel,
        token: &SecretString,
        cancel: impl Future<Output = ()>,
    ) -> Result<(), Error> {
        self.store_telling(account, label, token, |_| std::future::ready(()), cancel)
            .await
    }

    /// [`SecretStore::store`], telling the caller who is about to ask the user: when the service
    /// asks for a prompt to allow the change, `before_prompt` runs to its end with the service
    /// that will show it, and only then is the prompt shown. The prompt outlives this call when it
    /// is cancelled or fails, and the service stores the token should the user accept it later, for
    /// as long as [`SecretStore::may_still_ask`] says so. `Ok` and [`Error::Dismissed`] say that
    /// the prompt is over.
    ///
    /// # Errors
    ///
    /// Those of [`SecretStore::store`].
    pub async fn store_telling<F, D>(
        &self,
        account: &AccountKey,
        label: &ItemLabel,
        token: &SecretString,
        before_prompt: F,
        cancel: impl Future<Output = ()>,
    ) -> Result<(), Error>
    where
        F: FnOnce(PromptOwner) -> D,
        D: Future<Output = ()>,
    {
        self.store_with(Some(before_prompt), account, label, token, cancel)
            .await
    }

    /// Whether a prompt `owner` showed may still be answered: it is still on this bus. `false`
    /// is final: a bus never gives a unique name twice, and another bus is another session,
    /// whose services ended with it.
    ///
    /// # Errors
    ///
    /// [`Error::BusClosed`], [`Error::TimedOut`], [`Error::Protocol`] or [`Error::Bus`] when the
    /// bus cannot be asked.
    pub async fn may_still_ask(&self, owner: &PromptOwner) -> Result<bool, Error> {
        if self.bus_id().await? != owner.bus {
            return Ok(false);
        }
        let reply = self
            .bus_call("NameHasOwner", &(owner.service.as_str(),))
            .await?;
        body(&reply, "NameHasOwner")
    }

    /// The bus's own id: 32 hexadecimal digits, new for every bus that is started.
    async fn bus_id(&self) -> Result<String, Error> {
        let reply = self.bus_call("GetId", &()).await?;
        let id: String = body(&reply, "GetId")?;
        if PromptOwner::is_bus_id(&id) {
            Ok(id)
        } else {
            Err(Error::Protocol("the bus gave an id that is none"))
        }
    }

    /// [`SecretStore::store`] for work the user did not start (a token Microsoft rotated in the
    /// background): when the service asks for a prompt to allow the change, nothing is shown
    /// and the call fails with [`Error::PromptNeeded`].
    ///
    /// # Errors
    ///
    /// [`Error::PromptNeeded`] as above, and the errors of [`SecretStore::store`] but
    /// [`Error::Dismissed`].
    pub async fn store_without_prompt(
        &self,
        account: &AccountKey,
        label: &ItemLabel,
        token: &SecretString,
        cancel: impl Future<Output = ()>,
    ) -> Result<(), Error> {
        let none = None::<fn(PromptOwner) -> std::future::Ready<()>>;
        self.store_with(none, account, label, token, cancel).await
    }

    /// Stores with a prompt, `before_prompt` called first, or with none when it is `None`.
    async fn store_with<F, D>(
        &self,
        before_prompt: Option<F>,
        account: &AccountKey,
        label: &ItemLabel,
        token: &SecretString,
        cancel: impl Future<Output = ()>,
    ) -> Result<(), Error>
    where
        F: FnOnce(PromptOwner) -> D,
        D: Future<Output = ()>,
    {
        cancellable(cancel, async {
            let session = self.open_session(KeyPair::generate()?).await?;
            let result = self
                .store_in(&session, before_prompt, account, label, token)
                .await;
            session.close().await;
            result
        })
        .await
    }

    async fn store_in<F, D>(
        &self,
        session: &Session,
        before_prompt: Option<F>,
        account: &AccountKey,
        label: &ItemLabel,
        token: &SecretString,
    ) -> Result<(), Error>
    where
        F: FnOnce(PromptOwner) -> D,
        D: Future<Output = ()>,
    {
        let owner = &session.owner;
        let Some(collection) = self.default_collection_of(owner).await? else {
            return Err(Error::NoKeyring);
        };
        if self.is_locked(owner, &collection).await? {
            return Err(Error::Locked);
        }
        let attributes = account_attributes(account);
        let mut properties: HashMap<&str, Variant<'_>> = HashMap::new();
        properties.insert(
            "org.freedesktop.Secret.Item.Label",
            Variant::from(label.as_str()),
        );
        properties.insert(
            "org.freedesktop.Secret.Item.Attributes",
            Variant::from(attributes.clone()),
        );
        let sealed = session.key.seal(token.expose_secret().as_bytes())?;
        let secret = (
            session.path.clone(),
            sealed.iv,
            sealed.ciphertext,
            CONTENT_TYPE,
        );
        let reply = self
            .call(
                Target::Owner(owner),
                collection.as_str(),
                COLLECTION_INTERFACE,
                "CreateItem",
                &(properties, secret, true),
            )
            .await?;
        let (mut item, prompt): (OwnedObjectPath, OwnedObjectPath) = body(&reply, "CreateItem")?;
        if is_none(&item) {
            if is_none(&prompt) {
                return Err(Error::Protocol(
                    "CreateItem returned neither an item nor a prompt",
                ));
            }
            let Some(before_prompt) = before_prompt else {
                self.forget_prompt(owner, &prompt).await;
                return Err(Error::PromptNeeded);
            };
            let asks = PromptOwner {
                bus: self.bus_id().await?,
                service: owner.to_string(),
            };
            let _one_prompt = self.prompt.lock().await;
            before_prompt(asks).await;
            let result = self.run_prompt(owner, &prompt).await?;
            item = OwnedObjectPath::try_from(result)
                .map_err(|_| Error::Protocol("the CreateItem prompt did not return an item"))?;
            if is_none(&item) {
                return Err(Error::Protocol(
                    "the CreateItem prompt did not return an item",
                ));
            }
        }
        // Read back what the service stored, in the same session: a service that stored
        // something else (or a key exchange the two sides did not agree on) is caught here, not
        // at the next start.
        let stored = self.secret(session, &item).await?;
        if !constant_time_eq(&stored, token.expose_secret().as_bytes()) {
            self.delete_quietly(owner, &item).await;
            return Err(Error::Protocol("the stored item does not hold the token"));
        }
        self.remove_duplicates(owner, &attributes, &item).await;
        Ok(())
    }

    /// The stored token of `account`, or `None` when there is none. Never prompts; every call
    /// it makes is limited to the call timeout.
    ///
    /// When several items match (older copies a crash left behind), the most recently modified
    /// one is read; an item that goes away meanwhile (another program deleted it) is skipped.
    ///
    /// # Errors
    ///
    /// [`Error::Locked`] when no unlocked item of the account exists and one may be locked: a
    /// locked item that may be ours, or a locked default collection (call
    /// [`SecretStore::unlock`] or [`SecretStore::wait_until_unlocked`] and try again);
    /// [`Error::NoKeyring`] when nothing was found and the service has no default collection,
    /// so the keyring holding the item may just not be open;
    /// [`Error::Protocol`] when the stored secret is not UTF-8 text; [`Error::Crypto`] when it
    /// does not decrypt or the key exchange fails; [`Error::EncryptionUnsupported`],
    /// [`Error::NoService`], [`Error::ServiceVanished`], [`Error::TimedOut`],
    /// [`Error::BusClosed`], [`Error::Refused`] or [`Error::Bus`] when the service or the bus
    /// fails.
    pub async fn read(&self, account: &AccountKey) -> Result<Option<SecretString>, Error> {
        Box::pin(async {
            let session = self.open_session(KeyPair::generate()?).await?;
            let result = self.read_in(&session, account).await;
            session.close().await;
            result
        })
        .await
    }

    async fn read_in(
        &self,
        session: &Session,
        account: &AccountKey,
    ) -> Result<Option<SecretString>, Error> {
        let owner = &session.owner;
        let attributes = account_attributes(account);
        let (unlocked, locked) = self.search(owner, &attributes).await?;
        let items = self.sort(owner, unlocked, locked, &attributes).await?;
        let mut candidates = Vec::new();
        for item in items.unlocked {
            match self
                .property::<u64>(owner, &item, ITEM_INTERFACE, "Modified")
                .await
            {
                Ok(modified) => candidates.push((modified, item)),
                Err(error) if is_gone(&error) => {}
                Err(error) => return Err(error),
            }
        }
        candidates.sort_by(newer_first);
        for (_, item) in candidates {
            match self.secret(session, &item).await {
                Ok(plaintext) => return to_secret_string(plaintext).map(Some),
                Err(error) if is_gone(&error) => {}
                Err(error) => return Err(error),
            }
        }
        if !items.locked.is_empty() {
            return Err(Error::Locked);
        }
        self.nothing_found(owner).await.map(|()| None)
    }

    /// What a search that found nothing of an account means: nothing (`Ok`) only when the
    /// default collection exists and is unlocked; [`Error::Locked`] when it is locked (it may
    /// hide the item), [`Error::NoKeyring`] when there is none (the keyring that holds the item
    /// may not be open: KeePassXC with its database closed, GNOME Keyring whose keyring file is
    /// missing).
    async fn nothing_found(&self, owner: &OwnedUniqueName) -> Result<(), Error> {
        match self.default_collection_of(owner).await? {
            None => Err(Error::NoKeyring),
            Some(default) if self.is_locked(owner, &default).await? => Err(Error::Locked),
            Some(_) => Ok(()),
        }
    }

    /// Deletes every stored token of `account` and returns how many items it found to delete.
    /// 0 is no proof that none exists: a keyring the service does not show (a KeePassXC database
    /// or a KWallet wallet that is closed while another one is the default) may hold one, so
    /// the daemon keeps such a deletion queued. Needs only the account key, so a deletion the daemon had to
    /// postpone can run later without the token (`docs/DESIGN.md` §9.4, "Remove anyway"). An
    /// item that another program deleted meanwhile counts as deleted. When the service asks for
    /// a prompt to allow a deletion, the call waits for the user like [`SecretStore::unlock`].
    ///
    /// When `cancel` completes first, the call looks once more (each call limited to the call
    /// timeout): if no item of the account is left, the deletion happened after all and the
    /// call returns `Ok`; otherwise [`Error::Cancelled`].
    ///
    /// # Errors
    ///
    /// [`Error::Locked`] when an item that may be the account's is locked, or nothing unlocked
    /// matches while the default collection is locked (nothing is deleted then: call
    /// [`SecretStore::unlock`] and try again); [`Error::NoKeyring`] when nothing matches and the
    /// service has no default collection: the keyring holding the item may not be open, so
    /// nothing counts as deleted; [`Error::Dismissed`] when a prompt was needed
    /// and the user dismissed it (items deleted before it stay deleted); [`Error::Cancelled`]
    /// as above; [`Error::NoService`], [`Error::ServiceVanished`], [`Error::TimedOut`],
    /// [`Error::BusClosed`], [`Error::Refused`], [`Error::Protocol`] or [`Error::Bus`] when the
    /// service or the bus fails.
    pub async fn delete(
        &self,
        account: &AccountKey,
        cancel: impl Future<Output = ()>,
    ) -> Result<usize, Error> {
        self.delete_with(Prompts::Allowed, account, cancel).await
    }

    /// [`SecretStore::delete`] for work the user did not start (a queued deletion): when the
    /// service asks for a prompt to allow a deletion, nothing is shown and the call fails with
    /// [`Error::PromptNeeded`] (items deleted before it stay deleted).
    ///
    /// # Errors
    ///
    /// [`Error::PromptNeeded`] as above, and the errors of [`SecretStore::delete`] but
    /// [`Error::Dismissed`].
    pub async fn delete_without_prompt(
        &self,
        account: &AccountKey,
        cancel: impl Future<Output = ()>,
    ) -> Result<usize, Error> {
        self.delete_with(Prompts::Refused, account, cancel).await
    }

    async fn delete_with(
        &self,
        prompts: Prompts,
        account: &AccountKey,
        cancel: impl Future<Output = ()>,
    ) -> Result<usize, Error> {
        // Atomic rather than a `Cell`, so the future stays `Send` for a multi-threaded runtime.
        let found = AtomicUsize::new(0);
        let outcome = {
            let body = Box::pin(self.delete_now(prompts, account, &found));
            let cancel = pin!(cancel);
            tokio::select! {
                biased;
                result = body => Some(result),
                () = cancel => None,
            }
        };
        match outcome {
            Some(result) => result,
            None => match Box::pin(self.remaining(account)).await {
                Ok(false) => Ok(found.load(AtomicOrdering::Relaxed)),
                Ok(true) | Err(_) => Err(Error::Cancelled),
            },
        }
    }

    async fn delete_now(
        &self,
        prompts: Prompts,
        account: &AccountKey,
        found: &AtomicUsize,
    ) -> Result<usize, Error> {
        let attributes = account_attributes(account);
        // The first call goes to the well-known name, so an installed service is started.
        let reply = self
            .call(
                Target::WellKnown,
                SERVICE_PATH,
                SERVICE_INTERFACE,
                "SearchItems",
                &(&attributes,),
            )
            .await?;
        let owner = sender(&reply)?;
        let (unlocked, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) =
            body(&reply, "SearchItems")?;
        let items = self.sort(&owner, unlocked, locked, &attributes).await?;
        if !items.locked.is_empty() {
            return Err(Error::Locked);
        }
        if items.unlocked.is_empty() {
            return self.nothing_found(&owner).await.map(|()| 0);
        }
        found.store(items.unlocked.len(), AtomicOrdering::Relaxed);
        let mut deleted = 0;
        for item in items.unlocked {
            match self
                .call(
                    Target::Owner(&owner),
                    item.as_str(),
                    ITEM_INTERFACE,
                    "Delete",
                    &(),
                )
                .await
            {
                Ok(reply) => {
                    let prompt: OwnedObjectPath = body(&reply, "Delete")?;
                    if !is_none(&prompt) {
                        if prompts == Prompts::Refused {
                            self.forget_prompt(&owner, &prompt).await;
                            return Err(Error::PromptNeeded);
                        }
                        self.prompt_once(&owner, &prompt).await?;
                    }
                }
                // Another program deleted it first: it is gone, as asked.
                Err(error) if is_gone(&error) => {}
                Err(error) => return Err(error),
            }
            deleted += 1;
        }
        Ok(deleted)
    }

    /// Whether an item that may be `account`'s is left, or the store cannot tell (a locked
    /// default collection that hides its items, or none at all).
    async fn remaining(&self, account: &AccountKey) -> Result<bool, Error> {
        let attributes = account_attributes(account);
        let reply = self
            .call(
                Target::WellKnown,
                SERVICE_PATH,
                SERVICE_INTERFACE,
                "SearchItems",
                &(&attributes,),
            )
            .await?;
        let owner = sender(&reply)?;
        let (unlocked, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) =
            body(&reply, "SearchItems")?;
        let items = self.sort(&owner, unlocked, locked, &attributes).await?;
        if !items.unlocked.is_empty() || !items.locked.is_empty() {
            return Ok(true);
        }
        Ok(self.nothing_found(&owner).await.is_err())
    }

    /// The service's unique name and its default collection (`None` when it has none). The
    /// call goes to the well-known name, so the bus starts an installed service.
    async fn default_collection(
        &self,
    ) -> Result<(OwnedUniqueName, Option<OwnedObjectPath>), Error> {
        let reply = self
            .call(
                Target::WellKnown,
                SERVICE_PATH,
                SERVICE_INTERFACE,
                "ReadAlias",
                &(DEFAULT_ALIAS,),
            )
            .await?;
        let owner = sender(&reply)?;
        let path: OwnedObjectPath = body(&reply, "ReadAlias")?;
        Ok((owner, (!is_none(&path)).then_some(path)))
    }

    /// The default collection of the service at `owner`.
    async fn default_collection_of(
        &self,
        owner: &OwnedUniqueName,
    ) -> Result<Option<OwnedObjectPath>, Error> {
        self.alias(owner, DEFAULT_ALIAS).await
    }

    async fn alias(
        &self,
        owner: &OwnedUniqueName,
        alias: &str,
    ) -> Result<Option<OwnedObjectPath>, Error> {
        let reply = self
            .call(
                Target::Owner(owner),
                SERVICE_PATH,
                SERVICE_INTERFACE,
                "ReadAlias",
                &(alias,),
            )
            .await?;
        let path: OwnedObjectPath = body(&reply, "ReadAlias")?;
        Ok((!is_none(&path)).then_some(path))
    }

    /// The collections of the service at `owner` that are keyrings: all but the session's
    /// in-memory one.
    async fn keyrings(&self, owner: &OwnedUniqueName) -> Result<Vec<OwnedObjectPath>, Error> {
        let service = OwnedObjectPath::try_from(SERVICE_PATH).map_err(Error::Bus)?;
        let collections: Vec<OwnedObjectPath> = self
            .property(owner, &service, SERVICE_INTERFACE, "Collections")
            .await?;
        let session = self.alias(owner, SESSION_ALIAS).await?;
        Ok(collections
            .into_iter()
            .filter(|collection| Some(collection) != session.as_ref())
            .collect())
    }

    /// [`Availability`] of the service at `owner`, whose default collection is `default`.
    async fn state(
        &self,
        owner: &OwnedUniqueName,
        default: Option<&OwnedObjectPath>,
    ) -> Result<Availability, Error> {
        let Some(default) = default else {
            return Ok(if self.keyrings(owner).await?.is_empty() {
                Availability::NoKeyring
            } else {
                Availability::NoDefaultKeyring
            });
        };
        if self.is_locked(owner, default).await? {
            return Ok(Availability::Locked);
        }
        let schema = schema_attributes();
        let (_, locked) = self.search(owner, &schema).await?;
        if self
            .sort(owner, Vec::new(), locked, &schema)
            .await?
            .locked
            .is_empty()
        {
            Ok(Availability::Unlocked)
        } else {
            Ok(Availability::Locked)
        }
    }

    async fn state_of(&self, owner: &OwnedUniqueName) -> Result<Availability, Error> {
        let default = self.default_collection_of(owner).await?;
        self.state(owner, default.as_ref()).await
    }

    async fn create_default_collection(&self, owner: &OwnedUniqueName) -> Result<(), Error> {
        let mut properties: HashMap<&str, Variant<'_>> = HashMap::new();
        properties.insert(
            "org.freedesktop.Secret.Collection.Label",
            Variant::from(DEFAULT_COLLECTION_LABEL),
        );
        let reply = self
            .call(
                Target::Owner(owner),
                SERVICE_PATH,
                SERVICE_INTERFACE,
                "CreateCollection",
                &(properties, DEFAULT_ALIAS),
            )
            .await?;
        let (collection, prompt): (OwnedObjectPath, OwnedObjectPath) =
            body(&reply, "CreateCollection")?;
        if is_none(&collection) {
            if is_none(&prompt) {
                return Err(Error::Protocol(
                    "CreateCollection returned neither a collection nor a prompt",
                ));
            }
            self.run_prompt(owner, &prompt).await?;
        }
        if self.default_collection_of(owner).await?.is_none() {
            return Err(Error::NoKeyring);
        }
        Ok(())
    }

    async fn is_locked(
        &self,
        owner: &OwnedUniqueName,
        collection: &OwnedObjectPath,
    ) -> Result<bool, Error> {
        self.property(owner, collection, COLLECTION_INTERFACE, "Locked")
            .await
    }

    /// `SearchItems` on the service at `owner`: (unlocked, locked) items.
    async fn search(
        &self,
        owner: &OwnedUniqueName,
        attributes: &HashMap<String, String>,
    ) -> Result<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>), Error> {
        let reply = self
            .call(
                Target::Owner(owner),
                SERVICE_PATH,
                SERVICE_INTERFACE,
                "SearchItems",
                &(attributes,),
            )
            .await?;
        body(&reply, "SearchItems")
    }

    /// Sorts the items a search returned. Unlocked items are kept when their attributes hold
    /// every one of `attributes` with the same value (`SearchItems` promises this; it is
    /// checked again so a service that matches loosely can never hand us another program's
    /// item). Locked items are kept unless their attributes show an `application` or `account`
    /// different from ours (see the type's documentation for why a locked item's other
    /// attributes prove nothing). Items that went away meanwhile are dropped.
    async fn sort(
        &self,
        owner: &OwnedUniqueName,
        unlocked: Vec<OwnedObjectPath>,
        locked: Vec<OwnedObjectPath>,
        attributes: &HashMap<String, String>,
    ) -> Result<Items, Error> {
        let mut items = Items::default();
        for item in unlocked {
            match self.attributes(owner, &item).await? {
                Some(found) if holds(&found, attributes) => items.unlocked.push(item),
                Some(_) => tracing::debug!(
                    item = item.as_str(),
                    "ignored a Secret Service item whose attributes do not match the search"
                ),
                None => {}
            }
        }
        for item in locked {
            match self.attributes(owner, &item).await {
                Ok(Some(found)) if contradicts(&found, attributes) => tracing::debug!(
                    item = item.as_str(),
                    "ignored a locked Secret Service item that is not ours"
                ),
                Ok(Some(_)) => items.locked.push(item),
                Ok(None) => {}
                // A service that does not show a locked item's attributes: it may be ours.
                Err(Error::Refused(_) | Error::Locked | Error::Protocol(_)) => {
                    items.locked.push(item);
                }
                Err(error) => return Err(error),
            }
        }
        Ok(items)
    }

    /// The attributes of `item`, or `None` when it went away.
    async fn attributes(
        &self,
        owner: &OwnedUniqueName,
        item: &OwnedObjectPath,
    ) -> Result<Option<HashMap<String, String>>, Error> {
        match self
            .property(owner, item, ITEM_INTERFACE, "Attributes")
            .await
        {
            Ok(found) => Ok(Some(found)),
            Err(error) if is_gone(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The decrypted secret of `item` in `session`.
    async fn secret(
        &self,
        session: &Session,
        item: &OwnedObjectPath,
    ) -> Result<Zeroizing<Vec<u8>>, Error> {
        let reply = self
            .call(
                Target::Owner(&session.owner),
                item.as_str(),
                ITEM_INTERFACE,
                "GetSecret",
                &(session.path.clone(),),
            )
            .await?;
        let (_, iv, ciphertext, _): (OwnedObjectPath, Vec<u8>, Vec<u8>, String) =
            body(&reply, "GetSecret")?;
        Ok(session.key.open(&Sealed { iv, ciphertext })?)
    }

    /// Deletes `item` without prompting, logging a failure; for cleaning up. A service that wants
    /// to ask the user first gets its prompt back unshown, and the item stays: it is still found
    /// under the account's key, and goes with the account.
    async fn delete_quietly(&self, owner: &OwnedUniqueName, item: &OwnedObjectPath) {
        let deleted = self
            .call(
                Target::Owner(owner),
                item.as_str(),
                ITEM_INTERFACE,
                "Delete",
                &(),
            )
            .await;
        let deleted = match deleted {
            Ok(reply) => match body::<OwnedObjectPath>(&reply, "Delete") {
                Ok(prompt) if is_none(&prompt) => Ok(()),
                Ok(prompt) => {
                    self.forget_prompt(owner, &prompt).await;
                    Err(Error::PromptNeeded)
                }
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        };
        if let Err(error) = deleted {
            tracing::debug!(item = item.as_str(), %error, "could not delete a stored item");
        }
    }

    /// Deletes the other unlocked items of the account than `keep`; best effort, never prompts.
    async fn remove_duplicates(
        &self,
        owner: &OwnedUniqueName,
        attributes: &HashMap<String, String>,
        keep: &OwnedObjectPath,
    ) {
        let Ok((unlocked, _)) = self.search(owner, attributes).await else {
            return;
        };
        let others = unlocked.into_iter().filter(|item| item != keep).collect();
        let Ok(others) = self.sort(owner, others, Vec::new(), attributes).await else {
            return;
        };
        for item in others.unlocked {
            self.delete_quietly(owner, &item).await;
        }
    }

    async fn property<T>(
        &self,
        owner: &OwnedUniqueName,
        path: &OwnedObjectPath,
        interface: &str,
        name: &str,
    ) -> Result<T, Error>
    where
        T: TryFrom<OwnedVariant>,
    {
        let reply = self
            .call(
                Target::Owner(owner),
                path.as_str(),
                PROPERTIES_INTERFACE,
                "Get",
                &(interface, name),
            )
            .await?;
        let value: OwnedVariant = body(&reply, "Get")?;
        T::try_from(value).map_err(|_| Error::Protocol("a property of an unexpected type"))
    }

    /// Opens an encrypted session with `pair` as our half of the key exchange. The session is
    /// closed when the returned guard is closed or dropped, also when this fails after the
    /// service opened it.
    async fn open_session(&self, pair: KeyPair) -> Result<Session, Error> {
        let input = Variant::from(pair.public().to_vec());
        let reply = self
            .call(
                Target::WellKnown,
                SERVICE_PATH,
                SERVICE_INTERFACE,
                "OpenSession",
                &(crypto::ALGORITHM, input),
            )
            .await
            .map_err(|error| match error {
                Error::Refused(error)
                    if error_name(&error).as_deref()
                        == Some("org.freedesktop.DBus.Error.NotSupported") =>
                {
                    Error::EncryptionUnsupported(error)
                }
                other => other,
            })?;
        let owner = sender(&reply)?;
        let (output, path): (OwnedVariant, OwnedObjectPath) = body(&reply, "OpenSession")?;
        let mut closer = SessionCloser {
            connection: self.connection.clone(),
            owner: owner.clone(),
            path: path.clone(),
            timeout: self.call_timeout,
            open: true,
        };
        let peer = Vec::<u8>::try_from(output);
        let key = match peer {
            Ok(peer) => pair.derive(&peer).map_err(Error::from),
            Err(_) => Err(Error::Protocol("OpenSession returned no public key")),
        };
        match key {
            Ok(key) => Ok(Session {
                owner,
                path,
                key,
                closer,
            }),
            Err(error) => {
                closer.close().await;
                Err(error)
            }
        }
    }

    /// Runs a prompt the service asked for while holding the store's one-prompt lock.
    async fn prompt_once(
        &self,
        owner: &OwnedUniqueName,
        prompt: &OwnedObjectPath,
    ) -> Result<OwnedVariant, Error> {
        let _one_prompt = self.prompt.lock().await;
        self.run_prompt(owner, prompt).await
    }

    /// Shows the prompt at `prompt` and waits, without a time limit, for its `Completed`
    /// signal or for the service to go away. The caller holds the one-prompt lock; the caller's
    /// `cancel` ends the wait from outside.
    async fn run_prompt(
        &self,
        owner: &OwnedUniqueName,
        prompt: &OwnedObjectPath,
    ) -> Result<OwnedVariant, Error> {
        let rule = zbus::MatchRule::builder()
            .msg_type(MessageType::Signal)
            .sender(owner.as_str())
            .path(prompt.as_str())
            .interface(PROMPT_INTERFACE)
            .member("Completed")
            .build()
            .map_err(Error::Bus)?;
        let mut completed = self.subscribe(rule, 8).await?;
        let mut owners = self.owner_changes().await?;
        // No window to attach the prompt to: the daemon has none (an empty id is the spec's
        // "no window").
        self.call(
            Target::Owner(owner),
            prompt.as_str(),
            PROMPT_INTERFACE,
            "Prompt",
            &("",),
        )
        .await?;
        loop {
            tokio::select! {
                signal = completed.next() => match signal {
                    Some(Ok(message)) => {
                        let (dismissed, result): (bool, OwnedVariant) =
                            body(&message, "Completed")?;
                        return if dismissed { Err(Error::Dismissed) } else { Ok(result) };
                    }
                    Some(Err(_)) => {}
                    None => return Err(Error::BusClosed(None)),
                },
                change = owners.next() => if let Some(error) = owner_event(change, owner) {
                    return Err(error);
                },
            }
        }
    }

    /// Changes of the owner of `org.freedesktop.secrets`.
    async fn owner_changes(&self) -> Result<MessageStream, Error> {
        let rule = zbus::MatchRule::builder()
            .msg_type(MessageType::Signal)
            .sender(BUS_NAME)
            .interface(BUS_NAME)
            .member("NameOwnerChanged")
            .arg(0, SERVICE_NAME)
            .build()
            .map_err(Error::Bus)?;
        self.subscribe(rule, 8).await
    }

    /// A stream of the messages `rule` matches; adding the match is limited to the call
    /// timeout.
    async fn subscribe(
        &self,
        rule: zbus::MatchRule<'_>,
        queue: usize,
    ) -> Result<MessageStream, Error> {
        let stream = MessageStream::for_match_rule(
            rule.into_owned(),
            &self.connection,
            NonZeroUsize::new(queue),
        );
        match tokio::time::timeout(self.call_timeout, stream).await {
            Ok(Ok(stream)) => Ok(stream),
            Ok(Err(error)) => Err(bus_error(error)),
            Err(_) => Err(Error::TimedOut),
        }
    }

    /// A call to the bus itself, limited to the call timeout.
    async fn bus_call<B>(&self, method: &str, arguments: &B) -> Result<Message, Error>
    where
        B: zbus::export::serde::Serialize + zbus::DynamicType,
    {
        let call = self.connection.call_method(
            Some(BUS_NAME),
            BUS_PATH,
            Some(BUS_NAME),
            method,
            arguments,
        );
        match tokio::time::timeout(self.call_timeout, call).await {
            Ok(result) => result.map_err(bus_error),
            Err(_) => Err(Error::TimedOut),
        }
    }

    /// A call to the Secret Service, limited to the call timeout.
    async fn call<B>(
        &self,
        target: Target<'_>,
        path: &str,
        interface: &str,
        method: &str,
        arguments: &B,
    ) -> Result<Message, Error>
    where
        B: zbus::export::serde::Serialize + zbus::DynamicType,
    {
        let destination = match target {
            Target::WellKnown => BusName::try_from(SERVICE_NAME).map_err(Error::Bus)?,
            Target::Owner(owner) => BusName::from(owner.as_ref()),
        };
        let call = self.connection.call_method(
            Some(destination),
            path,
            Some(interface),
            method,
            arguments,
        );
        match tokio::time::timeout(self.call_timeout, call).await {
            Ok(result) => result.map_err(|error| classify(error, target)),
            Err(_) => Err(Error::TimedOut),
        }
    }
}

/// Runs `body` until it ends or `cancel` completes, whichever comes first; dropping `body`
/// releases whatever it held (the one-prompt lock, the session).
async fn cancellable<T>(
    cancel: impl Future<Output = ()>,
    body: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    // Boxed, so the futures of the store's methods stay small for their callers.
    let body = Box::pin(body);
    let cancel = pin!(cancel);
    tokio::select! {
        biased;
        result = body => result,
        () = cancel => Err(Error::Cancelled),
    }
}

/// The service that shows a prompt, as long as it is on the bus it was on then: see
/// [`SecretStore::store_telling`]. Both parts are the bus's own ids and say nothing of the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptOwner {
    bus: String,
    service: String,
}

impl PromptOwner {
    /// The owner whose [`PromptOwner::bus`] and [`PromptOwner::service`] were kept; `None` when
    /// they are not a bus's id and a unique bus name.
    #[must_use]
    pub fn new(bus: &str, service: &str) -> Option<Self> {
        (Self::is_bus_id(bus) && OwnedUniqueName::try_from(service).is_ok()).then(|| Self {
            bus: bus.to_owned(),
            service: service.to_owned(),
        })
    }

    fn is_bus_id(text: &str) -> bool {
        text.len() == 32 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
    }

    /// The id of the bus.
    #[must_use]
    pub fn bus(&self) -> &str {
        &self.bus
    }

    /// The service's unique name on it.
    #[must_use]
    pub fn service(&self) -> &str {
        &self.service
    }
}

/// Whether an operation may show a prompt the service asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prompts {
    /// It shows it and waits for the user.
    Allowed,
    /// It shows nothing and fails with [`Error::PromptNeeded`].
    Refused,
}

/// The items a search returned, sorted (see [`SecretStore::sort`]).
#[derive(Debug, Default)]
struct Items {
    /// Unlocked items that are ours.
    unlocked: Vec<OwnedObjectPath>,
    /// Locked items that may be ours.
    locked: Vec<OwnedObjectPath>,
}

/// One encrypted session: who opened it, its object and its key.
struct Session {
    owner: OwnedUniqueName,
    path: OwnedObjectPath,
    key: SessionKey,
    closer: SessionCloser,
}

impl Session {
    /// Closes the session (bounded by the call timeout); errors are logged only.
    async fn close(mut self) {
        self.closer.close().await;
    }
}

/// Closes a session on the service: by [`SessionCloser::close`], or from a task of its own when
/// it is dropped still open (the operation was cancelled or dropped).
struct SessionCloser {
    connection: Connection,
    owner: OwnedUniqueName,
    path: OwnedObjectPath,
    timeout: Duration,
    open: bool,
}

impl SessionCloser {
    async fn close(&mut self) {
        self.open = false;
        close_session(&self.connection, &self.owner, &self.path, self.timeout).await;
    }
}

impl Drop for SessionCloser {
    fn drop(&mut self) {
        if !self.open {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let connection = self.connection.clone();
            let owner = self.owner.clone();
            let path = self.path.clone();
            let timeout = self.timeout;
            runtime.spawn(async move { close_session(&connection, &owner, &path, timeout).await });
        }
    }
}

async fn close_session(
    connection: &Connection,
    owner: &OwnedUniqueName,
    path: &OwnedObjectPath,
    timeout: Duration,
) {
    let call = connection.call_method(
        Some(BusName::from(owner.as_ref())),
        path.as_str(),
        Some(SESSION_INTERFACE),
        "Close",
        &(),
    );
    if !matches!(tokio::time::timeout(timeout, call).await, Ok(Ok(_))) {
        tracing::debug!("could not close a Secret Service session; it ends with our connection");
    }
}

/// What a `NameOwnerChanged` message (or the end of their stream) means for an operation
/// talking to `owner`: `None` when nothing changed for it.
fn owner_event(change: Option<zbus::Result<Message>>, owner: &OwnedUniqueName) -> Option<Error> {
    match change {
        None => Some(Error::BusClosed(None)),
        Some(Err(_)) => None,
        Some(Ok(message)) => match message.body().deserialize::<(String, String, String)>() {
            Ok((_, _, new)) if new != owner.as_str() => Some(Error::ServiceVanished(None)),
            _ => None,
        },
    }
}

/// A bus-level error: our connection closing is told from everything else.
fn bus_error(error: zbus::Error) -> Error {
    match error {
        zbus::Error::InputOutput(_) => Error::BusClosed(Some(error)),
        other => Error::Bus(other),
    }
}

/// The unique name of the service that sent `reply`.
fn sender(reply: &Message) -> Result<OwnedUniqueName, Error> {
    reply
        .header()
        .sender()
        .map(|name| OwnedUniqueName::from(name.to_owned()))
        .ok_or(Error::Protocol("a reply without a sender"))
}

fn body<T>(message: &Message, what: &'static str) -> Result<T, Error>
where
    T: for<'d> zbus::export::serde::Deserialize<'d> + zbus::Type,
{
    message.body().deserialize::<T>().map_err(|_| {
        tracing::debug!(
            member = what,
            "a Secret Service reply had an unexpected shape"
        );
        Error::Protocol("a reply of an unexpected shape")
    })
}

/// The spec's "no object", `/`.
fn is_none(path: &OwnedObjectPath) -> bool {
    path.as_str() == "/"
}

/// Whether `found` holds every one of `wanted` with the same value.
fn holds(found: &HashMap<String, String>, wanted: &HashMap<String, String>) -> bool {
    wanted
        .iter()
        .all(|(name, value)| found.get(name) == Some(value))
}

/// Whether a locked item's readable attributes rule it out: an attribute of ours other than the
/// schema shown with another value. The schema proves nothing (GNOME Keyring shows a generic one
/// for an item it loaded locked), and a missing attribute proves nothing (it may be hidden).
fn contradicts(found: &HashMap<String, String>, wanted: &HashMap<String, String>) -> bool {
    wanted.iter().any(|(name, value)| {
        name != SCHEMA_ATTRIBUTE && found.get(name).is_some_and(|shown| shown != value)
    })
}

/// Orders (modified, path) pairs newest first. Equal times are ordered by the path's last
/// segment, numerically when both are numbers (`…/12` is newer than `…/9`, as services number
/// items in creation order), as text otherwise.
fn newer_first(a: &(u64, OwnedObjectPath), b: &(u64, OwnedObjectPath)) -> Ordering {
    b.0.cmp(&a.0)
        .then_with(|| path_order(b.1.as_str(), a.1.as_str()))
}

fn path_order(a: &str, b: &str) -> Ordering {
    let last = |path: &str| path.rsplit('/').next().unwrap_or_default().to_owned();
    let (a_last, b_last) = (last(a), last(b));
    match (a_last.parse::<u64>(), b_last.parse::<u64>()) {
        (Ok(a_number), Ok(b_number)) => a_number.cmp(&b_number).then_with(|| a.cmp(b)),
        _ => a.cmp(b),
    }
}

/// Compares two byte strings without stopping at the first difference.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let difference = a
        .iter()
        .zip(b)
        .fold(0_u8, |difference, (x, y)| difference | (x ^ y));
    std::hint::black_box(difference) == 0
}

/// The attributes every item of ours has.
fn schema_attributes() -> HashMap<String, String> {
    HashMap::from([
        (SCHEMA_ATTRIBUTE.to_owned(), SCHEMA.to_owned()),
        ("application".to_owned(), APPLICATION.to_owned()),
    ])
}

/// The attributes of the item of `account`.
fn account_attributes(account: &AccountKey) -> HashMap<String, String> {
    let mut attributes = schema_attributes();
    attributes.insert(ACCOUNT_ATTRIBUTE.to_owned(), account.as_str().to_owned());
    attributes
}

/// Turns a decrypted secret into a token without leaving a copy behind: the buffer is checked
/// to be UTF-8 first, then its exact-capacity allocation moves into the string.
fn to_secret_string(mut plaintext: Zeroizing<Vec<u8>>) -> Result<SecretString, Error> {
    if std::str::from_utf8(&plaintext).is_err() {
        return Err(Error::Protocol("the stored secret is not UTF-8 text"));
    }
    let bytes = std::mem::take(&mut *plaintext);
    match String::from_utf8(bytes) {
        Ok(text) => Ok(SecretString::from(text)),
        // Checked above; zeroise anyway rather than assume.
        Err(error) => {
            let mut bytes = error.into_bytes();
            zeroize::Zeroize::zeroize(&mut bytes);
            Err(Error::Protocol("the stored secret is not UTF-8 text"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(text: &str) -> OwnedObjectPath {
        OwnedObjectPath::try_from(text).unwrap()
    }

    /// Fails to compile when `future` is not `Send`.
    fn assert_send<T: Send>(future: T) -> T {
        future
    }

    #[test]
    fn every_operation_can_run_on_a_multi_threaded_runtime() {
        // The daemon spawns these on Tokio's multi-threaded runtime, which needs `Send`
        // futures; a `Cell` held across an await once made `delete` unusable there. Only the
        // types are checked: no store exists, so no future is made or polled.
        fn check(store: &SecretStore) {
            let key = AccountKey::new("acc-1").unwrap();
            let label = ItemLabel::sign_in("OneDrive", "ada@example.com");
            let token = SecretString::from("token");
            drop(assert_send(store.availability()));
            drop(assert_send(store.unlock(std::future::pending())));
            drop(assert_send(
                store.wait_until_unlocked(std::future::pending()),
            ));
            drop(assert_send(store.wait_for_service(std::future::pending())));
            drop(assert_send(store.store(
                &key,
                &label,
                &token,
                std::future::pending(),
            )));
            drop(assert_send(store.read(&key)));
            drop(assert_send(store.delete(&key, std::future::pending())));
            drop(assert_send(store.store_without_prompt(
                &key,
                &label,
                &token,
                std::future::pending(),
            )));
            drop(assert_send(
                store.delete_without_prompt(&key, std::future::pending()),
            ));
            drop(assert_send(store.watch()));
        }
        let _ = check;
    }

    #[test]
    fn our_items_carry_the_schema_the_application_and_the_account() {
        let attributes = account_attributes(&AccountKey::new("acc-1").unwrap());
        assert_eq!(attributes.len(), 3);
        assert_eq!(attributes["xdg:schema"], SCHEMA);
        assert_eq!(attributes["application"], APPLICATION);
        assert_eq!(attributes["account"], "acc-1");
    }

    #[test]
    fn decrypted_text_becomes_a_token_and_other_bytes_are_refused() {
        let token = to_secret_string(Zeroizing::new(b"M.C5_BAY.0.U.-token".to_vec())).unwrap();
        assert_eq!(token.expose_secret(), "M.C5_BAY.0.U.-token");
        assert!(matches!(
            to_secret_string(Zeroizing::new(vec![0xff, 0xfe])),
            Err(Error::Protocol(_))
        ));
    }

    #[test]
    fn a_token_prints_redacted() {
        let token = to_secret_string(Zeroizing::new(b"very-secret".to_vec())).unwrap();
        let printed = format!("{token:?}");
        assert!(!printed.contains("very-secret"), "{printed}");
    }

    #[test]
    fn the_newest_item_comes_first_and_equal_times_go_by_item_number() {
        let base = "/org/freedesktop/secrets/collection/login";
        let mut items = [
            (5, path(&format!("{base}/9"))),
            (5, path(&format!("{base}/12"))),
            (3, path(&format!("{base}/100"))),
            (7, path(&format!("{base}/2"))),
            (5, path(&format!("{base}/b"))),
            (5, path(&format!("{base}/a"))),
        ];
        items.sort_by(newer_first);
        let order: Vec<&str> = items
            .iter()
            .map(|(_, item)| item.as_str().rsplit('/').next().unwrap())
            .collect();
        assert_eq!(order, ["2", "b", "a", "12", "9", "100"]);
    }

    #[test]
    fn a_locked_item_is_ruled_out_only_by_a_readable_attribute_of_another_value() {
        let ours = account_attributes(&AccountKey::new("acc").unwrap());
        let shown = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
            pairs
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect()
        };
        // GNOME Keyring's view of an item it loaded locked: hashed names, a generic schema.
        assert!(!contradicts(
            &shown(&[
                ("xdg:schema", "org.freedesktop.Secret.Generic"),
                (
                    "gkr:compat:hashed:account",
                    "0cc175b9c0f1b6a831c399e269772661"
                ),
            ]),
            &ours
        ));
        assert!(!contradicts(&HashMap::new(), &ours));
        assert!(!contradicts(&ours, &ours));
        assert!(contradicts(&shown(&[("account", "other")]), &ours));
        assert!(contradicts(
            &shown(&[("application", "someone-else")]),
            &ours
        ));
        // Unlocked items are held to every attribute, the schema included.
        assert!(holds(&ours, &ours));
        let mut generic = ours.clone();
        generic.insert(
            "xdg:schema".to_owned(),
            "org.freedesktop.Secret.Generic".to_owned(),
        );
        assert!(!holds(&generic, &ours));
        let mut extra = ours.clone();
        extra.insert("Title".to_owned(), "added".to_owned());
        assert!(holds(&extra, &ours));
    }

    #[test]
    fn the_comparison_of_stored_and_given_tokens_is_exact() {
        assert!(constant_time_eq(b"token", b"token"));
        assert!(constant_time_eq(b"", b""));
        assert!(!constant_time_eq(b"token", b"tokem"));
        assert!(!constant_time_eq(b"token", b"token "));
        assert!(!constant_time_eq(b"", b"x"));
    }

    /// The key exchange pads the shared value to the prime's length, as GNOME Keyring does:
    /// a session whose shared value starts with a zero byte (one in 256, found by trying)
    /// stores and reads back a token, which another padding would break.
    #[tokio::test]
    async fn a_session_whose_shared_value_starts_with_zero_works_with_gnome_keyring() {
        use my_drive_test_bus::{
            TestBus,
            keyring::{KeyringState, TestKeyring},
        };
        let bus = TestBus::builder().start_or_fail();
        let keyring = TestKeyring::start_or_fail(&bus, KeyringState::Unlocked).await;
        let store = SecretStore::new(bus.connect().await.unwrap());
        let account = AccountKey::new("leading-zero").unwrap();
        let token = SecretString::from("token-in-a-leading-zero-session".to_owned());
        let mut tries = 0;
        let session = loop {
            tries += 1;
            assert!(
                tries <= 4096,
                "no leading-zero shared value in 4096 sessions"
            );
            // Our half is fixed before the service answers; the shared value is known after.
            let pair = KeyPair::generate().unwrap();
            let input = Variant::from(pair.public().to_vec());
            let reply = store
                .call(
                    Target::WellKnown,
                    SERVICE_PATH,
                    SERVICE_INTERFACE,
                    "OpenSession",
                    &(crypto::ALGORITHM, input),
                )
                .await
                .unwrap();
            let owner = sender(&reply).unwrap();
            let (output, path): (OwnedVariant, OwnedObjectPath) =
                body(&reply, "OpenSession").unwrap();
            let peer = Vec::<u8>::try_from(output).unwrap();
            let session = Session {
                owner: owner.clone(),
                path: path.clone(),
                key: pair.derive(&peer).unwrap(),
                closer: SessionCloser {
                    connection: store.connection.clone(),
                    owner,
                    path,
                    timeout: CALL_TIMEOUT,
                    open: true,
                },
            };
            if pair.shared_first_byte(&peer).unwrap() == 0 {
                break session;
            }
            session.close().await;
        };
        let label = ItemLabel::sign_in("OneDrive", "zero@example.com");
        store
            .store_in(
                &session,
                Some(|_| std::future::ready(())),
                &account,
                &label,
                &token,
            )
            .await
            .unwrap();
        session.close().await;
        let read = store.read(&account).await.unwrap().unwrap();
        assert_eq!(read.expose_secret(), token.expose_secret());
        let (items, _) = keyring
            .search(&HashMap::from([("account", "leading-zero")]))
            .await
            .unwrap();
        assert_eq!(
            keyring.secret(&items[0]).await.unwrap(),
            token.expose_secret().as_bytes()
        );
    }
}
