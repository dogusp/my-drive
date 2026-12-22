//! The account screens as a state machine: which page and dialog show, what they say, and what
//! the daemon is asked, for each thing that happens.
//!
//! It does no I/O: [`super::Link`] carries out the [`Effect`]s it returns and feeds back their
//! results as [`Input`]s. That keeps the rules of DESIGN §15 testable without a bus:
//!
//! - **Answers are matched to their questions.** Every call has a number; an answer whose number
//!   is not awaited (it came late, or from before the daemon changed) changes nothing. A sign-in
//!   or sign-out id that arrives after the user cancelled is cancelled at the daemon.
//! - **Progress in any order.** A step can arrive before the answer that names its sign-in: it
//!   waits for the id. Once a sign-in ended nothing after it counts.
//! - **No account is added in silence.** The daemon sends the steps of a sign-in only to the
//!   connection that started it, so every one is of this window. One the user gave up, or the
//!   window lost sight of, is cancelled at the daemon and followed to its end: if it succeeds all
//!   the same, its account is shown and named, once the list has it and a page can say it.
//! - **One read of a kind at a time.** While one is under way another is not sent; a change
//!   heard of meanwhile makes it run once more, so the last answer is never an old one.
//! - **An empty list is never guessed.** The welcome page shows only when the daemon said there
//!   are no accounts; a list that could not be read has its own page.
//!
//! Text from the daemon is made safe for display by [`super::words`] and `crate::text`; ids are
//! kept only when they have the shape of one.

use std::{
    collections::{HashMap, VecDeque},
    mem,
};

use my_drive_desktop::SignInAddress;
use my_drive_ipc::{
    DaemonError,
    types::{
        AccountDetails, AccountProblem, AccountState, AccountStatus, AccountStorage,
        AccountSummary, Page as ReportedPage, RenameResult, SignInError, SignInStep, SignOutResult,
        SignOutStep, StatusReason, WhenStoreUnreachable, check_name, codes, is_id,
    },
};

use super::{
    format::Clock,
    view::{
        Action, Button, DialogKind, DialogView, Once, Row, Screen, SignInStage, SignInView, Toast,
        UnavailableView, View,
    },
    words::{self, Purpose},
};
use crate::text::{details_from_outside, from_outside, is_valid_version, isolated};

/// The most steps kept for a sign-in or sign-out whose id has not arrived yet; a real one sends
/// a handful.
const EARLY_LIMIT: usize = 32;

/// How many ended sign-ins are remembered, so that nothing after an end counts.
const ENDED_LIMIT: usize = 32;

/// A call to the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Call {
    /// `ListAccounts`.
    Accounts,
    /// The `RedirectUri` property.
    RedirectUri,
    /// `AccountStatus`.
    Status(String),
    /// `AccountProblem`.
    Problem(String),
    /// `AccountStorage`.
    Storage(String),
    /// `AccountDetails`.
    Details(String),
    /// `CheckNow`.
    CheckNow(String),
    /// `UnlockKeyring`.
    Unlock,
    /// `BeginSignIn`, with the user's own client ID if any.
    BeginSignIn(Option<String>),
    /// `ReauthenticateAccount`.
    SignInAgain(String),
    /// `SetClientId`; `None` for the built-in one.
    SetClientId(String, Option<String>),
    /// `CancelSignIn`.
    CancelSignIn(String),
    /// `SignInAddress`, to copy it.
    CopyAddress(String),
    /// `SignInAddress`, to open it again.
    OpenAddress(String),
    /// `RenameAccount`.
    Rename(String, String),
    /// `SignOut`; `true` to remove the account even when the password store cannot be reached.
    SignOut(String, bool),
    /// `CancelSignOut`.
    CancelSignOut(String),
    /// `ReportView`.
    Report(Shown),
}

impl Call {
    /// `SignOut`'s choice when the password store cannot be reached.
    #[must_use]
    pub const fn when_unreachable(defer: bool) -> WhenStoreUnreachable {
        if defer {
            WhenStoreUnreachable::Defer
        } else {
            WhenStoreUnreachable::Refuse
        }
    }
}

/// What `ReportView` says the window shows.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Shown {
    /// The account on its page.
    pub account: Option<String>,
    /// The page.
    pub page: ReportedPage,
    /// The window is the active one.
    pub focused: bool,
}

/// What a call answered.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// Nothing to say.
    Done,
    /// The accounts.
    Accounts(Vec<AccountSummary>),
    /// The redirect address of a user's own client ID.
    RedirectUri(String),
    /// An account's status.
    Status(AccountStatus),
    /// What stands behind it.
    Problem(AccountProblem),
    /// An account's storage.
    Storage(AccountStorage),
    /// An account's details.
    Details(AccountDetails),
    /// The id of the sign-in or sign-out that started.
    Started(String),
    /// A sign-in's address, checked to be Microsoft's sign-in page. Its `Debug` does not show it.
    Address(SignInAddress),
    /// How a rename went.
    Renamed(RenameResult),
}

/// Why a call has no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// The daemon said no, and why.
    Refused(DaemonError),
    /// The daemon does not know the call, or answered something this version cannot read: it is
    /// of another version.
    Unsupported,
    /// No answer: the daemon or the bus is gone or silent. The connection pages say so
    /// ([`super::Link`] reports it); nothing here does.
    Lost,
}

/// A fixed address of the project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectPage {
    /// The source code.
    Source,
    /// Where problems are reported.
    Issues,
}

impl ProjectPage {
    /// The address.
    #[must_use]
    pub const fn address(self) -> &'static str {
        match self {
            Self::Source => "https://github.com/dogusp/my-drive",
            Self::Issues => "https://github.com/dogusp/my-drive/issues",
        }
    }
}

/// Something that happened.
#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// The daemon answers, its owner checked, and its signals are being listened to. Carries its
    /// version.
    Connected(String),
    /// The daemon is gone, or changed: nothing asked of it before counts any more.
    Disconnected,
    /// The answer to the [`Effect::Call`] with the same number.
    Answered(u64, Result<Reply, CallError>),
    /// `AccountsChanged`.
    AccountsChanged,
    /// `AccountChanged`.
    AccountChanged(String),
    /// `SignInProgress`.
    SignIn(String, SignInStep),
    /// `SignOutProgress`.
    SignOut(String, SignOutStep),
    /// Opening the page of the sign-in with this id again ended: a browser opened, or none did.
    AddressOpened(String, bool),
    /// Opening a page of the project failed.
    PageNotOpened(ProjectPage),
    /// A button or a key.
    Act(Action),
    /// The account with this id was chosen in the sidebar.
    Show(String),
    /// A tab of Settings.
    Tab(usize),
    /// The text in the Sign in page's client ID field.
    TypeClientId(String),
    /// **Save and sign in**, with the text in the field.
    SaveClientId(String),
    /// **Change…** in Settings, for the account with this id.
    ChangeClientId(String),
    /// **Sign out** in Settings, for the account with this id.
    AskSignOut(String),
    /// **Try again** in Settings' Storage row, for the account with this id.
    CheckAccount(String),
    /// The text in the Name field of the account with this id changed; it is saved with
    /// [`Input::Rename`], or when the field leaves the screen.
    TypeName(String, String),
    /// The name typed for the account with this id is to be saved.
    Rename(String, String),
    /// The window closes: what was typed is saved.
    Closing,
    /// The card of the account with this id came into view in Settings.
    CardShown(String),
    /// The window became the active one, or no longer is.
    Focused(bool),
    /// The toast with this number was on screen for its time.
    ToastShown(u32),
}

/// What the machine asks [`super::Link`] to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Call the daemon; answer with [`Input::Answered`] and the same number.
    Call(u64, Call),
    /// Put this text on the clipboard.
    Copy(String),
    /// Put the sign-in address on the clipboard, marked as a secret.
    CopyAddress(SignInAddress),
    /// Open the page of the sign-in with this id in the browser; answer with
    /// [`Input::AddressOpened`] and the same id.
    OpenAddress(String, SignInAddress),
    /// Open a page of the project; answer with [`Input::PageNotOpened`] when it fails.
    OpenPage(ProjectPage),
    /// Ask for the desktop's attention.
    Alert,
    /// Remember the account shown last.
    Remember(Option<String>),
}

/// What is known of an account.
#[derive(Debug, Clone)]
struct Account {
    summary: AccountSummary,
    status: Option<AccountStatus>,
    /// A status that waits for its `AccountProblem`, so the header changes once.
    next_status: Option<AccountStatus>,
    problem: AccountProblem,
    details: Option<AccountDetails>,
    /// `AccountDetails` has answered, even if it could not say.
    details_read: bool,
    storage: Option<AccountStorage>,
    /// It has been shown, so all of it is kept up to date.
    loaded: bool,
    name_error: &'static str,
    /// The text in its Name field, while it is not saved.
    typed_name: Option<String>,
    /// The name sent last, until a list read after it says what the name is.
    sent_name: Option<String>,
    /// The name to send after the one under way, or once the daemon answers again.
    next_name: Option<String>,
}

impl Account {
    fn new(summary: AccountSummary) -> Self {
        Self {
            summary,
            status: None,
            next_status: None,
            problem: AccountProblem::default(),
            details: None,
            details_read: false,
            storage: None,
            loaded: false,
            name_error: "",
            typed_name: None,
            sent_name: None,
            next_name: None,
        }
    }

    fn id(&self) -> &str {
        &self.summary.id
    }

    /// What it is called once everything sent and still to be sent is done.
    fn given_name(&self) -> &str {
        self.next_name
            .as_ref()
            .or(self.sent_name.as_ref())
            .unwrap_or(&self.summary.name)
    }
}

/// Whether a state comes from an error, so `AccountProblem` has something to say of it.
fn has_problem(state: AccountState) -> bool {
    matches!(
        state,
        AccountState::SignedOut
            | AccountState::SecretStoreMissing
            | AccountState::NoDefaultKeyring
            | AccountState::DriveReplaced
    )
}

/// The list of accounts, as far as it is known.
#[derive(Debug, Clone, PartialEq, Eq)]
enum List {
    /// Not read since the daemon answered.
    Loading,
    /// It could not be read; the daemon's message, and whether **Try again** runs.
    Unavailable { message: String, retrying: bool },
    /// Read.
    Known,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    /// The selected account's page, or the welcome page without accounts.
    Account,
    /// The add-account flow; `from_settings` is where it goes back to.
    AddAccount {
        from_settings: bool,
    },
    Settings,
}

/// What a sign-in is for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Purposes {
    /// Adding an account, on the Sign in page.
    Add,
    /// Signing in again, in the Sign in dialog; `built_in` also goes back to my-drive's own
    /// client ID.
    Again { account: String, built_in: bool },
    /// Signing in with another client ID, in the client ID dialog.
    Client {
        account: String,
        client_id: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Stage {
    /// Nothing runs.
    Ready,
    /// The daemon was asked, or checks the password store. After an error, that error stays on
    /// screen meanwhile.
    Starting(Option<Box<SignInError>>),
    /// In the browser, on this host; or no browser could be opened.
    Waiting { host: String, no_browser: bool },
    /// The password store shows its own window: to unlock, or to create a keyring.
    Keyring { creating: bool },
    /// Signed in; the list that holds the new account is on its way.
    Finishing(String),
    /// It failed.
    Failed(Box<SignInError>),
}

/// The one sign-in the window can run at a time.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Attempt {
    purpose: Purposes,
    stage: Stage,
    /// The call that starts it, until it answers.
    begin: Option<u64>,
    /// The daemon's id for it.
    id: Option<String>,
    /// Steps that came before the id.
    early: Vec<(String, SignInStep)>,
    /// The client ID it was started with, as far as the window knows it.
    client_id: Option<String>,
}

impl Attempt {
    fn new(purpose: Purposes) -> Self {
        Self {
            purpose,
            stage: Stage::Ready,
            begin: None,
            id: None,
            early: Vec::new(),
            client_id: None,
        }
    }

    /// Whether the daemon works on it.
    fn runs(&self) -> bool {
        matches!(
            self.stage,
            Stage::Starting(_) | Stage::Waiting { .. } | Stage::Keyring { .. }
        )
    }

    fn account(&self) -> Option<&str> {
        match &self.purpose {
            Purposes::Add => None,
            Purposes::Again { account, .. } | Purposes::Client { account, .. } => Some(account),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OutStage {
    Confirm,
    /// The daemon was asked.
    Running,
    /// The password store shows its own window; `cancelling` once the user gave up waiting.
    Unlock {
        cancelling: bool,
    },
    /// The sign-in could not be deleted.
    Undeletable {
        result: SignOutResult,
        reason: Option<StatusReason>,
    },
    /// Something failed; `known` when the daemon said what.
    Failed {
        details: String,
        known: bool,
    },
    /// It ended in a way this version does not know: the list says whether the account is gone.
    Checking,
    /// It is being signed out elsewhere.
    Busy {
        details: String,
    },
}

/// The sign-out dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SigningOut {
    account: String,
    /// Its name, still needed when the account has left the list.
    name: String,
    /// Its row, for the card that takes the focus afterwards.
    row: usize,
    /// **Remove anyway** was chosen.
    defer: bool,
    stage: OutStage,
    begin: Option<u64>,
    id: Option<String>,
    early: Vec<(String, SignOutStep)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Dialog {
    /// The attempt is the machine's `attempt`.
    SignIn {
        account: String,
    },
    /// The attempt is the machine's `attempt`.
    ClientId {
        account: String,
    },
    ClientIdHelp,
    SignOut(SigningOut),
    Shortcuts,
    Refused,
}

/// The state machine. Feed it every [`Input`], carry out the [`Effect`]s, draw its
/// [`Machine::view`].
#[derive(Debug, Clone)]
pub struct Machine {
    online: bool,
    next_request: u64,
    /// The calls whose answers are awaited.
    calls: HashMap<u64, Call>,
    /// The reads under way, and whether to read once more after them.
    reads: HashMap<Call, bool>,
    list: List,
    accounts: Vec<Account>,
    /// The first page after connecting can be drawn whole.
    settled: bool,
    current: Option<String>,
    page: Page,
    tab: usize,
    /// The text in the Sign in page's client ID field.
    typed: String,
    attempt: Option<Attempt>,
    /// The sign-ins of this window that nothing on screen follows any more and that have not
    /// ended yet.
    abandoned: Vec<String>,
    /// The sign-ins that ended last.
    ended: VecDeque<String>,
    /// The accounts sign-ins of this window ended with, still to be shown and named.
    arrived: Vec<String>,
    dialog: Option<Dialog>,
    redirect_uri: String,
    /// The daemon's version when it is not the window's.
    service: Option<String>,
    focused: bool,
    reported: Option<Shown>,
    remembered: Option<String>,
    /// What is still to be said, each with its number; the first one shows.
    toasts: VecDeque<(u32, String)>,
    /// The number given last.
    toast_serial: u32,
    focus_card: Once<usize>,
    effects: Vec<Effect>,
}

impl Machine {
    /// A machine that knows nothing yet; `remembered` is the account shown last time.
    #[must_use]
    pub fn new(remembered: Option<String>) -> Self {
        Self {
            online: false,
            next_request: 0,
            calls: HashMap::new(),
            reads: HashMap::new(),
            list: List::Loading,
            accounts: Vec::new(),
            settled: false,
            current: remembered.clone(),
            page: Page::Account,
            tab: 0,
            typed: String::new(),
            attempt: None,
            abandoned: Vec::new(),
            ended: VecDeque::new(),
            arrived: Vec::new(),
            dialog: None,
            redirect_uri: String::new(),
            service: None,
            focused: false,
            reported: None,
            remembered,
            toasts: VecDeque::new(),
            toast_serial: 0,
            focus_card: Once::default(),
            effects: Vec::new(),
        }
    }

    /// Takes in what happened and returns what to do next.
    pub fn handle(&mut self, input: Input) -> Vec<Effect> {
        match input {
            Input::Connected(version) => self.connected(version),
            Input::Disconnected => self.disconnected(),
            Input::Answered(request, result) => self.answered(request, result),
            Input::AccountsChanged => self.read(Call::Accounts),
            Input::AccountChanged(id) => self.account_changed(&id),
            Input::SignIn(id, step) => self.sign_in_step(id, step),
            Input::SignOut(id, step) => self.sign_out_step(id, step),
            Input::AddressOpened(id, opened) => self.address_opened(&id, opened),
            Input::PageNotOpened(page) => self.toast(format!(
                "my-drive couldn't open a browser. The address is {}",
                page.address()
            )),
            Input::Act(action) => self.act(action),
            Input::Show(id) => self.show_account(&id),
            Input::Tab(tab) => self.tab = tab.min(1),
            Input::TypeClientId(text) => self.typed = text,
            Input::SaveClientId(text) => self.save_client_id(&text),
            Input::ChangeClientId(id) => self.change_client_id(&id),
            Input::AskSignOut(id) => self.ask_sign_out(&id),
            Input::CheckAccount(id) => self.check(&id),
            Input::TypeName(id, text) => self.type_name(&id, text),
            Input::Rename(id, text) => self.rename(&id, &text),
            Input::Closing => {
                self.save_names();
                self.send_waiting_names();
            }
            Input::CardShown(id) => self.load(&id),
            Input::Focused(focused) => self.focused = focused,
            Input::ToastShown(serial) => {
                if self
                    .toasts
                    .front()
                    .is_some_and(|(shown, _)| *shown == serial)
                {
                    self.toasts.pop_front();
                }
            }
        }
        self.settle();
        mem::take(&mut self.effects)
    }

    /// Whether the view changes as time passes ("Last updated 2 minutes ago").
    #[must_use]
    pub fn follows_time(&self) -> bool {
        self.list == List::Known
            && self.accounts.iter().any(|account| {
                account
                    .storage
                    .as_ref()
                    .is_some_and(|storage| storage.last_error.is_some())
            })
    }

    // ---- Calls ----------------------------------------------------------------------------

    fn call(&mut self, call: Call) -> Option<u64> {
        if !self.online {
            return None;
        }
        let request = self.next_request;
        self.next_request = self.next_request.wrapping_add(1);
        self.calls.insert(request, call.clone());
        self.effects.push(Effect::Call(request, call));
        Some(request)
    }

    /// Reads something, or, while it is being read, once more afterwards.
    fn read(&mut self, call: Call) {
        if let Some(again) = self.reads.get_mut(&call) {
            *again = true;
        } else if self.call(call.clone()).is_some() {
            self.reads.insert(call, false);
        }
    }

    fn calling(&self, call: &Call) -> bool {
        self.calls.values().any(|running| running == call)
    }

    fn answered(&mut self, request: u64, result: Result<Reply, CallError>) {
        let Some(call) = self.calls.remove(&request) else {
            return;
        };
        if self.reads.remove(&call) == Some(true) {
            // What it read may already be old; the answer after it counts as well.
            self.read(call.clone());
        }
        match (call, result) {
            (Call::Accounts, Ok(Reply::Accounts(accounts))) => self.accounts_read(accounts),
            (Call::Accounts, Err(error)) => self.accounts_failed(error),
            (Call::RedirectUri, Ok(Reply::RedirectUri(address))) => {
                self.redirect_uri = from_outside(&address);
            }
            (Call::Status(id), result) => self.status_read(&id, result),
            (Call::Problem(id), result) => {
                let problem = match result {
                    Ok(Reply::Problem(problem)) => problem,
                    // An older daemon without the call, or one that does not take us for its
                    // own: no Show details (DESIGN §5.2).
                    _ => AccountProblem::default(),
                };
                if let Some(account) = self.account_mut(&id) {
                    if let Some(status) = account.next_status.take() {
                        account.status = Some(status);
                    }
                    account.problem = problem;
                }
            }
            (Call::Storage(id), Ok(Reply::Storage(storage))) => {
                if let Some(account) = self.account_mut(&id) {
                    account.storage = Some(storage);
                }
            }
            (Call::Details(id), result) => {
                if let Some(account) = self.account_mut(&id) {
                    account.details_read = true;
                    if let Ok(Reply::Details(details)) = result {
                        account.details = Some(details);
                    }
                }
            }
            (Call::BeginSignIn(_) | Call::SignInAgain(_) | Call::SetClientId(..), result) => {
                self.sign_in_started(request, result);
            }
            (Call::CopyAddress(id), Ok(Reply::Address(address))) if self.waits_for(&id) => {
                self.effects.push(Effect::CopyAddress(address));
                self.toast("Address copied".to_owned());
            }
            (Call::OpenAddress(id), Ok(Reply::Address(address))) if self.waits_for(&id) => {
                self.effects.push(Effect::OpenAddress(id, address));
            }
            (Call::CopyAddress(id) | Call::OpenAddress(id), Err(_)) if self.waits_for(&id) => {
                self.toast("my-drive couldn't get the sign-in address".to_owned());
            }
            (Call::Rename(id, name), result) => self.renamed(&id, name, &result),
            (Call::CancelSignIn(id), Err(CallError::Refused(DaemonError::UnknownSignIn(_)))) => {
                // It has ended, or was the sign-in of a daemon before this one. Its end, if it
                // is still on the way, counts.
                self.abandoned.retain(|abandoned| *abandoned != id);
            }
            (Call::SignOut(..), result) => self.sign_out_started(request, result),
            // The daemon says how these went with its signals; a call that failed because the
            // sign-in or account ended meanwhile has nothing left to do.
            _ => {}
        }
    }

    // ---- The connection -------------------------------------------------------------------

    fn connected(&mut self, version: String) {
        self.disconnected();
        self.online = true;
        self.service = (version != crate::VERSION && is_valid_version(&version)).then_some(version);
        self.read(Call::Accounts);
        self.read(Call::RedirectUri);
        // Those the daemon still runs hold a place at it, and their pages are open.
        for id in self.abandoned.clone() {
            self.call(Call::CancelSignIn(id));
        }
    }

    /// The daemon is gone, or did not answer: nothing of its sign-ins and sign-outs stays on
    /// screen. The page and the account shown stay for when it answers again (DESIGN §15.2), as do
    /// what is still to be said and the names it was not sent. A
    /// sign-in may still run there, if only one call was not answered: it is abandoned.
    fn disconnected(&mut self) {
        self.online = false;
        self.stop_attempt();
        self.calls.clear();
        self.reads.clear();
        self.list = List::Loading;
        self.settled = false;
        self.reported = None;
        for account in &mut self.accounts {
            // Its field leaves the screen; the text in it was typed last.
            let typed = account
                .typed_name
                .take()
                .filter(|text| check_name(text).is_ok());
            *account = Account {
                next_name: typed.or_else(|| account.next_name.take()),
                ..Account::new(account.summary.clone())
            };
        }
        self.attempt =
            matches!(self.page, Page::AddAccount { .. }).then(|| Attempt::new(Purposes::Add));
        if !matches!(self.dialog, Some(Dialog::Shortcuts | Dialog::ClientIdHelp)) {
            self.dialog = None;
        }
    }

    // ---- The accounts ---------------------------------------------------------------------

    fn account(&self, id: &str) -> Option<&Account> {
        self.accounts.iter().find(|account| account.id() == id)
    }

    fn account_mut(&mut self, id: &str) -> Option<&mut Account> {
        self.accounts.iter_mut().find(|account| account.id() == id)
    }

    fn row(&self, id: &str) -> Option<usize> {
        self.accounts.iter().position(|account| account.id() == id)
    }

    /// The name inside a sentence.
    fn name(&self, id: &str) -> String {
        self.account(id)
            .map(|account| isolated(&account.summary.name))
            .unwrap_or_default()
    }

    fn accounts_read(&mut self, read: Vec<AccountSummary>) {
        // Another read follows when something happened since this one was asked for.
        let last = !self.reads.contains_key(&Call::Accounts);
        let mut old = mem::take(&mut self.accounts);
        let order: Vec<String> = old.iter().map(|account| account.id().to_owned()).collect();
        for summary in read {
            // An id is remembered in a file and sent back to the daemon: only the real shape.
            if !is_id(&summary.id) || self.account(&summary.id).is_some() {
                continue;
            }
            let account = match old.iter().position(|known| known.id() == summary.id) {
                Some(index) => {
                    let mut known = old.swap_remove(index);
                    if known.loaded && known.summary.state != summary.state {
                        self.read(Call::Status(summary.id.clone()));
                    }
                    known.summary = summary;
                    if last && !self.renaming(known.id()) {
                        known.sent_name = None;
                    }
                    known
                }
                None => Account::new(summary),
            };
            self.accounts.push(account);
        }
        self.list = List::Known;
        self.choose_current(&order);
        self.close_what_lost_its_account();
        if last {
            self.forget_missing_arrivals();
            self.send_waiting_names();
        }
        self.finish_checking();
        if self.accounts.is_empty() && self.page == Page::Settings {
            self.page = Page::Account;
        }
    }

    /// Keeps the account shown; when it left, the next one in the old order, else the one
    /// before it (DESIGN §15.2); at the start, the remembered one or the first.
    fn choose_current(&mut self, order: &[String]) {
        if let Some(current) = &self.current {
            if self.account(current).is_some() {
                return;
            }
            let row = order.iter().position(|id| id == current);
            let neighbour = row.and_then(|row| {
                let after = order[row + 1..].iter();
                let before = order[..row].iter().rev();
                after
                    .chain(before)
                    .find(|id| self.account(id).is_some())
                    .cloned()
            });
            if neighbour.is_some() {
                self.current = neighbour;
                return;
            }
        }
        self.current = self.accounts.first().map(|account| account.id().to_owned());
    }

    /// Dialogs about an account that left close with it (DESIGN §5.2, §15.2), except a sign-out
    /// that is under way: its end is still to come.
    fn close_what_lost_its_account(&mut self) {
        let gone = match &self.dialog {
            Some(Dialog::SignIn { account } | Dialog::ClientId { account }) => {
                self.account(account).is_none()
            }
            Some(Dialog::SignOut(out)) => {
                self.account(&out.account).is_none()
                    && !matches!(
                        out.stage,
                        OutStage::Running | OutStage::Unlock { .. } | OutStage::Checking
                    )
            }
            _ => false,
        };
        if gone {
            self.stop_attempt();
            self.attempt = None;
            self.dialog = None;
        }
        let row = match &self.dialog {
            Some(Dialog::SignOut(out)) => self.row(&out.account),
            _ => None,
        };
        if let (Some(Dialog::SignOut(out)), Some(row)) = (&mut self.dialog, row) {
            out.row = row;
        }
    }

    fn accounts_failed(&mut self, error: CallError) {
        let message = match error {
            CallError::Refused(
                DaemonError::Failed(message)
                | DaemonError::NotAllowed(message)
                | DaemonError::Busy(message)
                | DaemonError::InvalidArgument(message),
            ) => message,
            CallError::Refused(other) => other.to_string(),
            CallError::Unsupported => {
                "The background service is another version and answered something this window \
                 can't read."
                    .to_owned()
            }
            CallError::Lost => return,
        };
        self.list = List::Unavailable {
            message,
            retrying: self.reads.contains_key(&Call::Accounts),
        };
    }

    fn account_changed(&mut self, id: &str) {
        match self.account(id) {
            // `AccountsChanged` may have been missed, or its list is still on the way.
            None => self.read(Call::Accounts),
            Some(account) if account.loaded => self.read_all(id),
            Some(_) => self.read(Call::Status(id.to_owned())),
        }
    }

    /// Reads what the account's page and card show, once.
    fn load(&mut self, id: &str) {
        if self.online
            && let Some(account) = self.account_mut(id)
            && !account.loaded
        {
            account.loaded = true;
            self.read_all(id);
        }
    }

    fn read_all(&mut self, id: &str) {
        self.read(Call::Status(id.to_owned()));
        self.read(Call::Details(id.to_owned()));
        self.read(Call::Storage(id.to_owned()));
    }

    fn status_read(&mut self, id: &str, result: Result<Reply, CallError>) {
        let status = match result {
            Ok(Reply::Status(status)) => status,
            Err(CallError::Refused(DaemonError::UnknownAccount(_))) => {
                self.read(Call::Accounts);
                return;
            }
            _ => return,
        };
        let Some(account) = self.account_mut(id) else {
            return;
        };
        account.summary.state = status.state;
        if has_problem(status.state) && account.loaded {
            account.next_status = Some(status);
            self.read(Call::Problem(id.to_owned()));
        } else {
            account.next_status = None;
            account.problem = AccountProblem::default();
            account.status = Some(status);
        }
    }

    fn check(&mut self, id: &str) {
        let call = Call::CheckNow(id.to_owned());
        if self.account(id).is_some() && !self.calling(&call) {
            self.call(call);
        }
    }

    // ---- What the user does ---------------------------------------------------------------

    fn act(&mut self, action: Action) {
        if self.list != List::Known {
            match action {
                Action::LoadAccounts => self.load_accounts(),
                Action::CopyDetails => self.copy_details(),
                Action::Shortcuts if self.dialog.is_none() => {
                    self.dialog = Some(Dialog::Shortcuts);
                }
                Action::CloseDialog | Action::Back => self.close_dialog(),
                _ => {}
            }
            return;
        }
        match action {
            Action::AddAccount => self.add_account(),
            Action::OpenSettings => self.open_settings(),
            Action::Back => self.back(),
            Action::CheckNow => self.check_current(),
            Action::Unlock => {
                if !self.calling(&Call::Unlock) {
                    self.call(Call::Unlock);
                }
            }
            Action::LoadAccounts => {}
            Action::SignIn => self.sign_in_again(false),
            Action::SignInBuiltIn => self.sign_in_again(true),
            Action::ChangeClientId => {
                if let Some(id) = self.current.clone() {
                    self.change_client_id(&id);
                }
            }
            Action::StartSignIn => self.start_sign_in(),
            Action::CancelAttempt => self.cancel_attempt(),
            Action::CancelSetup => self.leave_flow(),
            Action::CopySignInAddress => self.address(Call::CopyAddress),
            Action::OpenSignInAddress => self.address(Call::OpenAddress),
            Action::ShowAccount => self.show_added(),
            Action::CopyDetails => self.copy_details(),
            Action::CopyRequest => self.copy_request(),
            Action::ClientIdHelp => {
                if self.dialog.is_none() {
                    self.dialog = Some(Dialog::ClientIdHelp);
                }
            }
            Action::CopyRedirectUri => {
                if !self.redirect_uri.is_empty() {
                    self.effects.push(Effect::Copy(self.redirect_uri.clone()));
                    self.toast("Address copied".to_owned());
                }
            }
            Action::UseBuiltInId => self.set_client_id(None),
            Action::EditClientId => {
                if matches!(self.dialog, Some(Dialog::ClientId { .. })) {
                    self.stop_attempt();
                }
            }
            Action::SignOut => self.sign_out(false),
            Action::RemoveAnyway => self.sign_out(true),
            Action::CloseDialog => self.close_dialog(),
            Action::Shortcuts => {
                if self.dialog.is_none() {
                    self.dialog = Some(Dialog::Shortcuts);
                }
            }
            Action::OpenSource => self.effects.push(Effect::OpenPage(ProjectPage::Source)),
            Action::ReportProblem => self.effects.push(Effect::OpenPage(ProjectPage::Issues)),
        }
    }

    fn load_accounts(&mut self) {
        if let List::Unavailable { retrying, .. } = &mut self.list
            && !*retrying
        {
            *retrying = true;
            self.read(Call::Accounts);
        }
    }

    fn add_account(&mut self) {
        if self.dialog.is_some() || matches!(self.page, Page::AddAccount { .. }) {
            return;
        }
        self.page = Page::AddAccount {
            from_settings: self.page == Page::Settings,
        };
        self.typed.clear();
        self.attempt = Some(Attempt::new(Purposes::Add));
    }

    fn open_settings(&mut self) {
        // Not on the first run: there is nothing to set (DESIGN §15.6).
        if self.dialog.is_some() || self.accounts.is_empty() || self.page == Page::Settings {
            return;
        }
        self.leave_flow();
        self.page = Page::Settings;
        self.tab = 0;
    }

    fn show_account(&mut self, id: &str) {
        if self.dialog.is_some() || self.list != List::Known || self.account(id).is_none() {
            return;
        }
        self.leave_flow();
        self.page = Page::Account;
        self.current = Some(id.to_owned());
    }

    fn back(&mut self) {
        if self.dialog.is_some() {
            self.close_dialog();
            return;
        }
        match self.page {
            Page::Account => {}
            Page::Settings => self.page = Page::Account,
            Page::AddAccount { .. } => match self.attempt.as_ref().map(|attempt| &attempt.stage) {
                Some(Stage::Starting(_) | Stage::Waiting { .. } | Stage::Keyring { .. }) => {
                    self.cancel_attempt();
                }
                // Signed in already: the account's page is about to show.
                Some(Stage::Finishing(_)) => {}
                Some(Stage::Ready | Stage::Failed(_)) | None => self.leave_flow(),
            },
        }
    }

    fn check_current(&mut self) {
        if self.page == Page::Account
            && let Some(id) = self.current.clone()
        {
            self.check(&id);
        }
    }

    /// Leaves the add-account flow, if it shows, for the page it was opened from.
    fn leave_flow(&mut self) {
        if let Page::AddAccount { from_settings } = self.page {
            self.stop_attempt();
            self.attempt = None;
            self.typed.clear();
            self.page = if from_settings && !self.accounts.is_empty() {
                Page::Settings
            } else {
                Page::Account
            };
        }
    }

    /// Says `text` once what was said before it has been shown. The sentence on screen said again
    /// starts afresh; one that waits already is not said twice.
    fn toast(&mut self, text: String) {
        let place = self.toasts.iter().position(|(_, said)| *said == text);
        if place.is_some_and(|place| place > 0) {
            return;
        }
        self.toast_serial = self.toast_serial.wrapping_add(1).max(1);
        match self.toasts.front_mut() {
            Some(first) if place.is_some() => first.0 = self.toast_serial,
            _ => self.toasts.push_back((self.toast_serial, text)),
        }
    }

    fn close_dialog(&mut self) {
        match &mut self.dialog {
            None => {}
            Some(Dialog::SignIn { .. } | Dialog::ClientId { .. }) => {
                self.stop_attempt();
                self.attempt = None;
                self.dialog = None;
            }
            Some(Dialog::SignOut(out)) => match &mut out.stage {
                // Asked already; its end decides.
                OutStage::Running | OutStage::Checking => {}
                OutStage::Unlock { cancelling } => {
                    if !*cancelling {
                        *cancelling = true;
                        if let Some(id) = out.id.clone() {
                            self.call(Call::CancelSignOut(id));
                        }
                    }
                }
                _ => self.dialog = None,
            },
            Some(Dialog::ClientIdHelp | Dialog::Shortcuts | Dialog::Refused) => {
                self.dialog = None;
            }
        }
    }

    /// The error on screen, of a sign-in.
    fn sign_in_error(&self) -> Option<&SignInError> {
        match &self.attempt.as_ref()?.stage {
            Stage::Failed(error) | Stage::Starting(Some(error)) => Some(error),
            _ => None,
        }
    }

    fn copy_details(&mut self) {
        let details = match &self.list {
            List::Unavailable { message, .. } => {
                details_from_outside(&format!("my-drive error: accounts_unavailable\n{message}"))
            }
            _ => match &self.dialog {
                Some(Dialog::SignOut(out)) => out_details(&out.stage),
                _ => {
                    if self.sign_in_error().is_some() {
                        // The words of the view, whatever the clock says.
                        self.sign_in_view(&Midnight).details
                    } else {
                        self.current
                            .as_deref()
                            .and_then(|id| self.account(id))
                            .and_then(|account| account.problem.details.as_deref())
                            .map(details_from_outside)
                            .unwrap_or_default()
                    }
                }
            },
        };
        if !details.is_empty() {
            self.effects.push(Effect::Copy(details));
            self.toast("Details copied".to_owned());
        }
    }

    fn copy_request(&mut self) {
        let request = if let Some(error) = self.sign_in_error() {
            let own = self
                .attempt
                .as_ref()
                .and_then(|attempt| attempt.client_id.clone());
            words::administrator_request(own.as_deref(), error.admin_consent_address.as_deref())
        } else {
            let Some(account) = self.current.as_deref().and_then(|id| self.account(id)) else {
                return;
            };
            words::administrator_request(
                account
                    .details
                    .as_ref()
                    .map(|details| details.client_id.as_str()),
                account.problem.admin_consent_address.as_deref(),
            )
        };
        self.effects.push(Effect::Copy(request));
        self.toast("Request copied".to_owned());
    }

    // ---- Signing in -----------------------------------------------------------------------

    /// **Sign in** on the account page: the dialog starts at once (DESIGN §5.2).
    fn sign_in_again(&mut self, built_in: bool) {
        let Some(account) = self.current.clone() else {
            return;
        };
        if self.dialog.is_some() || self.page != Page::Account {
            return;
        }
        self.dialog = Some(Dialog::SignIn {
            account: account.clone(),
        });
        self.attempt = Some(Attempt::new(Purposes::Again { account, built_in }));
        self.start_sign_in();
    }

    fn change_client_id(&mut self, id: &str) {
        if self.dialog.is_some()
            || self.account(id).is_none()
            || matches!(self.page, Page::AddAccount { .. })
        {
            return;
        }
        let account = id.to_owned();
        self.dialog = Some(Dialog::ClientId {
            account: account.clone(),
        });
        self.attempt = Some(Attempt::new(Purposes::Client {
            account,
            client_id: None,
        }));
    }

    fn save_client_id(&mut self, text: &str) {
        if let Some(id) = words::client_id(text) {
            self.set_client_id(Some(id));
        }
    }

    fn set_client_id(&mut self, id: Option<String>) {
        if let Some(Dialog::ClientId { .. }) = &self.dialog
            && let Some(Attempt {
                purpose: Purposes::Client { client_id, .. },
                stage: Stage::Ready,
                ..
            }) = &mut self.attempt
        {
            *client_id = id;
            self.start_sign_in();
        }
    }

    /// Starts the attempt, or starts it again after an error.
    fn start_sign_in(&mut self) {
        let Some(attempt) = &self.attempt else {
            return;
        };
        let before = match &attempt.stage {
            Stage::Ready => None,
            Stage::Failed(error) => Some(error.clone()),
            _ => return,
        };
        let call = match &attempt.purpose {
            Purposes::Add => match (self.typed.trim(), words::client_id(&self.typed)) {
                ("", _) => Call::BeginSignIn(None),
                (_, Some(id)) => Call::BeginSignIn(Some(id)),
                // The button is off and the field says why.
                (_, None) => return,
            },
            Purposes::Again {
                account,
                built_in: false,
            } => Call::SignInAgain(account.clone()),
            Purposes::Again {
                account,
                built_in: true,
            } => Call::SetClientId(account.clone(), None),
            Purposes::Client { account, client_id } => {
                Call::SetClientId(account.clone(), client_id.clone())
            }
        };
        let client_id = match &call {
            Call::BeginSignIn(id) | Call::SetClientId(_, id) => id.clone(),
            Call::SignInAgain(id) => self
                .account(id)
                .and_then(|account| account.details.as_ref())
                .map(|details| details.client_id.clone()),
            _ => None,
        };
        let begin = self.call(call);
        if let Some(attempt) = &mut self.attempt {
            attempt.client_id = client_id;
            attempt.stage = Stage::Starting(before);
            attempt.begin = begin;
            attempt.id = None;
            attempt.early.clear();
        }
    }

    fn sign_in_started(&mut self, request: u64, result: Result<Reply, CallError>) {
        let awaited = self
            .attempt
            .as_ref()
            .is_some_and(|attempt| attempt.begin == Some(request));
        if !awaited {
            // Cancelled before the daemon named it: it is stopped now.
            if let Ok(Reply::Started(id)) = result {
                self.abandon(id);
            }
            return;
        }
        let Some(attempt) = &mut self.attempt else {
            return;
        };
        attempt.begin = None;
        let early = mem::take(&mut attempt.early);
        let started = match result {
            Ok(Reply::Started(id)) if is_id(&id) => {
                attempt.id = Some(id);
                None
            }
            other => Some(other),
        };
        if let Some(failed) = started {
            self.sign_in_refused(failed);
        }
        for (id, step) in early {
            self.sign_in_step(id, step);
        }
    }

    /// The sign-in did not start.
    fn sign_in_refused(&mut self, result: Result<Reply, CallError>) {
        let failure = match result {
            Err(CallError::Refused(DaemonError::NotAllowed(_))) => {
                self.end_attempt();
                self.dialog = Some(Dialog::Refused);
                return;
            }
            Err(CallError::Refused(DaemonError::UnknownAccount(_))) => {
                self.end_attempt();
                self.read(Call::Accounts);
                return;
            }
            Err(CallError::Lost) => {
                self.end_attempt();
                return;
            }
            Err(CallError::Refused(error)) => refusal(error),
            Ok(_) | Err(CallError::Unsupported) => SignInError {
                code: "unsupported".to_owned(),
                details: "my-drive error: unsupported\nThe background service is another \
                          version and doesn't know this call."
                    .to_owned(),
                ..SignInError::default()
            },
        };
        if let Some(attempt) = &mut self.attempt {
            attempt.stage = Stage::Failed(Box::new(failure));
        }
    }

    fn sign_in_step(&mut self, id: String, step: SignInStep) {
        // Once it has ended nothing more counts.
        if self.ended.contains(&id) {
            return;
        }
        let attempt = match &mut self.attempt {
            Some(attempt) if attempt.id.as_ref() == Some(&id) => attempt,
            Some(attempt) if attempt.begin.is_some() && !self.abandoned.contains(&id) => {
                if attempt.early.len() < EARLY_LIMIT {
                    attempt.early.push((id, step));
                }
                return;
            }
            _ => {
                self.abandoned_step(id, step);
                return;
            }
        };
        if matches!(step, SignInStep::Succeeded { .. } | SignInStep::Failed(_)) {
            remember_end(&mut self.ended, id);
        }
        match step {
            SignInStep::CheckingStore | SignInStep::Unknown(_) => {}
            SignInStep::WaitingForKeyring => attempt.stage = Stage::Keyring { creating: false },
            SignInStep::CreatingKeyring => attempt.stage = Stage::Keyring { creating: true },
            SignInStep::BrowserOpened { host } => {
                attempt.stage = Stage::Waiting {
                    host,
                    no_browser: false,
                };
            }
            SignInStep::BrowserFailed => {
                attempt.stage = Stage::Waiting {
                    host: String::new(),
                    no_browser: true,
                };
            }
            SignInStep::Succeeded { account } => self.signed_in(account),
            SignInStep::Failed(error) if error.code == codes::ABORTED => self.end_attempt(),
            SignInStep::Failed(error) => attempt.stage = Stage::Failed(Box::new(error)),
        }
    }

    /// A step of a sign-in nothing on screen follows. The daemon sends steps only to who started
    /// the sign-in, so this window did, even when it never heard the id: the call that starts it
    /// went unanswered.
    fn abandoned_step(&mut self, id: String, step: SignInStep) {
        match step {
            SignInStep::Succeeded { account } => {
                self.abandoned.retain(|abandoned| *abandoned != id);
                remember_end(&mut self.ended, id);
                self.arrive(account);
            }
            SignInStep::Failed(_) => {
                self.abandoned.retain(|abandoned| *abandoned != id);
                remember_end(&mut self.ended, id);
            }
            _ => self.abandon(id),
        }
    }

    /// Cancels a sign-in at the daemon, now or once it answers again, and keeps its id until it
    /// has ended: it can still succeed.
    fn abandon(&mut self, id: String) {
        if is_id(&id) && !self.ended.contains(&id) && !self.abandoned.contains(&id) {
            self.abandoned.push(id.clone());
            self.call(Call::CancelSignIn(id));
        }
    }

    fn signed_in(&mut self, account: String) {
        let Some(attempt) = &mut self.attempt else {
            return;
        };
        if let Some(again) = attempt.account().map(ToOwned::to_owned) {
            self.attempt = None;
            self.dialog = None;
            if self.list == List::Known {
                self.toast("Signed in".to_owned());
                self.alert();
                self.read_all(&again);
            } else {
                // No page can say it now.
                self.arrive(again);
            }
        } else {
            attempt.stage = Stage::Finishing(account.clone());
            self.arrive(account);
        }
    }

    /// A sign-in of this window ended with `account`: it is shown and named once a list read from
    /// now on has it.
    fn arrive(&mut self, account: String) {
        if !self.arrived.contains(&account) {
            self.arrived.push(account);
        }
        self.read(Call::Accounts);
    }

    /// The list is the last word: an account it does not have was removed again elsewhere before
    /// this window saw it.
    fn forget_missing_arrivals(&mut self) {
        let accounts = &self.accounts;
        self.arrived
            .retain(|id| accounts.iter().any(|account| account.id() == id));
        if let Some(Attempt {
            stage: Stage::Finishing(id),
            ..
        }) = &self.attempt
            && self.account(id).is_none()
        {
            self.leave_flow();
        }
    }

    /// Shows the accounts that sign-ins of this window ended with, and says as whom.
    fn show_arrivals(&mut self) {
        let (here, missing): (Vec<String>, Vec<String>) = mem::take(&mut self.arrived)
            .into_iter()
            .partition(|id| self.account(id).is_some());
        self.arrived = missing;
        let Some(last) = here.last().cloned() else {
            return;
        };
        let emails: Vec<String> = here
            .iter()
            .filter_map(|id| self.account(id))
            .map(|account| isolated(&account.summary.email))
            .collect();
        for id in &here {
            if self.account(id).is_some_and(|account| account.loaded) {
                self.read_all(id);
            }
        }
        self.current = Some(last);
        // Another sign-in under way, or a question on screen, keeps its page.
        let kept = self.attempt.as_ref().is_some_and(Attempt::runs)
            || matches!(
                self.dialog,
                Some(Dialog::SignIn { .. } | Dialog::ClientId { .. } | Dialog::SignOut(_))
            );
        if !kept {
            self.attempt = None;
            self.typed.clear();
            self.page = Page::Account;
        }
        self.toast(format!("Signed in as {}", emails.join(" and ")));
        self.alert();
    }

    fn alert(&mut self) {
        if !self.focused {
            self.effects.push(Effect::Alert);
        }
    }

    /// The attempt ended without a word to show: the page is ready again, a dialog closes.
    fn end_attempt(&mut self) {
        if matches!(self.page, Page::AddAccount { .. }) {
            self.attempt = Some(Attempt::new(Purposes::Add));
        } else {
            self.attempt = None;
            self.dialog = None;
        }
    }

    /// Stops what runs, at the daemon too; the attempt is ready to start again.
    fn stop_attempt(&mut self) {
        let Some(attempt) = &mut self.attempt else {
            return;
        };
        let running = attempt.runs();
        // Without an id yet, `begin`'s answer finds nobody waiting and abandons it.
        let id = attempt.id.take();
        attempt.begin = None;
        let early = mem::take(&mut attempt.early);
        attempt.stage = Stage::Ready;
        if let (true, Some(id)) = (running, id) {
            self.abandon(id);
        }
        // Whose steps they are is no longer waited for.
        for (id, step) in early {
            self.sign_in_step(id, step);
        }
    }

    /// **Cancel**: this attempt only. In a dialog, the dialog closes with it.
    fn cancel_attempt(&mut self) {
        if self.dialog.is_some() {
            self.close_dialog();
        } else if !matches!(
            self.attempt.as_ref().map(|attempt| &attempt.stage),
            Some(Stage::Finishing(_))
        ) {
            self.stop_attempt();
        }
    }

    /// Whether the sign-in `id` is waiting in the browser.
    fn waits_for(&self, id: &str) -> bool {
        self.attempt.as_ref().is_some_and(|attempt| {
            attempt.id.as_deref() == Some(id) && matches!(attempt.stage, Stage::Waiting { .. })
        })
    }

    fn address(&mut self, call: fn(String) -> Call) {
        let id = self.attempt.as_ref().and_then(|attempt| attempt.id.clone());
        if let Some(id) = id
            && self.waits_for(&id)
            && !self.calling(&call(id.clone()))
        {
            self.call(call(id));
        }
    }

    fn address_opened(&mut self, id: &str, opened: bool) {
        // Not the one that was opened: the user started another meanwhile.
        if !self.waits_for(id) {
            return;
        }
        if let Some(Attempt {
            stage: Stage::Waiting { no_browser, .. },
            ..
        }) = &mut self.attempt
        {
            *no_browser = !opened;
            if !opened {
                self.toast("my-drive couldn't open a browser".to_owned());
            }
        }
    }

    /// **Show account** on "already added".
    fn show_added(&mut self) {
        let id = self
            .sign_in_error()
            .and_then(|error| error.account_id.clone());
        if let Some(id) = id {
            self.show_account(&id);
        }
    }

    // ---- Settings: names and signing out --------------------------------------------------

    fn type_name(&mut self, id: &str, text: String) {
        if let Some(account) = self.account_mut(id) {
            let shown = from_outside(account.given_name());
            account.typed_name = (text != shown).then_some(text);
        }
    }

    /// Saves the names typed into fields that leave the screen. One that cannot be a name is
    /// dropped: there is no field left to say so under.
    fn save_names(&mut self) {
        let typed: Vec<(String, String)> = self
            .accounts
            .iter_mut()
            .filter_map(|account| Some((account.summary.id.clone(), account.typed_name.take()?)))
            .collect();
        for (id, text) in typed {
            if check_name(&text).is_ok() {
                self.rename(&id, &text);
            }
        }
    }

    /// Sends the names that waited for the daemon.
    fn send_waiting_names(&mut self) {
        let waiting: Vec<(String, String)> = self
            .accounts
            .iter()
            .filter(|account| !self.renaming(account.id()))
            .filter_map(|account| Some((account.id().to_owned(), account.next_name.clone()?)))
            .collect();
        for (id, name) in waiting {
            self.rename(&id, &name);
        }
    }

    fn renaming(&self, id: &str) -> bool {
        self.calls
            .values()
            .any(|call| matches!(call, Call::Rename(account, _) if account == id))
    }

    /// Whether a name is on its way to the daemon: the window's end waits for it.
    #[must_use]
    pub fn saving(&self) -> bool {
        self.calls
            .values()
            .any(|call| matches!(call, Call::Rename(..)))
    }

    fn rename(&mut self, id: &str, text: &str) {
        // Without the daemon it waits too.
        let waits = !self.online || self.renaming(id);
        let Some(account) = self.account_mut(id) else {
            return;
        };
        account.typed_name = None;
        match check_name(text) {
            Ok(name) => {
                account.name_error = "";
                // What it is called once everything sent has been done.
                let last = account.sent_name.as_ref().unwrap_or(&account.summary.name);
                let differs = name != *last;
                account.next_name = (waits && differs).then(|| name.clone());
                if !waits && differs {
                    account.sent_name = Some(name.clone());
                    self.call(Call::Rename(id.to_owned(), name));
                }
            }
            Err(result) => account.name_error = words::rename(result),
        }
    }

    fn renamed(&mut self, id: &str, name: String, result: &Result<Reply, CallError>) {
        let error = match result {
            Ok(Reply::Renamed(result)) => words::rename(*result),
            Err(CallError::Refused(DaemonError::NotAllowed(_))) if self.dialog.is_none() => {
                self.dialog = Some(Dialog::Refused);
                ""
            }
            Err(CallError::Refused(DaemonError::UnknownAccount(_)) | CallError::Lost) => "",
            Ok(_) | Err(_) => "my-drive couldn't save the name. Try again.",
        };
        let done = matches!(result, Ok(Reply::Renamed(RenameResult::Ok)));
        let mut next = None;
        if let Some(account) = self.account_mut(id) {
            account.name_error = error;
            if done {
                account.summary.name = name;
            } else {
                account.sent_name = None;
            }
            next = account.next_name.take();
        }
        if let Some(next) = next {
            self.rename(id, &next);
        }
        self.read(Call::Accounts);
    }

    fn ask_sign_out(&mut self, id: &str) {
        let Some(row) = self.row(id) else { return };
        if self.dialog.is_some() || self.page != Page::Settings {
            return;
        }
        self.dialog = Some(Dialog::SignOut(SigningOut {
            account: id.to_owned(),
            name: self.name(id),
            row,
            defer: false,
            stage: OutStage::Confirm,
            begin: None,
            id: None,
            early: Vec::new(),
        }));
    }

    /// **Sign out**, **Try again** (with the choice made last) and **Remove anyway**.
    fn sign_out(&mut self, remove_anyway: bool) {
        let Some(Dialog::SignOut(out)) = &mut self.dialog else {
            return;
        };
        match out.stage {
            OutStage::Undeletable { .. } => out.defer |= remove_anyway,
            OutStage::Confirm | OutStage::Failed { .. } if !remove_anyway => {}
            _ => return,
        }
        let call = Call::SignOut(out.account.clone(), out.defer);
        let begin = self.call(call);
        if let Some(Dialog::SignOut(out)) = &mut self.dialog {
            out.stage = OutStage::Running;
            out.begin = begin;
            out.id = None;
            out.early.clear();
        }
    }

    fn sign_out_started(&mut self, request: u64, result: Result<Reply, CallError>) {
        // The dialog cannot be closed while it is asked; only a daemon that went away takes it
        // off the screen, and its answers are dropped before this.
        let Some(Dialog::SignOut(out)) = &mut self.dialog else {
            return;
        };
        if out.begin != Some(request) {
            return;
        }
        out.begin = None;
        out.stage = match result {
            Ok(Reply::Started(id)) if is_id(&id) => {
                out.id = Some(id);
                for (id, step) in mem::take(&mut out.early) {
                    self.sign_out_step(id, step);
                }
                return;
            }
            Err(CallError::Refused(DaemonError::NotAllowed(_))) => {
                self.dialog = Some(Dialog::Refused);
                return;
            }
            Err(CallError::Refused(DaemonError::UnknownAccount(_)) | CallError::Lost) => {
                self.dialog = None;
                self.read(Call::Accounts);
                return;
            }
            Err(CallError::Refused(DaemonError::Busy(message))) => OutStage::Busy {
                details: details_from_outside(&format!("my-drive error: busy\n{message}")),
            },
            Err(CallError::Refused(DaemonError::Failed(message))) => OutStage::Failed {
                details: details_from_outside(&format!(
                    "my-drive error: {}\n{message}",
                    codes::LOCAL_FAILURE
                )),
                known: true,
            },
            Err(CallError::Refused(error)) => OutStage::Failed {
                details: details_from_outside(&refusal(error).details),
                known: false,
            },
            Ok(_) | Err(CallError::Unsupported) => OutStage::Failed {
                details: "my-drive error: unsupported".to_owned(),
                known: false,
            },
        };
    }

    fn sign_out_step(&mut self, id: String, step: SignOutStep) {
        let Some(Dialog::SignOut(out)) = &mut self.dialog else {
            return;
        };
        if out.id.as_ref() != Some(&id) {
            if out.begin.is_some() && out.early.len() < EARLY_LIMIT {
                out.early.push((id, step));
            }
            return;
        }
        if !matches!(out.stage, OutStage::Running | OutStage::Unlock { .. }) {
            return;
        }
        let (result, reason, details) = match step {
            SignOutStep::Unknown(_) => return,
            SignOutStep::WaitingForKeyring => {
                if out.stage == OutStage::Running {
                    out.stage = OutStage::Unlock { cancelling: false };
                }
                return;
            }
            SignOutStep::Finished {
                result,
                reason,
                details,
            } => (result, reason, details),
        };
        match result {
            SignOutResult::Ok => self.signed_out(),
            SignOutResult::Cancelled => self.dialog = None,
            SignOutResult::KeyringStillLocked
            | SignOutResult::NoSecretStore
            | SignOutResult::NoDefaultKeyring => {
                out.stage = OutStage::Undeletable { result, reason };
            }
            SignOutResult::Failed => {
                let details = details
                    .filter(|details| !details.trim().is_empty())
                    .unwrap_or_else(|| words::sign_out_details(result, reason));
                out.stage = OutStage::Failed {
                    details: details_from_outside(&details),
                    known: true,
                };
            }
            SignOutResult::Unknown => {
                out.stage = OutStage::Checking;
                self.read(Call::Accounts);
            }
        }
    }

    /// The account of the dialog is gone: its card leaves and the next one's Name field takes
    /// the focus (DESIGN §9.4).
    fn signed_out(&mut self) {
        let Some(Dialog::SignOut(out)) = self.dialog.take() else {
            return;
        };
        let order: Vec<String> = self
            .accounts
            .iter()
            .map(|account| account.id().to_owned())
            .collect();
        self.accounts.retain(|account| account.id() != out.account);
        self.choose_current(&order);
        if self.accounts.is_empty() {
            self.page = Page::Account;
        } else {
            self.focus_card
                .send(out.row.min(self.accounts.len().saturating_sub(1)));
        }
        self.toast(format!("Signed out of {}", out.name));
        self.read(Call::Accounts);
    }

    /// After a result this version does not know: the list says what happened.
    fn finish_checking(&mut self) {
        let Some(Dialog::SignOut(out)) = &self.dialog else {
            return;
        };
        if out.stage != OutStage::Checking || self.reads.contains_key(&Call::Accounts) {
            return;
        }
        if self.account(&out.account).is_none() {
            self.signed_out();
        } else if let Some(Dialog::SignOut(out)) = &mut self.dialog {
            out.stage = OutStage::Failed {
                details: words::sign_out_details(SignOutResult::Unknown, None),
                known: false,
            };
        }
    }

    // ---- After every input ----------------------------------------------------------------

    /// What follows from the state, whatever led to it: the shown account is read, the daemon
    /// told what the window shows, and the account remembered.
    fn settle(&mut self) {
        if !self.online || self.list != List::Known {
            return;
        }
        if let Some(current) = self.current.clone() {
            self.load(&current);
        }
        self.settled = self.settled
            || self
                .current
                .as_deref()
                .and_then(|id| self.account(id))
                .is_none_or(|account| self.is_ready(account));
        if self.settled && !self.arrived.is_empty() {
            self.show_arrivals();
            if let Some(current) = self.current.clone() {
                self.load(&current);
            }
        }
        if self.page != Page::Settings || self.tab != 0 {
            self.save_names();
        }
        if self.current != self.remembered {
            self.remembered.clone_from(&self.current);
            self.effects.push(Effect::Remember(self.current.clone()));
        }
        if !self.settled {
            return;
        }
        let shown = Shown {
            account: (self.screen() == Screen::Account)
                .then(|| self.current.clone())
                .flatten(),
            page: match self.page {
                Page::AddAccount { .. } => ReportedPage::AddAccount,
                Page::Settings => ReportedPage::Settings,
                Page::Account if self.accounts.is_empty() => ReportedPage::Welcome,
                Page::Account => ReportedPage::Account,
            },
            focused: self.focused,
        };
        // One at a time, so the daemon hears them in order; the answer comes back here.
        let reporting = self
            .calls
            .values()
            .any(|call| matches!(call, Call::Report(_)));
        if self.reported.as_ref() != Some(&shown) && !reporting {
            self.reported = Some(shown.clone());
            self.call(Call::Report(shown));
        }
    }

    /// Whether the account's header can be drawn whole. An account whose status could not be
    /// read at all counts too, so the page never waits for ever.
    fn is_ready(&self, account: &Account) -> bool {
        let reading =
            |call: fn(String) -> Call| self.reads.contains_key(&call(account.id().to_owned()));
        !(reading(Call::Status) || reading(Call::Problem) || !account.details_read)
    }

    // ---- What is drawn --------------------------------------------------------------------

    fn screen(&self) -> Screen {
        match (&self.list, self.page) {
            (List::Unavailable { .. }, _) => Screen::Unavailable,
            (List::Loading, _) => Screen::Loading,
            (List::Known, _) if !self.settled => Screen::Loading,
            (List::Known, Page::AddAccount { .. }) => Screen::AddAccount,
            (List::Known, Page::Settings) => Screen::Settings,
            (List::Known, Page::Account) if self.accounts.is_empty() => Screen::Welcome,
            (List::Known, Page::Account) => Screen::Account,
        }
    }

    /// What the window shows now.
    #[must_use]
    pub fn view(&self, clock: &dyn Clock) -> View {
        let screen = self.screen();
        let current = self.current.as_deref().and_then(|id| self.account(id));
        View {
            screen,
            sidebar: !self.accounts.is_empty()
                && matches!(
                    screen,
                    Screen::Account | Screen::AddAccount | Screen::Settings
                ),
            rows: self
                .accounts
                .iter()
                .map(|account| self.row_view(account, clock))
                .collect(),
            current: self.current.as_deref().and_then(|id| self.row(id)),
            unavailable: match &self.list {
                List::Unavailable { message, retrying } => UnavailableView {
                    detail: format!("Details: {}", isolated(message)),
                    retrying: *retrying,
                },
                _ => UnavailableView::default(),
            },
            account: current
                .map(|account| self.account_view(account))
                .unwrap_or_default(),
            storage: current
                .map(|account| self.storage_view(account, clock))
                .unwrap_or_default(),
            sign_in: self.sign_in_view(clock),
            dialog: self.dialog_view(clock),
            tab: self.tab,
            service: self.service.as_ref().map_or_else(String::new, |version| {
                format!(
                    "The background service is version {version}. It updates when you log out \
                     and back in."
                )
            }),
            toast: self
                .toasts
                .front()
                .map(|(serial, text)| Toast {
                    serial: *serial,
                    text: text.clone(),
                    waiting: self.toasts.len() > 1,
                })
                .unwrap_or_default(),
            focus_card: self.focus_card.clone(),
        }
    }

    fn storage_view(&self, account: &Account, clock: &dyn Clock) -> super::view::StorageView {
        let checking = self.calling(&Call::CheckNow(account.id().to_owned()));
        words::storage(account.storage.as_ref(), checking, clock)
    }

    fn row_view(&self, account: &Account, clock: &dyn Clock) -> Row {
        let name = from_outside(&account.summary.name);
        let (state, dot) = words::sidebar(account.summary.state);
        Row {
            id: account.id().to_owned(),
            initial: words::initial(&name),
            state: state.to_owned(),
            dot,
            accessible: words::accessible_row(&name, state),
            identity: words::identity(&account.summary),
            storage: self.storage_view(account, clock),
            client_id: match &account.details {
                Some(details) if details.builtin_client_id => "Built-in".to_owned(),
                Some(details) => from_outside(&details.client_id),
                None => String::new(),
            },
            given_name: from_outside(account.given_name()),
            name_error: account.name_error,
            name,
        }
    }

    fn account_view(&self, account: &Account) -> super::view::AccountView {
        let status = account.status.as_ref().filter(|_| account.details_read);
        let mut view = words::account(
            &account.summary,
            status,
            account.details.as_ref(),
            &account.problem,
        );
        let checking = self.calling(&Call::CheckNow(account.id().to_owned()));
        let unlocking = self.calling(&Call::Unlock);
        for button in [&mut view.primary, &mut view.secondary] {
            button.busy = match button.action {
                Some(Action::CheckNow) => checking,
                Some(Action::Unlock) => unlocking,
                _ => false,
            };
        }
        view
    }

    fn sign_in_view(&self, clock: &dyn Clock) -> SignInView {
        let Some(attempt) = &self.attempt else {
            return SignInView::default();
        };
        let adding = attempt.purpose == Purposes::Add;
        let mut view = match &attempt.stage {
            Stage::Ready => ready(adding),
            Stage::Starting(None) if adding => {
                let mut view = ready(true);
                view.stage = SignInStage::Starting;
                view.primary.busy = true;
                view
            }
            Stage::Starting(None) => SignInView {
                stage: SignInStage::Starting,
                title: "Getting ready to sign in".to_owned(),
                body: "my-drive checks your password store, then opens your browser.".to_owned(),
                spinner: "Waiting for sign-in",
                cancel: true,
                ..SignInView::default()
            },
            Stage::Starting(Some(error)) => {
                let mut view = self.failed_view(attempt, error, clock);
                view.primary.busy = true;
                view
            }
            Stage::Failed(error) => self.failed_view(attempt, error, clock),
            Stage::Waiting { host, no_browser } => waiting(host, *no_browser),
            Stage::Finishing(_) => SignInView {
                address: false,
                cancel: false,
                ..waiting("", false)
            },
            Stage::Keyring { creating } => keyring(*creating),
        };
        if adding {
            view.advanced_open |= !self.typed.trim().is_empty();
            view.client_id.clone_from(&self.typed);
        }
        view
    }

    fn failed_view(&self, attempt: &Attempt, error: &SignInError, clock: &dyn Clock) -> SignInView {
        let account = attempt.account().and_then(|id| self.account(id));
        let added = error
            .account_id
            .as_deref()
            .and_then(|id| self.account(id))
            .map(|account| account.summary.email.as_str());
        let purpose = Purpose {
            again: account.map(|account| {
                (
                    account.summary.name.as_str(),
                    account.summary.email.as_str(),
                )
            }),
            added,
        };
        words::failed_sign_in(error, purpose, clock)
    }

    fn dialog_view(&self, clock: &dyn Clock) -> DialogView {
        let close = |text: &str| Button::new(text, Action::CloseDialog);
        match &self.dialog {
            None => DialogView::default(),
            Some(Dialog::SignIn { account }) => {
                let sign_in = self.sign_in_view(clock);
                DialogView {
                    kind: DialogKind::SignIn,
                    title: format!("Sign in to {}", self.name(account)),
                    cancel: close("Cancel"),
                    primary: sign_in.primary,
                    details: sign_in.details,
                    report: sign_in.report,
                    ..DialogView::default()
                }
            }
            Some(Dialog::ClientId { account }) => self.client_id_view(account, clock),
            Some(Dialog::ClientIdHelp) => DialogView {
                kind: DialogKind::ClientIdHelp,
                title: "Use your own client ID".to_owned(),
                body: "Register an app in the Microsoft Entra admin center with these settings, \
                       then paste its Application (client) ID under Advanced. It applies to the \
                       account you add only."
                    .to_owned(),
                redirect_uri: self.redirect_uri.clone(),
                primary: close("Close"),
                ..DialogView::default()
            },
            Some(Dialog::SignOut(out)) => sign_out_view(out),
            Some(Dialog::Shortcuts) => DialogView {
                kind: DialogKind::Shortcuts,
                title: "Keyboard shortcuts".to_owned(),
                primary: close("Close"),
                ..DialogView::default()
            },
            Some(Dialog::Refused) => DialogView {
                kind: DialogKind::Refused,
                title: "my-drive's background service refused this".to_owned(),
                body: "It accepts this only from the my-drive installed on this system. If you \
                       started this window another way, start my-drive from your applications \
                       menu instead."
                    .to_owned(),
                primary: close("Close"),
                ..DialogView::default()
            },
        }
    }

    fn client_id_view(&self, id: &str, clock: &dyn Clock) -> DialogView {
        let sign_in = self.sign_in_view(clock);
        let account = self.account(id);
        let email = account
            .map(|account| isolated(&account.summary.email))
            .unwrap_or_default();
        let form = !matches!(
            sign_in.stage,
            SignInStage::Error | SignInStage::Waiting | SignInStage::Keyring
        );
        let failed = sign_in.stage == SignInStage::Error;
        DialogView {
            kind: DialogKind::ClientId,
            title: "Use your own client ID".to_owned(),
            body: format!(
                "Register an app in the Microsoft Entra admin center with these settings, then \
                 paste its Application (client) ID below. It applies to {} only.",
                self.name(id)
            ),
            note: format!(
                "You'll sign in again with the new ID, as {email}. Until that works, my-drive \
                 keeps using the current sign-in."
            ),
            redirect_uri: self.redirect_uri.clone(),
            built_in: account
                .and_then(|account| account.details.as_ref())
                .is_some_and(|details| !details.builtin_client_id),
            back: if failed && !sign_in.primary.busy {
                Button::new("Back", Action::EditClientId)
            } else {
                Button::default()
            },
            cancel: Button::new("Cancel", Action::CloseDialog),
            primary: if form {
                Button::new("Save and sign in", Action::StartSignIn)
                    .busy(sign_in.stage == SignInStage::Starting)
            } else {
                sign_in.primary
            },
            details: sign_in.details,
            report: sign_in.report,
            ..DialogView::default()
        }
    }
}

/// A clock for the views only their texts are taken from.
#[derive(Debug)]
struct Midnight;

impl Clock for Midnight {
    fn now(&self) -> i64 {
        0
    }

    fn local(&self, _seconds: i64) -> super::format::LocalTime {
        super::format::LocalTime {
            year: 1970,
            month: 1,
            day: 1,
            ..super::format::LocalTime::default()
        }
    }

    fn twelve_hour(&self) -> bool {
        false
    }
}

/// Adds `id` to the sign-ins that have ended.
fn remember_end(ended: &mut VecDeque<String>, id: String) {
    if ended.len() == ENDED_LIMIT {
        ended.pop_front();
    }
    ended.push_back(id);
}

/// The error a D-Bus refusal of a sign-in shows as (DESIGN §7.3, "Which row shows"; §15.3 for
/// `Failed`): the window writes the details, since no sign-in exists to carry them.
fn refusal(error: DaemonError) -> SignInError {
    let (code, message) = match error {
        DaemonError::Busy(message) => (words::BUSY, message),
        DaemonError::TooManyAccounts(message) => (words::TOO_MANY_ACCOUNTS, message),
        DaemonError::TooManySignIns(message) => (words::TOO_MANY_SIGN_INS, message),
        DaemonError::Failed(message) => (codes::LOCAL_FAILURE, message),
        DaemonError::InvalidArgument(message) => ("invalid_argument", message),
        DaemonError::NotAllowed(message) => ("not_allowed", message),
        DaemonError::UnknownAccount(message) => ("unknown_account", message),
        DaemonError::UnknownSignIn(message) => ("unknown_sign_in", message),
        DaemonError::UnknownSignOut(message) => ("unknown_sign_out", message),
        other => ("refused", other.to_string()),
    };
    SignInError {
        code: code.to_owned(),
        details: format!("my-drive error: {code}\n{message}"),
        ..SignInError::default()
    }
}

/// The page before anything runs, or, in a dialog, nothing: the dialog has its own form.
fn ready(adding: bool) -> SignInView {
    if !adding {
        return SignInView::default();
    }
    SignInView {
        title: "Sign in to OneDrive".to_owned(),
        body: "Personal, work and school accounts all work. You sign in on Microsoft's own page \
               in your browser; my-drive never sees your password."
            .to_owned(),
        primary: Button::new("Sign in with browser", Action::StartSignIn),
        advanced: true,
        ..SignInView::default()
    }
}

fn waiting(host: &str, no_browser: bool) -> SignInView {
    // The host is the daemon's; anything but a plain host name is not shown.
    let plain = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'));
    let host = if plain {
        host
    } else {
        my_drive_desktop::SIGN_IN_HOST
    };
    SignInView {
        stage: SignInStage::Waiting,
        title: "Continue in your browser".to_owned(),
        body: if no_browser {
            "my-drive couldn't open a browser. Copy the sign-in address and paste it into one."
                .to_owned()
        } else {
            format!(
                "A sign-in page from {host} opened in your browser. Come back here when you're \
                 done."
            )
        },
        spinner: "Waiting for sign-in",
        address: true,
        address_first: no_browser,
        cancel: true,
        ..SignInView::default()
    }
}

fn keyring(creating: bool) -> SignInView {
    let (title, body) = if creating {
        (
            "Set up your keyring",
            "my-drive keeps your sign-in in your system's password store, and it has no keyring \
             open yet. Create one, or unlock your existing one, in the window your desktop \
             opened.",
        )
    } else {
        (
            "Unlock your keyring",
            "my-drive keeps your sign-in in your system's password store, and it is locked. \
             Unlock it in the window your desktop opened.",
        )
    };
    SignInView {
        stage: SignInStage::Keyring,
        title: title.to_owned(),
        body: body.to_owned(),
        spinner: "Waiting for your keyring",
        note: words::KEYRING_NOTE,
        cancel: true,
        ..SignInView::default()
    }
}

/// The details of a sign-out's state; empty where there are none.
fn out_details(stage: &OutStage) -> String {
    match stage {
        OutStage::Undeletable { result, reason } => words::sign_out_details(*result, *reason),
        OutStage::Failed { details, .. } | OutStage::Busy { details } => details.clone(),
        _ => String::new(),
    }
}

/// Every step and result of the sign-out dialog (DESIGN §9.4).
fn sign_out_view(out: &SigningOut) -> DialogView {
    let name = &out.name;
    let cancel = Button::new("Cancel", Action::CloseDialog);
    let again = Button::new("Try again", Action::SignOut);
    let view = DialogView {
        kind: DialogKind::SignOut,
        details: out_details(&out.stage),
        ..DialogView::default()
    };
    match &out.stage {
        OutStage::Confirm | OutStage::Running | OutStage::Checking => {
            let running = out.stage != OutStage::Confirm;
            DialogView {
                title: format!("Sign out of {name}?"),
                body: "my-drive forgets this account and deletes its sign-in from your password \
                       store. Nothing on OneDrive changes."
                    .to_owned(),
                cancel: cancel.busy(running),
                primary: Button::new(
                    if running {
                        "Signing out…"
                    } else {
                        "Sign out"
                    },
                    Action::SignOut,
                )
                .busy(running),
                danger: true,
                ..view
            }
        }
        OutStage::Unlock { cancelling } => DialogView {
            title: "Unlock your keyring".to_owned(),
            body: "my-drive needs your keyring unlocked to delete the sign-in. Unlock it in the \
                   window your desktop opened."
                .to_owned(),
            note: words::KEYRING_NOTE.to_owned(),
            spinner: "Waiting for your keyring",
            cancel: cancel.busy(*cancelling),
            ..view
        },
        OutStage::Undeletable { result, reason } => DialogView {
            title: "The sign-in couldn't be deleted".to_owned(),
            body: format!(
                "{} Try again, or remove {name} now: my-drive deletes its sign-in from the \
                 password store the next time it can reach it.",
                words::undeletable(*result, *reason).unwrap_or_default()
            ),
            cancel,
            destructive: Button::new("Remove anyway", Action::RemoveAnyway),
            primary: again,
            ..view
        },
        OutStage::Failed { known, .. } => DialogView {
            title: format!("Couldn't sign out of {name}"),
            body: if *known {
                format!(
                    "Nothing was changed: my-drive couldn't save its list of accounts on this \
                     computer, so {name} stays as it was. Try again; if it happens again, copy \
                     the details and report the problem."
                )
            } else {
                "my-drive couldn't finish signing out. The details below say what it was."
                    .to_owned()
            },
            cancel,
            primary: again,
            report: *known,
            ..view
        },
        OutStage::Busy { .. } => DialogView {
            title: format!("{name} is busy"),
            body: "Another my-drive window or the command line is signing out of this account \
                   already. When it's done, the account leaves this list."
                .to_owned(),
            primary: Button::new("Close", Action::CloseDialog),
            ..view
        },
    }
}

#[cfg(test)]
#[path = "machine_tests.rs"]
mod tests;
