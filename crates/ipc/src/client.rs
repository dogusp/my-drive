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
    types::{
        AccountDetails, AccountProblem, AccountStatus, AccountStorage, AccountSummary,
        ActivityPage, AdoptResult, DriveAdoption, FolderCheck, FolderTreeStatus, FolderTreeSummary,
        FoundFolder, IssueGroup, IssuePage, IssueSection, Page, RemoteFolderPage, RenameResult,
        SafetyStop, SecretStoreState, Selection, SetupAnswer, ShowResult, SignOutData, StepData,
        StopAnswer, StopChoice, StopFilePage, StopSort, SyncIssues, SyncProgress, SyncRootStatus,
        UnusableItemPage, WhenStoreUnreachable,
    },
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

    /// The providers accounts can be added for, `(id, name)`.
    #[zbus(property(emits_changed_signal = "const"))]
    fn providers(&self) -> zbus::Result<Vec<(String, String)>>;

    /// The redirect address a user's own client id registers.
    #[zbus(property(emits_changed_signal = "const"))]
    fn redirect_uri(&self) -> zbus::Result<String>;

    /// The accounts, in the order added.
    #[zbus(no_autostart)]
    fn list_accounts(&self) -> zbus::Result<Vec<AccountSummary>>;

    /// An account's status.
    #[zbus(no_autostart)]
    fn account_status(&self, account: &str) -> zbus::Result<AccountStatus>;

    /// An account's storage.
    #[zbus(no_autostart)]
    fn account_storage(&self, account: &str) -> zbus::Result<AccountStorage>;

    /// An account's details.
    #[zbus(no_autostart)]
    fn account_details(&self, account: &str) -> zbus::Result<AccountDetails>;

    /// What stands behind an account's error state.
    #[zbus(no_autostart)]
    fn account_problem(&self, account: &str) -> zbus::Result<AccountProblem>;

    /// Checks an account's sign-in and storage now.
    #[zbus(no_autostart)]
    fn check_now(&self, account: &str) -> zbus::Result<()>;

    /// What the password store can do now.
    #[zbus(no_autostart)]
    fn check_secret_store(&self) -> zbus::Result<SecretStoreState>;

    /// Asks the password store to unlock or create its keyring.
    #[zbus(no_autostart)]
    fn unlock_keyring(&self) -> zbus::Result<()>;

    /// Starts adding an account; `client_id` empty for the built-in one.
    #[zbus(no_autostart)]
    fn begin_sign_in(&self, provider: &str, client_id: &str) -> zbus::Result<String>;

    /// Stops a sign-in this connection started.
    #[zbus(no_autostart)]
    fn cancel_sign_in(&self, id: &str) -> zbus::Result<()>;

    /// The address of a sign-in this connection started.
    #[zbus(no_autostart)]
    fn sign_in_address(&self, id: &str) -> zbus::Result<String>;

    /// Starts signing an account in again.
    #[zbus(no_autostart)]
    fn reauthenticate_account(&self, account: &str) -> zbus::Result<String>;

    /// Starts signing an account in with another client id (empty: the built-in one).
    #[zbus(no_autostart)]
    fn set_client_id(&self, account: &str, client_id: &str) -> zbus::Result<String>;

    /// Renames an account.
    #[zbus(no_autostart)]
    fn rename_account(&self, account: &str, name: &str) -> zbus::Result<RenameResult>;

    /// Starts signing an account out.
    #[zbus(no_autostart)]
    fn sign_out(&self, account: &str, when_store_unreachable: &str) -> zbus::Result<String>;

    /// Stops a sign-out this connection started.
    #[zbus(no_autostart)]
    fn cancel_sign_out(&self, id: &str) -> zbus::Result<()>;

    /// What the window shows.
    #[zbus(no_autostart)]
    fn report_view(&self, account: &str, page: &str, focused: bool) -> zbus::Result<()>;

    /// How far an account's folder tree can be trusted.
    #[zbus(no_autostart)]
    fn folder_tree_status(&self, account: &str) -> zbus::Result<FolderTreeStatus>;

    /// The size of an account's folder tree.
    #[zbus(no_autostart)]
    fn folder_tree_summary(&self, account: &str) -> zbus::Result<FolderTreeSummary>;

    /// A folder with a page of its subfolders.
    #[zbus(no_autostart)]
    fn list_remote_folders(
        &self,
        account: &str,
        folder: &str,
        after_name: &str,
        after_id: &str,
        limit: u32,
    ) -> zbus::Result<RemoteFolderPage>;

    /// The folder at a path.
    #[zbus(no_autostart)]
    fn find_remote_folder(&self, account: &str, path: &[&str]) -> zbus::Result<FoundFolder>;

    /// A page of the items without a place in the tree.
    #[zbus(no_autostart)]
    fn list_unusable_items(
        &self,
        account: &str,
        after_id: &str,
        limit: u32,
    ) -> zbus::Result<UnusableItemPage>;

    /// The excluded folders.
    #[zbus(no_autostart)]
    fn selection(&self, account: &str) -> zbus::Result<Selection>;

    /// Replaces the list of excluded folders.
    #[zbus(no_autostart)]
    fn set_selection(&self, account: &str, excluded: &[&str]) -> zbus::Result<()>;

    /// The user has seen the tree's notice.
    #[zbus(no_autostart)]
    fn dismiss_tree_notice(&self, account: &str) -> zbus::Result<()>;

    /// The path proposed for the account's sync folder (DESIGN §7.4).
    #[zbus(no_autostart)]
    fn proposed_sync_root(&self, account: &str) -> zbus::Result<String>;

    /// Whether the folder at `path` (a full path, or `~/…`) can be the account's sync folder (DESIGN
    /// §7.4). Changes nothing.
    #[zbus(no_autostart)]
    fn check_sync_root(&self, account: &str, path: &str) -> zbus::Result<FolderCheck>;

    /// Makes the folder a check gave `check_token` for the account's sync folder and starts syncing
    /// (DESIGN §7.8).
    #[zbus(no_autostart)]
    fn finish_setup(
        &self,
        account: &str,
        check_token: &str,
        excluded: &[&str],
    ) -> zbus::Result<SetupAnswer>;

    /// Whether the folder at `path` is the account's sync folder, moved: then syncing goes on with it;
    /// or can be used in its place (DESIGN §5.4).
    #[zbus(no_autostart)]
    fn locate_sync_root(&self, account: &str, path: &str) -> zbus::Result<FolderCheck>;

    /// Syncs with the folder a check gave `check_token` for in place of the account's own, as a merge:
    /// nothing is deleted (DESIGN §5.4).
    #[zbus(no_autostart)]
    fn use_sync_root(&self, account: &str, check_token: &str) -> zbus::Result<SetupAnswer>;

    /// Downloads everything again into the account's folder, which is gone or was emptied (DESIGN
    /// §5.4).
    #[zbus(no_autostart)]
    fn download_again(&self, account: &str) -> zbus::Result<SetupAnswer>;

    /// Goes on with the account's folder, which lost only my-drive's marker (DESIGN §5.6).
    #[zbus(no_autostart)]
    fn continue_with_folder(&self, account: &str) -> zbus::Result<SetupAnswer>;

    /// What syncing with the drive that replaced the account's means (DESIGN §5.4).
    #[zbus(no_autostart)]
    fn prepare_adopt_drive(&self, account: &str) -> zbus::Result<DriveAdoption>;

    /// Syncs the account's folder with the drive `drive_token` names, as a merge (DESIGN §5.4).
    #[zbus(no_autostart)]
    fn adopt_replaced_drive(&self, account: &str, drive_token: &str) -> zbus::Result<AdoptResult>;

    /// The disk and the trash of the account's folder (DESIGN §5.3).
    #[zbus(no_autostart)]
    fn sync_root_status(&self, account: &str) -> zbus::Result<SyncRootStatus>;

    /// What syncs right now (DESIGN §5.7).
    #[zbus(no_autostart)]
    fn sync_progress(&self, account: &str) -> zbus::Result<SyncProgress>;

    /// At most `limit` of the things done, the newest first, before the entry `before` (0: from the
    /// newest) (DESIGN §5.4).
    #[zbus(no_autostart)]
    fn activity(&self, account: &str, before: u64, limit: u32) -> zbus::Result<ActivityPage>;

    /// What does not sync, counted by group (DESIGN §10.5).
    #[zbus(no_autostart)]
    fn sync_issues(&self, account: &str) -> zbus::Result<SyncIssues>;

    /// At most `limit` files of a group in a section, after the one named (empty: from the first)
    /// (DESIGN §10.5).
    #[zbus(no_autostart)]
    fn sync_issue_items(
        &self,
        account: &str,
        group: &str,
        section: &str,
        after_id: &str,
        limit: u32,
    ) -> zbus::Result<IssuePage>;

    /// Tries a group's files again in the next sync, never sooner than Microsoft allows (DESIGN
    /// §10.5).
    #[zbus(no_autostart)]
    fn retry_sync_issues(&self, account: &str, group: &str) -> zbus::Result<()>;

    /// The user has seen the news of a group (DESIGN §10.5).
    #[zbus(no_autostart)]
    fn dismiss_sync_issues(&self, account: &str, group: &str) -> zbus::Result<()>;

    /// What waits for the user's decision, in the order to look at it; empty when nothing does (DESIGN
    /// §6).
    #[zbus(no_autostart)]
    fn safety_stops(&self, account: &str) -> zbus::Result<Vec<SafetyStop>>;

    /// At most `limit` files of a safety stop after the first `offset`, sorted by `name`, `folder` or
    /// `size` (DESIGN §6).
    #[zbus(no_autostart)]
    fn safety_stop_files(
        &self,
        account: &str,
        stop: &str,
        offset: u32,
        limit: u32,
        sort: &str,
    ) -> zbus::Result<StopFilePage>;

    /// Answers a safety stop, for exactly its files (DESIGN §6).
    #[zbus(no_autostart)]
    fn resolve_safety_stop(
        &self,
        account: &str,
        stop: &str,
        choice: &str,
    ) -> zbus::Result<StopAnswer>;

    /// Stops syncing until `Resume`, over restarts too (DESIGN §5.4).
    #[zbus(no_autostart)]
    fn pause(&self, account: &str) -> zbus::Result<()>;

    /// Goes on syncing (DESIGN §5.4).
    #[zbus(no_autostart)]
    fn resume(&self, account: &str) -> zbus::Result<()>;

    /// Opens the account's folder in the file manager (DESIGN §5.8); `activation_token` may be empty.
    ///
    #[zbus(no_autostart)]
    fn open_sync_root(&self, account: &str, activation_token: &str) -> zbus::Result<ShowResult>;

    /// Shows something in the account's folder, by its path in it, in the file manager; it is never
    /// opened (DESIGN §5.8).
    #[zbus(no_autostart)]
    fn show_in_folder(
        &self,
        account: &str,
        path: &str,
        activation_token: &str,
    ) -> zbus::Result<ShowResult>;

    /// The list of accounts changed.
    #[zbus(signal)]
    fn accounts_changed(&self) -> zbus::Result<()>;

    /// An account's status, storage or details changed.
    #[zbus(signal)]
    fn account_changed(&self, account: String) -> zbus::Result<()>;

    /// An account's folder tree, its status or its excluded folders changed.
    #[zbus(signal)]
    fn folder_tree_changed(&self, account: String) -> zbus::Result<()>;

    /// What syncs right now changed.
    #[zbus(signal)]
    fn sync_progress_changed(&self, account: String) -> zbus::Result<()>;

    /// Something was done.
    #[zbus(signal)]
    fn activity_changed(&self, account: String) -> zbus::Result<()>;

    /// The files that do not sync changed.
    #[zbus(signal)]
    fn sync_issues_changed(&self, account: String) -> zbus::Result<()>;

    /// A step of a sign-in this connection started.
    #[zbus(signal)]
    fn sign_in_progress(&self, id: String, step: String, data: StepData) -> zbus::Result<()>;

    /// A step of a sign-out this connection started.
    #[zbus(signal)]
    fn sign_out_progress(&self, id: String, step: String, data: SignOutData) -> zbus::Result<()>;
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
    /// [`INTERFACE`] on the daemon's object, for its methods.
    methods: Proxy<'static>,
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
        let methods = zbus::proxy::Builder::<Proxy<'static>>::new(connection)
            .destination(owner.unique_name().to_owned())
            .path(OBJECT_PATH)
            .interface(INTERFACE)
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .map_err(Error::Proxy)?;
        Ok(Self {
            properties,
            methods,
            owner,
        })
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

    /// The providers accounts can be added for, `(id, name)`.
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::version`].
    pub async fn providers(&self) -> Result<Vec<(String, String)>, Error> {
        self.property("Providers").await
    }

    /// The redirect address a user's own client id registers (`http://localhost`).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::version`].
    pub async fn redirect_uri(&self) -> Result<String, Error> {
        self.property("RedirectUri").await
    }

    /// The accounts, in the order added.
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::version`]; [`Error::NotAllowed`] when the daemon does not admit us.
    /// [`Error::daemon_error`] reads the daemon's own error out of [`Error::Call`].
    pub async fn list_accounts(&self) -> Result<Vec<AccountSummary>, Error> {
        self.call("ListAccounts", &()).await
    }

    /// An account's status.
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::list_accounts`]; `UnknownAccount` for an id the daemon does not know.
    pub async fn account_status(&self, account: &str) -> Result<AccountStatus, Error> {
        self.call("AccountStatus", &(account,)).await
    }

    /// An account's storage.
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_status`].
    pub async fn account_storage(&self, account: &str) -> Result<AccountStorage, Error> {
        self.call("AccountStorage", &(account,)).await
    }

    /// An account's details.
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_status`].
    pub async fn account_details(&self, account: &str) -> Result<AccountDetails, Error> {
        self.call("AccountDetails", &(account,)).await
    }

    /// What stands behind an account's error state, for **Show details** (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_status`], and [`Error::NotAllowed`] when the daemon does not
    /// take this program for ours.
    pub async fn account_problem(&self, account: &str) -> Result<AccountProblem, Error> {
        self.call("AccountProblem", &(account,)).await
    }

    /// Checks an account's sign-in and storage now.
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_status`].
    pub async fn check_now(&self, account: &str) -> Result<(), Error> {
        self.call("CheckNow", &(account,)).await
    }

    /// What the password store can do now.
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::list_accounts`].
    pub async fn check_secret_store(&self) -> Result<SecretStoreState, Error> {
        self.call("CheckSecretStore", &()).await
    }

    /// Asks the password store to unlock its keyring, or to create one.
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::list_accounts`].
    pub async fn unlock_keyring(&self) -> Result<(), Error> {
        self.call("UnlockKeyring", &()).await
    }

    /// Starts adding an account with `provider` and `client_id` (`None`: the built-in one);
    /// returns the sign-in's id. Subscribe to `SignInProgress` first.
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::list_accounts`]; `InvalidArgument` for an unknown provider or a
    /// malformed client id, `Busy` when too many sign-ins run.
    pub async fn begin_sign_in(
        &self,
        provider: &str,
        client_id: Option<&str>,
    ) -> Result<String, Error> {
        self.call("BeginSignIn", &(provider, client_id.unwrap_or_default()))
            .await
    }

    /// Stops a sign-in this connection started.
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::list_accounts`]; `UnknownSignIn` for an id that is not ours.
    pub async fn cancel_sign_in(&self, id: &str) -> Result<(), Error> {
        self.call("CancelSignIn", &(id,)).await
    }

    /// The address of a sign-in this connection started, for **Copy sign-in address**.
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::cancel_sign_in`].
    pub async fn sign_in_address(&self, id: &str) -> Result<String, Error> {
        self.call("SignInAddress", &(id,)).await
    }

    /// Starts signing `account` in again; returns the sign-in's id.
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_status`]; `Busy` while it signs in or out.
    pub async fn reauthenticate_account(&self, account: &str) -> Result<String, Error> {
        self.call("ReauthenticateAccount", &(account,)).await
    }

    /// Starts signing `account` in with `client_id` (`None`: the built-in one); returns the
    /// sign-in's id.
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::reauthenticate_account`]; `InvalidArgument` for a malformed client id.
    pub async fn set_client_id(
        &self,
        account: &str,
        client_id: Option<&str>,
    ) -> Result<String, Error> {
        self.call("SetClientId", &(account, client_id.unwrap_or_default()))
            .await
    }

    /// Renames `account`.
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_status`].
    pub async fn rename_account(&self, account: &str, name: &str) -> Result<RenameResult, Error> {
        self.call("RenameAccount", &(account, name)).await
    }

    /// Starts signing `account` out; returns the sign-out's id. Subscribe to `SignOutProgress`
    /// first.
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::reauthenticate_account`].
    pub async fn sign_out(
        &self,
        account: &str,
        when_store_unreachable: WhenStoreUnreachable,
    ) -> Result<String, Error> {
        let when = match when_store_unreachable {
            WhenStoreUnreachable::Refuse => "refuse",
            WhenStoreUnreachable::Defer => "defer",
        };
        self.call("SignOut", &(account, when)).await
    }

    /// Stops a sign-out this connection started.
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::list_accounts`]; `UnknownSignOut` for an id that is not ours.
    pub async fn cancel_sign_out(&self, id: &str) -> Result<(), Error> {
        self.call("CancelSignOut", &(id,)).await
    }

    /// Tells the daemon what the window shows: `account` (`None` for none), `page`, focus.
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_status`].
    pub async fn report_view(
        &self,
        account: Option<&str>,
        page: Page,
        focused: bool,
    ) -> Result<(), Error> {
        self.call("ReportView", &(account.unwrap_or_default(), page, focused))
            .await
    }

    /// How far `account`'s folder tree can be trusted.
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_status`].
    pub async fn folder_tree_status(&self, account: &str) -> Result<FolderTreeStatus, Error> {
        self.call("FolderTreeStatus", &(account,)).await
    }

    /// The size of `account`'s folder tree and what of it is kept (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_problem`].
    pub async fn folder_tree_summary(&self, account: &str) -> Result<FolderTreeSummary, Error> {
        self.call("FolderTreeSummary", &(account,)).await
    }

    /// `folder` (`None`: the top level) with at most `limit` of its subfolders (1 to
    /// [`crate::types::PAGE_MAX`]) after the one with this name and id (`None`: from the first)
    /// (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_problem`]; `UnknownFolder` when the tree has no such folder,
    /// `TreeNotReady` when nothing of it was read yet.
    pub async fn list_remote_folders(
        &self,
        account: &str,
        folder: Option<&str>,
        after: Option<(&str, &str)>,
        limit: u32,
    ) -> Result<RemoteFolderPage, Error> {
        let (name, id) = after.unwrap_or_default();
        let body = (account, folder.unwrap_or_default(), name, id, limit);
        self.call("ListRemoteFolders", &body).await
    }

    /// The folder at `path`, one name per level, as a person types it (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::list_remote_folders`].
    pub async fn find_remote_folder(
        &self,
        account: &str,
        path: &[&str],
    ) -> Result<FoundFolder, Error> {
        self.call("FindRemoteFolder", &(account, path)).await
    }

    /// At most `limit` of the items without a place in the tree, after the one with this id
    /// (`None`: from the first) (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_problem`].
    pub async fn list_unusable_items(
        &self,
        account: &str,
        after: Option<&str>,
        limit: u32,
    ) -> Result<UnusableItemPage, Error> {
        let body = (account, after.unwrap_or_default(), limit);
        self.call("ListUnusableItems", &body).await
    }

    /// The folders excluded from `account` (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_problem`].
    pub async fn selection(&self, account: &str) -> Result<Selection, Error> {
        self.call("Selection", &(account,)).await
    }

    /// Replaces the list of folders excluded from `account` (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_problem`]; `UnknownFolder` when one of them is not a folder of
    /// the tree (nothing is changed then), `InvalidArgument` for more than
    /// [`crate::types::EXCLUDED_MAX`].
    pub async fn set_selection(&self, account: &str, excluded: &[&str]) -> Result<(), Error> {
        self.call("SetSelection", &(account, excluded)).await
    }

    /// Tells the daemon the user has seen the notice of [`FolderTreeStatus`] (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_problem`].
    pub async fn dismiss_tree_notice(&self, account: &str) -> Result<(), Error> {
        self.call("DismissTreeNotice", &(account,)).await
    }

    /// The path proposed for the account's sync folder (DESIGN §7.4) (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_problem`].
    pub async fn proposed_sync_root(&self, account: &str) -> Result<String, Error> {
        self.call("ProposedSyncRoot", &(account,)).await
    }

    /// Whether the folder at `path` (a full path, or `~/…`) can be the account's sync folder (DESIGN
    /// §7.4). Changes nothing (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_problem`].
    pub async fn check_sync_root(&self, account: &str, path: &str) -> Result<FolderCheck, Error> {
        self.call("CheckSyncRoot", &(account, path)).await
    }

    /// Makes the folder a check gave `check_token` for the account's sync folder and starts syncing
    /// (DESIGN §7.8) (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_problem`]; `HasSyncRoot`, `UnknownCheck`; `InvalidArgument` for excluded folders while
    /// nothing follows them yet (before M5).
    pub async fn finish_setup(
        &self,
        account: &str,
        check_token: &str,
        excluded: &[&str],
    ) -> Result<SetupAnswer, Error> {
        self.call("FinishSetup", &(account, check_token, excluded))
            .await
    }

    /// Whether the folder at `path` is the account's sync folder, moved: then syncing goes on with it;
    /// or can be used in its place (DESIGN §5.4) (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_problem`]; `NoSyncRoot`.
    pub async fn locate_sync_root(&self, account: &str, path: &str) -> Result<FolderCheck, Error> {
        self.call("LocateSyncRoot", &(account, path)).await
    }

    /// Syncs with the folder a check gave `check_token` for in place of the account's own, as a merge:
    /// nothing is deleted (DESIGN §5.4) (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_problem`]; `NoSyncRoot`, `UnknownCheck`.
    pub async fn use_sync_root(
        &self,
        account: &str,
        check_token: &str,
    ) -> Result<SetupAnswer, Error> {
        self.call("UseSyncRoot", &(account, check_token)).await
    }

    /// Downloads everything again into the account's folder, which is gone or was emptied (DESIGN
    /// §5.4) (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_problem`]; `NoSyncRoot`.
    pub async fn download_again(&self, account: &str) -> Result<SetupAnswer, Error> {
        self.call("DownloadAgain", &(account,)).await
    }

    /// Goes on with the account's folder, which lost only my-drive's marker (DESIGN §5.6) (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_problem`]; `NoSyncRoot`.
    pub async fn continue_with_folder(&self, account: &str) -> Result<SetupAnswer, Error> {
        self.call("ContinueWithFolder", &(account,)).await
    }

    /// What syncing with the drive that replaced the account's means (DESIGN §5.4) (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_problem`]; `NotReplaced`.
    pub async fn prepare_adopt_drive(&self, account: &str) -> Result<DriveAdoption, Error> {
        self.call("PrepareAdoptDrive", &(account,)).await
    }

    /// Syncs the account's folder with the drive `drive_token` names, as a merge (DESIGN §5.4) (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_problem`]; `NotReplaced`, `UnknownCheck`.
    pub async fn adopt_replaced_drive(
        &self,
        account: &str,
        drive_token: &str,
    ) -> Result<AdoptResult, Error> {
        self.call("AdoptReplacedDrive", &(account, drive_token))
            .await
    }

    /// The disk and the trash of the account's folder (DESIGN §5.3).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_status`]; `NoSyncRoot`.
    pub async fn sync_root_status(&self, account: &str) -> Result<SyncRootStatus, Error> {
        self.call("SyncRootStatus", &(account,)).await
    }

    /// What syncs right now (DESIGN §5.7).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_status`]; `NoSyncRoot`.
    pub async fn sync_progress(&self, account: &str) -> Result<SyncProgress, Error> {
        self.call("SyncProgress", &(account,)).await
    }

    /// At most `limit` of the things done, the newest first, before the entry `before` (0: from the
    /// newest) (DESIGN §5.4).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_status`]; `NoSyncRoot`.
    pub async fn activity(
        &self,
        account: &str,
        before: Option<u64>,
        limit: u32,
    ) -> Result<ActivityPage, Error> {
        self.call("Activity", &(account, before.unwrap_or_default(), limit))
            .await
    }

    /// What does not sync, counted by group (DESIGN §10.5).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_status`]; `NoSyncRoot`.
    pub async fn sync_issues(&self, account: &str) -> Result<SyncIssues, Error> {
        self.call("SyncIssues", &(account,)).await
    }

    /// At most `limit` files of a group in a section, after the one named (empty: from the first)
    /// (DESIGN §10.5) (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_problem`]; `NoSyncRoot`.
    pub async fn sync_issue_items(
        &self,
        account: &str,
        group: IssueGroup,
        section: IssueSection,
        after_id: Option<&str>,
        limit: u32,
    ) -> Result<IssuePage, Error> {
        self.call(
            "SyncIssueItems",
            &(account, group, section, after_id.unwrap_or_default(), limit),
        )
        .await
    }

    /// Tries a group's files again in the next sync, never sooner than Microsoft allows (DESIGN
    /// §10.5).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_status`]; `NoSyncRoot`.
    pub async fn retry_sync_issues(&self, account: &str, group: IssueGroup) -> Result<(), Error> {
        self.call("RetrySyncIssues", &(account, group)).await
    }

    /// The user has seen the news of a group (DESIGN §10.5) (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_problem`]; `NoSyncRoot`.
    pub async fn dismiss_sync_issues(&self, account: &str, group: IssueGroup) -> Result<(), Error> {
        self.call("DismissSyncIssues", &(account, group)).await
    }

    /// What waits for the user's decision, in the order to look at it; empty when nothing does (DESIGN
    /// §6).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_status`]; `NoSyncRoot`.
    pub async fn safety_stops(&self, account: &str) -> Result<Vec<SafetyStop>, Error> {
        self.call("SafetyStops", &(account,)).await
    }

    /// At most `limit` files of a safety stop after the first `offset`, sorted by `name`, `folder` or
    /// `size` (DESIGN §6) (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_problem`]; `NoSyncRoot`; `UnknownStop` when it is not there any more.
    pub async fn safety_stop_files(
        &self,
        account: &str,
        stop: &str,
        offset: u32,
        limit: u32,
        sort: StopSort,
    ) -> Result<StopFilePage, Error> {
        self.call("SafetyStopFiles", &(account, stop, offset, limit, sort))
            .await
    }

    /// Answers a safety stop, for exactly its files (DESIGN §6) (own).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_problem`]; `NoSyncRoot`.
    pub async fn resolve_safety_stop(
        &self,
        account: &str,
        stop: &str,
        choice: StopChoice,
    ) -> Result<StopAnswer, Error> {
        self.call("ResolveSafetyStop", &(account, stop, choice))
            .await
    }

    /// Stops syncing until `Resume`, over restarts too (DESIGN §5.4).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_status`]; `NoSyncRoot`.
    pub async fn pause(&self, account: &str) -> Result<(), Error> {
        self.call("Pause", &(account,)).await
    }

    /// Goes on syncing (DESIGN §5.4).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_status`]; `NoSyncRoot`.
    pub async fn resume(&self, account: &str) -> Result<(), Error> {
        self.call("Resume", &(account,)).await
    }

    /// Opens the account's folder in the file manager (DESIGN §5.8); `activation_token` may be empty.
    /// .
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_status`]; `NoSyncRoot`.
    pub async fn open_sync_root(
        &self,
        account: &str,
        activation_token: Option<&str>,
    ) -> Result<ShowResult, Error> {
        self.call(
            "OpenSyncRoot",
            &(account, activation_token.unwrap_or_default()),
        )
        .await
    }

    /// Shows something in the account's folder, by its path in it, in the file manager; it is never
    /// opened (DESIGN §5.8).
    ///
    /// # Errors
    ///
    /// As [`DaemonClient::account_status`]; `NoSyncRoot`.
    pub async fn show_in_folder(
        &self,
        account: &str,
        path: &str,
        activation_token: Option<&str>,
    ) -> Result<ShowResult, Error> {
        self.call(
            "ShowInFolder",
            &(account, path, activation_token.unwrap_or_default()),
        )
        .await
    }

    /// Calls `method` of [`INTERFACE`]; never starts anything.
    async fn call<B, R>(&self, method: &str, body: &B) -> Result<R, Error>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
        R: for<'d> serde::Deserialize<'d> + zbus::zvariant::Type,
    {
        let reply: Option<R> = self
            .methods
            .call_with_flags(method, MethodFlags::NO_AUTO_START, body)
            .await
            .map_err(call_error)?;
        // `call_with_flags` returns `None` only for `NO_REPLY_EXPECTED`, which we never set.
        reply.ok_or(Error::Call(zbus::Error::InvalidReply))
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
        let _registration = crate::serve(&daemon, DaemonInterface::for_tests("1.0.0"))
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
