//! The values the daemon's interface carries, shared by the daemon and its clients.
//!
//! Choices are D-Bus strings (`s`) in snake case, never numbers, so a client can log and compare
//! them; a value a client does not know (a newer daemon) reads as the `Unknown` variant instead
//! of failing the whole answer. Records whose fields vary by case (an account's status, a sign-in
//! error) are dictionaries (`a{sv}`, as the portals and NetworkManager use them), so a later
//! version can add a key without a new interface name; a key that is absent is `None`.
//!
//! Nothing here holds a token, a pre-authenticated address or file contents (ARCHITECTURE §4).

use serde::{Deserialize, Serialize};
use zbus::{DeserializeDict, SerializeDict, Type};

mod syncing;

pub use syncing::*;

/// The one provider in phase 1.
pub const PROVIDER_ONEDRIVE: &str = "onedrive";

/// The provider's name as the window shows it.
pub const PROVIDER_ONEDRIVE_NAME: &str = "OneDrive";

/// The longest account id, sign-in id or sign-out id the daemon hands out or accepts, in bytes.
pub const ID_MAX: usize = 64;

/// Whether `id` has the shape of an id the daemon hands out (accounts, sign-ins, sign-outs): 32
/// lowercase hexadecimal digits, a random 128-bit value. Anything else is refused before it is
/// looked up, so no text from a caller reaches a log or a map unchecked.
#[must_use]
pub fn is_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Personal or work or school.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum AccountKind {
    /// A personal Microsoft account.
    Personal,
    /// A work or school account of an organisation.
    Work,
    /// A kind this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// The state an account is in, as the sidebar and the account page show it (DESIGN §5.2,
/// §5.6, §15.4). When several hold, the daemon sends the one DESIGN §5.2 and §5.6 put first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum AccountState {
    /// Signed in, no folder chosen yet ("Setup not finished"; in M1 "Not syncing yet").
    SetupNotFinished,
    /// The account's saved sign-in cannot be used: Microsoft ended it or refuses it, it belongs
    /// to another account, or it is gone from the password store; [`StatusReason`] says which.
    SignedOut,
    /// The keyring is locked, or the password store shows no keyring at all.
    KeyringLocked,
    /// The password store is missing, not answering or cannot encrypt; [`StatusReason`] says
    /// which.
    SecretStoreMissing,
    /// The password store has keyrings but none is the default.
    NoDefaultKeyring,
    /// The same person's OneDrive was replaced by another drive. Only for an account with a
    /// folder: an account without one takes the new drive without asking (DESIGN §5.2).
    DriveReplaced,
    /// Nothing syncs before the user has answered what `SafetyStops` lists.
    SafetyStop,
    /// A newer my-drive wrote the account's state database.
    DatabaseNewer,
    /// The state database cannot be used; `AccountProblem` has the details.
    Database,
    /// my-drive's record of the account was lost ([`AccountStatus::notice`]): the user has to finish
    /// the setup again (`FinishSetup`) before anything syncs.
    SetupAgain,
    /// The sync folder cannot be used ([`AccountStatus::folder_problem`]).
    FolderProblem,
    /// The disk of the sync folder is full, or nearly so. Looked at again by itself.
    DiskFull,
    /// OneDrive cannot be asked now ([`AccountStatus::problem`]).
    Waiting,
    /// The user paused syncing (`Pause`).
    Paused,
    /// Microsoft cannot be reached.
    Offline,
    /// Nothing can be said of the files yet ([`AccountStatus::phase`]).
    GettingReady,
    /// Files are on their way (`SyncProgress`).
    Syncing,
    /// Both sides are in step, but for what `SyncIssues` counts.
    UpToDate,
    /// A state this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// Why an account is in its state, for the states that have more than one cause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum StatusReason {
    /// [`AccountState::SignedOut`]: Microsoft ended the sign-in (expired, revoked, password
    /// changed, consent withdrawn).
    Ended,
    /// [`AccountState::SignedOut`]: the saved sign-in belongs to another account; it is not
    /// used again.
    AccountMismatch,
    /// [`AccountState::SignedOut`]: the password store answers but holds no sign-in for the
    /// account (deleted there, or kept in a keyring that is no longer the default). Not kept
    /// across restarts: it may come back with its keyring.
    Missing,
    /// [`AccountState::SignedOut`]: the organisation now requires its administrator to approve
    /// the app (`admin_consent_required`).
    AdminConsentRequired,
    /// [`AccountState::SignedOut`]: a policy of the organisation blocks the sign-in
    /// (`blocked_by_policy`).
    BlockedByPolicy,
    /// [`AccountState::SignedOut`]: the sign-in no longer grants a permission my-drive needs
    /// (`permissions_not_granted`).
    PermissionsNotGranted,
    /// [`AccountState::SignedOut`]: Microsoft refuses the app registration the sign-in was
    /// issued to (`invalid_client`, `unauthorized_client`: a user's own client ID deleted or
    /// changed), or answers the refresh with another lasting error.
    ClientRefused,
    /// [`AccountState::SecretStoreMissing`]: no Secret Service runs and none can be started.
    NotRunning,
    /// [`AccountState::SecretStoreMissing`]: it went away, did not answer in time, refused or
    /// broke the protocol.
    NotAnswering,
    /// [`AccountState::SecretStoreMissing`]: it takes only unencrypted sessions.
    NoEncryption,
    /// A reason this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// One account in the sidebar's order: `ListAccounts`' answer (DESIGN §7.8, §15.8).
#[derive(Debug, Clone, PartialEq, Eq, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct AccountSummary {
    /// The account's id: 32 hexadecimal digits, never reused.
    pub id: String,
    /// The name the user sees ("Personal", the organisation's name), 1 to 64 characters.
    pub name: String,
    /// The provider's id ([`PROVIDER_ONEDRIVE`]).
    pub provider: String,
    /// Personal or work or school.
    pub kind: AccountKind,
    /// The e-mail address (or user principal name) Microsoft gives for the account.
    pub email: String,
    /// The account's state.
    pub state: AccountState,
    /// Whether the account has a sync folder. It stays true while the setup has to be done again.
    pub setup_finished: bool,
}

/// What the account page's status header shows: `AccountStatus`' answer (DESIGN §5.4, §5.6). The keys
/// about syncing are absent where they have nothing to say, and with a daemon older than M3, which a
/// window updated while it runs may meet.
#[derive(Debug, Clone, PartialEq, Eq, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct AccountStatus {
    /// The state.
    pub state: AccountState,
    /// Why, for [`AccountState::SignedOut`] and [`AccountState::SecretStoreMissing`].
    pub reason: Option<StatusReason>,
    /// The account's e-mail address, for the detail line ("Microsoft ended the sign-in for
    /// {email}").
    pub email: String,
    /// For [`AccountState::GettingReady`]: what is being done.
    pub phase: Option<Phase>,
    /// For [`AccountState::FolderProblem`]: what is wrong.
    pub folder_problem: Option<FolderProblem>,
    /// For [`AccountState::Waiting`]: [`TreeProblem::Throttled`], [`TreeProblem::Provider`],
    /// [`TreeProblem::DriveNotFound`], [`TreeProblem::ChangesUnreadable`] or
    /// [`TreeProblem::ListedTooOften`].
    pub problem: Option<TreeProblem>,
    /// For [`AccountState::SetupAgain`]: what happened to my-drive's record of the account.
    pub notice: Option<TreeNotice>,
    /// When the daemon tries again by itself, in seconds since 1970, for a state that waits.
    pub retry_at: Option<i64>,
    /// When both sides were last found in step, in seconds since 1970; kept over restarts.
    pub last_sync: Option<i64>,
    /// Files that do not sync before the user does something ([`IssueSection::Fix`]).
    pub files_to_fix: Option<u64>,
    /// Files my-drive tries again by itself ([`IssueSection::Waiting`]).
    pub files_waiting: Option<u64>,
}

impl AccountStatus {
    /// The status of an account in `state` of which nothing more is said.
    #[must_use]
    pub fn new(state: AccountState, email: String) -> Self {
        Self {
            state,
            reason: None,
            email,
            phase: None,
            folder_problem: None,
            problem: None,
            notice: None,
            retry_at: None,
            last_sync: None,
            files_to_fix: None,
            files_waiting: None,
        }
    }
}

/// How full the account's OneDrive is, decided by the daemon (DESIGN §5.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum StorageLevel {
    /// Under 90 % used.
    Normal,
    /// 90 % or more used, or Microsoft says `nearing` or `critical`.
    NearlyFull,
    /// Nothing left and not over, or Microsoft says `exceeded` while used is at most the total.
    Full,
    /// More used than the total.
    Over,
    /// Microsoft gives no total, or 0.
    NoLimit,
    /// A level this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// Why the last storage check failed or cannot run (DESIGN §5.5, "Reasons").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum StorageError {
    /// Microsoft could not be reached.
    Offline,
    /// Microsoft asked to wait; the daemon tries again by itself.
    Throttled,
    /// Microsoft answered with an error, or an answer that could not be read.
    Provider,
    /// The account is signed out.
    NeedsSignIn,
    /// The keyring is locked.
    KeyringLocked,
    /// The password store is missing, not answering or cannot encrypt.
    NoSecretStore,
    /// The password store has no default keyring.
    NoDefaultKeyring,
    /// The OneDrive was replaced (accounts with a folder only; never in M1).
    DriveReplaced,
    /// A reason this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// The Storage card: `AccountStorage`' answer (DESIGN §5.4, §5.5).
#[derive(Debug, Clone, PartialEq, Eq, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct AccountStorage {
    /// Bytes used, including the recycle bin; absent when the storage was never checked.
    pub used: Option<u64>,
    /// The drive's size in bytes; absent when Microsoft reports none.
    pub total: Option<u64>,
    /// How full it is.
    pub level: StorageLevel,
    /// When the last check succeeded, in seconds since 1970 (UTC).
    pub updated_at: Option<i64>,
    /// Whether a check runs now.
    pub checking: bool,
    /// Why the last check failed or cannot run; absent when it succeeded.
    pub last_error: Option<StorageError>,
}

/// What Settings › Accounts shows besides the name and the storage: `AccountDetails`' answer
/// (DESIGN §9.7, §15.8).
#[derive(Debug, Clone, PartialEq, Eq, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct AccountDetails {
    /// The client (application) id the account signs in with, `xxxxxxxx-xxxx-…`.
    pub client_id: String,
    /// Whether it is my-drive's built-in one; otherwise the user's own.
    pub builtin_client_id: bool,
    /// The full path of the sync folder; absent while the account has none.
    pub path: Option<String>,
}

/// What stands behind a state that comes from an error: `AccountProblem`'s answer, for the
/// status header's **Show details** and the signed-out rows' buttons (DESIGN §5.2, §5.4).
/// Own-only, as it carries Microsoft's messages. Keys with nothing to say are absent.
#[derive(Debug, Clone, PartialEq, Eq, Default, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct AccountProblem {
    /// Plain text for **Show details**, first line "my-drive error: {code}": for every state
    /// that comes from an error. Absent when the state is none, or when it was recorded by a
    /// my-drive that kept no details.
    pub details: Option<String>,
    /// The organisation's display name, for a work or school account whose name is known.
    pub organisation: Option<String>,
    /// For [`StatusReason::AdminConsentRequired`] only: the address an administrator approves
    /// my-drive at, built from fixed parts and validated GUIDs (DESIGN §7.3).
    pub admin_consent_address: Option<String>,
}

/// What the password store can do right now (`CheckSecretStore`, DESIGN §7.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum SecretStoreAvailability {
    /// It runs, its default keyring is unlocked.
    Available,
    /// The default keyring, or an item that may be ours, is locked.
    Locked,
    /// It shows no keyring at all; the daemon asks it to create one when a sign-in needs it.
    NoKeyring,
    /// It has keyrings but none is the default.
    NoDefaultKeyring,
    /// It is missing, not answering or cannot encrypt; the reason says which.
    Missing,
    /// A value this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// `CheckSecretStore`' answer.
#[derive(Debug, Clone, PartialEq, Eq, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct SecretStoreState {
    /// What the store can do.
    pub state: SecretStoreAvailability,
    /// For [`SecretStoreAvailability::Missing`]: [`StatusReason::NotRunning`],
    /// [`StatusReason::NotAnswering`] or [`StatusReason::NoEncryption`].
    pub reason: Option<StatusReason>,
}

/// The pages of the window `ReportView` names (DESIGN §4.5, §15.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum Page {
    /// The welcome page.
    Welcome,
    /// The add-account flow.
    AddAccount,
    /// An account's page.
    Account,
    /// Settings.
    Settings,
    /// An account's safety stop.
    SafetyStop,
    /// An account's files that can't sync.
    Files,
    /// An account's activity.
    Activity,
    /// An account's conflicts.
    Conflicts,
    /// An account's folders to choose.
    ChooseFolders,
}

/// What `SignOut` does when the password store cannot delete the sign-in (DESIGN §9.4, §9.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum WhenStoreUnreachable {
    /// Change nothing and say why: the dialog offers **Try again** and **Remove anyway**.
    Refuse,
    /// **Remove anyway**: remove the account now and delete its sign-in the next time the store
    /// answers.
    Defer,
}

/// The stable codes of sign-in errors (DESIGN §7.3, "Which row shows"). A window must accept
/// codes it does not know: a newer daemon may send one.
pub mod codes {
    /// The password store is missing, not answering or cannot encrypt (`reason` says which).
    pub const NO_SECRET_STORE: &str = "no_secret_store";
    /// The user dismissed the unlock prompt, or the keyring stayed locked.
    pub const KEYRING_STILL_LOCKED: &str = "keyring_still_locked";
    /// The user closed the store's window that would create a keyring.
    pub const NO_KEYRING_OPEN: &str = "no_keyring_open";
    /// The store has keyrings but none is the default.
    pub const NO_DEFAULT_KEYRING: &str = "no_default_keyring";
    /// The organisation must approve my-drive.
    pub const ADMIN_CONSENT_REQUIRED: &str = "admin_consent_required";
    /// The organisation's policy blocked the sign-in.
    pub const BLOCKED_BY_POLICY: &str = "blocked_by_policy";
    /// The user cancelled on Microsoft's page.
    pub const CANCELLED_BY_USER: &str = "cancelled_by_user";
    /// The sign-in page waited 10 minutes.
    pub const TIMED_OUT: &str = "timed_out";
    /// Microsoft could not be reached.
    pub const OFFLINE: &str = "offline";
    /// Microsoft asked to wait longer than the daemon waits by itself.
    pub const THROTTLED: &str = "throttled";
    /// The sign-in did not grant every permission.
    pub const PERMISSIONS_NOT_GRANTED: &str = "permissions_not_granted";
    /// The account is already added.
    pub const ALREADY_ADDED: &str = "already_added";
    /// Signing in again as another account.
    pub const DIFFERENT_ACCOUNT: &str = "different_account";
    /// A work or school account without a OneDrive yet.
    pub const NO_DRIVE: &str = "no_drive";
    /// Microsoft's answer could not be read.
    pub const INVALID_RESPONSE: &str = "invalid_response";
    /// Something on this computer failed.
    pub const LOCAL_FAILURE: &str = "local_failure";
    /// Microsoft answered with an error not singled out.
    pub const PROVIDER_ERROR: &str = "provider_error";
    /// The attempt was cancelled here (`CancelSignIn`, the window closed, the daemon stopping).
    pub const ABORTED: &str = "aborted";
}

/// Why a sign-in failed, sent as `{code, details, …}` (DESIGN §7.3, §7.8): `code` picks the
/// window's row, `details` is the plain text behind **Show details**, whose first line is always
/// "my-drive error: {code}". The other keys are present only for the codes that carry them.
#[derive(Debug, Clone, PartialEq, Eq, Default, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct SignInError {
    /// One of [`codes`], or a code a newer daemon added.
    pub code: String,
    /// Plain text for **Show details**; text from Microsoft is shown as plain text.
    pub details: String,
    /// `no_secret_store`: [`StatusReason::NotRunning`], [`StatusReason::NotAnswering`] or
    /// [`StatusReason::NoEncryption`].
    pub reason: Option<StatusReason>,
    /// `admin_consent_required`: the organisation's name, from a structured field only.
    pub organisation: Option<String>,
    /// `admin_consent_required`: the address built from fixed parts and validated GUIDs.
    pub admin_consent_address: Option<String>,
    /// `throttled`: when Microsoft's wait ends, in seconds since 1970, when it gave one.
    pub retry_at: Option<i64>,
    /// `permissions_not_granted`: the missing scopes (`Files.ReadWrite.All`, `User.Read`).
    pub missing: Option<Vec<String>>,
    /// `already_added`: the id of the account that is already added (DESIGN §15.8's
    /// `account_id`).
    pub account_id: Option<String>,
    /// `different_account`: the e-mail address of the account that signed in instead.
    pub other_email: Option<String>,
    /// `no_drive`: the account's e-mail address.
    pub email: Option<String>,
}

/// A step of a sign-in, as `SignInProgress` sends it (DESIGN §7.8, §15.8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInStep {
    /// Checking the password store before the browser opens.
    CheckingStore,
    /// The keyring is locked; the store's own unlock window is open ("Unlock your keyring").
    WaitingForKeyring,
    /// The store has no keyring; it was asked to create one ("Set up your keyring").
    CreatingKeyring,
    /// A sign-in page on `host` opened in the browser.
    BrowserOpened {
        /// The page's host, `login.microsoftonline.com`.
        host: String,
    },
    /// No browser could be opened: the window offers the address to copy (`SignInAddress`).
    BrowserFailed,
    /// Signed in: the account exists (added or signed in again).
    Succeeded {
        /// Its id.
        account: String,
    },
    /// The attempt ended without a sign-in.
    Failed(SignInError),
    /// A step this version does not know (sent by a newer daemon); the name it had.
    Unknown(String),
}

/// The keys `SignInProgress` sends with a step: `host` for `browser_opened`, `account_id` for
/// `succeeded`, the [`SignInError`] keys for `failed` (DESIGN §15.8).
#[derive(Debug, Clone, PartialEq, Eq, Default, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct StepData {
    /// `browser_opened`: the page's host.
    pub host: Option<String>,
    /// `succeeded`: the account's id; `failed` with `already_added`: the account already added
    /// ([`SignInError::account_id`]).
    pub account_id: Option<String>,
    /// `failed`: [`SignInError::code`].
    pub code: Option<String>,
    /// `failed`: [`SignInError::details`].
    pub details: Option<String>,
    /// `failed`: [`SignInError::reason`].
    pub reason: Option<StatusReason>,
    /// `failed`: [`SignInError::organisation`].
    pub organisation: Option<String>,
    /// `failed`: [`SignInError::admin_consent_address`].
    pub admin_consent_address: Option<String>,
    /// `failed`: [`SignInError::retry_at`].
    pub retry_at: Option<i64>,
    /// `failed`: [`SignInError::missing`].
    pub missing: Option<Vec<String>>,
    /// `failed`: [`SignInError::other_email`].
    pub other_email: Option<String>,
    /// `failed`: [`SignInError::email`].
    pub email: Option<String>,
}

impl SignInStep {
    /// The step's name on the bus and its data.
    #[must_use]
    pub fn to_wire(&self) -> (String, StepData) {
        let name = |text: &str| text.to_owned();
        match self {
            Self::CheckingStore => (name("checking_store"), StepData::default()),
            Self::WaitingForKeyring => (name("waiting_for_keyring"), StepData::default()),
            Self::CreatingKeyring => (name("creating_keyring"), StepData::default()),
            Self::BrowserOpened { host } => (
                name("browser_opened"),
                StepData {
                    host: Some(host.clone()),
                    ..StepData::default()
                },
            ),
            Self::BrowserFailed => (name("browser_failed"), StepData::default()),
            Self::Succeeded { account } => (
                name("succeeded"),
                StepData {
                    account_id: Some(account.clone()),
                    ..StepData::default()
                },
            ),
            Self::Failed(error) => (
                name("failed"),
                StepData {
                    host: None,
                    account_id: error.account_id.clone(),
                    code: Some(error.code.clone()),
                    details: Some(error.details.clone()),
                    reason: error.reason,
                    organisation: error.organisation.clone(),
                    admin_consent_address: error.admin_consent_address.clone(),
                    retry_at: error.retry_at,
                    missing: error.missing.clone(),
                    other_email: error.other_email.clone(),
                    email: error.email.clone(),
                },
            ),
            Self::Unknown(step) => (step.clone(), StepData::default()),
        }
    }

    /// The step a `SignInProgress` signal names. A step or a field it lacks is read as well as
    /// it can: an unknown step is [`SignInStep::Unknown`], a `failed` without a code is
    /// `provider_error`.
    #[must_use]
    pub fn from_wire(step: &str, data: StepData) -> Self {
        match step {
            "checking_store" => Self::CheckingStore,
            "waiting_for_keyring" => Self::WaitingForKeyring,
            "creating_keyring" => Self::CreatingKeyring,
            "browser_opened" => Self::BrowserOpened {
                host: data.host.unwrap_or_default(),
            },
            "browser_failed" => Self::BrowserFailed,
            "succeeded" => Self::Succeeded {
                account: data.account_id.unwrap_or_default(),
            },
            "failed" => Self::Failed(SignInError {
                code: data
                    .code
                    .unwrap_or_else(|| codes::PROVIDER_ERROR.to_owned()),
                details: data.details.unwrap_or_default(),
                reason: data.reason,
                organisation: data.organisation,
                admin_consent_address: data.admin_consent_address,
                retry_at: data.retry_at,
                missing: data.missing,
                account_id: data.account_id,
                other_email: data.other_email,
                email: data.email,
            }),
            other => Self::Unknown(other.to_owned()),
        }
    }
}

/// How a sign-out ended (`SignOutProgress` with `finished`, DESIGN §9.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum SignOutResult {
    /// The account is gone; its sign-in deleted from the password store, or (with
    /// [`WhenStoreUnreachable::Defer`]) queued for deletion.
    Ok,
    /// The keyring stayed locked (the prompt was dismissed). Nothing changed.
    KeyringStillLocked,
    /// The password store is missing or not answering ([`StatusReason`]). Nothing changed.
    NoSecretStore,
    /// The password store has no default keyring. Nothing changed.
    NoDefaultKeyring,
    /// `CancelSignOut` stopped it before the sign-in was deleted. Nothing changed (the store's
    /// own window stays open; what the user answers there still counts).
    Cancelled,
    /// Something on this computer failed (the account list could not be written). Nothing
    /// changed; the details say what.
    Failed,
    /// A result this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// A step of a sign-out, as `SignOutProgress` sends it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignOutStep {
    /// The keyring is locked; the store's own unlock window is open ("Unlock your keyring").
    WaitingForKeyring,
    /// It ended.
    Finished {
        /// How.
        result: SignOutResult,
        /// For [`SignOutResult::NoSecretStore`]: [`StatusReason::NotRunning`] or
        /// [`StatusReason::NotAnswering`] (a deletion opens no encrypted session, so
        /// [`StatusReason::NoEncryption`] never comes here).
        reason: Option<StatusReason>,
        /// For [`SignOutResult::Failed`]: what failed, plain text starting "my-drive error:".
        details: Option<String>,
    },
    /// A step this version does not know (sent by a newer daemon); the name it had.
    Unknown(String),
}

/// The keys `SignOutProgress` sends with a step.
#[derive(Debug, Clone, PartialEq, Eq, Default, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct SignOutData {
    /// `finished`: the result.
    pub result: Option<SignOutResult>,
    /// `finished` with `no_secret_store`: why.
    pub reason: Option<StatusReason>,
    /// `finished` with `failed`: what failed.
    pub details: Option<String>,
}

impl SignOutStep {
    /// The step's name on the bus and its data.
    #[must_use]
    pub fn to_wire(&self) -> (String, SignOutData) {
        match self {
            Self::WaitingForKeyring => ("waiting_for_keyring".to_owned(), SignOutData::default()),
            Self::Finished {
                result,
                reason,
                details,
            } => (
                "finished".to_owned(),
                SignOutData {
                    result: Some(*result),
                    reason: *reason,
                    details: details.clone(),
                },
            ),
            Self::Unknown(step) => (step.clone(), SignOutData::default()),
        }
    }

    /// The step a `SignOutProgress` signal names; a `finished` without a result reads as
    /// [`SignOutResult::Unknown`].
    #[must_use]
    pub fn from_wire(step: &str, data: SignOutData) -> Self {
        match step {
            "waiting_for_keyring" => Self::WaitingForKeyring,
            "finished" => Self::Finished {
                result: data.result.unwrap_or(SignOutResult::Unknown),
                reason: data.reason,
                details: data.details,
            },
            other => Self::Unknown(other.to_owned()),
        }
    }
}

/// The result of `RenameAccount` (DESIGN §9.4, §9.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum RenameResult {
    /// Renamed (or the name was already that).
    Ok,
    /// Nothing is left after trimming: "Enter a name."
    Empty,
    /// More than 64 characters: "Use at most 64 characters."
    TooLong,
    /// Control or text-direction characters: "A name can't contain control or text-direction
    /// characters."
    ForbiddenCharacter,
    /// A result this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// How far the account's remote folder tree can be trusted: `FolderTreeStatus`' answer. It says
/// nothing of what is in the tree, so any admitted caller may read it.
#[derive(Debug, Clone, PartialEq, Eq, Default, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct FolderTreeStatus {
    /// The drive was listed whole at least once: there is a whole tree to show. While false the
    /// tree is what the first listing has brought so far (perhaps nothing).
    pub complete: bool,
    /// The tree is what the last check found. While false with `complete`, it is being listed
    /// again or changes are being applied, and it may be a mixture of old and new.
    pub up_to_date: bool,
    /// Whether the daemon is reading the drive now.
    pub reading: bool,
    /// When a check last found the tree up to date, in seconds since 1970; absent when none has
    /// since the daemon started.
    pub checked_at: Option<i64>,
    /// Why the last check failed or cannot run.
    pub problem: Option<TreeProblem>,
    /// When the daemon tries again by itself, in seconds since 1970, while it waits because of
    /// `problem`.
    pub retry_at: Option<i64>,
    /// Something happened to what my-drive kept about the drive, which the user has not
    /// dismissed yet (`DismissTreeNotice`).
    pub notice: Option<TreeNotice>,
    /// When that was, in seconds since 1970.
    pub notice_at: Option<i64>,
    /// Counts the tree's changes: equal numbers, equal trees.
    pub revision: u64,
}

/// Why the folder tree cannot be read now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum TreeProblem {
    /// Microsoft could not be reached.
    Offline,
    /// Microsoft asked to wait; the daemon tries again by itself.
    Throttled,
    /// Microsoft answered with an error.
    Provider,
    /// Microsoft says the drive is not there.
    DriveNotFound,
    /// Microsoft's list of changes could not be followed to its end several times in a row; the
    /// daemon rests for hours before it tries again, or until `CheckNow`.
    ChangesUnreadable,
    /// The changes keep asking for the whole drive to be listed again; the daemon rests for
    /// hours before it does, or until `CheckNow`.
    ListedTooOften,
    /// The state database on this computer cannot be used (a full disk, a permission); its log
    /// says why.
    Database,
    /// A newer my-drive wrote the state database.
    DatabaseNewer,
    /// The account is signed out.
    NeedsSignIn,
    /// The keyring is locked.
    KeyringLocked,
    /// The password store is missing, not answering or cannot encrypt.
    NoSecretStore,
    /// The password store has no default keyring.
    NoDefaultKeyring,
    /// A reason this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// What happened to the account's state database. After each, the folders the user excluded are
/// not known any more; nothing on OneDrive or in a synced folder changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum TreeNotice {
    /// It could not be read: it was set aside beside the new one, not deleted.
    Replaced,
    /// It was gone, and a new one was made.
    Lost,
    /// Another one was in its place (a copy put there by hand).
    Exchanged,
    /// Something this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// The whole tree's size and what of it is kept on this computer: `FolderTreeSummary`'s answer.
/// Every figure is absent until the drive was listed whole once; the kept ones also after the
/// excluded folders changed while the tree is not up to date, until it is again.
#[derive(Debug, Clone, PartialEq, Eq, Default, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct FolderTreeSummary {
    /// Folders, the top level's own not counted.
    pub folders: Option<u64>,
    /// Of those, the ones that are not excluded.
    pub kept_folders: Option<u64>,
    /// Files.
    pub files: Option<u64>,
    /// Of those, the ones not in an excluded folder.
    pub kept_files: Option<u64>,
    /// The files' bytes.
    pub bytes: Option<u64>,
    /// Of those, the bytes not in an excluded folder.
    pub kept_bytes: Option<u64>,
    /// How many entries `ListUnusableItems` has.
    pub unusable: Option<u64>,
    /// The tree's revision the figures are of; it may be behind [`FolderTreeStatus::revision`]
    /// while the tree is not up to date.
    pub revision: Option<u64>,
}

/// One folder of the drive with a page of its subfolders: `ListRemoteFolders`' answer.
#[derive(Debug, Clone, PartialEq, Eq, Default, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct RemoteFolderPage {
    /// The folder's id (the top level's too).
    pub id: String,
    /// Its path from the top level, one name per level; empty for the top level. Names are
    /// OneDrive's, unchanged: show them as plain text.
    pub path: Vec<String>,
    /// Whether it or a folder above it is excluded.
    pub excluded: bool,
    /// The files directly in it.
    pub files: u64,
    /// Their bytes.
    pub file_bytes: u64,
    /// Everything below it; absent until the drive was listed whole once.
    pub contents: Option<FolderContents>,
    /// A page of its subfolders, ordered by name (byte order), then id.
    pub subfolders: Vec<RemoteSubfolder>,
    /// Whether more follow: ask again with the last one's name and id.
    pub more: bool,
}

/// What is below a folder, at any depth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct FolderContents {
    /// Folders.
    pub folders: u64,
    /// Files.
    pub files: u64,
    /// The files' bytes.
    pub bytes: u64,
}

/// A subfolder in a [`RemoteFolderPage`].
#[derive(Debug, Clone, PartialEq, Eq, Default, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct RemoteSubfolder {
    /// Its id.
    pub id: String,
    /// Its name as OneDrive has it, unchanged: show it as plain text.
    pub name: String,
    /// Whether it has subfolders of its own.
    pub has_subfolders: bool,
    /// Whether it, or a folder above it, is excluded.
    pub excluded: bool,
    /// Everything below it; absent while that is not known.
    pub contents: Option<FolderContents>,
}

/// What a path names: `FindRemoteFolder`'s answer.
#[derive(Debug, Clone, PartialEq, Eq, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct FoundFolder {
    /// What was found.
    pub result: FindResult,
    /// The folder's id, for [`FindResult::Found`].
    pub id: Option<String>,
}

/// Whether a path names a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum FindResult {
    /// One folder.
    Found,
    /// Nothing.
    NotFound,
    /// Something that is not a folder.
    NotAFolder,
    /// Several items whose names differ only in upper and lower case, none of them exactly as
    /// asked.
    Ambiguous,
    /// A result this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// A page of what cannot be synced because of how OneDrive describes it: `ListUnusableItems`'
/// answer.
#[derive(Debug, Clone, PartialEq, Eq, Default, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct UnusableItemPage {
    /// The items, ordered by id.
    pub items: Vec<UnusableItem>,
    /// Whether more follow: ask again with the last one's id.
    pub more: bool,
}

/// Something on OneDrive that has no place in the tree, with everything below it.
#[derive(Debug, Clone, PartialEq, Eq, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct UnusableItem {
    /// Its id.
    pub id: String,
    /// Its name, when OneDrive gave one. It may hold any character, `/` included: show it as
    /// plain text and never use it as a path.
    pub name: Option<String>,
    /// The path of the folder it is in, when that is known.
    pub parent_path: Option<Vec<String>>,
    /// What is wrong.
    pub reason: UnusableReason,
    /// How many items are below it and held back with it.
    pub below: u64,
}

/// Why an item has no place in the tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum UnusableReason {
    /// Its name is missing, too long or holds `/` or NUL.
    Name,
    /// OneDrive does not say, or not in a usable way, which folder it is in.
    Folder,
    /// OneDrive says it is in another drive.
    OtherDrive,
    /// The folder it is in was deleted, or OneDrive never listed it.
    FolderMissing,
    /// The folders above it contain each other.
    Loop,
    /// It is too many folders deep.
    TooDeep,
    /// A reason this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// The folders the user excluded: `Selection`'s answer. Everything else is kept.
#[derive(Debug, Clone, PartialEq, Eq, Default, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct Selection {
    /// Their ids, in no meaningful order.
    pub excluded: Vec<String>,
}

/// The most entries a list call gives at once.
pub const PAGE_MAX: u32 = 500;

/// The most folders that can be excluded.
pub const EXCLUDED_MAX: usize = 10_000;

/// The longest item id accepted, in bytes (what the state database keeps at most).
pub const ITEM_ID_MAX: usize = 512;

/// The longest item name accepted, in bytes (the longest my-drive takes from OneDrive).
pub const ITEM_NAME_MAX: usize = 2048;

/// The most levels a path may have.
pub const PATH_LEVELS_MAX: usize = 2048;

/// The longest path accepted, all names together, in bytes. OneDrive allows 400 characters.
pub const PATH_BYTES_MAX: usize = 64 * 1024;

/// Whether `id` has the shape of a drive item's id: 1 to [`ITEM_ID_MAX`] bytes of visible ASCII.
#[must_use]
pub fn is_item_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= ITEM_ID_MAX && id.bytes().all(|byte| byte.is_ascii_graphic())
}

/// The longest account name, in characters (DESIGN §9.4).
pub const NAME_MAX: usize = 64;

/// Whether `c` may not appear in an account name: control characters (C0, C1, DEL), the line
/// and paragraph separators, and the characters that change text direction or hide themselves
/// (DESIGN §9.4, §14).
#[must_use]
pub fn is_forbidden_in_name(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061c}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}'
                | '\u{feff}'
        )
}

/// Checks a name for `RenameAccount`: trimmed, 1 to [`NAME_MAX`] characters, none of
/// [`is_forbidden_in_name`].
///
/// # Errors
///
/// The [`RenameResult`] that says what is wrong.
pub fn check_name(name: &str) -> Result<String, RenameResult> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(RenameResult::Empty);
    }
    if trimmed.chars().any(is_forbidden_in_name) {
        return Err(RenameResult::ForbiddenCharacter);
    }
    if trimmed.chars().count() > NAME_MAX {
        return Err(RenameResult::TooLong);
    }
    Ok(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use zbus::wire::{LE, serialized::Context, to_bytes};

    fn round_trip<T>(value: &T) -> T
    where
        T: Serialize + for<'de> Deserialize<'de> + Type,
    {
        let encoded = to_bytes(Context::new(LE, 0), value).unwrap();
        encoded.deserialize().unwrap().0
    }

    #[test]
    fn the_signatures_are_the_documented_ones() {
        assert_eq!(AccountSummary::SIGNATURE, "a{sv}");
        assert_eq!(AccountStatus::SIGNATURE, "a{sv}");
        assert_eq!(AccountStorage::SIGNATURE, "a{sv}");
        assert_eq!(AccountDetails::SIGNATURE, "a{sv}");
        assert_eq!(AccountProblem::SIGNATURE, "a{sv}");
        assert_eq!(SecretStoreState::SIGNATURE, "a{sv}");
        assert_eq!(SignInError::SIGNATURE, "a{sv}");
        assert_eq!(StepData::SIGNATURE, "a{sv}");
        assert_eq!(SignOutData::SIGNATURE, "a{sv}");
        assert_eq!(FolderTreeStatus::SIGNATURE, "a{sv}");
        assert_eq!(FolderTreeSummary::SIGNATURE, "a{sv}");
        assert_eq!(RemoteFolderPage::SIGNATURE, "a{sv}");
        assert_eq!(FoundFolder::SIGNATURE, "a{sv}");
        assert_eq!(UnusableItemPage::SIGNATURE, "a{sv}");
        assert_eq!(Selection::SIGNATURE, "a{sv}");
        assert_eq!(TreeProblem::SIGNATURE, "s");
        assert_eq!(AccountState::SIGNATURE, "s");
        assert_eq!(Page::SIGNATURE, "s");
        assert_eq!(WhenStoreUnreachable::SIGNATURE, "s");
        assert_eq!(RenameResult::SIGNATURE, "s");
    }

    #[test]
    fn a_folder_page_survives_the_bus() {
        let contents = Some(FolderContents {
            folders: 1,
            files: 2,
            bytes: 3,
        });
        let page = RemoteFolderPage {
            id: "A!1".to_owned(),
            path: vec!["Work".to_owned(), "\u{202e}x".to_owned()],
            excluded: true,
            files: 4,
            file_bytes: 5,
            contents,
            subfolders: vec![
                RemoteSubfolder {
                    id: "A!2".to_owned(),
                    name: "a\nb".to_owned(),
                    has_subfolders: true,
                    excluded: true,
                    contents,
                },
                RemoteSubfolder::default(),
            ],
            more: true,
        };
        assert_eq!(round_trip(&page), page);
        let empty = RemoteFolderPage::default();
        assert_eq!(round_trip(&empty), empty);
        let items = UnusableItemPage {
            items: vec![UnusableItem {
                id: "A!3".to_owned(),
                name: Some("a/b".to_owned()),
                parent_path: Some(Vec::new()),
                reason: UnusableReason::FolderMissing,
                below: 7,
            }],
            more: false,
        };
        assert_eq!(round_trip(&items), items);
        let status = FolderTreeStatus {
            problem: Some(TreeProblem::ChangesUnreadable),
            notice: Some(TreeNotice::Replaced),
            notice_at: Some(1),
            revision: u64::MAX,
            ..FolderTreeStatus::default()
        };
        assert_eq!(round_trip(&status), status);
    }

    #[test]
    fn item_ids_are_visible_ascii_and_bounded() {
        assert!(is_item_id("A1B2C3D4E5F6A7B!101"));
        assert!(is_item_id(&"a".repeat(ITEM_ID_MAX)));
        for bad in ["", "a b", "a\n", "é", &"a".repeat(ITEM_ID_MAX + 1)] {
            assert!(!is_item_id(bad), "{bad:?}");
        }
    }

    #[test]
    fn choices_are_snake_case_strings_and_unknown_ones_are_kept_apart() {
        let encoded = to_bytes(Context::new(LE, 0), &AccountState::SecretStoreMissing).unwrap();
        let text: String = encoded.deserialize().unwrap().0;
        assert_eq!(text, "secret_store_missing");
        let encoded = to_bytes(Context::new(LE, 0), &"from_a_newer_daemon").unwrap();
        let state: AccountState = encoded.deserialize().unwrap().0;
        assert_eq!(state, AccountState::Unknown);
    }

    #[test]
    fn every_reason_has_its_documented_name() {
        for (reason, name) in [
            (StatusReason::Ended, "ended"),
            (StatusReason::AccountMismatch, "account_mismatch"),
            (StatusReason::Missing, "missing"),
            (StatusReason::AdminConsentRequired, "admin_consent_required"),
            (StatusReason::BlockedByPolicy, "blocked_by_policy"),
            (
                StatusReason::PermissionsNotGranted,
                "permissions_not_granted",
            ),
            (StatusReason::ClientRefused, "client_refused"),
            (StatusReason::NotRunning, "not_running"),
            (StatusReason::NotAnswering, "not_answering"),
            (StatusReason::NoEncryption, "no_encryption"),
        ] {
            let encoded = to_bytes(Context::new(LE, 0), &reason).unwrap();
            let text: String = encoded.deserialize().unwrap().0;
            assert_eq!(text, name);
            let status = AccountStatus {
                reason: Some(reason),
                ..AccountStatus::new(AccountState::SignedOut, "ada@example.com".to_owned())
            };
            assert_eq!(round_trip(&status), status);
        }
    }

    #[test]
    fn a_syncing_status_survives_the_bus_and_an_older_one_is_read() {
        let status = AccountStatus {
            phase: Some(Phase::Scanning),
            folder_problem: Some(FolderProblem::DiskNotConnected),
            problem: Some(TreeProblem::Throttled),
            notice: Some(TreeNotice::Lost),
            retry_at: Some(1),
            last_sync: Some(2),
            files_to_fix: Some(3),
            files_waiting: Some(4),
            ..AccountStatus::new(AccountState::Waiting, "ada@example.com".to_owned())
        };
        assert_eq!(round_trip(&status), status);

        // What a daemon of before sent: only these keys.
        #[derive(SerializeDict, Type)]
        #[zbus(signature = "a{sv}")]
        struct Before {
            state: AccountState,
            email: String,
        }
        let before = Before {
            state: AccountState::KeyringLocked,
            email: "ada@example.com".to_owned(),
        };
        let encoded = to_bytes(Context::new(LE, 0), &before).unwrap();
        let read: AccountStatus = encoded.deserialize().unwrap().0;
        assert_eq!(read, AccountStatus::new(before.state, before.email));
    }

    #[test]
    fn records_round_trip_and_absent_keys_are_none() {
        let summary = AccountSummary {
            id: "0123456789abcdef0123456789abcdef".to_owned(),
            name: "Personal".to_owned(),
            provider: PROVIDER_ONEDRIVE.to_owned(),
            kind: AccountKind::Personal,
            email: "ada@example.com".to_owned(),
            state: AccountState::SetupNotFinished,
            setup_finished: false,
        };
        assert_eq!(round_trip(&summary), summary);
        let storage = AccountStorage {
            used: None,
            total: Some(5),
            level: StorageLevel::NoLimit,
            updated_at: None,
            checking: true,
            last_error: Some(StorageError::Offline),
        };
        assert_eq!(round_trip(&storage), storage);
        let error = SignInError {
            code: codes::PERMISSIONS_NOT_GRANTED.to_owned(),
            details: "my-drive error: permissions_not_granted\n".to_owned(),
            missing: Some(vec!["User.Read".to_owned()]),
            ..SignInError::default()
        };
        assert_eq!(round_trip(&error), error);
    }

    #[test]
    fn steps_go_to_the_wire_and_back() {
        let steps = [
            SignInStep::CheckingStore,
            SignInStep::WaitingForKeyring,
            SignInStep::CreatingKeyring,
            SignInStep::BrowserOpened {
                host: "login.microsoftonline.com".to_owned(),
            },
            SignInStep::BrowserFailed,
            SignInStep::Succeeded {
                account: "0123456789abcdef0123456789abcdef".to_owned(),
            },
            SignInStep::Failed(SignInError {
                code: codes::ALREADY_ADDED.to_owned(),
                details: "my-drive error: already_added\n".to_owned(),
                account_id: Some("0123456789abcdef0123456789abcdef".to_owned()),
                ..SignInError::default()
            }),
            SignInStep::Unknown("from_a_newer_daemon".to_owned()),
        ];
        for step in steps {
            let (name, data) = step.to_wire();
            assert_eq!(SignInStep::from_wire(&name, round_trip(&data)), step);
        }
        let steps = [
            SignOutStep::WaitingForKeyring,
            SignOutStep::Finished {
                result: SignOutResult::NoSecretStore,
                reason: Some(StatusReason::NotRunning),
                details: None,
            },
            SignOutStep::Unknown("later".to_owned()),
        ];
        for step in steps {
            let (name, data) = step.to_wire();
            assert_eq!(SignOutStep::from_wire(&name, round_trip(&data)), step);
        }
    }

    #[test]
    fn names_follow_the_design() {
        assert_eq!(check_name("  Work  "), Ok("Work".to_owned()));
        assert_eq!(check_name("   "), Err(RenameResult::Empty));
        assert_eq!(check_name(&"a".repeat(65)), Err(RenameResult::TooLong));
        assert_eq!(check_name(&"é".repeat(64)), Ok("é".repeat(64)));
        assert_eq!(
            check_name("a\u{202e}b"),
            Err(RenameResult::ForbiddenCharacter)
        );
        assert_eq!(check_name("a\nb"), Err(RenameResult::ForbiddenCharacter));
    }

    proptest! {
        #[test]
        fn a_checked_name_is_trimmed_short_and_clean(name in "\\PC{0,80}|.{0,80}") {
            match check_name(&name) {
                Ok(checked) => {
                    prop_assert_eq!(checked.trim(), checked.as_str());
                    prop_assert!(!checked.is_empty());
                    prop_assert!(checked.chars().count() <= NAME_MAX);
                    prop_assert!(!checked.chars().any(is_forbidden_in_name));
                }
                Err(RenameResult::Empty) => prop_assert!(name.trim().is_empty()),
                Err(_) => {}
            }
        }

        #[test]
        fn only_random_ids_have_the_id_shape(id in ".{0,40}") {
            let shaped = id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase());
            prop_assert_eq!(is_id(&id), shaped);
        }
    }
}
