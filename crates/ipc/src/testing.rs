//! A programmable stand-in for the daemon's core, for the tests of the interface and of its
//! clients (the window, the CLI). Only with the `test-support` feature, which only
//! dev-dependencies enable.

use std::sync::{Arc, Mutex, MutexGuard};

use zbus::names::OwnedUniqueName;

use crate::{
    About, Backend, BoxFuture, CallerPolicy, DaemonError, DaemonInterface,
    types::{
        AccountDetails, AccountProblem, AccountStatus, AccountStorage, AccountSummary, FindResult,
        FolderTreeStatus, FolderTreeSummary, FoundFolder, Page, RemoteFolderPage, RenameResult,
        SecretStoreAvailability, SecretStoreState, Selection, UnusableItem, UnusableItemPage,
        WhenStoreUnreachable,
    },
};

/// One account the fake knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeAccount {
    /// What `ListAccounts` says of it.
    pub summary: AccountSummary,
    /// What `AccountStatus` answers.
    pub status: AccountStatus,
    /// What `AccountStorage` answers.
    pub storage: AccountStorage,
    /// What `AccountDetails` answers.
    pub details: AccountDetails,
}

/// What the fake answers, and the calls it received.
#[derive(Debug, Clone)]
pub struct FakeState {
    /// The accounts, in order.
    pub accounts: Vec<FakeAccount>,
    /// What `CheckSecretStore` answers.
    pub store: SecretStoreState,
    /// The id `BeginSignIn`, `ReauthenticateAccount`, `SetClientId` and `SignOut` return.
    pub operation_id: String,
    /// The address `SignInAddress` returns.
    pub address: String,
    /// Every call the core received, as `Member(arguments)`, the caller left out.
    pub calls: Vec<String>,
    /// The callers of the calls, in the same order.
    pub callers: Vec<Option<String>>,
    /// What `AccountProblem` answers, for every account.
    pub problem: AccountProblem,
    /// While set, the calls that start something for their caller (`BeginSignIn`,
    /// `ReauthenticateAccount`, `SetClientId`, `ReportView`) answer only once it is notified.
    pub hold: Option<Arc<tokio::sync::Notify>>,
    /// `ListAccounts` fails as a core that could not start does.
    pub not_started: bool,
    /// Every account's folder tree.
    pub tree: FakeTree,
}

/// The folder tree the fake answers from.
#[derive(Debug, Clone, Default)]
pub struct FakeTree {
    /// What `FolderTreeStatus` answers.
    pub status: FolderTreeStatus,
    /// What `FolderTreeSummary` answers.
    pub summary: FolderTreeSummary,
    /// The folders, the top level first, each with all of its subfolders in order;
    /// `ListRemoteFolders` cuts the pages. Empty: nothing was read yet (`TreeNotReady`).
    pub folders: Vec<RemoteFolderPage>,
    /// How many of the next `ListRemoteFolders` and `FindRemoteFolder` answer `Busy`.
    pub busy: u32,
    /// What `ListUnusableItems` gives pages of.
    pub unusable: Vec<UnusableItem>,
    /// The excluded folders.
    pub excluded: Vec<String>,
}

impl Default for FakeState {
    fn default() -> Self {
        Self {
            accounts: Vec::new(),
            store: SecretStoreState {
                state: SecretStoreAvailability::Available,
                reason: None,
            },
            operation_id: "00000000000000000000000000000001".to_owned(),
            address: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize?client_id=x"
                .to_owned(),
            calls: Vec::new(),
            callers: Vec::new(),
            problem: AccountProblem::default(),
            hold: None,
            not_started: false,
            tree: FakeTree::default(),
        }
    }
}

/// A [`Backend`] that answers from a [`FakeState`] and records every call.
#[derive(Debug, Default)]
pub struct FakeBackend {
    state: Mutex<FakeState>,
}

impl FakeBackend {
    /// A fake answering from `state`.
    #[must_use]
    pub fn new(state: FakeState) -> Self {
        Self {
            state: Mutex::new(state),
        }
    }

    /// The state, to read the calls or change the answers.
    ///
    /// # Panics
    ///
    /// When a test panicked while holding it.
    pub fn state(&self) -> MutexGuard<'_, FakeState> {
        #[expect(
            clippy::unwrap_used,
            reason = "test support: a poisoned lock fails the test"
        )]
        self.state.lock().unwrap()
    }

    /// `Busy`, as long as [`FakeTree::busy`] says so.
    fn busy(&self) -> Result<(), DaemonError> {
        let mut state = self.state();
        if state.tree.busy == 0 {
            return Ok(());
        }
        state.tree.busy -= 1;
        Err(DaemonError::Busy(
            "the folder tree is being written".to_owned(),
        ))
    }

    fn record(&self, caller: Option<&OwnedUniqueName>, call: String) {
        let mut state = self.state();
        state.calls.push(call);
        state.callers.push(caller.map(ToString::to_string));
    }

    fn account<T>(
        &self,
        account: &str,
        pick: impl FnOnce(&FakeAccount) -> T,
    ) -> Result<T, DaemonError> {
        self.state()
            .accounts
            .iter()
            .find(|known| known.summary.id == account)
            .map(pick)
            .ok_or_else(|| DaemonError::UnknownAccount("no account has this id".to_owned()))
    }
}

/// `value`, once `hold` was notified (at once without one).
fn held<'a, T: Send + 'a>(hold: Option<Arc<tokio::sync::Notify>>, value: T) -> BoxFuture<'a, T> {
    Box::pin(async move {
        if let Some(hold) = hold {
            hold.notified().await;
        }
        value
    })
}

fn ready<'a, T: Send + 'a>(value: T) -> BoxFuture<'a, T> {
    Box::pin(std::future::ready(value))
}

impl Backend for FakeBackend {
    fn list_accounts(&self) -> BoxFuture<'_, Result<Vec<AccountSummary>, DaemonError>> {
        self.record(None, "ListAccounts()".to_owned());
        let state = self.state();
        let answer = if state.not_started {
            Err(DaemonError::Failed(
                "the daemon could not start; its log says why".to_owned(),
            ))
        } else {
            Ok(state
                .accounts
                .iter()
                .map(|account| account.summary.clone())
                .collect())
        };
        drop(state);
        ready(answer)
    }

    fn caller_left(&self, caller: &OwnedUniqueName) {
        self.record(Some(caller), "CallerLeft()".to_owned());
    }

    fn account_status(&self, account: String) -> BoxFuture<'_, Result<AccountStatus, DaemonError>> {
        self.record(None, format!("AccountStatus({account})"));
        ready(self.account(&account, |known| known.status.clone()))
    }

    fn account_storage(
        &self,
        account: String,
    ) -> BoxFuture<'_, Result<AccountStorage, DaemonError>> {
        self.record(None, format!("AccountStorage({account})"));
        ready(self.account(&account, |known| known.storage.clone()))
    }

    fn account_details(
        &self,
        account: String,
    ) -> BoxFuture<'_, Result<AccountDetails, DaemonError>> {
        self.record(None, format!("AccountDetails({account})"));
        ready(self.account(&account, |known| known.details.clone()))
    }

    fn account_problem(
        &self,
        account: String,
    ) -> BoxFuture<'_, Result<AccountProblem, DaemonError>> {
        self.record(None, format!("AccountProblem({account})"));
        let problem = self.state().problem.clone();
        ready(self.account(&account, |_| problem))
    }

    fn check_now(&self, account: String) -> BoxFuture<'_, Result<(), DaemonError>> {
        self.record(None, format!("CheckNow({account})"));
        ready(self.account(&account, |_| ()))
    }

    fn check_secret_store(&self) -> BoxFuture<'_, SecretStoreState> {
        self.record(None, "CheckSecretStore()".to_owned());
        ready(self.state().store.clone())
    }

    fn unlock_keyring(&self) -> BoxFuture<'_, ()> {
        self.record(None, "UnlockKeyring()".to_owned());
        ready(())
    }

    fn begin_sign_in(
        &self,
        caller: OwnedUniqueName,
        provider: String,
        client_id: Option<String>,
    ) -> BoxFuture<'_, Result<String, DaemonError>> {
        self.record(
            Some(&caller),
            format!("BeginSignIn({provider}, {})", client_id.unwrap_or_default()),
        );
        let hold = self.state().hold.clone();
        held(hold, Ok(self.state().operation_id.clone()))
    }

    fn cancel_sign_in(
        &self,
        caller: OwnedUniqueName,
        id: String,
    ) -> BoxFuture<'_, Result<(), DaemonError>> {
        self.record(Some(&caller), format!("CancelSignIn({id})"));
        ready(Ok(()))
    }

    fn sign_in_address(
        &self,
        caller: OwnedUniqueName,
        id: String,
    ) -> BoxFuture<'_, Result<String, DaemonError>> {
        self.record(Some(&caller), format!("SignInAddress({id})"));
        ready(Ok(self.state().address.clone()))
    }

    fn reauthenticate_account(
        &self,
        caller: OwnedUniqueName,
        account: String,
    ) -> BoxFuture<'_, Result<String, DaemonError>> {
        self.record(Some(&caller), format!("ReauthenticateAccount({account})"));
        let id = self.state().operation_id.clone();
        let hold = self.state().hold.clone();
        held(hold, self.account(&account, |_| id))
    }

    fn set_client_id(
        &self,
        caller: OwnedUniqueName,
        account: String,
        client_id: Option<String>,
    ) -> BoxFuture<'_, Result<String, DaemonError>> {
        self.record(
            Some(&caller),
            format!("SetClientId({account}, {})", client_id.unwrap_or_default()),
        );
        let id = self.state().operation_id.clone();
        let hold = self.state().hold.clone();
        held(hold, self.account(&account, |_| id))
    }

    fn rename_account(
        &self,
        account: String,
        name: String,
    ) -> BoxFuture<'_, Result<RenameResult, DaemonError>> {
        self.record(None, format!("RenameAccount({account}, {name})"));
        let mut state = self.state();
        let result = match state
            .accounts
            .iter_mut()
            .find(|known| known.summary.id == account)
        {
            Some(known) => {
                known.summary.name = name;
                Ok(RenameResult::Ok)
            }
            None => Err(DaemonError::UnknownAccount(
                "no account has this id".to_owned(),
            )),
        };
        ready(result)
    }

    fn sign_out(
        &self,
        caller: OwnedUniqueName,
        account: String,
        when_store_unreachable: WhenStoreUnreachable,
    ) -> BoxFuture<'_, Result<String, DaemonError>> {
        self.record(
            Some(&caller),
            format!("SignOut({account}, {when_store_unreachable:?})"),
        );
        let id = self.state().operation_id.clone();
        ready(self.account(&account, |_| id))
    }

    fn cancel_sign_out(
        &self,
        caller: OwnedUniqueName,
        id: String,
    ) -> BoxFuture<'_, Result<(), DaemonError>> {
        self.record(Some(&caller), format!("CancelSignOut({id})"));
        ready(Ok(()))
    }

    fn report_view(
        &self,
        caller: OwnedUniqueName,
        account: Option<String>,
        page: Page,
        focused: bool,
    ) -> BoxFuture<'_, Result<(), DaemonError>> {
        self.record(
            Some(&caller),
            format!(
                "ReportView({}, {page:?}, {focused})",
                account.unwrap_or_default()
            ),
        );
        let hold = self.state().hold.clone();
        held(hold, Ok(()))
    }

    fn folder_tree_status(
        &self,
        account: String,
    ) -> BoxFuture<'_, Result<FolderTreeStatus, DaemonError>> {
        self.record(None, format!("FolderTreeStatus({account})"));
        let status = self.state().tree.status.clone();
        ready(self.account(&account, |_| status))
    }

    fn folder_tree_summary(
        &self,
        account: String,
    ) -> BoxFuture<'_, Result<FolderTreeSummary, DaemonError>> {
        self.record(None, format!("FolderTreeSummary({account})"));
        let summary = self.state().tree.summary.clone();
        ready(self.account(&account, |_| summary))
    }

    fn list_remote_folders(
        &self,
        account: String,
        folder: Option<String>,
        after: Option<(String, String)>,
        limit: u32,
    ) -> BoxFuture<'_, Result<RemoteFolderPage, DaemonError>> {
        self.record(
            None,
            format!(
                "ListRemoteFolders({account}, {}, {}, {limit})",
                folder.as_deref().unwrap_or_default(),
                after.as_ref().map_or("", |(_, id)| id)
            ),
        );
        let busy = self.busy();
        let folders = self.state().tree.folders.clone();
        let page = self.account(&account, |_| ()).and_then(|()| {
            busy?;
            if folders.is_empty() {
                return Err(DaemonError::TreeNotReady("nothing was read yet".to_owned()));
            }
            let mut page = match &folder {
                None => folders.first(),
                Some(id) => folders.iter().find(|known| known.id == *id),
            }
            .cloned()
            .ok_or_else(|| DaemonError::UnknownFolder("no folder has this id".to_owned()))?;
            if let Some(after) = &after {
                page.subfolders
                    .retain(|known| (&known.name, &known.id) > (&after.0, &after.1));
            }
            let limit = usize::try_from(limit).unwrap_or(usize::MAX);
            page.more = page.subfolders.len() > limit;
            page.subfolders.truncate(limit);
            Ok(page)
        });
        ready(page)
    }

    fn find_remote_folder(
        &self,
        account: String,
        path: Vec<String>,
    ) -> BoxFuture<'_, Result<FoundFolder, DaemonError>> {
        self.record(
            None,
            format!("FindRemoteFolder({account}, {})", path.join("/")),
        );
        let busy = self.busy();
        let folders = self.state().tree.folders.clone();
        let found = self.account(&account, |_| ()).and_then(|()| {
            busy?;
            if folders.is_empty() {
                return Err(DaemonError::TreeNotReady("nothing was read yet".to_owned()));
            }
            let id = folders
                .iter()
                .find(|known| known.path == path)
                .map(|known| known.id.clone());
            Ok(FoundFolder {
                result: if id.is_some() {
                    FindResult::Found
                } else {
                    FindResult::NotFound
                },
                id,
            })
        });
        ready(found)
    }

    fn list_unusable_items(
        &self,
        account: String,
        after: Option<String>,
        limit: u32,
    ) -> BoxFuture<'_, Result<UnusableItemPage, DaemonError>> {
        self.record(
            None,
            format!(
                "ListUnusableItems({account}, {}, {limit})",
                after.as_deref().unwrap_or_default()
            ),
        );
        let mut items = self.state().tree.unusable.clone();
        items.retain(|item| after.as_ref().is_none_or(|after| item.id > *after));
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let more = items.len() > limit;
        items.truncate(limit);
        ready(self.account(&account, |_| UnusableItemPage { items, more }))
    }

    fn selection(&self, account: String) -> BoxFuture<'_, Result<Selection, DaemonError>> {
        self.record(None, format!("Selection({account})"));
        let excluded = self.state().tree.excluded.clone();
        ready(self.account(&account, |_| Selection { excluded }))
    }

    fn set_selection(
        &self,
        account: String,
        excluded: Vec<String>,
    ) -> BoxFuture<'_, Result<(), DaemonError>> {
        self.record(
            None,
            format!("SetSelection({account}, {})", excluded.join(" ")),
        );
        let known = self.account(&account, |_| ());
        if known.is_ok() {
            self.state().tree.excluded = excluded;
        }
        ready(known)
    }

    fn dismiss_tree_notice(&self, account: String) -> BoxFuture<'_, Result<(), DaemonError>> {
        self.record(None, format!("DismissTreeNotice({account})"));
        let known = self.account(&account, |_| ());
        if known.is_ok() {
            let mut state = self.state();
            state.tree.status.notice = None;
            state.tree.status.notice_at = None;
        }
        ready(known)
    }
}

impl DaemonInterface {
    /// An object answering from a fresh [`FakeBackend`], taking this test program for our own:
    /// for tests that need a daemon on the bus and not its accounts.
    ///
    /// # Panics
    ///
    /// When `/proc/self/exe` cannot be read.
    #[must_use]
    pub fn for_tests(version: &str) -> Self {
        Self::with_fake(version, Arc::new(FakeBackend::default()))
    }

    /// An object answering from `fake`, taking this test program for our own.
    ///
    /// # Panics
    ///
    /// When `/proc/self/exe` cannot be read.
    #[must_use]
    pub fn with_fake(version: &str, fake: Arc<FakeBackend>) -> Self {
        #[expect(clippy::expect_used, reason = "test support: a failure fails the test")]
        let this_program =
            std::fs::read_link("/proc/self/exe").expect("cannot read /proc/self/exe");
        Self::new(
            About {
                version: version.to_owned(),
                redirect_uri: "http://localhost".to_owned(),
            },
            fake,
            CallerPolicy::trusting([this_program]),
        )
    }
}
