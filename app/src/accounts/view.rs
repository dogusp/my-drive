//! What the window draws, as plain values: the machine makes a [`View`] after every change, and
//! the bridge hands QML the parts that differ. Nothing here decides anything.
//!
//! Every text in a view is finished: text from outside is cut, escaped and isolated (DESIGN
//! §14) by the module that made the sentence.

/// A value QML reads. The bridge turns it into a `QVariant`.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// Text.
    Text(String),
    /// Yes or no.
    Flag(bool),
    /// A number.
    Number(f64),
    /// Named values.
    Record(Record),
}

/// Named values, in the order they are declared.
pub type Record = Vec<(&'static str, Value)>;

impl From<&str> for Value {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

impl From<&String> for Value {
    fn from(text: &String) -> Self {
        Self::Text(text.clone())
    }
}

impl From<bool> for Value {
    fn from(flag: bool) -> Self {
        Self::Flag(flag)
    }
}

impl From<f64> for Value {
    fn from(number: f64) -> Self {
        Self::Number(number)
    }
}

impl From<Record> for Value {
    fn from(record: Record) -> Self {
        Self::Record(record)
    }
}

/// The tone of a status circle, a dot or a bar; `Theme.toneNamed` in QML knows the names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tone {
    /// `subtle` behind `muted`.
    #[default]
    Muted,
    /// Under way, ordinary.
    Accent,
    /// Needs a look.
    Warning,
    /// Something failed.
    Danger,
}

impl Tone {
    /// The name QML knows it by.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Muted => "muted",
            Self::Accent => "accent",
            Self::Warning => "warning",
            Self::Danger => "danger",
        }
    }
}

/// What a button or a key asks for; QML sends the name back when it is pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// **Add account**.
    AddAccount,
    /// Settings.
    OpenSettings,
    /// Esc and Alt+Left: back, or stop what the page is doing.
    Back,
    /// F5, **Try again** on the account page and its Storage card.
    CheckNow,
    /// **Unlock**: ask the password store to unlock its keyring.
    Unlock,
    /// **Try again** on the page "my-drive can't load your accounts".
    LoadAccounts,
    /// **Sign in** on the account page.
    SignIn,
    /// **Sign in with the built-in ID**.
    SignInBuiltIn,
    /// **Change client ID…**, **Use your own client ID…**, for the account shown.
    ChangeClientId,
    /// **Sign in with browser** and **Try again** in a sign-in.
    StartSignIn,
    /// **Cancel** in a sign-in: this attempt only.
    CancelAttempt,
    /// **Cancel setup**.
    CancelSetup,
    /// **Copy sign-in address**.
    CopySignInAddress,
    /// **Open it again**.
    OpenSignInAddress,
    /// **Show account** on "already added".
    ShowAccount,
    /// **Copy details** of the error on screen.
    CopyDetails,
    /// **Copy a request for your administrator**.
    CopyRequest,
    /// **How to create one**.
    ClientIdHelp,
    /// The redirect address beside a client ID field.
    CopyRedirectUri,
    /// **Use the built-in ID** in the client ID dialog.
    UseBuiltInId,
    /// **Back** to the field of the client ID dialog.
    EditClientId,
    /// **Sign out**, confirmed; **Try again** in the sign-out dialog.
    SignOut,
    /// **Remove anyway**.
    RemoveAnyway,
    /// **Cancel**, **Close** and Esc in a dialog.
    CloseDialog,
    /// Ctrl+?.
    Shortcuts,
    /// **Source code**.
    OpenSource,
    /// **Report a problem**.
    ReportProblem,
}

impl Action {
    /// Every action.
    pub const ALL: &'static [Self] = &[
        Self::AddAccount,
        Self::OpenSettings,
        Self::Back,
        Self::CheckNow,
        Self::Unlock,
        Self::LoadAccounts,
        Self::SignIn,
        Self::SignInBuiltIn,
        Self::ChangeClientId,
        Self::StartSignIn,
        Self::CancelAttempt,
        Self::CancelSetup,
        Self::CopySignInAddress,
        Self::OpenSignInAddress,
        Self::ShowAccount,
        Self::CopyDetails,
        Self::CopyRequest,
        Self::ClientIdHelp,
        Self::CopyRedirectUri,
        Self::UseBuiltInId,
        Self::EditClientId,
        Self::SignOut,
        Self::RemoveAnyway,
        Self::CloseDialog,
        Self::Shortcuts,
        Self::OpenSource,
        Self::ReportProblem,
    ];

    /// The name QML sends.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::AddAccount => "addAccount",
            Self::OpenSettings => "openSettings",
            Self::Back => "back",
            Self::CheckNow => "checkNow",
            Self::Unlock => "unlock",
            Self::LoadAccounts => "loadAccounts",
            Self::SignIn => "signIn",
            Self::SignInBuiltIn => "signInBuiltIn",
            Self::ChangeClientId => "changeClientId",
            Self::StartSignIn => "startSignIn",
            Self::CancelAttempt => "cancelAttempt",
            Self::CancelSetup => "cancelSetup",
            Self::CopySignInAddress => "copySignInAddress",
            Self::OpenSignInAddress => "openSignInAddress",
            Self::ShowAccount => "showAccount",
            Self::CopyDetails => "copyDetails",
            Self::CopyRequest => "copyRequest",
            Self::ClientIdHelp => "clientIdHelp",
            Self::CopyRedirectUri => "copyRedirectUri",
            Self::UseBuiltInId => "useBuiltInId",
            Self::EditClientId => "editClientId",
            Self::SignOut => "signOut",
            Self::RemoveAnyway => "removeAnyway",
            Self::CloseDialog => "closeDialog",
            Self::Shortcuts => "shortcuts",
            Self::OpenSource => "openSource",
            Self::ReportProblem => "reportProblem",
        }
    }

    /// The action QML names, if it is one.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|action| action.name() == name)
    }
}

/// A button: what it reads and what it asks for. An empty text is no button.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Button {
    /// The words on it.
    pub text: String,
    /// What it asks for.
    pub action: Option<Action>,
    /// Its work is under way: a spinner, and it cannot be pressed.
    pub busy: bool,
}

impl Button {
    /// A button reading `text` that asks for `action`.
    #[must_use]
    pub fn new(text: &str, action: Action) -> Self {
        Self {
            text: text.to_owned(),
            action: Some(action),
            busy: false,
        }
    }

    /// The same button, `busy` or not.
    #[must_use]
    pub fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }

    fn record(&self) -> Record {
        vec![
            ("text", (&self.text).into()),
            ("action", self.action.map_or("", Action::name).into()),
            ("busy", self.busy.into()),
        ]
    }
}

/// Which page fills the window once the daemon answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Screen {
    /// The accounts are being read: the Connecting page stays.
    #[default]
    Loading,
    /// "my-drive can't load your accounts".
    Unavailable,
    /// The first run.
    Welcome,
    /// The add-account flow.
    AddAccount,
    /// An account's page.
    Account,
    /// Settings.
    Settings,
}

impl Screen {
    /// The name QML knows it by.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Loading => "loading",
            Self::Unavailable => "unavailable",
            Self::Welcome => "welcome",
            Self::AddAccount => "addAccount",
            Self::Account => "account",
            Self::Settings => "settings",
        }
    }
}

/// The page "my-drive can't load your accounts" (DESIGN §4.5).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UnavailableView {
    /// "Details: {message}".
    pub detail: String,
    /// **Try again** is under way.
    pub retrying: bool,
}

impl UnavailableView {
    /// For QML.
    #[must_use]
    pub fn record(&self) -> Record {
        vec![
            ("detail", (&self.detail).into()),
            ("retrying", self.retrying.into()),
        ]
    }
}

/// The Storage card, and the Storage row of Settings (DESIGN §5.5).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StorageView {
    /// The figure, or the sentence in its place; empty until the daemon has said anything.
    pub figure: String,
    /// `figure` is a figure, not "Checking storage…" or "Couldn't check your storage.".
    pub known: bool,
    /// The first check runs: a spinner beside "Checking storage…".
    pub first_check: bool,
    /// How much of the bar is filled, 0 to 1; `None` draws no bar.
    pub filled: Option<f64>,
    /// The bar's colour.
    pub tone: Tone,
    /// The bar's value in words, for a screen reader.
    pub value_text: String,
    /// The state line; empty for none.
    pub state: String,
    /// The caption when Microsoft gives no limit; empty otherwise.
    pub note: String,
    /// The freshness line; empty for none.
    pub freshness: String,
    /// **Try again** shows beside the freshness line.
    pub retry: Button,
    /// The level, for announcing a change of it: empty while nothing needs a word.
    pub level: &'static str,
}

impl StorageView {
    /// For QML.
    #[must_use]
    pub fn record(&self) -> Record {
        vec![
            ("figure", (&self.figure).into()),
            ("known", self.known.into()),
            ("firstCheck", self.first_check.into()),
            ("bar", self.filled.is_some().into()),
            ("filled", self.filled.unwrap_or_default().into()),
            ("tone", self.tone.name().into()),
            ("valueText", (&self.value_text).into()),
            ("state", (&self.state).into()),
            ("note", (&self.note).into()),
            ("freshness", (&self.freshness).into()),
            ("retry", self.retry.record().into()),
            ("level", self.level.into()),
        ]
    }
}

/// An account's page: its identity line and status header (DESIGN §5.1, §15.5).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AccountView {
    /// The account's id, so a page knows when another account shows.
    pub id: String,
    /// Its name.
    pub name: String,
    /// "{email} · personal account".
    pub identity: String,
    /// The status is known: the header shows.
    pub ready: bool,
    /// The circle's icon.
    pub icon: &'static str,
    /// The circle's tone.
    pub tone: Tone,
    /// The title.
    pub title: String,
    /// The detail line.
    pub detail: String,
    /// The secondary button.
    pub secondary: Button,
    /// The primary button.
    pub primary: Button,
    /// **Report a problem** shows beside **Show details**.
    pub report: bool,
    /// What **Show details** opens; empty for no expander.
    pub details: String,
}

impl AccountView {
    /// For QML.
    #[must_use]
    pub fn record(&self) -> Record {
        vec![
            ("id", (&self.id).into()),
            ("name", (&self.name).into()),
            ("identity", (&self.identity).into()),
            ("ready", self.ready.into()),
            ("icon", self.icon.into()),
            ("tone", self.tone.name().into()),
            ("title", (&self.title).into()),
            ("detail", (&self.detail).into()),
            ("secondary", self.secondary.record().into()),
            ("primary", self.primary.record().into()),
            ("report", self.report.into()),
            ("details", (&self.details).into()),
        ]
    }
}

/// Where a sign-in stands (DESIGN §7.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SignInStage {
    /// Nothing runs: **Sign in with browser**, or the field of the client ID dialog.
    #[default]
    Ready,
    /// The daemon checks the password store and opens the browser.
    Starting,
    /// The user signs in in the browser.
    Waiting,
    /// The password store shows its own window.
    Keyring,
    /// It ended without a sign-in.
    Error,
}

impl SignInStage {
    /// The name QML knows it by.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Starting => "starting",
            Self::Waiting => "waiting",
            Self::Keyring => "keyring",
            Self::Error => "error",
        }
    }
}

/// A sign-in, on the Sign in page or in a dialog.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each says whether one part of the page shows; they are what QML draws, not a state"
)]
pub struct SignInView {
    /// Where it stands.
    pub stage: SignInStage,
    /// The error's icon; empty for no circle.
    pub icon: &'static str,
    /// The circle's tone.
    pub tone: Tone,
    /// The title.
    pub title: String,
    /// The body.
    pub body: String,
    /// The spinner's accessible name; empty for no spinner.
    pub spinner: &'static str,
    /// The sign-in address can be copied and opened again.
    pub address: bool,
    /// No browser opened, so copying the address is the primary action.
    pub address_first: bool,
    /// The line under **Cancel**; empty for none.
    pub note: &'static str,
    /// **Cancel** shows: it stops this attempt.
    pub cancel: bool,
    /// The secondary action of an error.
    pub secondary: Button,
    /// The primary action.
    pub primary: Button,
    /// **Report a problem** shows.
    pub report: bool,
    /// What **Show details** opens; empty for no expander.
    pub details: String,
    /// The Advanced section shows (on the page only).
    pub advanced: bool,
    /// The Advanced section opens by itself.
    pub advanced_open: bool,
    /// The client ID typed so far.
    pub client_id: String,
}

impl SignInView {
    /// For QML.
    #[must_use]
    pub fn record(&self) -> Record {
        vec![
            ("stage", self.stage.name().into()),
            ("icon", self.icon.into()),
            ("tone", self.tone.name().into()),
            ("title", (&self.title).into()),
            ("body", (&self.body).into()),
            ("spinner", self.spinner.into()),
            ("address", self.address.into()),
            ("addressFirst", self.address_first.into()),
            ("note", self.note.into()),
            ("cancel", self.cancel.into()),
            ("secondary", self.secondary.record().into()),
            ("primary", self.primary.record().into()),
            ("report", self.report.into()),
            ("details", (&self.details).into()),
            ("advanced", self.advanced.into()),
            ("advancedOpen", self.advanced_open.into()),
            ("clientId", (&self.client_id).into()),
        ]
    }
}

/// Which dialog is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DialogKind {
    /// None.
    #[default]
    None,
    /// "Sign in to {account}".
    SignIn,
    /// "Use your own client ID".
    ClientId,
    /// The same, to read only.
    ClientIdHelp,
    /// "Sign out of {account}?" and what follows.
    SignOut,
    /// "Keyboard shortcuts".
    Shortcuts,
    /// "my-drive's background service refused this".
    Refused,
}

impl DialogKind {
    /// The name QML knows it by.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::None => "",
            Self::SignIn => "signIn",
            Self::ClientId => "clientId",
            Self::ClientIdHelp => "clientIdHelp",
            Self::SignOut => "signOut",
            Self::Shortcuts => "shortcuts",
            Self::Refused => "refused",
        }
    }
}

/// The open dialog.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DialogView {
    /// Which one.
    pub kind: DialogKind,
    /// The title.
    pub title: String,
    /// The body.
    pub body: String,
    /// The line under the body or the field; empty for none.
    pub note: String,
    /// The redirect address of the client ID dialogs.
    pub redirect_uri: String,
    /// The account's own client ID is set, so **Use the built-in ID** shows.
    pub built_in: bool,
    /// The spinner's accessible name; empty for no spinner.
    pub spinner: &'static str,
    /// **Cancel** (or **Close**).
    pub cancel: Button,
    /// **Back**, from an error to the field of the client ID dialog.
    pub back: Button,
    /// The quiet, destructive action.
    pub destructive: Button,
    /// The action, primary.
    pub primary: Button,
    /// The action is destructive: a danger button that Enter does not press by itself.
    pub danger: bool,
    /// **Report a problem** shows.
    pub report: bool,
    /// What **Show details** opens; empty for no expander.
    pub details: String,
}

impl DialogView {
    /// For QML.
    #[must_use]
    pub fn record(&self) -> Record {
        vec![
            ("kind", self.kind.name().into()),
            ("title", (&self.title).into()),
            ("body", (&self.body).into()),
            ("note", (&self.note).into()),
            ("redirectUri", (&self.redirect_uri).into()),
            ("builtIn", self.built_in.into()),
            ("spinner", self.spinner.into()),
            ("cancel", self.cancel.record().into()),
            ("back", self.back.record().into()),
            ("destructive", self.destructive.record().into()),
            ("primary", self.primary.record().into()),
            ("danger", self.danger.into()),
            ("report", self.report.into()),
            ("details", (&self.details).into()),
        ]
    }
}

/// One account, in the sidebar and in Settings › Accounts.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Row {
    /// Its id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// The avatar's letter.
    pub initial: String,
    /// The sidebar's second line.
    pub state: String,
    /// The dot's tone.
    pub dot: Tone,
    /// "{name}, OneDrive, {state}".
    pub accessible: String,
    /// "{email} · personal account".
    pub identity: String,
    /// The Storage row.
    pub storage: StorageView,
    /// "Built-in", or the account's own client ID.
    pub client_id: String,
    /// Its name once everything sent and still to be sent is done; what Esc gives back.
    pub given_name: String,
    /// Why the name typed last was not taken; empty when it was.
    pub name_error: &'static str,
}

/// The sentence at the bottom of the window. It stays until QML says that it has been shown,
/// whatever happens to the page meanwhile.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Toast {
    /// Another number for every sentence; 0 when there is none.
    pub serial: u32,
    /// What it says.
    pub text: String,
    /// Another one waits for its turn.
    pub waiting: bool,
}

impl Toast {
    /// For QML.
    #[must_use]
    pub fn record(&self) -> Record {
        vec![
            ("serial", f64::from(self.serial).into()),
            ("text", (&self.text).into()),
            ("waiting", self.waiting.into()),
        ]
    }
}

/// Something that happens once: QML acts when the number changes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Once<T> {
    /// Counts up with each one; 0 before the first.
    pub serial: u32,
    /// What it carries.
    pub value: T,
}

impl<T> Once<T> {
    /// The next one, carrying `value`.
    pub fn send(&mut self, value: T) {
        self.serial = self.serial.wrapping_add(1).max(1);
        self.value = value;
    }
}

/// Everything the window shows while the daemon runs.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct View {
    /// The page.
    pub screen: Screen,
    /// The sidebar shows.
    pub sidebar: bool,
    /// The accounts, in the order added.
    pub rows: Vec<Row>,
    /// The selected account's row.
    pub current: Option<usize>,
    /// The page of accounts that could not be loaded.
    pub unavailable: UnavailableView,
    /// The account page.
    pub account: AccountView,
    /// Its Storage card.
    pub storage: StorageView,
    /// The sign-in of the add-account flow or of the open dialog.
    pub sign_in: SignInView,
    /// The open dialog.
    pub dialog: DialogView,
    /// The Settings tab: 0 Accounts, 1 About.
    pub tab: usize,
    /// "The background service is version …" on the About tab; empty when it is the window's.
    pub service: String,
    /// The toast to show now.
    pub toast: Toast,
    /// After an account left from Settings: the card whose Name field takes the focus.
    pub focus_card: Once<usize>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_action_is_read_back_from_its_name() {
        let mut names = std::collections::HashSet::new();
        for action in Action::ALL {
            assert_eq!(Action::from_name(action.name()), Some(*action));
            assert!(names.insert(action.name()));
        }
        assert_eq!(Action::from_name(""), None);
        assert_eq!(Action::from_name("quit"), None);
    }

    #[test]
    fn a_thing_that_happens_twice_has_two_numbers() {
        let mut card = Once::default();
        assert_eq!(card.serial, 0);
        card.send("Signed in".to_owned());
        card.send("Signed in".to_owned());
        assert_eq!(card.serial, 2);
        card.serial = u32::MAX;
        card.send(String::new());
        assert_eq!(card.serial, 1, "never 0 again");
    }
}
