//! The server side of the daemon's interface: the object the daemon serves, what it asks of the
//! daemon's core ([`Backend`]), the signals it sends ([`Event`], [`emit`]) and how it claims its
//! name on the bus.

use std::{
    collections::HashSet,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use zbus::{
    Connection,
    fdo::{RequestNameFlags, RequestNameReply},
    interface,
    message::Header,
    names::{BusName, OwnedUniqueName},
    object_server::{Interface, SignalEmitter},
};

use crate::{
    BUS_NAME, Error, OBJECT_PATH,
    caller::{Admitted, CallerPolicy, Refusal},
    error::DaemonError,
    types::{
        ACTIVATION_TOKEN_MAX, AccountDetails, AccountProblem, AccountStatus, AccountStorage,
        AccountSummary, ActivityPage, AdoptResult, DriveAdoption, EXCLUDED_MAX, FOLDER_PATH_MAX,
        FolderCheck, FolderRefusal, FolderTreeStatus, FolderTreeSummary, FoundFolder, ISSUE_ID_MAX,
        ITEM_NAME_MAX, IssueGroup, IssuePage, IssueSection, PAGE_MAX, PATH_BYTES_MAX,
        PATH_LEVELS_MAX, PROVIDER_ONEDRIVE, PROVIDER_ONEDRIVE_NAME, Page, RemoteFolderPage,
        RenameResult, SafetyStop, SecretStoreState, Selection, SetupAnswer, ShowResult, SignInStep,
        SignOutData, SignOutStep, StepData, StopAnswer, StopChoice, StopFilePage, StopSort,
        SyncIssues, SyncProgress, SyncRootStatus, UnusableItemPage, WhenStoreUnreachable, is_id,
        is_item_id, is_relative_path,
    },
};

/// A boxed future the [`Backend`] returns, so the trait can be used as `dyn Backend`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the interface asks of the daemon's core. The interface checks the caller (see
/// [`CallerPolicy`]) and the shape of every argument before it calls one of these: account and
/// operation ids have the shape of [`is_id`], choices are parsed, texts are bounded. The core
/// checks the rest (whether an id exists and belongs to the caller).
///
/// `caller` is the unique bus name of the connection that made the call: the core binds the
/// sign-ins and sign-outs it starts, and the view it reports, to it, and forgets them when that
/// connection leaves the bus.
pub trait Backend: Send + Sync + 'static {
    /// The accounts in the order they were added; `Failed` when the core could not start (an
    /// empty list would say "no accounts").
    fn list_accounts(&self) -> BoxFuture<'_, Result<Vec<AccountSummary>, DaemonError>>;
    /// The connection `caller` left the bus: its sign-ins stop and its view is forgotten. The
    /// daemon calls it for every connection that leaves; the interface also calls it when the
    /// caller of a call that started something for it is gone by the time the call returns.
    fn caller_left(&self, caller: &OwnedUniqueName);
    /// One account's status.
    fn account_status(&self, account: String) -> BoxFuture<'_, Result<AccountStatus, DaemonError>>;
    /// One account's storage.
    fn account_storage(
        &self,
        account: String,
    ) -> BoxFuture<'_, Result<AccountStorage, DaemonError>>;
    /// One account's details.
    fn account_details(
        &self,
        account: String,
    ) -> BoxFuture<'_, Result<AccountDetails, DaemonError>>;
    /// What stands behind an account's error state.
    fn account_problem(
        &self,
        account: String,
    ) -> BoxFuture<'_, Result<AccountProblem, DaemonError>>;
    /// Checks the sign-in and the storage of an account now (ignored while a check runs and
    /// within 30 seconds of the last one).
    fn check_now(&self, account: String) -> BoxFuture<'_, Result<(), DaemonError>>;
    /// What the password store can do now.
    fn check_secret_store(&self) -> BoxFuture<'_, SecretStoreState>;
    /// Asks the password store to unlock (or create) its default keyring, without waiting for
    /// the user's answer.
    fn unlock_keyring(&self) -> BoxFuture<'_, ()>;
    /// Starts adding an account; returns the sign-in's id. `client_id` is `None` for the
    /// built-in one.
    fn begin_sign_in(
        &self,
        caller: OwnedUniqueName,
        provider: String,
        client_id: Option<String>,
    ) -> BoxFuture<'_, Result<String, DaemonError>>;
    /// Stops a sign-in the caller started.
    fn cancel_sign_in(
        &self,
        caller: OwnedUniqueName,
        id: String,
    ) -> BoxFuture<'_, Result<(), DaemonError>>;
    /// The address of a sign-in the caller started, for **Copy sign-in address**.
    fn sign_in_address(
        &self,
        caller: OwnedUniqueName,
        id: String,
    ) -> BoxFuture<'_, Result<String, DaemonError>>;
    /// Starts signing an account in again; returns the sign-in's id.
    fn reauthenticate_account(
        &self,
        caller: OwnedUniqueName,
        account: String,
    ) -> BoxFuture<'_, Result<String, DaemonError>>;
    /// Starts signing an account in again with another client id (`None`: the built-in one);
    /// returns the sign-in's id. The id is replaced only when it succeeds as the same account.
    fn set_client_id(
        &self,
        caller: OwnedUniqueName,
        account: String,
        client_id: Option<String>,
    ) -> BoxFuture<'_, Result<String, DaemonError>>;
    /// Renames an account; `name` was checked with [`crate::types::check_name`] already.
    fn rename_account(
        &self,
        account: String,
        name: String,
    ) -> BoxFuture<'_, Result<RenameResult, DaemonError>>;
    /// Starts signing an account out; returns the sign-out's id.
    fn sign_out(
        &self,
        caller: OwnedUniqueName,
        account: String,
        when_store_unreachable: WhenStoreUnreachable,
    ) -> BoxFuture<'_, Result<String, DaemonError>>;
    /// Stops a sign-out the caller started, if its sign-in is not deleted yet.
    fn cancel_sign_out(
        &self,
        caller: OwnedUniqueName,
        id: String,
    ) -> BoxFuture<'_, Result<(), DaemonError>>;
    /// What the caller's window shows.
    fn report_view(
        &self,
        caller: OwnedUniqueName,
        account: Option<String>,
        page: Page,
        focused: bool,
    ) -> BoxFuture<'_, Result<(), DaemonError>>;

    // The folder tree. These answer "failed" unless a backend has a tree, so that a stand-in
    // for tests of something else need not; the daemon's core implements all of them, and its
    // tests call each.

    /// How far the account's folder tree can be trusted.
    fn folder_tree_status(
        &self,
        account: String,
    ) -> BoxFuture<'_, Result<FolderTreeStatus, DaemonError>> {
        let _ = account;
        no_tree()
    }
    /// The tree's size and what of it is kept.
    fn folder_tree_summary(
        &self,
        account: String,
    ) -> BoxFuture<'_, Result<FolderTreeSummary, DaemonError>> {
        let _ = account;
        no_tree()
    }
    /// A folder (`None`: the top level) and at most `limit` of its subfolders (1 to
    /// [`PAGE_MAX`]) after the one with this name and id (`None`: from the first).
    fn list_remote_folders(
        &self,
        account: String,
        folder: Option<String>,
        after: Option<(String, String)>,
        limit: u32,
    ) -> BoxFuture<'_, Result<RemoteFolderPage, DaemonError>> {
        let _ = (account, folder, after, limit);
        no_tree()
    }
    /// The folder at `path`, as a person types it.
    fn find_remote_folder(
        &self,
        account: String,
        path: Vec<String>,
    ) -> BoxFuture<'_, Result<FoundFolder, DaemonError>> {
        let _ = (account, path);
        no_tree()
    }
    /// At most `limit` of the items without a place in the tree, after the one with this id.
    fn list_unusable_items(
        &self,
        account: String,
        after: Option<String>,
        limit: u32,
    ) -> BoxFuture<'_, Result<UnusableItemPage, DaemonError>> {
        let _ = (account, after, limit);
        no_tree()
    }
    /// The excluded folders.
    fn selection(&self, account: String) -> BoxFuture<'_, Result<Selection, DaemonError>> {
        let _ = account;
        no_tree()
    }
    /// Replaces the list of excluded folders; at most [`EXCLUDED_MAX`].
    fn set_selection(
        &self,
        account: String,
        excluded: Vec<String>,
    ) -> BoxFuture<'_, Result<(), DaemonError>> {
        let _ = (account, excluded);
        no_tree()
    }
    /// The user has seen the tree's notice.
    fn dismiss_tree_notice(&self, account: String) -> BoxFuture<'_, Result<(), DaemonError>> {
        let _ = account;
        no_tree()
    }

    // Syncing, with defaults for the same reason. A token a check gives is bound to its `caller`,
    // and forgotten with it.

    /// The path proposed for the account's sync folder (DESIGN §7.4).
    fn proposed_sync_root(&self, account: String) -> BoxFuture<'_, Result<String, DaemonError>> {
        let _ = account;
        no_syncing()
    }
    /// Whether the folder at `path` (a full path, or `~/…`) can be the account's sync folder (DESIGN
    /// §7.4). Changes nothing.
    fn check_sync_root(
        &self,
        caller: OwnedUniqueName,
        account: String,
        path: String,
    ) -> BoxFuture<'_, Result<FolderCheck, DaemonError>> {
        let _ = (caller, account, path);
        no_syncing()
    }
    /// Makes the folder a check gave `check_token` for the account's sync folder and starts syncing
    /// (DESIGN §7.8).
    fn finish_setup(
        &self,
        caller: OwnedUniqueName,
        account: String,
        check_token: String,
        excluded: Vec<String>,
    ) -> BoxFuture<'_, Result<SetupAnswer, DaemonError>> {
        let _ = (caller, account, check_token, excluded);
        no_syncing()
    }
    /// Whether the folder at `path` is the account's sync folder, moved: then syncing goes on with it;
    /// or can be used in its place (DESIGN §5.4).
    fn locate_sync_root(
        &self,
        caller: OwnedUniqueName,
        account: String,
        path: String,
    ) -> BoxFuture<'_, Result<FolderCheck, DaemonError>> {
        let _ = (caller, account, path);
        no_syncing()
    }
    /// Syncs with the folder a check gave `check_token` for in place of the account's own, as a merge:
    /// nothing is deleted (DESIGN §5.4).
    fn use_sync_root(
        &self,
        caller: OwnedUniqueName,
        account: String,
        check_token: String,
    ) -> BoxFuture<'_, Result<SetupAnswer, DaemonError>> {
        let _ = (caller, account, check_token);
        no_syncing()
    }
    /// Downloads everything again into the account's folder, which is gone or was emptied (DESIGN
    /// §5.4).
    fn download_again(&self, account: String) -> BoxFuture<'_, Result<SetupAnswer, DaemonError>> {
        let _ = account;
        no_syncing()
    }
    /// Goes on with the account's folder, which lost only my-drive's marker (DESIGN §5.6).
    fn continue_with_folder(
        &self,
        account: String,
    ) -> BoxFuture<'_, Result<SetupAnswer, DaemonError>> {
        let _ = account;
        no_syncing()
    }
    /// What syncing with the drive that replaced the account's means (DESIGN §5.4).
    fn prepare_adopt_drive(
        &self,
        caller: OwnedUniqueName,
        account: String,
    ) -> BoxFuture<'_, Result<DriveAdoption, DaemonError>> {
        let _ = (caller, account);
        no_syncing()
    }
    /// Syncs the account's folder with the drive `drive_token` names, as a merge (DESIGN §5.4).
    fn adopt_replaced_drive(
        &self,
        caller: OwnedUniqueName,
        account: String,
        drive_token: String,
    ) -> BoxFuture<'_, Result<AdoptResult, DaemonError>> {
        let _ = (caller, account, drive_token);
        no_syncing()
    }
    /// The disk and the trash of the account's folder (DESIGN §5.3).
    fn sync_root_status(
        &self,
        account: String,
    ) -> BoxFuture<'_, Result<SyncRootStatus, DaemonError>> {
        let _ = account;
        no_syncing()
    }
    /// What syncs right now (DESIGN §5.7).
    fn sync_progress(&self, account: String) -> BoxFuture<'_, Result<SyncProgress, DaemonError>> {
        let _ = account;
        no_syncing()
    }
    /// At most `limit` of the things done, the newest first, before the entry `before` (0: from the
    /// newest) (DESIGN §5.4).
    fn activity(
        &self,
        account: String,
        before: Option<u64>,
        limit: u32,
    ) -> BoxFuture<'_, Result<ActivityPage, DaemonError>> {
        let _ = (account, before, limit);
        no_syncing()
    }
    /// What does not sync, counted by group (DESIGN §10.5).
    fn sync_issues(&self, account: String) -> BoxFuture<'_, Result<SyncIssues, DaemonError>> {
        let _ = account;
        no_syncing()
    }
    /// At most `limit` files of a group in a section, after the one named (empty: from the first)
    /// (DESIGN §10.5).
    fn sync_issue_items(
        &self,
        account: String,
        group: IssueGroup,
        section: IssueSection,
        after_id: Option<String>,
        limit: u32,
    ) -> BoxFuture<'_, Result<IssuePage, DaemonError>> {
        let _ = (account, group, section, after_id, limit);
        no_syncing()
    }
    /// Tries a group's files again in the next sync, never sooner than Microsoft allows (DESIGN
    /// §10.5).
    fn retry_sync_issues(
        &self,
        account: String,
        group: IssueGroup,
    ) -> BoxFuture<'_, Result<(), DaemonError>> {
        let _ = (account, group);
        no_syncing()
    }
    /// The user has seen the news of a group (DESIGN §10.5).
    fn dismiss_sync_issues(
        &self,
        account: String,
        group: IssueGroup,
    ) -> BoxFuture<'_, Result<(), DaemonError>> {
        let _ = (account, group);
        no_syncing()
    }
    /// What waits for the user's decision, in the order to look at it; empty when nothing does (DESIGN
    /// §6).
    fn safety_stops(&self, account: String) -> BoxFuture<'_, Result<Vec<SafetyStop>, DaemonError>> {
        let _ = account;
        no_syncing()
    }
    /// At most `limit` files of a safety stop after the first `offset`, sorted by `name`, `folder` or
    /// `size` (DESIGN §6).
    fn safety_stop_files(
        &self,
        account: String,
        stop: String,
        offset: u32,
        limit: u32,
        sort: StopSort,
    ) -> BoxFuture<'_, Result<StopFilePage, DaemonError>> {
        let _ = (account, stop, offset, limit, sort);
        no_syncing()
    }
    /// Answers a safety stop, for exactly its files (DESIGN §6).
    fn resolve_safety_stop(
        &self,
        account: String,
        stop: String,
        choice: StopChoice,
    ) -> BoxFuture<'_, Result<StopAnswer, DaemonError>> {
        let _ = (account, stop, choice);
        no_syncing()
    }
    /// Stops syncing until `Resume`, over restarts too (DESIGN §5.4).
    fn pause(&self, account: String) -> BoxFuture<'_, Result<(), DaemonError>> {
        let _ = account;
        no_syncing()
    }
    /// Goes on syncing (DESIGN §5.4).
    fn resume(&self, account: String) -> BoxFuture<'_, Result<(), DaemonError>> {
        let _ = account;
        no_syncing()
    }
    /// Opens the account's folder in the file manager (DESIGN §5.8); `activation_token` may be empty.
    ///
    fn open_sync_root(
        &self,
        account: String,
        activation_token: Option<String>,
    ) -> BoxFuture<'_, Result<ShowResult, DaemonError>> {
        let _ = (account, activation_token);
        no_syncing()
    }
    /// Shows something in the account's folder, by its path in it, in the file manager; it is never
    /// opened (DESIGN §5.8).
    fn show_in_folder(
        &self,
        account: String,
        path: String,
        activation_token: Option<String>,
    ) -> BoxFuture<'_, Result<ShowResult, DaemonError>> {
        let _ = (account, path, activation_token);
        no_syncing()
    }
}

/// The answer of a backend that syncs nothing.
fn no_syncing<'a, T: Send + 'a>() -> BoxFuture<'a, Result<T, DaemonError>> {
    Box::pin(std::future::ready(Err(DaemonError::Failed(
        "this daemon syncs nothing".to_owned(),
    ))))
}

/// The answer of a backend without a folder tree.
fn no_tree<'a, T: Send + 'a>() -> BoxFuture<'a, Result<T, DaemonError>> {
    Box::pin(std::future::ready(Err(DaemonError::Failed(
        "this daemon keeps no folder tree".to_owned(),
    ))))
}

/// The constants the object serves as properties.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct About {
    /// The daemon's version, as in its `Cargo.toml`.
    pub version: String,
    /// The redirect address registered for the client id (`http://localhost`), for the client
    /// id dialogs (DESIGN §9.4).
    pub redirect_uri: String,
}

/// The longest client id accepted, in bytes; a GUID is 36.
const CLIENT_ID_MAX: usize = 64;
/// The longest account name accepted before it is checked, in bytes: 64 characters of 4 bytes,
/// with room for the spaces trimming removes.
const NAME_BYTES_MAX: usize = 1024;
/// The longest provider id accepted, in bytes.
const PROVIDER_MAX: usize = 64;

/// The object the daemon serves at [`OBJECT_PATH`], implementing [`crate::INTERFACE`].
///
/// It decides nothing itself: it checks who calls ([`CallerPolicy`]) and the shape of every
/// argument, then asks the [`Backend`]. Its members are listed in the crate's documentation.
///
/// Every error a member of the interface returns is named under [`crate::ERROR_PREFIX`], never
/// `org.freedesktop.DBus.Error.*`, which clients read as the bus's answers (the crate's "Error
/// names"). The tests below call the interface every way it can fail and check that.
#[derive(Clone)]
pub struct DaemonInterface {
    about: About,
    backend: Arc<dyn Backend>,
    policy: CallerPolicy,
    refusals: Arc<Mutex<Refusals>>,
}

/// How many refused callers are remembered; past it the set starts again, and the next refusal
/// of each may be logged at info once more. Unique names are never reused on a bus.
const REFUSED_REMEMBERED: usize = 4096;

/// How many refusals are logged at info in one [`REFUSALS_WINDOW`], whoever they are of.
const REFUSALS_AT_INFO: u32 = 10;

/// The time [`REFUSALS_AT_INFO`] counts in.
const REFUSALS_WINDOW: Duration = Duration::from_secs(10 * 60);

/// Which refused calls are logged at info: the first of each caller, and of all callers
/// together a few per ten minutes. A program that keeps calling, on one connection or on a new
/// one each time, cannot fill the journal.
#[derive(Debug, Default)]
struct Refusals {
    /// The callers refused so far.
    callers: HashSet<OwnedUniqueName>,
    /// When the current window began.
    since: Option<Instant>,
    /// Refusals logged at info in it.
    logged: u32,
}

/// How a refusal is logged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogAs {
    /// At info.
    Info,
    /// At info, the last one of this window.
    LastInfo,
    /// At debug.
    Debug,
}

impl Refusals {
    /// How the refusal of `caller` at `now` is logged.
    fn log_as(&mut self, caller: &OwnedUniqueName, now: Instant) -> LogAs {
        if self.callers.len() >= REFUSED_REMEMBERED {
            self.callers.clear();
        }
        if !self.callers.insert(caller.clone()) {
            return LogAs::Debug;
        }
        if self
            .since
            .is_none_or(|since| now.saturating_duration_since(since) >= REFUSALS_WINDOW)
        {
            self.since = Some(now);
            self.logged = 0;
        }
        if self.logged >= REFUSALS_AT_INFO {
            return LogAs::Debug;
        }
        self.logged += 1;
        if self.logged == REFUSALS_AT_INFO {
            LogAs::LastInfo
        } else {
            LogAs::Info
        }
    }
}

impl std::fmt::Debug for DaemonInterface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonInterface")
            .field("about", &self.about)
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

impl DaemonInterface {
    /// Creates the object: `about` for its constant properties, `backend` for everything else,
    /// `policy` to decide who may call.
    #[must_use]
    pub fn new(about: About, backend: Arc<dyn Backend>, policy: CallerPolicy) -> Self {
        Self {
            about,
            backend,
            policy,
            refusals: Arc::default(),
        }
    }

    /// Logs the refusal of `caller`'s call of `member`, `reason` in a fixed sentence.
    fn log_refusal(
        &self,
        caller: &OwnedUniqueName,
        member: Option<&str>,
        reason: &(dyn std::fmt::Display + Sync),
    ) {
        let log_as = self
            .refusals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .log_as(caller, Instant::now());
        match log_as {
            LogAs::Info | LogAs::LastInfo => tracing::info!(
                caller = %caller,
                member,
                %reason,
                "refused a call; later refusals of this caller are logged at debug"
            ),
            LogAs::Debug => {
                tracing::debug!(caller = %caller, member, %reason, "refused a call");
            }
        }
        if log_as == LogAs::LastInfo {
            tracing::info!(
                "many callers were refused; for the next minutes refusals are logged at debug only"
            );
        }
    }

    /// Checks the caller of the call `header` belongs to; `own` for the calls only our own
    /// window and CLI may make.
    async fn admit(
        &self,
        connection: &Connection,
        header: &Header<'_>,
        own: bool,
    ) -> Result<OwnedUniqueName, DaemonError> {
        let Some(sender) = header.sender() else {
            // A peer-to-peer connection has no sender: nobody the bus vouches for.
            return Err(DaemonError::NotAllowed(
                "the call came without a sender on the bus".to_owned(),
            ));
        };
        let member = header.member().map(ToString::to_string);
        let caller: OwnedUniqueName = sender.to_owned().into();
        match self.policy.check(connection, sender).await {
            Ok(Admitted::Own) => Ok(caller),
            Ok(Admitted::Other) if !own => Ok(caller),
            Ok(Admitted::Other) => {
                self.log_refusal(
                    &caller,
                    member.as_deref(),
                    &"only my-drive's own window and CLI may make this call",
                );
                Err(DaemonError::NotAllowed(
                    "my-drive's background service accepts this only from the my-drive window \
                     and my-drive-cli installed on this system"
                        .to_owned(),
                ))
            }
            Err(refusal) => {
                self.log_refusal(&caller, member.as_deref(), &refusal);
                Err(DaemonError::NotAllowed(refusal_text(&refusal)))
            }
        }
    }

    /// After a call that started something bound to `caller` (a sign-in, a view): when the
    /// caller left the bus while the call ran, the departure may have come before the thing
    /// existed and been missed, so it is told again now. The bus answers `NameHasOwner` in
    /// order with its `NameOwnerChanged`, so a caller still there is told later by the
    /// departure itself.
    async fn forget_if_gone(&self, connection: &Connection, caller: &OwnedUniqueName) {
        forget_if_gone(&*self.backend, connection, caller).await;
    }
}

/// [`DaemonInterface::forget_if_gone`].
async fn forget_if_gone(backend: &dyn Backend, connection: &Connection, caller: &OwnedUniqueName) {
    let present = async {
        zbus::fdo::DBusProxy::builder(connection)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await?
            .name_has_owner(BusName::from(caller.as_ref()))
            .await
            .map_err(zbus::Error::from)
    };
    match present.await {
        Ok(true) => {}
        Ok(false) => {
            tracing::debug!(caller = %caller, "the caller left while its call ran");
            backend.caller_left(caller);
        }
        Err(error) => {
            // Fail closed: what cannot be confirmed alive is treated as gone.
            tracing::debug!(caller = %caller, %error, "cannot tell whether the caller is still on the bus");
            backend.caller_left(caller);
        }
    }
}

/// What a refused caller is told.
fn refusal_text(refusal: &Refusal) -> String {
    match refusal {
        Refusal::OtherNamespace(_) => "my-drive's background service accepts calls only from \
                                       programs running on this system itself, not inside a \
                                       container (toolbox, distrobox) or a sandbox; run it on \
                                       the host"
            .to_owned(),
        other => format!("my-drive's background service does not accept this caller: {other}"),
    }
}

/// Checks an account id's shape.
fn account_id(account: &str) -> Result<String, DaemonError> {
    if is_id(account) {
        Ok(account.to_owned())
    } else {
        Err(DaemonError::UnknownAccount(
            "no account has this id".to_owned(),
        ))
    }
}

/// Checks a folder id's shape; empty is `None`.
fn item_id(id: &str) -> Result<Option<String>, DaemonError> {
    if id.is_empty() {
        Ok(None)
    } else if is_item_id(id) {
        Ok(Some(id.to_owned()))
    } else {
        Err(DaemonError::UnknownFolder(
            "no folder has this id".to_owned(),
        ))
    }
}

/// Checks how many entries a list call asks for.
fn page_limit(limit: u32) -> Result<u32, DaemonError> {
    if (1..=PAGE_MAX).contains(&limit) {
        Ok(limit)
    } else {
        Err(DaemonError::InvalidArgument(format!(
            "a list gives 1 to {PAGE_MAX} entries at a time"
        )))
    }
}

/// Checks a path's bounds; what it names is the core's to find out.
fn folder_path(path: Vec<String>) -> Result<Vec<String>, DaemonError> {
    let bytes = path
        .iter()
        .fold(0_usize, |sum, name| sum.saturating_add(name.len()));
    if path.len() > PATH_LEVELS_MAX || bytes > PATH_BYTES_MAX {
        return Err(DaemonError::InvalidArgument(
            "that path is too long".to_owned(),
        ));
    }
    Ok(path)
}

/// Checks the shape of a token a check gave.
fn given_token(token: &str) -> Result<String, DaemonError> {
    if is_id(token) {
        Ok(token.to_owned())
    } else {
        Err(DaemonError::UnknownCheck(
            "no check gave this token".to_owned(),
        ))
    }
}

/// Checks a list of folders to exclude: its length and the shape of each id.
fn excluded_folders(excluded: Vec<String>) -> Result<Vec<String>, DaemonError> {
    if excluded.len() > EXCLUDED_MAX {
        return Err(DaemonError::InvalidArgument(format!(
            "at most {EXCLUDED_MAX} folders can be excluded"
        )));
    }
    if !excluded.iter().all(|id| is_item_id(id)) {
        return Err(DaemonError::UnknownFolder(
            "no folder has this id".to_owned(),
        ));
    }
    Ok(excluded)
}

/// Checks a path inside a sync folder.
fn relative_path(path: &str) -> Result<String, DaemonError> {
    if is_relative_path(path) {
        Ok(path.to_owned())
    } else {
        Err(DaemonError::InvalidArgument(
            "that isn't a path inside the sync folder".to_owned(),
        ))
    }
}

/// Checks the id a page of files goes on after; empty is `None`. It is compared, never looked up.
fn issue_id(id: &str) -> Result<Option<String>, DaemonError> {
    if id.len() > ISSUE_ID_MAX {
        return Err(DaemonError::InvalidArgument(
            "no file has this id".to_owned(),
        ));
    }
    Ok((!id.is_empty()).then(|| id.to_owned()))
}

/// The activation token, when it is one: showing a folder does not depend on it.
fn usable_token(token: &str) -> Option<String> {
    let usable = !token.is_empty()
        && token.len() <= ACTIVATION_TOKEN_MAX
        && token.bytes().all(|byte| (b' '..=b'~').contains(&byte));
    usable.then(|| token.to_owned())
}

/// Refuses the value a choice this version does not know reads as.
fn known<T: PartialEq>(value: T, unknown: T, what: &str) -> Result<T, DaemonError> {
    if value == unknown {
        Err(DaemonError::InvalidArgument(format!("unknown {what}")))
    } else {
        Ok(value)
    }
}

/// Checks a client id's length; its form is checked by the core. Empty means the built-in one.
fn client_id(text: &str) -> Result<Option<String>, DaemonError> {
    if text.len() > CLIENT_ID_MAX {
        return Err(DaemonError::InvalidArgument(
            "that isn't a client id".to_owned(),
        ));
    }
    Ok((!text.is_empty()).then(|| text.to_owned()))
}

/// Parses a choice sent as a string.
fn choice<T: serde::de::DeserializeOwned>(text: &str, what: &str) -> Result<T, DaemonError> {
    if text.len() > 64 {
        return Err(DaemonError::InvalidArgument(format!("unknown {what}")));
    }
    let deserializer: serde::de::value::StrDeserializer<'_, serde::de::value::Error> =
        serde::de::IntoDeserializer::into_deserializer(text);
    T::deserialize(deserializer)
        .map_err(|_| DaemonError::InvalidArgument(format!("unknown {what}")))
}

#[interface(name = "io.github.dogusp.MyDrive.Daemon1")]
impl DaemonInterface {
    /// The daemon's version, as in its `Cargo.toml`. It never changes while a daemon runs.
    #[zbus(property(emits_changed_signal = "const"))]
    fn version(&self) -> String {
        self.about.version.clone()
    }

    /// The providers accounts can be added for, `(id, name)`: OneDrive only in phase 1.
    #[zbus(property(emits_changed_signal = "const"))]
    #[expect(
        clippy::unused_self,
        reason = "a D-Bus property is a method of the interface object"
    )]
    fn providers(&self) -> Vec<(String, String)> {
        vec![(
            PROVIDER_ONEDRIVE.to_owned(),
            PROVIDER_ONEDRIVE_NAME.to_owned(),
        )]
    }

    /// The redirect address of the client id dialogs (DESIGN §9.4).
    #[zbus(property(emits_changed_signal = "const"))]
    fn redirect_uri(&self) -> String {
        self.about.redirect_uri.clone()
    }

    /// The accounts in the order they were added (DESIGN §7.8). Any admitted caller.
    async fn list_accounts(
        &self,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<Vec<AccountSummary>, DaemonError> {
        self.admit(connection, &header, false).await?;
        self.backend.list_accounts().await
    }

    /// An account's status (DESIGN §5.4). Any admitted caller.
    async fn account_status(
        &self,
        account: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<AccountStatus, DaemonError> {
        self.admit(connection, &header, false).await?;
        self.backend.account_status(account_id(account)?).await
    }

    /// An account's storage (DESIGN §5.5). Any admitted caller.
    async fn account_storage(
        &self,
        account: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<AccountStorage, DaemonError> {
        self.admit(connection, &header, false).await?;
        self.backend.account_storage(account_id(account)?).await
    }

    /// An account's details (DESIGN §9.7). Any admitted caller.
    async fn account_details(
        &self,
        account: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<AccountDetails, DaemonError> {
        self.admit(connection, &header, false).await?;
        self.backend.account_details(account_id(account)?).await
    }

    /// What stands behind an account's error state (DESIGN §5.4). Own: it carries Microsoft's
    /// messages.
    async fn account_problem(
        &self,
        account: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<AccountProblem, DaemonError> {
        self.admit(connection, &header, true).await?;
        self.backend.account_problem(account_id(account)?).await
    }

    /// Checks an account's sign-in and storage now (DESIGN §5.4). Any admitted caller.
    async fn check_now(
        &self,
        account: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        self.admit(connection, &header, false).await?;
        self.backend.check_now(account_id(account)?).await
    }

    /// What the password store can do now (DESIGN §7.8). Any admitted caller.
    async fn check_secret_store(
        &self,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<SecretStoreState, DaemonError> {
        self.admit(connection, &header, false).await?;
        Ok(self.backend.check_secret_store().await)
    }

    /// Asks the password store to unlock its keyring, or to create one; returns at once (DESIGN
    /// §5.4). Any admitted caller.
    async fn unlock_keyring(
        &self,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        self.admit(connection, &header, false).await?;
        self.backend.unlock_keyring().await;
        Ok(())
    }

    /// Starts adding an account (DESIGN §7.8); `client_id` empty for the built-in one. Own.
    async fn begin_sign_in(
        &self,
        provider: &str,
        client_id: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<String, DaemonError> {
        let caller = self.admit(connection, &header, true).await?;
        if provider.len() > PROVIDER_MAX {
            return Err(DaemonError::InvalidArgument("unknown provider".to_owned()));
        }
        let client_id = self::client_id(client_id)?;
        let id = self
            .backend
            .begin_sign_in(caller.clone(), provider.to_owned(), client_id)
            .await?;
        self.forget_if_gone(connection, &caller).await;
        Ok(id)
    }

    /// Stops a sign-in this connection started (DESIGN §7.8). Own.
    async fn cancel_sign_in(
        &self,
        id: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        let caller = self.admit(connection, &header, true).await?;
        if !is_id(id) {
            return Err(DaemonError::UnknownSignIn(
                "no sign-in has this id".to_owned(),
            ));
        }
        self.backend.cancel_sign_in(caller, id.to_owned()).await
    }

    /// The address of a sign-in this connection started, for **Copy sign-in address** (DESIGN
    /// §7.8). Own.
    async fn sign_in_address(
        &self,
        id: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<String, DaemonError> {
        let caller = self.admit(connection, &header, true).await?;
        if !is_id(id) {
            return Err(DaemonError::UnknownSignIn(
                "no sign-in has this id".to_owned(),
            ));
        }
        self.backend.sign_in_address(caller, id.to_owned()).await
    }

    /// Starts signing an account in again (DESIGN §5.4). Own.
    async fn reauthenticate_account(
        &self,
        account: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<String, DaemonError> {
        let caller = self.admit(connection, &header, true).await?;
        let id = self
            .backend
            .reauthenticate_account(caller.clone(), account_id(account)?)
            .await?;
        self.forget_if_gone(connection, &caller).await;
        Ok(id)
    }

    /// Starts signing an account in with another client id, empty for the built-in one
    /// (DESIGN §9.7). Own.
    async fn set_client_id(
        &self,
        account: &str,
        client_id: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<String, DaemonError> {
        let caller = self.admit(connection, &header, true).await?;
        let account = account_id(account)?;
        let client_id = self::client_id(client_id)?;
        let id = self
            .backend
            .set_client_id(caller.clone(), account, client_id)
            .await?;
        self.forget_if_gone(connection, &caller).await;
        Ok(id)
    }

    /// Renames an account (DESIGN §9.7). Own.
    async fn rename_account(
        &self,
        account: &str,
        name: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<RenameResult, DaemonError> {
        self.admit(connection, &header, true).await?;
        let account = account_id(account)?;
        if name.len() > NAME_BYTES_MAX {
            return Ok(RenameResult::TooLong);
        }
        match crate::types::check_name(name) {
            Ok(name) => self.backend.rename_account(account, name).await,
            Err(refused) => Ok(refused),
        }
    }

    /// Starts signing an account out, `when_store_unreachable` being `refuse` or `defer`
    /// (DESIGN §9.7). Own.
    async fn sign_out(
        &self,
        account: &str,
        when_store_unreachable: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<String, DaemonError> {
        let caller = self.admit(connection, &header, true).await?;
        let account = account_id(account)?;
        let when = choice(
            when_store_unreachable,
            "choice for an unreachable password store",
        )?;
        self.backend.sign_out(caller, account, when).await
    }

    /// Stops a sign-out this connection started, while its sign-in is not deleted yet. Own.
    async fn cancel_sign_out(
        &self,
        id: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        let caller = self.admit(connection, &header, true).await?;
        if !is_id(id) {
            return Err(DaemonError::UnknownSignOut(
                "no sign-out has this id".to_owned(),
            ));
        }
        self.backend.cancel_sign_out(caller, id.to_owned()).await
    }

    /// Tells the daemon which account (empty for none) and page the window shows and whether it
    /// has focus (DESIGN §4.5). Own.
    async fn report_view(
        &self,
        account: &str,
        page: &str,
        focused: bool,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        let caller = self.admit(connection, &header, true).await?;
        let account = if account.is_empty() {
            None
        } else {
            Some(account_id(account)?)
        };
        let page = choice(page, "page")?;
        self.backend
            .report_view(caller.clone(), account, page, focused)
            .await?;
        self.forget_if_gone(connection, &caller).await;
        Ok(())
    }

    /// How far the account's folder tree can be trusted. Any admitted caller: it names nothing
    /// that is on the drive.
    async fn folder_tree_status(
        &self,
        account: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<FolderTreeStatus, DaemonError> {
        self.admit(connection, &header, false).await?;
        self.backend.folder_tree_status(account_id(account)?).await
    }

    /// The size of the account's folder tree and what of it is kept. Own: it speaks of what is
    /// only on OneDrive.
    async fn folder_tree_summary(
        &self,
        account: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<FolderTreeSummary, DaemonError> {
        self.admit(connection, &header, true).await?;
        self.backend.folder_tree_summary(account_id(account)?).await
    }

    /// A folder (empty: the top level) with at most `limit` of its subfolders, after the one
    /// named (both empty: from the first) (DESIGN §8.8). Own.
    #[expect(
        clippy::too_many_arguments,
        reason = "two of them are zbus's, not the caller's"
    )]
    async fn list_remote_folders(
        &self,
        account: &str,
        folder: &str,
        after_name: &str,
        after_id: &str,
        limit: u32,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<RemoteFolderPage, DaemonError> {
        self.admit(connection, &header, true).await?;
        let account = account_id(account)?;
        let folder = item_id(folder)?;
        let limit = page_limit(limit)?;
        let after = match (after_name, item_id(after_id)?) {
            ("", None) => None,
            (name, Some(id)) if !name.is_empty() && name.len() <= ITEM_NAME_MAX => {
                Some((name.to_owned(), id))
            }
            _ => {
                return Err(DaemonError::InvalidArgument(
                    "the entry to go on after needs its name and its id".to_owned(),
                ));
            }
        };
        self.backend
            .list_remote_folders(account, folder, after, limit)
            .await
    }

    /// The folder at `path`, one name per level: byte for byte, or where nothing has the name,
    /// whatever its case. Own.
    async fn find_remote_folder(
        &self,
        account: &str,
        path: Vec<String>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<FoundFolder, DaemonError> {
        self.admit(connection, &header, true).await?;
        self.backend
            .find_remote_folder(account_id(account)?, folder_path(path)?)
            .await
    }

    /// At most `limit` of the items OneDrive describes in a way no tree can hold, after the one
    /// named (empty: from the first). Own.
    async fn list_unusable_items(
        &self,
        account: &str,
        after_id: &str,
        limit: u32,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<UnusableItemPage, DaemonError> {
        self.admit(connection, &header, true).await?;
        self.backend
            .list_unusable_items(account_id(account)?, item_id(after_id)?, page_limit(limit)?)
            .await
    }

    /// The folders the user excluded (DESIGN §8.8). Own: they are only on OneDrive.
    async fn selection(
        &self,
        account: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<Selection, DaemonError> {
        self.admit(connection, &header, true).await?;
        self.backend.selection(account_id(account)?).await
    }

    /// Replaces the list of excluded folders (DESIGN §8.8); each must be a folder of the
    /// account's tree, and one that is not refuses the whole list. Own.
    async fn set_selection(
        &self,
        account: &str,
        excluded: Vec<String>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        self.admit(connection, &header, true).await?;
        let account = account_id(account)?;
        let excluded = excluded_folders(excluded)?;
        self.backend.set_selection(account, excluded).await
    }

    /// The user has seen what `FolderTreeStatus` gives as `notice`. Own.
    async fn dismiss_tree_notice(
        &self,
        account: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        self.admit(connection, &header, true).await?;
        self.backend.dismiss_tree_notice(account_id(account)?).await
    }

    /// The path proposed for the account's sync folder (DESIGN §7.4). Own: it may hold the
    /// organisation's name.
    async fn proposed_sync_root(
        &self,
        account: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<String, DaemonError> {
        self.admit(connection, &header, true).await?;
        self.backend.proposed_sync_root(account_id(account)?).await
    }

    /// Whether the folder at `path` (a full path, or `~/…`) can be the account's sync folder (DESIGN
    /// §7.4). Changes nothing. Own: it looks into the user's folders.
    async fn check_sync_root(
        &self,
        account: &str,
        path: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<FolderCheck, DaemonError> {
        let caller = self.admit(connection, &header, true).await?;
        let account = account_id(account)?;
        if path.len() > FOLDER_PATH_MAX {
            return Ok(FolderCheck::refused(FolderRefusal::UnusablePath));
        }
        let answer = self
            .backend
            .check_sync_root(caller.clone(), account, path.to_owned())
            .await?;
        self.forget_if_gone(connection, &caller).await;
        Ok(answer)
    }

    /// Makes the folder a check gave `check_token` for the account's sync folder and starts syncing
    /// (DESIGN §7.8). Own.
    async fn finish_setup(
        &self,
        account: &str,
        check_token: &str,
        excluded: Vec<String>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<SetupAnswer, DaemonError> {
        let caller = self.admit(connection, &header, true).await?;
        let answer = self
            .backend
            .finish_setup(
                caller.clone(),
                account_id(account)?,
                given_token(check_token)?,
                excluded_folders(excluded)?,
            )
            .await?;
        self.forget_if_gone(connection, &caller).await;
        Ok(answer)
    }

    /// Whether the folder at `path` is the account's sync folder, moved: then syncing goes on with it;
    /// or can be used in its place (DESIGN §5.4). Own.
    async fn locate_sync_root(
        &self,
        account: &str,
        path: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<FolderCheck, DaemonError> {
        let caller = self.admit(connection, &header, true).await?;
        let account = account_id(account)?;
        if path.len() > FOLDER_PATH_MAX {
            return Ok(FolderCheck::refused(FolderRefusal::UnusablePath));
        }
        let answer = self
            .backend
            .locate_sync_root(caller.clone(), account, path.to_owned())
            .await?;
        self.forget_if_gone(connection, &caller).await;
        Ok(answer)
    }

    /// Syncs with the folder a check gave `check_token` for in place of the account's own, as a merge:
    /// nothing is deleted (DESIGN §5.4). Own.
    async fn use_sync_root(
        &self,
        account: &str,
        check_token: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<SetupAnswer, DaemonError> {
        let caller = self.admit(connection, &header, true).await?;
        let answer = self
            .backend
            .use_sync_root(
                caller.clone(),
                account_id(account)?,
                given_token(check_token)?,
            )
            .await?;
        self.forget_if_gone(connection, &caller).await;
        Ok(answer)
    }

    /// Downloads everything again into the account's folder, which is gone or was emptied (DESIGN
    /// §5.4). Own.
    async fn download_again(
        &self,
        account: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<SetupAnswer, DaemonError> {
        self.admit(connection, &header, true).await?;
        self.backend.download_again(account_id(account)?).await
    }

    /// Goes on with the account's folder, which lost only my-drive's marker (DESIGN §5.6). Own.
    async fn continue_with_folder(
        &self,
        account: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<SetupAnswer, DaemonError> {
        self.admit(connection, &header, true).await?;
        self.backend
            .continue_with_folder(account_id(account)?)
            .await
    }

    /// What syncing with the drive that replaced the account's means (DESIGN §5.4). Own.
    async fn prepare_adopt_drive(
        &self,
        account: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<DriveAdoption, DaemonError> {
        let caller = self.admit(connection, &header, true).await?;
        let answer = self
            .backend
            .prepare_adopt_drive(caller.clone(), account_id(account)?)
            .await?;
        self.forget_if_gone(connection, &caller).await;
        Ok(answer)
    }

    /// Syncs the account's folder with the drive `drive_token` names, as a merge (DESIGN §5.4). Own.
    async fn adopt_replaced_drive(
        &self,
        account: &str,
        drive_token: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<AdoptResult, DaemonError> {
        let caller = self.admit(connection, &header, true).await?;
        let answer = self
            .backend
            .adopt_replaced_drive(
                caller.clone(),
                account_id(account)?,
                given_token(drive_token)?,
            )
            .await?;
        self.forget_if_gone(connection, &caller).await;
        Ok(answer)
    }

    /// The disk and the trash of the account's folder (DESIGN §5.3). Any admitted caller.
    async fn sync_root_status(
        &self,
        account: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<SyncRootStatus, DaemonError> {
        self.admit(connection, &header, false).await?;
        self.backend.sync_root_status(account_id(account)?).await
    }

    /// What syncs right now (DESIGN §5.7). Any admitted caller.
    async fn sync_progress(
        &self,
        account: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<SyncProgress, DaemonError> {
        self.admit(connection, &header, false).await?;
        self.backend.sync_progress(account_id(account)?).await
    }

    /// At most `limit` of the things done, the newest first, before the entry `before` (0: from the
    /// newest) (DESIGN §5.4). Any admitted caller.
    async fn activity(
        &self,
        account: &str,
        before: u64,
        limit: u32,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<ActivityPage, DaemonError> {
        self.admit(connection, &header, false).await?;
        self.backend
            .activity(
                account_id(account)?,
                (before != 0).then_some(before),
                page_limit(limit)?,
            )
            .await
    }

    /// What does not sync, counted by group (DESIGN §10.5). Any admitted caller: it has no names.
    async fn sync_issues(
        &self,
        account: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<SyncIssues, DaemonError> {
        self.admit(connection, &header, false).await?;
        self.backend.sync_issues(account_id(account)?).await
    }

    /// At most `limit` files of a group in a section, after the one named (empty: from the first)
    /// (DESIGN §10.5). Own: some are only on OneDrive.
    #[expect(
        clippy::too_many_arguments,
        reason = "two of them are zbus's, not the caller's"
    )]
    async fn sync_issue_items(
        &self,
        account: &str,
        group: &str,
        section: &str,
        after_id: &str,
        limit: u32,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<IssuePage, DaemonError> {
        self.admit(connection, &header, true).await?;
        self.backend
            .sync_issue_items(
                account_id(account)?,
                known(choice(group, "group")?, IssueGroup::Unknown, "group")?,
                known(
                    choice(section, "section")?,
                    IssueSection::Unknown,
                    "section",
                )?,
                issue_id(after_id)?,
                page_limit(limit)?,
            )
            .await
    }

    /// Tries a group's files again in the next sync, never sooner than Microsoft allows (DESIGN
    /// §10.5). Any admitted caller.
    async fn retry_sync_issues(
        &self,
        account: &str,
        group: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        self.admit(connection, &header, false).await?;
        self.backend
            .retry_sync_issues(
                account_id(account)?,
                known(choice(group, "group")?, IssueGroup::Unknown, "group")?,
            )
            .await
    }

    /// The user has seen the news of a group (DESIGN §10.5). Own.
    async fn dismiss_sync_issues(
        &self,
        account: &str,
        group: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        self.admit(connection, &header, true).await?;
        self.backend
            .dismiss_sync_issues(
                account_id(account)?,
                known(choice(group, "group")?, IssueGroup::Unknown, "group")?,
            )
            .await
    }

    /// What waits for the user's decision, in the order to look at it; empty when nothing does (DESIGN
    /// §6). Any admitted caller.
    async fn safety_stops(
        &self,
        account: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<Vec<SafetyStop>, DaemonError> {
        self.admit(connection, &header, false).await?;
        self.backend.safety_stops(account_id(account)?).await
    }

    /// At most `limit` files of a safety stop after the first `offset`, sorted by `name`, `folder` or
    /// `size` (DESIGN §6). Own.
    #[expect(
        clippy::too_many_arguments,
        reason = "two of them are zbus's, not the caller's"
    )]
    async fn safety_stop_files(
        &self,
        account: &str,
        stop: &str,
        offset: u32,
        limit: u32,
        sort: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<StopFilePage, DaemonError> {
        self.admit(connection, &header, true).await?;
        let account = account_id(account)?;
        let (limit, sort) = (page_limit(limit)?, choice(sort, "order")?);
        if !is_id(stop) {
            return Err(DaemonError::UnknownStop(
                "no safety stop has this id".to_owned(),
            ));
        }
        self.backend
            .safety_stop_files(account, stop.to_owned(), offset, limit, sort)
            .await
    }

    /// Answers a safety stop, for exactly its files (DESIGN §6). Own: it can move files to the trash.
    async fn resolve_safety_stop(
        &self,
        account: &str,
        stop: &str,
        choice: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<StopAnswer, DaemonError> {
        self.admit(connection, &header, true).await?;
        let account = account_id(account)?;
        let choice = known(
            self::choice(choice, "answer")?,
            StopChoice::Unknown,
            "answer",
        )?;
        if !is_id(stop) {
            return Ok(StopAnswer::Changed);
        }
        self.backend
            .resolve_safety_stop(account, stop.to_owned(), choice)
            .await
    }

    /// Stops syncing until `Resume`, over restarts too (DESIGN §5.4). Any admitted caller.
    async fn pause(
        &self,
        account: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        self.admit(connection, &header, false).await?;
        self.backend.pause(account_id(account)?).await
    }

    /// Goes on syncing (DESIGN §5.4). Any admitted caller.
    async fn resume(
        &self,
        account: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        self.admit(connection, &header, false).await?;
        self.backend.resume(account_id(account)?).await
    }

    /// Opens the account's folder in the file manager (DESIGN §5.8); `activation_token` may be empty.
    /// Any admitted caller.
    async fn open_sync_root(
        &self,
        account: &str,
        activation_token: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<ShowResult, DaemonError> {
        self.admit(connection, &header, false).await?;
        self.backend
            .open_sync_root(account_id(account)?, usable_token(activation_token))
            .await
    }

    /// Shows something in the account's folder, by its path in it, in the file manager; it is never
    /// opened (DESIGN §5.8). Any admitted caller.
    async fn show_in_folder(
        &self,
        account: &str,
        path: &str,
        activation_token: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<ShowResult, DaemonError> {
        self.admit(connection, &header, false).await?;
        self.backend
            .show_in_folder(
                account_id(account)?,
                relative_path(path)?,
                usable_token(activation_token),
            )
            .await
    }

    /// The list of accounts changed: one was added, removed, renamed or changed state. Ids
    /// only (none here); read `ListAccounts` again.
    #[zbus(signal)]
    async fn accounts_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    /// The status, storage, details, safety stops or sync folder's disk and trash of `account`
    /// changed. Ids only.
    #[zbus(signal)]
    async fn account_changed(emitter: &SignalEmitter<'_>, account: &str) -> zbus::Result<()>;

    /// The folder tree of `account`, its status or its excluded folders changed. Ids only: read
    /// what is shown again. At most about once a second while a drive is being listed.
    #[zbus(signal)]
    async fn folder_tree_changed(emitter: &SignalEmitter<'_>, account: &str) -> zbus::Result<()>;

    /// What `SyncProgress` gives for `account` changed. Ids only; at most twice a second.
    #[zbus(signal)]
    async fn sync_progress_changed(emitter: &SignalEmitter<'_>, account: &str) -> zbus::Result<()>;

    /// `Activity` has something new for `account`. Ids only; at most twice a second.
    #[zbus(signal)]
    async fn activity_changed(emitter: &SignalEmitter<'_>, account: &str) -> zbus::Result<()>;

    /// The files of `account` that do not sync changed. Ids only; at most twice a second.
    #[zbus(signal)]
    async fn sync_issues_changed(emitter: &SignalEmitter<'_>, account: &str) -> zbus::Result<()>;

    /// A step of the sign-in `id`; sent only to the connection that started it.
    #[zbus(signal)]
    async fn sign_in_progress(
        emitter: &SignalEmitter<'_>,
        id: &str,
        step: &str,
        data: StepData,
    ) -> zbus::Result<()>;

    /// A step of the sign-out `id`; sent only to the connection that started it.
    #[zbus(signal)]
    async fn sign_out_progress(
        emitter: &SignalEmitter<'_>,
        id: &str,
        step: &str,
        data: SignOutData,
    ) -> zbus::Result<()>;
}

/// A signal the daemon's core asks to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// `AccountsChanged`, to every listener.
    AccountsChanged,
    /// `AccountChanged(account)`, to every listener: ids only.
    AccountChanged(String),
    /// `FolderTreeChanged(account)`, to every listener: ids only.
    FolderTreeChanged(String),
    /// `SyncProgressChanged(account)`, to every listener: ids only.
    SyncProgressChanged(String),
    /// `ActivityChanged(account)`, to every listener: ids only.
    ActivityChanged(String),
    /// `SyncIssuesChanged(account)`, to every listener: ids only.
    SyncIssuesChanged(String),
    /// `SignInProgress`, only to the connection `to`: it may carry e-mail addresses and
    /// Microsoft's messages, which are own-only (DESIGN §4.5).
    SignInProgress {
        /// The connection that started the sign-in.
        to: OwnedUniqueName,
        /// The sign-in's id.
        id: String,
        /// The step.
        step: SignInStep,
    },
    /// `SignOutProgress`, only to the connection `to`.
    SignOutProgress {
        /// The connection that started the sign-out.
        to: OwnedUniqueName,
        /// The sign-out's id.
        id: String,
        /// The step.
        step: SignOutStep,
    },
}

/// Sends `event` on `connection` from the daemon's object.
///
/// # Errors
///
/// When the signal cannot be built or sent (the connection closed).
pub async fn emit(connection: &Connection, event: Event) -> zbus::Result<()> {
    let emitter = SignalEmitter::new(connection, OBJECT_PATH)?;
    match event {
        Event::AccountsChanged => DaemonInterface::accounts_changed(&emitter).await,
        Event::AccountChanged(account) => {
            DaemonInterface::account_changed(&emitter, &account).await
        }
        Event::FolderTreeChanged(account) => {
            DaemonInterface::folder_tree_changed(&emitter, &account).await
        }
        Event::SyncProgressChanged(account) => {
            DaemonInterface::sync_progress_changed(&emitter, &account).await
        }
        Event::ActivityChanged(account) => {
            DaemonInterface::activity_changed(&emitter, &account).await
        }
        Event::SyncIssuesChanged(account) => {
            DaemonInterface::sync_issues_changed(&emitter, &account).await
        }
        Event::SignInProgress { to, id, step } => {
            let emitter = emitter.set_destination(BusName::from(to));
            let (step, data) = step.to_wire();
            DaemonInterface::sign_in_progress(&emitter, &id, &step, data).await
        }
        Event::SignOutProgress { to, id, step } => {
            let emitter = emitter.set_destination(BusName::from(to));
            let (step, data) = step.to_wire();
            DaemonInterface::sign_out_progress(&emitter, &id, &step, data).await
        }
    }
}

/// The daemon's hold on the bus: its object is served and it owns [`BUS_NAME`].
///
/// Dropping it keeps both until the connection closes; [`Registration::release`] gives them up
/// before that, so a new daemon can start at once.
#[derive(Debug)]
#[must_use = "the name is held until the connection closes or `release` is called"]
pub struct Registration {
    connection: Connection,
}

impl Registration {
    /// Gives up [`BUS_NAME`] and stops serving the object, in that order, so no call reaches a
    /// half-removed daemon.
    ///
    /// # Errors
    ///
    /// [`Error::Release`] when the bus does not answer the request or the object cannot be
    /// removed; the bus releases the name anyway when the connection closes.
    /// [`Error::NotOwner`] when this connection no longer owned the name, so this release did
    /// not free it. The object is removed in both cases where the call got that far.
    pub async fn release(self) -> Result<(), Error> {
        let released = self
            .connection
            .release_name(BUS_NAME)
            .await
            .map_err(Error::Release)?;
        self.connection
            .object_server()
            .remove::<DaemonInterface, _>(OBJECT_PATH)
            .await
            .map_err(Error::Release)?;
        if released {
            Ok(())
        } else {
            Err(Error::NotOwner)
        }
    }
}

/// Serves `daemon` at [`OBJECT_PATH`] on `connection`, then claims [`BUS_NAME`].
///
/// The object is registered first, so a call that started the daemon through D-Bus activation,
/// which the bus delivers as soon as the name has an owner, always finds it; and the name is
/// asked for only once a call to this connection was answered, because zbus begins to take calls
/// in the background and never answers one that comes before. The name is asked for without queueing and without allowing replacement: owning it is the lock that keeps one
/// daemon per session, and no other program can take it over.
///
/// # Errors
///
/// [`Error::AlreadyRunning`] when another connection owns the name (the object is removed again
/// before returning), [`Error::Register`] when the object cannot be registered, this connection
/// already serves one or it takes no calls within 20 seconds, [`Error::RequestName`] when the bus fails the request.
pub async fn serve(
    connection: &Connection,
    daemon: DaemonInterface,
) -> Result<Registration, Error> {
    let objects = connection.object_server();
    let refused = objects
        .at(OBJECT_PATH, daemon)
        .await
        .map_err(Error::Register)?;
    if refused.is_some() {
        return Err(Error::Register(zbus::Error::InterfaceExists(
            DaemonInterface::name(),
            // `OBJECT_PATH` is a valid object path: `at` above has just parsed it.
            zbus::ObjectPath::from_static_str_unchecked(OBJECT_PATH),
        )));
    }
    if let Err(error) = takes_calls(connection).await {
        remove_object(connection).await;
        return Err(Error::Register(error));
    }

    match connection
        .request_name_with_flags(BUS_NAME, RequestNameFlags::DO_NOT_QUEUE)
        .await
    {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => Ok(Registration {
            connection: connection.clone(),
        }),
        // Without `DO_NOT_QUEUE` the bus would queue us; with it, a taken name is `NameTaken`.
        // Should a bus queue us anyway, leave the queue: waiting would make a second daemon.
        Ok(RequestNameReply::InQueue) => {
            let _ = connection.release_name(BUS_NAME).await;
            remove_object(connection).await;
            Err(Error::AlreadyRunning)
        }
        // zbus turns the bus's `Exists` reply into `Err(NameTaken)`, so `Ok(Exists)` cannot
        // happen; it is matched with it so that a zbus that returned it would still be right.
        Err(zbus::Error::NameTaken) | Ok(RequestNameReply::Exists) => {
            remove_object(connection).await;
            Err(Error::AlreadyRunning)
        }
        Err(error) => {
            remove_object(connection).await;
            Err(Error::RequestName(error))
        }
    }
}

/// How long [`serve`] waits for the connection to take calls. It is a matter of milliseconds,
/// on a machine so busy that it is not, of seconds.
const TAKES_CALLS_WITHIN: Duration = Duration::from_secs(20);

/// How long one `Ping` of [`takes_calls`] is waited for before the next: one that came too early
/// gets no answer at all.
const PING_AGAIN_AFTER: Duration = Duration::from_millis(50);

/// Waits until calls to `connection` are answered, by calling itself through the bus. A direct
/// connection (without a bus, and so without a name to wait for) is not looked at.
async fn takes_calls(connection: &Connection) -> zbus::Result<()> {
    let Some(this) = connection.unique_name().filter(|_| connection.is_bus()) else {
        return Ok(());
    };
    let answered = async {
        loop {
            let ping = connection.call_method(
                Some(this),
                OBJECT_PATH,
                Some("org.freedesktop.DBus.Peer"),
                "Ping",
                &(),
            );
            if let Ok(answer) = tokio::time::timeout(PING_AGAIN_AFTER, ping).await {
                return answer.map(drop);
            }
        }
    };
    tokio::time::timeout(TAKES_CALLS_WITHIN, answered)
        .await
        .unwrap_or_else(|_| {
            let late = std::io::Error::from(std::io::ErrorKind::TimedOut);
            Err(zbus::Error::InputOutput(Arc::new(late)))
        })
}

/// Removes the object [`serve`] registered, when serving failed. A failure here is not
/// reported: the caller already gets the error that matters, and a daemon that cannot claim the
/// name exits right after.
async fn remove_object(connection: &Connection) {
    let _ = connection
        .object_server()
        .remove::<DaemonInterface, _>(OBJECT_PATH)
        .await;
}

#[cfg(test)]
mod tests {
    use super::{
        DaemonInterface, LogAs, REFUSALS_AT_INFO, REFUSALS_WINDOW, REFUSED_REMEMBERED, Refusals,
        choice,
    };
    use crate::{
        ERROR_PREFIX, INTERFACE, OBJECT_PATH,
        error::{SERVICE_ANSWERS, error_name},
        types::{Page, WhenStoreUnreachable},
    };
    use std::time::{Duration, Instant};
    use zbus::{Guid, Variant, connection::Builder, object_server::Interface};

    /// A caller gone by the time its call returns is forgotten; one still there is not.
    #[tokio::test]
    async fn what_a_caller_started_does_not_outlive_it() {
        let bus = my_drive_test_bus::TestBus::builder().start_or_fail();
        let connection = bus.connect().await.unwrap();
        let fake = std::sync::Arc::new(crate::testing::FakeBackend::default());
        let present: zbus::names::OwnedUniqueName = connection.unique_name().unwrap().to_owned();
        super::forget_if_gone(&*fake, &connection, &present).await;
        assert_eq!(fake.state().calls, Vec::<String>::new());

        let other = bus.connect().await.unwrap();
        let gone: zbus::names::OwnedUniqueName = other.unique_name().unwrap().to_owned();
        drop(other);
        let bus_proxy = zbus::fdo::DBusProxy::new(&connection).await.unwrap();
        for _ in 0..500 {
            let name = zbus::names::BusName::from(gone.as_ref());
            if !bus_proxy.name_has_owner(name).await.unwrap() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        super::forget_if_gone(&*fake, &connection, &gone).await;
        assert_eq!(fake.state().calls, ["CallerLeft()"]);
        assert_eq!(fake.state().callers, [Some(gone.to_string())]);
    }

    fn unique(name: &str) -> zbus::names::OwnedUniqueName {
        zbus::names::UniqueName::try_from(name).unwrap().into()
    }

    #[test]
    fn a_refused_caller_is_logged_at_info_once() {
        let mut refusals = Refusals::default();
        let now = Instant::now();
        assert_eq!(refusals.log_as(&unique(":1.7"), now), LogAs::Info);
        assert_eq!(refusals.log_as(&unique(":1.7"), now), LogAs::Debug);
        // Nor in a later window.
        assert_eq!(
            refusals.log_as(&unique(":1.7"), now + REFUSALS_WINDOW),
            LogAs::Debug
        );
        assert_eq!(refusals.log_as(&unique(":1.8"), now), LogAs::Info);
        // What is remembered is bounded.
        for n in 0..=REFUSED_REMEMBERED {
            refusals.log_as(&unique(&format!(":2.{n}")), now);
        }
        assert!(refusals.callers.len() <= REFUSED_REMEMBERED);
    }

    /// A program that connects again for every call is a new caller each time: all of them
    /// together get a few lines per window.
    #[test]
    fn callers_that_keep_coming_back_cannot_fill_the_journal() {
        let mut refusals = Refusals::default();
        let start = Instant::now();
        let mut lines = 0;
        for n in 0..20_000_u32 {
            // 20,000 connections in just under an hour: six windows.
            let now = start + Duration::from_millis(u64::from(n) * 179);
            if refusals.log_as(&unique(&format!(":3.{n}")), now) != LogAs::Debug {
                lines += 1;
            }
        }
        assert_eq!(lines, 6 * REFUSALS_AT_INFO);
    }

    #[test]
    fn the_object_implements_the_published_interface() {
        assert_eq!(DaemonInterface::name().as_str(), crate::INTERFACE);
    }

    #[test]
    fn the_object_reports_the_constants_it_was_given() {
        let daemon = DaemonInterface::for_tests("1.2.3-test");
        assert_eq!(daemon.version(), "1.2.3-test");
        assert_eq!(daemon.redirect_uri(), "http://localhost");
        assert_eq!(
            daemon.providers(),
            [("onedrive".to_owned(), "OneDrive".to_owned())]
        );
    }

    #[test]
    fn choices_are_read_by_their_names_only() {
        assert_eq!(choice::<Page>("account", "page").unwrap(), Page::Account);
        assert_eq!(
            choice::<WhenStoreUnreachable>("defer", "choice").unwrap(),
            WhenStoreUnreachable::Defer
        );
        assert!(choice::<Page>("Account", "page").is_err());
        assert!(choice::<Page>("", "page").is_err());
        assert!(choice::<Page>(&"a".repeat(100), "page").is_err());
    }

    #[test]
    fn folder_arguments_are_bounded() {
        assert_eq!(super::item_id("").unwrap(), None);
        assert_eq!(super::item_id("A!1").unwrap().as_deref(), Some("A!1"));
        assert!(super::item_id("A 1").is_err());
        assert!(super::page_limit(0).is_err());
        assert_eq!(super::page_limit(500).unwrap(), 500);
        assert!(super::page_limit(501).is_err());
        let path = |levels: usize, bytes: usize| vec!["a".repeat(bytes); levels];
        assert!(super::folder_path(Vec::new()).is_ok());
        assert!(super::folder_path(path(super::PATH_LEVELS_MAX, 1)).is_ok());
        assert!(super::folder_path(path(super::PATH_LEVELS_MAX + 1, 1)).is_err());
        assert!(super::folder_path(path(1, super::PATH_BYTES_MAX)).is_ok());
        assert!(super::folder_path(path(2, super::PATH_BYTES_MAX / 2 + 1)).is_err());
    }

    #[test]
    fn arguments_of_syncing_are_bounded() {
        assert!(super::given_token("0123456789abcdef0123456789abcdef").is_ok());
        assert!(super::given_token("").is_err());
        assert_eq!(super::issue_id("").unwrap(), None);
        assert!(super::issue_id(&"a".repeat(super::ISSUE_ID_MAX)).is_ok());
        assert!(super::issue_id(&"a".repeat(super::ISSUE_ID_MAX + 1)).is_err());
        assert_eq!(super::usable_token("t").as_deref(), Some("t"));
        for unusable in ["", "a\nb", "é", &"a".repeat(513)] {
            assert_eq!(super::usable_token(unusable), None);
        }
        assert!(super::relative_path("a/../b").is_err());
        assert!(super::excluded_folders(vec!["A!1".to_owned()]).is_ok());
        assert!(super::excluded_folders(vec!["a b".to_owned()]).is_err());
    }

    /// The standard interface of property reads and writes.
    const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

    /// The `name` attributes of the `<kind …>` elements of introspection XML.
    fn members<'a>(xml: &'a str, kind: &str) -> Vec<&'a str> {
        let opening = format!("<{kind} name=\"");
        xml.match_indices(&opening)
            .filter_map(|(start, _)| {
                let rest = &xml[start + opening.len()..];
                rest.find('"').map(|end| &rest[..end])
            })
            .collect()
    }

    /// Every method, with arguments of the right types.
    pub(crate) const METHODS: &[&str] = &[
        "ListAccounts",
        "AccountStatus",
        "AccountStorage",
        "AccountDetails",
        "AccountProblem",
        "CheckNow",
        "CheckSecretStore",
        "UnlockKeyring",
        "BeginSignIn",
        "CancelSignIn",
        "SignInAddress",
        "ReauthenticateAccount",
        "SetClientId",
        "RenameAccount",
        "SignOut",
        "CancelSignOut",
        "ReportView",
        "FolderTreeStatus",
        "FolderTreeSummary",
        "ListRemoteFolders",
        "FindRemoteFolder",
        "ListUnusableItems",
        "Selection",
        "SetSelection",
        "DismissTreeNotice",
        "ProposedSyncRoot",
        "CheckSyncRoot",
        "FinishSetup",
        "LocateSyncRoot",
        "UseSyncRoot",
        "DownloadAgain",
        "ContinueWithFolder",
        "PrepareAdoptDrive",
        "AdoptReplacedDrive",
        "SyncRootStatus",
        "SyncProgress",
        "Activity",
        "SyncIssues",
        "SyncIssueItems",
        "RetrySyncIssues",
        "DismissSyncIssues",
        "SafetyStops",
        "SafetyStopFiles",
        "ResolveSafetyStop",
        "Pause",
        "Resume",
        "OpenSyncRoot",
        "ShowInFolder",
    ];

    #[test]
    fn the_interface_has_exactly_the_members_whose_errors_are_tested() {
        // A new method, property or signal changes this list: it comes with its error cases in
        // `every_error_the_interface_returns_is_named_as_the_daemons_or_its_object_servers`
        // and in the bus tests (`tests/interface.rs`), and its own errors named under
        // `ERROR_PREFIX`.
        let mut xml = String::new();
        DaemonInterface::for_tests("1").introspect_to_writer(&mut xml, 0);
        let mut methods = members(&xml, "method");
        methods.sort_unstable();
        let mut expected = METHODS.to_vec();
        expected.sort_unstable();
        assert_eq!(methods, expected, "{xml}");
        let mut signals = members(&xml, "signal");
        signals.sort_unstable();
        assert_eq!(
            signals,
            [
                "AccountChanged",
                "AccountsChanged",
                "ActivityChanged",
                "FolderTreeChanged",
                "SignInProgress",
                "SignOutProgress",
                "SyncIssuesChanged",
                "SyncProgressChanged"
            ],
            "{xml}"
        );
        let mut properties = members(&xml, "property");
        properties.sort_unstable();
        assert_eq!(properties, ["Providers", "RedirectUri", "Version"], "{xml}");
    }

    /// The arguments each method is called with in the error test: the right types, so only
    /// the daemon's own checks can refuse them.
    async fn call(client: &zbus::Connection, method: &str) -> zbus::Result<zbus::message::Message> {
        let id = "0123456789abcdef0123456789abcdef";
        let send = async |body: &(dyn erased::Body + Sync)| body.send(client, method).await;
        match method {
            "ListAccounts" | "CheckSecretStore" | "UnlockKeyring" => send(&()).await,
            "AccountStatus"
            | "AccountStorage"
            | "AccountDetails"
            | "AccountProblem"
            | "CheckNow"
            | "CancelSignIn"
            | "SignInAddress"
            | "ReauthenticateAccount"
            | "CancelSignOut"
            | "FolderTreeStatus"
            | "FolderTreeSummary"
            | "Selection"
            | "DismissTreeNotice"
            | "ProposedSyncRoot"
            | "DownloadAgain"
            | "ContinueWithFolder"
            | "PrepareAdoptDrive"
            | "SyncRootStatus"
            | "SyncProgress"
            | "SyncIssues"
            | "SafetyStops"
            | "Pause"
            | "Resume" => send(&(id,)).await,
            "CheckSyncRoot" | "LocateSyncRoot" => send(&(id, "~/OneDrive")).await,
            "FinishSetup" => send(&(id, id, [].as_slice() as &[&str])).await,
            "UseSyncRoot" | "AdoptReplacedDrive" => send(&(id, id)).await,
            "Activity" => send(&(id, 0_u64, 10_u32)).await,
            "SyncIssueItems" => send(&(id, "in_use", "fix", "", 10_u32)).await,
            "RetrySyncIssues" | "DismissSyncIssues" => send(&(id, "in_use")).await,
            "SafetyStopFiles" => send(&(id, id, 0_u32, 10_u32, "name")).await,
            "ResolveSafetyStop" => send(&(id, id, "keep_here")).await,
            "OpenSyncRoot" => send(&(id, "")).await,
            "ShowInFolder" => send(&(id, "a/b", "")).await,
            "ListRemoteFolders" => send(&(id, "", "", "", 10_u32)).await,
            "FindRemoteFolder" => send(&(id, ["Documents"].as_slice())).await,
            "ListUnusableItems" => send(&(id, "", 10_u32)).await,
            "SetSelection" => send(&(id, ["A!1"].as_slice())).await,
            "BeginSignIn" => send(&("onedrive", "")).await,
            "SetClientId" => send(&(id, "")).await,
            "RenameAccount" => send(&(id, "Personal")).await,
            "SignOut" => send(&(id, "refuse")).await,
            "ReportView" => send(&(id, "account", true)).await,
            other => panic!("no arguments for {other}"),
        }
    }

    /// Message bodies of different types behind one reference.
    mod erased {
        use crate::{INTERFACE, OBJECT_PATH};
        use std::{future::Future, pin::Pin};

        pub(super) trait Body {
            fn send<'a>(
                &'a self,
                client: &'a zbus::Connection,
                method: &'a str,
            ) -> Pin<Box<dyn Future<Output = zbus::Result<zbus::message::Message>> + 'a>>;
        }

        impl<T> Body for T
        where
            T: serde::Serialize + zbus::zvariant::DynamicType + Sync,
        {
            fn send<'a>(
                &'a self,
                client: &'a zbus::Connection,
                method: &'a str,
            ) -> Pin<Box<dyn Future<Output = zbus::Result<zbus::message::Message>> + 'a>>
            {
                Box::pin(client.call_method(None::<()>, OBJECT_PATH, Some(INTERFACE), method, self))
            }
        }
    }

    #[tokio::test]
    async fn every_error_the_interface_returns_is_named_as_the_daemons_or_its_object_servers() {
        let (server_socket, client_socket) = std::os::unix::net::UnixStream::pair().unwrap();
        let server = Builder::unix_stream(server_socket)
            .p2p()
            .server(Guid::generate())
            .serve_at(OBJECT_PATH, DaemonInterface::for_tests("1"))
            .build();
        let client = Builder::unix_stream(client_socket).p2p().build();
        let (server, client) = tokio::join!(server, client);
        let (_server, client) = (server.unwrap(), client.unwrap());

        let mut calls: Vec<(String, zbus::Result<zbus::message::Message>)> = vec![
            (
                "an unknown property".to_owned(),
                client
                    .call_method(
                        None::<()>,
                        OBJECT_PATH,
                        Some(PROPERTIES),
                        "Get",
                        &(INTERFACE, "Nope"),
                    )
                    .await,
            ),
            (
                "setting the read-only version".to_owned(),
                client
                    .call_method(
                        None::<()>,
                        OBJECT_PATH,
                        Some(PROPERTIES),
                        "Set",
                        &(INTERFACE, "Version", Variant::from("2")),
                    )
                    .await,
            ),
            (
                "a property read with wrong arguments".to_owned(),
                client
                    .call_method(None::<()>, OBJECT_PATH, Some(PROPERTIES), "Get", &(7_u32,))
                    .await,
            ),
            (
                "an unknown method".to_owned(),
                client
                    .call_method(None::<()>, OBJECT_PATH, Some(INTERFACE), "Nope", &())
                    .await,
            ),
            (
                "an unknown interface".to_owned(),
                client
                    .call_method(
                        None::<()>,
                        OBJECT_PATH,
                        Some("org.example.Nope"),
                        "Ping",
                        &(),
                    )
                    .await,
            ),
            (
                "an unknown object".to_owned(),
                client
                    .call_method(None::<()>, "/nope", Some(INTERFACE), "Ping", &())
                    .await,
            ),
        ];
        // Every method from a peer the bus does not vouch for (no sender): refused under our
        // prefix. With arguments of the wrong type: the object server's own answer.
        for method in METHODS {
            calls.push((
                format!("{method} without a sender"),
                call(&client, method).await,
            ));
            calls.push((
                format!("{method} with wrong arguments"),
                client
                    .call_method(None::<()>, OBJECT_PATH, Some(INTERFACE), *method, &(7_u32,))
                    .await,
            ));
        }
        for (case, result) in calls {
            let Err(error) = result else {
                panic!("{case}: succeeded");
            };
            let name = error_name(&error).unwrap_or_else(|| panic!("{case}: {error:?}"));
            assert!(
                name.starts_with(ERROR_PREFIX) || SERVICE_ANSWERS.contains(&name.as_str()),
                "{case}: {name}"
            );
            if case.ends_with("without a sender") {
                assert_eq!(name, crate::NOT_ALLOWED, "{case}");
            }
        }
    }
}
