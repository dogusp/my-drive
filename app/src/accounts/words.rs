//! The words of the account screens: which row of DESIGN's tables shows for each state, reason,
//! error and result (§5.2, §5.5, §7.3, §9.4, §15). Pure functions from what the daemon said to
//! the [`super::view`] values; the machine decides when they show.

use my_drive_ipc::types::{
    AccountDetails, AccountKind, AccountProblem, AccountState, AccountStatus, AccountStorage,
    AccountSummary, RenameResult, SignInError, SignOutResult, StatusReason, StorageError,
    StorageLevel, codes,
};

use super::{
    format::{Clock, Rounding, ago, size, wait_end},
    view::{AccountView, Action, Button, SignInStage, SignInView, StorageView, Tone},
};
use crate::text::{details_from_outside, from_outside, isolated};

/// The line under **Cancel** while the password store's window is open (DESIGN §7.3).
pub const KEYRING_NOTE: &str = "If you cancel, your desktop's window stays open; close it there.";

/// What a field says of a text that is no client ID (DESIGN §7.3).
pub const NOT_A_CLIENT_ID: &str =
    "That isn't a client ID. It looks like 1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6f.";

const TRY_AGAIN: &str = "Try again";
const COPY_DETAILS: &str = "Copy details";
const COPY_REQUEST: &str = "Copy a request for your administrator";

// The icons, by their file names in Lucide 1.92 (DESIGN writes their aliases `shield-alert`,
// `triangle-alert` and `circle-alert`).
const CLOUD: &str = "cloud";
const KEY: &str = "key-round";
const SIGN_IN: &str = "log-in";
const SHIELD: &str = "shield-exclamation-point";
const TRIANGLE: &str = "triangle-exclamation-point";
const CIRCLE: &str = "circle-exclamation-point";

/// Whether `text` is a GUID, the shape of a client or tenant id.
#[must_use]
pub fn is_guid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

/// The client ID in `text`, as typed or pasted: trimmed, lower case. `None` when it is not one.
#[must_use]
pub fn client_id(text: &str) -> Option<String> {
    let text = text.trim();
    is_guid(text).then(|| text.to_ascii_lowercase())
}

/// "personal account" or "work or school account"; nothing for a kind this version does not
/// know.
fn kind(kind: AccountKind) -> Option<&'static str> {
    match kind {
        AccountKind::Personal => Some("personal account"),
        AccountKind::Work => Some("work or school account"),
        AccountKind::Unknown => None,
    }
}

/// The identity line: "{email} · personal account" (DESIGN §5.1). The user can select and copy
/// the address there, so isolates stand around it only where they do something: text in ASCII
/// has one direction, and a copied address must not hold characters nobody sees.
#[must_use]
pub fn identity(summary: &AccountSummary) -> String {
    let email = from_outside(&summary.email);
    match kind(summary.kind) {
        Some(kind) if email.is_ascii() => format!("{email} · {kind}"),
        Some(kind) => format!("\u{2068}{email}\u{2069} · {kind}"),
        None => email,
    }
}

/// The avatar's letter: the first letter or digit of the name, upper case.
#[must_use]
pub fn initial(name: &str) -> String {
    name.chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_default()
}

/// The sidebar's second line and the dot (DESIGN §15.4).
#[must_use]
pub fn sidebar(state: AccountState) -> (&'static str, Tone) {
    match state {
        AccountState::SetupNotFinished => ("Not syncing yet", Tone::Muted),
        AccountState::KeyringLocked => ("Waiting for keyring", Tone::Muted),
        AccountState::SignedOut
        | AccountState::SecretStoreMissing
        | AccountState::NoDefaultKeyring
        | AccountState::DriveReplaced => ("Needs attention", Tone::Warning),
        AccountState::Unknown => ("OneDrive", Tone::Muted),
    }
}

/// The row's accessible name: "{name}, OneDrive, Not syncing yet" (DESIGN §15.4).
#[must_use]
pub fn accessible_row(name: &str, state: &str) -> String {
    if state == "OneDrive" {
        format!("{name}, OneDrive")
    } else {
        format!("{name}, OneDrive, {state}")
    }
}

/// The status header of `summary`'s account (DESIGN §15.5). Without `status` (not read yet) the
/// header is not ready.
#[must_use]
pub fn account(
    summary: &AccountSummary,
    status: Option<&AccountStatus>,
    details: Option<&AccountDetails>,
    problem: &AccountProblem,
) -> AccountView {
    let mut view = AccountView {
        id: summary.id.clone(),
        name: from_outside(&summary.name),
        identity: identity(summary),
        ..AccountView::default()
    };
    let Some(status) = status else {
        return view;
    };
    view.ready = true;
    header(&mut view, status, details, problem);
    let explains = !matches!(
        status.state,
        AccountState::SetupNotFinished | AccountState::KeyringLocked | AccountState::Unknown
    );
    if explains && let Some(details) = &problem.details {
        view.details = details_from_outside(details);
    }
    // Nothing to copy: no button that copies nothing.
    if view.details.is_empty() && view.secondary.action == Some(Action::CopyDetails) {
        view.secondary = Button::default();
    }
    view
}

/// Fills in the circle, the texts and the buttons.
fn header(
    view: &mut AccountView,
    status: &AccountStatus,
    details: Option<&AccountDetails>,
    problem: &AccountProblem,
) {
    let email = isolated(&status.email);
    let sign_in = || Button::new("Sign in", Action::SignIn);
    let check = || Button::new(TRY_AGAIN, Action::CheckNow);
    let mut show = |icon, tone, title: &str, detail: String, secondary, primary| {
        view.icon = icon;
        view.tone = tone;
        title.clone_into(&mut view.title);
        view.detail = detail;
        view.secondary = secondary;
        view.primary = primary;
    };
    let none = Button::default;
    match status.state {
        AccountState::SetupNotFinished => show(
            CLOUD,
            Tone::Muted,
            "Not syncing yet",
            "This version of my-drive signs in and shows your storage; syncing comes later. \
             Nothing on OneDrive is changed."
                .to_owned(),
            none(),
            none(),
        ),
        AccountState::KeyringLocked => show(
            KEY,
            Tone::Muted,
            "Waiting for your keyring",
            "my-drive keeps your sign-in in your keyring, and it's locked. Unlock it so my-drive \
             can read and save your sign-in."
                .to_owned(),
            none(),
            Button::new("Unlock", Action::Unlock),
        ),
        AccountState::SecretStoreMissing => {
            let (title, detail) = match status.reason {
                Some(StatusReason::NotRunning) => (
                    "my-drive can't reach your password store",
                    "my-drive keeps your sign-in in your system's password store, and none is \
                     running. Start it, or log out and back in.",
                ),
                Some(StatusReason::NoEncryption) => (
                    "my-drive can't use your password store",
                    "The password store running here only takes sign-ins sent unencrypted, which \
                     other programs could read on the way, so my-drive won't use it. Switch to \
                     one that encrypts them, such as GNOME Keyring, KWallet or KeePassXC.",
                ),
                _ => (
                    "my-drive can't reach your password store",
                    "my-drive keeps your sign-in in your system's password store, and it isn't \
                     answering. Try again, or log out and back in.",
                ),
            };
            show(
                KEY,
                Tone::Warning,
                title,
                detail.to_owned(),
                none(),
                check(),
            );
        }
        AccountState::NoDefaultKeyring => show(
            KEY,
            Tone::Warning,
            "my-drive can't find your keyring",
            format!(
                "Your sign-in for {email} is kept in your password store's default keyring, and \
                 none is set. In the app that manages your passwords, make the keyring that \
                 holds it the default, then try again."
            ),
            none(),
            check(),
        ),
        AccountState::SignedOut => {
            let row = signed_out(status.reason, &email, details, problem);
            show(
                row.icon,
                Tone::Warning,
                row.title,
                row.detail,
                row.secondary,
                row.primary.unwrap_or_else(sign_in),
            );
            view.report = row.report;
        }
        // Never sent to a window of this version (DESIGN §5.2, §15.4): both ends would have to
        // be of different versions.
        AccountState::DriveReplaced | AccountState::Unknown => show(
            CLOUD,
            Tone::Muted,
            "my-drive can't show this account's state",
            "The background service is a newer version than this window. Close this window and \
             open it again."
                .to_owned(),
            none(),
            none(),
        ),
    }
}

/// A signed-out row; without `primary`, its action is **Sign in**.
struct SignedOut {
    icon: &'static str,
    title: &'static str,
    detail: String,
    secondary: Button,
    primary: Option<Button>,
    report: bool,
}

#[allow(
    clippy::too_many_lines,
    reason = "one table, kept in the order of DESIGN §15.5 so the two can be compared"
)]
fn signed_out(
    reason: Option<StatusReason>,
    email: &str,
    details: Option<&AccountDetails>,
    problem: &AccountProblem,
) -> SignedOut {
    let organisation = organisation(problem.organisation.as_deref());
    let row = |icon, title, detail| SignedOut {
        icon,
        title,
        detail,
        secondary: Button::default(),
        primary: None,
        report: false,
    };
    match (reason, details) {
        (Some(StatusReason::Ended), _) => row(
            SIGN_IN,
            "You're signed out",
            format!("Microsoft ended the sign-in for {email}. Sign in to continue."),
        ),
        (Some(StatusReason::AccountMismatch), _) => row(
            SIGN_IN,
            "You're signed out",
            format!(
                "The saved sign-in for {email} belongs to a different account, so my-drive \
                 stopped using it. Sign in to continue."
            ),
        ),
        (Some(StatusReason::Missing), _) => SignedOut {
            secondary: Button::new(TRY_AGAIN, Action::CheckNow),
            ..row(
                KEY,
                "my-drive can't find your sign-in",
                format!(
                    "Your password store's default keyring has no sign-in for {email}. If you \
                     changed your default keyring, make the old one the default again and try \
                     again; otherwise sign in again."
                ),
            )
        },
        (Some(StatusReason::AdminConsentRequired), _) => SignedOut {
            secondary: Button::new(COPY_REQUEST, Action::CopyRequest),
            ..row(
                SHIELD,
                "Your organisation has to approve my-drive",
                format!(
                    "{} now lets only approved apps reach work files, so my-drive can't reach \
                     the files of {email}. Ask your IT administrator to approve my-drive, then \
                     sign in again.",
                    organisation.start
                ),
            )
        },
        (Some(StatusReason::BlockedByPolicy), _) => SignedOut {
            secondary: Button::new(COPY_DETAILS, Action::CopyDetails),
            ..row(
                SHIELD,
                "Your organisation blocked the sign-in",
                format!(
                    "A rule of {} no longer lets {email} sign in from this app or this device. \
                     Your IT administrator can tell you why, and the details help them; then \
                     sign in again.",
                    organisation.inside
                ),
            )
        },
        (Some(StatusReason::PermissionsNotGranted), _) => row(
            SHIELD,
            "my-drive lost permissions it needs",
            format!(
                "The sign-in for {email} no longer gives my-drive every permission it needs. \
                 Sign in again and accept every permission my-drive asks for. If your \
                 organisation decides which permissions apps get, your IT administrator can \
                 grant them."
            ),
        ),
        (Some(StatusReason::ClientRefused), Some(details)) if details.builtin_client_id => {
            SignedOut {
                secondary: Button::new("Use your own client ID…", Action::ChangeClientId),
                report: true,
                ..row(
                    SHIELD,
                    "Microsoft refused my-drive's sign-in",
                    format!(
                        "Microsoft no longer accepts the sign-in my-drive uses for {email}. Sign \
                         in again; if that fails too, use a client ID of your own and report the \
                         problem."
                    ),
                )
            }
        }
        (Some(StatusReason::ClientRefused), Some(_)) => SignedOut {
            secondary: Button::new("Change client ID…", Action::ChangeClientId),
            primary: Some(Button::new(
                "Sign in with the built-in ID",
                Action::SignInBuiltIn,
            )),
            ..row(
                SHIELD,
                "Microsoft refused your client ID",
                format!(
                    "{email} signs in with a client ID of your own, and Microsoft no longer \
                     accepts it: it may have been deleted or changed in the Microsoft Entra \
                     admin center. Sign in with my-drive's built-in ID, or change the client ID."
                ),
            )
        },
        // A newer daemon's reason, no reason, or a refused client ID whose kind is not known.
        _ => row(
            SIGN_IN,
            "You're signed out",
            format!("my-drive can't use the sign-in for {email} any more. Sign in to continue."),
        ),
    }
}

/// "{Organisation}" at the start of a sentence and inside one (DESIGN §5.2, §7.3).
struct Organisation {
    start: String,
    inside: String,
}

fn organisation(name: Option<&str>) -> Organisation {
    match name.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => Organisation {
            start: isolated(name),
            inside: isolated(name),
        },
        None => Organisation {
            start: "Your organisation".to_owned(),
            inside: "your organisation".to_owned(),
        },
    }
}

/// The request **Copy a request for your administrator** copies (DESIGN §7.3). `address` is
/// used only when it is exactly the admin consent address the daemon builds, `client_id` only
/// when it is a client ID; without one, it is read from the address.
#[must_use]
pub fn administrator_request(client_id: Option<&str>, address: Option<&str>) -> String {
    let address = address.and_then(|address| Some((address, consent_client_id(address)?)));
    // The one the administrator approves with the link; never two different ones.
    let client_id = address
        .map(|(_, id)| id)
        .or(client_id.filter(|id| is_guid(id)));
    let who = client_id.map_or_else(String::new, |id| format!(" (client ID {id})"));
    let how = address.map_or_else(
        || {
            "Approve it in the Microsoft Entra admin center under Enterprise applications."
                .to_owned()
        },
        |(address, _)| format!("Approve it here: {address}"),
    );
    format!(
        "Please approve the app my-drive{who} for our organisation. It syncs OneDrive files on \
         Linux and asks for: read and write the user's files, read the user's profile, stay \
         signed in. {how}"
    )
}

/// The client ID in `address` when it is
/// `https://login.microsoftonline.com/{tid}/adminconsent?client_id={id}` with two GUIDs, and
/// nothing else.
fn consent_client_id(address: &str) -> Option<&str> {
    let rest = address.strip_prefix("https://login.microsoftonline.com/")?;
    let (tenant, id) = rest.split_once("/adminconsent?client_id=")?;
    (is_guid(tenant) && is_guid(id)).then_some(id)
}

/// The Storage card (DESIGN §5.5). `checking` is a check this window asked for and has not
/// heard of yet.
#[must_use]
pub fn storage(storage: Option<&AccountStorage>, checking: bool, clock: &dyn Clock) -> StorageView {
    let Some(storage) = storage else {
        return StorageView::default();
    };
    let checking = checking || storage.checking;
    let retry = match storage.last_error {
        Some(StorageError::Offline | StorageError::Provider) => Button::new(
            if checking { "Checking…" } else { TRY_AGAIN },
            Action::CheckNow,
        )
        .busy(checking),
        _ => Button::default(),
    };
    let reason = match storage.last_error {
        Some(StorageError::Offline) => "You're offline.",
        Some(StorageError::Provider) => "Microsoft didn't answer.",
        Some(StorageError::Throttled) => {
            "Microsoft asked my-drive to wait; it tries again by itself."
        }
        _ => "",
    };
    let Some(used) = storage.used else {
        return if storage.last_error.is_none() {
            StorageView {
                figure: "Checking storage…".to_owned(),
                first_check: true,
                ..StorageView::default()
            }
        } else {
            StorageView {
                figure: "Couldn't check your storage.".to_owned(),
                freshness: reason.to_owned(),
                retry,
                ..StorageView::default()
            }
        };
    };
    let freshness = match (storage.last_error, storage.updated_at) {
        (Some(_), Some(updated)) => format!("Last updated {}. {reason}", ago(updated, clock))
            .trim_end()
            .to_owned(),
        (Some(_), None) => reason.to_owned(),
        (None, _) => String::new(),
    };
    StorageView {
        known: true,
        freshness,
        retry,
        ..figure(used, storage.total, storage.level)
    }
}

/// The figure, the bar and the state line of a level.
fn figure(used: u64, total: Option<u64>, level: StorageLevel) -> StorageView {
    let used_text = size(used, Rounding::Down);
    let total = total.filter(|total| *total > 0);
    let (Some(total), false) = (total, level == StorageLevel::NoLimit) else {
        return StorageView {
            figure: format!("{used_text} used"),
            note: "Microsoft doesn't report a storage limit for this account.".to_owned(),
            ..StorageView::default()
        };
    };
    let figure = format!("{used_text} of {} used", size(total, Rounding::Nearest));
    // Whole percent, rounded down; the bar takes the same share, exactly enough for its pixels.
    let share = |used: u64| u128::from(used) * 10_000 / u128::from(total);
    let filled = u32::try_from(share(used).min(10_000)).unwrap_or(10_000);
    let filled = f64::from(filled) / 10_000.0;
    let percent = match share(used) / 100 {
        0 if used > 0 => "less than 1 percent".to_owned(),
        percent => format!("{percent} percent"),
    };
    match level {
        StorageLevel::Full => StorageView {
            figure,
            filled: Some(1.0),
            tone: Tone::Danger,
            value_text: "full".to_owned(),
            state: "Your OneDrive is full. Free up space or get more storage from Microsoft to \
                    add files to it."
                .to_owned(),
            level: "full",
            ..StorageView::default()
        },
        StorageLevel::Over => StorageView {
            figure,
            filled: Some(1.0),
            tone: Tone::Danger,
            value_text: "over the limit".to_owned(),
            state: format!(
                "Your OneDrive is {} over its limit. Free up space or get more storage from \
                 Microsoft to add files to it.",
                size(used.saturating_sub(total), Rounding::Up)
            ),
            level: "over",
            ..StorageView::default()
        },
        StorageLevel::NearlyFull => StorageView {
            figure,
            filled: Some(filled),
            tone: Tone::Warning,
            value_text: percent,
            state: format!(
                "Your OneDrive is almost full: {} left.",
                size(total.saturating_sub(used), Rounding::Down)
            ),
            level: "nearlyFull",
            ..StorageView::default()
        },
        // A level this version does not know shows its figures and claims nothing.
        StorageLevel::Normal | StorageLevel::NoLimit | StorageLevel::Unknown => StorageView {
            figure,
            filled: Some(filled),
            tone: Tone::Accent,
            value_text: percent,
            ..StorageView::default()
        },
    }
}

/// What a sign-in is for, as far as its words depend on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Purpose<'a> {
    /// The account signed in again: its name and address; `None` when one is added.
    pub again: Option<(&'a str, &'a str)>,
    /// The address of the account `already_added` names, when the window knows it.
    pub added: Option<&'a str>,
}

/// The state a failed sign-in shows (DESIGN §7.3, "Which row shows"; §5.2 for a busy account).
#[must_use]
pub fn failed_sign_in(error: &SignInError, purpose: Purpose<'_>, clock: &dyn Clock) -> SignInView {
    let row = failure_row(error, purpose, clock);
    let details = if error.details.trim().is_empty() {
        format!("my-drive error: {}", error.code)
    } else {
        error.details.clone()
    };
    SignInView {
        stage: SignInStage::Error,
        icon: row.icon,
        tone: row.tone,
        title: row.title,
        body: row.body,
        cancel: row.cancel,
        secondary: row.secondary,
        primary: row
            .primary
            .unwrap_or_else(|| Button::new(TRY_AGAIN, Action::StartSignIn)),
        report: row.report,
        details: details_from_outside(&details),
        advanced: row.advanced && purpose.again.is_none(),
        advanced_open: row.advanced,
        ..SignInView::default()
    }
}

/// One row of the table of errors; without `primary`, its action is **Try again**.
#[derive(Default)]
struct Failure {
    icon: &'static str,
    tone: Tone,
    title: String,
    body: String,
    cancel: bool,
    secondary: Button,
    primary: Option<Button>,
    report: bool,
    advanced: bool,
}

/// `busy`: only the window writes this code, for the D-Bus error `Busy` (DESIGN §5.2).
pub const BUSY: &str = "busy";
/// `too_many_accounts`: the window writes it for the D-Bus error `TooManyAccounts`.
pub const TOO_MANY_ACCOUNTS: &str = "too_many_accounts";
/// `too_many_sign_ins`: the window writes it for the D-Bus error `TooManySignIns`.
pub const TOO_MANY_SIGN_INS: &str = "too_many_sign_ins";

#[allow(
    clippy::too_many_lines,
    reason = "one table, kept in the order of DESIGN §7.3 so the two can be compared"
)]
fn failure_row(error: &SignInError, purpose: Purpose<'_>, clock: &dyn Clock) -> Failure {
    let row = |icon, tone, title: &str, body: &str| Failure {
        icon,
        tone,
        title: title.to_owned(),
        body: body.to_owned(),
        ..Failure::default()
    };
    let copy_details = || Button::new(COPY_DETAILS, Action::CopyDetails);
    match error.code.as_str() {
        codes::NO_SECRET_STORE => match error.reason {
            Some(StatusReason::NotRunning) => row(
                KEY,
                Tone::Warning,
                "my-drive needs a password store",
                "To keep you signed in, my-drive stores a key in your system's password store \
                 (the Secret Service), and none is running. Install one of these, log out and \
                 back in, then try again: GNOME Keyring (gnome-keyring), KWallet (kwalletd6), or \
                 KeePassXC with its Secret Service integration turned on.",
            ),
            Some(StatusReason::NoEncryption) => row(
                KEY,
                Tone::Warning,
                "Your password store can't take your sign-in safely",
                "my-drive sends your sign-in to the password store only encrypted, and the one \
                 running here doesn't accept that: other programs could read an unencrypted one \
                 on its way. Use a password store that does, such as GNOME Keyring, KWallet or \
                 KeePassXC, then try again.",
            ),
            _ => row(
                KEY,
                Tone::Warning,
                "my-drive couldn't use your password store",
                "Your system's password store didn't answer as expected, so my-drive couldn't \
                 save your sign-in. Try again; if it keeps happening, log out and back in.",
            ),
        },
        codes::KEYRING_STILL_LOCKED => Failure {
            cancel: true,
            ..row(
                KEY,
                Tone::Warning,
                "The keyring is still locked",
                "my-drive can't save your sign-in until it is unlocked.",
            )
        },
        codes::NO_KEYRING_OPEN => Failure {
            cancel: true,
            ..row(
                KEY,
                Tone::Warning,
                "No keyring is open",
                "my-drive can't save your sign-in until your password store has a keyring open.",
            )
        },
        codes::NO_DEFAULT_KEYRING => row(
            KEY,
            Tone::Warning,
            "Choose a default keyring",
            "my-drive saves your sign-in in your password store's default keyring, and none is \
             set. In the app that manages your passwords, make one of your keyrings the default, \
             then try again.",
        ),
        codes::ADMIN_CONSENT_REQUIRED => Failure {
            secondary: Button::new(COPY_REQUEST, Action::CopyRequest),
            advanced: true,
            ..row(
                SHIELD,
                Tone::Warning,
                "Your organisation has to approve my-drive",
                &format!(
                    "{} lets only approved apps reach work files. Ask your IT administrator to \
                     approve my-drive, or use a client ID of your own {}.",
                    organisation(error.organisation.as_deref()).start,
                    if purpose.again.is_some() {
                        "in Settings › Accounts"
                    } else {
                        "under Advanced"
                    }
                ),
            )
        },
        codes::BLOCKED_BY_POLICY => Failure {
            secondary: copy_details(),
            advanced: true,
            ..row(
                SHIELD,
                Tone::Warning,
                "Your organisation blocked this sign-in",
                "Its rules don't allow signing in from this app or this device. Your IT \
                 administrator can tell you why; the details below help them.",
            )
        },
        codes::CANCELLED_BY_USER => row(
            SIGN_IN,
            Tone::Muted,
            "Sign-in was cancelled",
            "Nothing was changed. You can try again whenever you like.",
        ),
        codes::TIMED_OUT => row(
            SIGN_IN,
            Tone::Muted,
            "Sign-in took too long",
            "The sign-in page stopped waiting after 10 minutes. Start again to get a new one.",
        ),
        codes::OFFLINE => row(
            "cloud-off",
            Tone::Muted,
            "Can't reach Microsoft",
            "Check your internet connection, then try again.",
        ),
        codes::ALREADY_ADDED => Failure {
            primary: Some(purpose.added.map_or_else(Button::default, |_| {
                Button::new("Show account", Action::ShowAccount)
            })),
            ..row(
                "cloud-check",
                Tone::Muted,
                "This account is already added",
                &purpose.added.map_or_else(
                    || "my-drive already has this account.".to_owned(),
                    |email| format!("{} is already added.", isolated(email)),
                ),
            )
        },
        codes::NO_DRIVE => row(
            "cloud-exclamation-point",
            Tone::Warning,
            "This account has no OneDrive yet",
            &format!(
                "Microsoft creates a work or school OneDrive the first time it is opened. Open \
                 OneDrive on the web once with {}, then try again. If your organisation doesn't \
                 give you OneDrive, your IT administrator can tell you.",
                error
                    .email
                    .as_deref()
                    .map_or_else(|| "this account".to_owned(), isolated)
            ),
        ),
        codes::DIFFERENT_ACCOUNT => {
            let other = error.other_email.as_deref().map_or_else(
                || "You signed in with another account.".to_owned(),
                |other| format!("You signed in as {}.", isolated(other)),
            );
            let wanted = purpose.again.map_or_else(String::new, |(_, email)| {
                format!(" Sign in as {} to continue.", isolated(email))
            });
            row(
                TRIANGLE,
                Tone::Warning,
                "That's a different account",
                &format!("{other}{wanted}"),
            )
        }
        codes::THROTTLED => row(
            "clock",
            Tone::Muted,
            "Microsoft asked my-drive to wait",
            &format!(
                "Microsoft is handling too many requests and asked my-drive to wait before \
                 signing in. {}",
                error.retry_at.map_or_else(
                    || "Try again in a few minutes.".to_owned(),
                    |end| format!("Try again after {}.", wait_end(end, clock))
                )
            ),
        ),
        codes::PERMISSIONS_NOT_GRANTED => Failure {
            secondary: copy_details(),
            ..row(
                SHIELD,
                Tone::Warning,
                "my-drive didn't get the permissions it needs",
                &format!(
                    "The sign-in finished without permission to {}. Try again and accept every \
                     permission my-drive asks for. If your organisation decides which \
                     permissions apps get, your IT administrator can grant them.",
                    missing_permissions(error.missing.as_deref().unwrap_or_default())
                ),
            )
        },
        codes::INVALID_RESPONSE => Failure {
            secondary: copy_details(),
            report: true,
            ..row(
                CIRCLE,
                Tone::Danger,
                "Sign-in didn't work",
                "Microsoft's answer wasn't what my-drive expected. Try again; if it happens \
                 again, copy the details and report the problem.",
            )
        },
        codes::LOCAL_FAILURE => Failure {
            secondary: copy_details(),
            report: true,
            ..row(
                CIRCLE,
                Tone::Danger,
                "Sign-in couldn't start",
                "The problem is on this computer, not at Microsoft. Try again; if it happens \
                 again, copy the details and report the problem.",
            )
        },
        codes::PROVIDER_ERROR => Failure {
            secondary: copy_details(),
            ..row(
                CIRCLE,
                Tone::Danger,
                "Sign-in didn't work",
                "Microsoft answered with an error. The details below say what it was.",
            )
        },
        TOO_MANY_ACCOUNTS => row(
            TRIANGLE,
            Tone::Warning,
            "my-drive can't add more accounts",
            "my-drive keeps at most 1,000 accounts, and that many are added. Sign out of one you \
             no longer use, then try again.",
        ),
        TOO_MANY_SIGN_INS => row(
            SIGN_IN,
            Tone::Muted,
            "Too many sign-ins at once",
            "Other my-drive windows or the command line are signing in right now. Finish or \
             cancel one of those sign-ins, then try again.",
        ),
        BUSY => row(
            SIGN_IN,
            Tone::Muted,
            &format!(
                "{} is busy",
                purpose
                    .again
                    .map_or_else(|| "The account".to_owned(), |(name, _)| isolated(name))
            ),
            "Another my-drive window or the command line is signing in to this account or \
             signing out of it. Finish or cancel it there, then try again.",
        ),
        _ => Failure {
            secondary: copy_details(),
            ..row(
                CIRCLE,
                Tone::Danger,
                "Sign-in didn't work",
                "my-drive ran into a problem it can't describe here. The details below say what \
                 it was.",
            )
        },
    }
}

/// "{what}" of "Permissions missing", in plain words (DESIGN §7.3).
fn missing_permissions(missing: &[String]) -> &'static str {
    let has = |scope: &str| missing.iter().any(|name| name.eq_ignore_ascii_case(scope));
    match (has("Files.ReadWrite.All"), has("User.Read")) {
        (true, true) => "read and change your files, and read your profile",
        (true, false) => "read and change your files",
        (false, true) => "read your profile",
        // Scopes this version does not know; the details name them.
        (false, false) => "do everything it needs",
    }
}

/// The first sentence of "The sign-in couldn't be deleted" (DESIGN §9.4); `None` for a result
/// that has another state.
#[must_use]
pub fn undeletable(result: SignOutResult, reason: Option<StatusReason>) -> Option<&'static str> {
    match (result, reason) {
        (SignOutResult::KeyringStillLocked, _) => Some("Your keyring is still locked."),
        (SignOutResult::NoSecretStore, Some(StatusReason::NotRunning)) => {
            Some("No password store is running.")
        }
        (SignOutResult::NoSecretStore, _) => Some("Your password store isn't answering."),
        (SignOutResult::NoDefaultKeyring, _) => Some("Your password store has no default keyring."),
        _ => None,
    }
}

/// The details the window writes for a result that came with none (DESIGN §9.4).
#[must_use]
pub fn sign_out_details(result: SignOutResult, reason: Option<StatusReason>) -> String {
    let code = match result {
        SignOutResult::KeyringStillLocked => "keyring_still_locked",
        SignOutResult::NoSecretStore => "no_secret_store",
        SignOutResult::NoDefaultKeyring => "no_default_keyring",
        SignOutResult::Failed => codes::LOCAL_FAILURE,
        SignOutResult::Ok | SignOutResult::Cancelled | SignOutResult::Unknown => "unknown_result",
    };
    let reason = match (result, reason) {
        (SignOutResult::NoSecretStore, Some(StatusReason::NotRunning)) => "\nReason: not_running",
        (SignOutResult::NoSecretStore, Some(StatusReason::NotAnswering)) => {
            "\nReason: not_answering"
        }
        _ => "",
    };
    format!("my-drive error: {code}{reason}")
}

/// What Settings says under a Name field whose text was not taken (DESIGN §9.4); empty when it
/// was.
#[must_use]
pub fn rename(result: RenameResult) -> &'static str {
    match result {
        RenameResult::Ok => "",
        RenameResult::Empty => "Enter a name.",
        RenameResult::TooLong => "Use at most 64 characters.",
        RenameResult::ForbiddenCharacter => {
            "A name can't contain control or text-direction characters."
        }
        RenameResult::Unknown => "my-drive can't use this name.",
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::accounts::format::tests::{NOW, clock};

    const TENANT: &str = "11111111-2222-3333-4444-555555555555";
    const CLIENT: &str = "1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6f";
    const GB: u64 = 1 << 30;

    fn summary() -> AccountSummary {
        AccountSummary {
            id: "a".repeat(32),
            name: "Personal".to_owned(),
            provider: "onedrive".to_owned(),
            kind: AccountKind::Personal,
            email: "ada@example.com".to_owned(),
            state: AccountState::SetupNotFinished,
            setup_finished: false,
        }
    }

    fn shown(
        state: AccountState,
        reason: Option<StatusReason>,
        builtin: bool,
        problem: &AccountProblem,
    ) -> AccountView {
        account(
            &summary(),
            Some(&AccountStatus {
                state,
                reason,
                email: "ada@example.com".to_owned(),
            }),
            Some(&AccountDetails {
                client_id: CLIENT.to_owned(),
                builtin_client_id: builtin,
            }),
            problem,
        )
    }

    fn with_details() -> AccountProblem {
        AccountProblem {
            details: Some("my-drive error: x\nAADSTS1".to_owned()),
            ..AccountProblem::default()
        }
    }

    /// Every row of DESIGN §15.5: its icon, tone, title and buttons.
    #[test]
    #[allow(clippy::too_many_lines, reason = "the table of DESIGN §15.5")]
    fn each_state_has_its_header() {
        use AccountState as State;
        use StatusReason as Reason;
        let cases = [
            (
                State::SetupNotFinished,
                None,
                true,
                "cloud",
                Tone::Muted,
                "Not syncing yet",
                "",
                "",
            ),
            (
                State::KeyringLocked,
                None,
                true,
                "key-round",
                Tone::Muted,
                "Waiting for your keyring",
                "",
                "Unlock",
            ),
            (
                State::SecretStoreMissing,
                Some(Reason::NotRunning),
                true,
                "key-round",
                Tone::Warning,
                "my-drive can't reach your password store",
                "",
                "Try again",
            ),
            (
                State::SecretStoreMissing,
                Some(Reason::NotAnswering),
                true,
                "key-round",
                Tone::Warning,
                "my-drive can't reach your password store",
                "",
                "Try again",
            ),
            (
                State::SecretStoreMissing,
                Some(Reason::NoEncryption),
                true,
                "key-round",
                Tone::Warning,
                "my-drive can't use your password store",
                "",
                "Try again",
            ),
            (
                State::NoDefaultKeyring,
                None,
                true,
                "key-round",
                Tone::Warning,
                "my-drive can't find your keyring",
                "",
                "Try again",
            ),
            (
                State::SignedOut,
                Some(Reason::Ended),
                true,
                "log-in",
                Tone::Warning,
                "You're signed out",
                "",
                "Sign in",
            ),
            (
                State::SignedOut,
                Some(Reason::AccountMismatch),
                true,
                "log-in",
                Tone::Warning,
                "You're signed out",
                "",
                "Sign in",
            ),
            (
                State::SignedOut,
                Some(Reason::Missing),
                true,
                "key-round",
                Tone::Warning,
                "my-drive can't find your sign-in",
                "Try again",
                "Sign in",
            ),
            (
                State::SignedOut,
                Some(Reason::AdminConsentRequired),
                true,
                "shield-exclamation-point",
                Tone::Warning,
                "Your organisation has to approve my-drive",
                "Copy a request for your administrator",
                "Sign in",
            ),
            (
                State::SignedOut,
                Some(Reason::BlockedByPolicy),
                true,
                "shield-exclamation-point",
                Tone::Warning,
                "Your organisation blocked the sign-in",
                "Copy details",
                "Sign in",
            ),
            (
                State::SignedOut,
                Some(Reason::PermissionsNotGranted),
                true,
                "shield-exclamation-point",
                Tone::Warning,
                "my-drive lost permissions it needs",
                "",
                "Sign in",
            ),
            (
                State::SignedOut,
                Some(Reason::ClientRefused),
                false,
                "shield-exclamation-point",
                Tone::Warning,
                "Microsoft refused your client ID",
                "Change client ID…",
                "Sign in with the built-in ID",
            ),
            (
                State::SignedOut,
                Some(Reason::ClientRefused),
                true,
                "shield-exclamation-point",
                Tone::Warning,
                "Microsoft refused my-drive's sign-in",
                "Use your own client ID…",
                "Sign in",
            ),
            (
                State::SignedOut,
                Some(Reason::Unknown),
                true,
                "log-in",
                Tone::Warning,
                "You're signed out",
                "",
                "Sign in",
            ),
            (
                State::SignedOut,
                None,
                true,
                "log-in",
                Tone::Warning,
                "You're signed out",
                "",
                "Sign in",
            ),
        ];
        for (state, reason, builtin, icon, tone, title, secondary, primary) in cases {
            let view = shown(state, reason, builtin, &with_details());
            let case = format!("{state:?} {reason:?}");
            assert_eq!(view.icon, icon, "{case}");
            assert_eq!(view.tone, tone, "{case}");
            assert_eq!(view.title, title, "{case}");
            assert_eq!(view.secondary.text, secondary, "{case}");
            assert_eq!(view.primary.text, primary, "{case}");
            assert_eq!(
                view.report,
                reason == Some(Reason::ClientRefused) && builtin,
                "{case}"
            );
            let quiet = matches!(state, State::SetupNotFinished | State::KeyringLocked);
            assert_eq!(view.details.is_empty(), quiet, "{case}");
            assert!(view.ready);
        }
    }

    #[test]
    fn an_error_state_without_details_offers_none() {
        let view = shown(
            AccountState::SignedOut,
            Some(StatusReason::BlockedByPolicy),
            true,
            &AccountProblem::default(),
        );
        assert_eq!(view.details, "");
        assert_eq!(view.secondary, Button::default());
    }

    #[test]
    fn the_organisation_is_named_when_microsoft_named_it() {
        let named = AccountProblem {
            organisation: Some("Contoso\u{202E}".to_owned()),
            ..AccountProblem::default()
        };
        let reason = Some(StatusReason::AdminConsentRequired);
        let view = shown(AccountState::SignedOut, reason, true, &named);
        assert!(
            view.detail
                .starts_with("\u{2068}Contoso\\u{202E}\u{2069} now lets only"),
            "{}",
            view.detail
        );
        let view = shown(
            AccountState::SignedOut,
            reason,
            true,
            &AccountProblem::default(),
        );
        assert!(view.detail.starts_with("Your organisation now lets only"));
        let reason = Some(StatusReason::BlockedByPolicy);
        let view = shown(
            AccountState::SignedOut,
            reason,
            true,
            &AccountProblem::default(),
        );
        assert!(
            view.detail
                .starts_with("A rule of your organisation no longer")
        );
    }

    #[test]
    fn a_status_not_read_yet_shows_no_header() {
        let view = account(&summary(), None, None, &AccountProblem::default());
        assert!(!view.ready);
        assert_eq!(view.identity, "ada@example.com · personal account");
    }

    /// An address that could turn the direction of the line stands in isolates; an ordinary one
    /// is copied from the page as it is.
    #[test]
    fn only_an_address_that_needs_isolates_gets_them() {
        let mut summary = summary();
        assert!(!identity(&summary).contains('\u{2068}'));
        summary.email = "\u{5d0}@example.com".to_owned();
        assert_eq!(
            identity(&summary),
            "\u{2068}\u{5d0}@example.com\u{2069} · personal account"
        );
    }

    #[test]
    fn the_sidebar_says_the_state_in_a_few_words() {
        assert_eq!(
            sidebar(AccountState::SetupNotFinished),
            ("Not syncing yet", Tone::Muted)
        );
        for state in [
            AccountState::SignedOut,
            AccountState::SecretStoreMissing,
            AccountState::NoDefaultKeyring,
        ] {
            assert_eq!(sidebar(state), ("Needs attention", Tone::Warning));
        }
        assert_eq!(
            accessible_row("Personal", "Not syncing yet"),
            "Personal, OneDrive, Not syncing yet"
        );
        assert_eq!(
            accessible_row("Work", "Needs attention"),
            "Work, OneDrive, Needs attention"
        );
        assert_eq!(accessible_row("Work", "OneDrive"), "Work, OneDrive");
        assert_eq!(initial("  élan"), "É");
        assert_eq!(initial("…"), "");
    }

    fn checked(used: u64, total: Option<u64>, level: StorageLevel) -> AccountStorage {
        AccountStorage {
            used: Some(used),
            total,
            level,
            updated_at: Some(NOW - 120),
            checking: false,
            last_error: None,
        }
    }

    #[test]
    fn each_level_has_its_figure_bar_and_line() {
        let show =
            |used, total, level| storage(Some(&checked(used, total, level)), false, &clock());
        let view = show(312 * GB, Some(1024 * GB), StorageLevel::Normal);
        assert_eq!(view.figure, "312 GB of 1 TB used");
        assert_eq!(view.filled, Some(0.3046));
        assert_eq!(view.value_text, "30 percent");
        assert_eq!((view.state.as_str(), view.level), ("", ""));
        assert_eq!(view.freshness, "");
        let view = show(5, Some(5 * GB), StorageLevel::Normal);
        assert_eq!(view.value_text, "less than 1 percent");
        let view = show(0, Some(5 * GB), StorageLevel::Normal);
        assert_eq!(view.value_text, "0 percent");
        let view = show(47 * GB / 10, Some(5 * GB), StorageLevel::NearlyFull);
        assert_eq!(view.tone, Tone::Warning);
        assert_eq!(view.state, "Your OneDrive is almost full: 307 MB left.");
        let view = show(5 * GB, Some(5 * GB), StorageLevel::Full);
        assert_eq!((view.filled, view.tone), (Some(1.0), Tone::Danger));
        assert_eq!(view.value_text, "full");
        let view = show(6 * GB + 1, Some(5 * GB), StorageLevel::Over);
        assert_eq!(
            view.state,
            "Your OneDrive is 1.1 GB over its limit. Free up space or get more storage from \
             Microsoft to add files to it."
        );
        assert_eq!(view.value_text, "over the limit");
        for total in [None, Some(0)] {
            let view = show(3 * GB, total, StorageLevel::NoLimit);
            assert_eq!(view.figure, "3 GB used");
            assert_eq!(view.filled, None);
            assert!(view.note.starts_with("Microsoft doesn't report"));
        }
    }

    #[test]
    fn what_is_not_fresh_says_so() {
        let failed = |last_error| {
            let storage_ = AccountStorage {
                last_error: Some(last_error),
                ..checked(GB, Some(5 * GB), StorageLevel::Normal)
            };
            storage(Some(&storage_), false, &clock())
        };
        let view = failed(StorageError::Offline);
        assert_eq!(
            view.freshness,
            "Last updated 2 minutes ago. You're offline."
        );
        assert_eq!(view.retry.text, "Try again");
        let view = failed(StorageError::Provider);
        assert_eq!(
            view.freshness,
            "Last updated 2 minutes ago. Microsoft didn't answer."
        );
        let view = failed(StorageError::Throttled);
        assert!(view.freshness.ends_with("it tries again by itself."));
        assert_eq!(view.retry, Button::default());
        for error in [
            StorageError::NeedsSignIn,
            StorageError::KeyringLocked,
            StorageError::NoSecretStore,
            StorageError::NoDefaultKeyring,
            StorageError::DriveReplaced,
            StorageError::Unknown,
        ] {
            let view = failed(error);
            assert_eq!(view.freshness, "Last updated 2 minutes ago.", "{error:?}");
            assert_eq!(view.retry, Button::default());
        }
    }

    #[test]
    fn a_storage_never_checked_says_what_happens() {
        assert_eq!(storage(None, false, &clock()), StorageView::default());
        let never = AccountStorage {
            used: None,
            total: None,
            level: StorageLevel::Normal,
            updated_at: None,
            checking: true,
            last_error: None,
        };
        let view = storage(Some(&never), false, &clock());
        assert_eq!(view.figure, "Checking storage…");
        assert!(view.first_check && !view.known);
        let offline = AccountStorage {
            checking: false,
            last_error: Some(StorageError::Offline),
            ..never
        };
        let view = storage(Some(&offline), false, &clock());
        assert_eq!(view.figure, "Couldn't check your storage.");
        assert_eq!(view.freshness, "You're offline.");
        let view = storage(Some(&offline), true, &clock());
        assert_eq!(
            view.retry,
            Button::new("Checking…", Action::CheckNow).busy(true)
        );
    }

    fn failure(code: &str) -> SignInError {
        SignInError {
            code: code.to_owned(),
            details: format!("my-drive error: {code}\nmore"),
            ..SignInError::default()
        }
    }

    const ADDING: Purpose<'_> = Purpose {
        again: None,
        added: None,
    };

    /// Every row of DESIGN §7.3 and §15.1: title, icon, tone and buttons.
    #[test]
    #[allow(clippy::too_many_lines, reason = "the table of DESIGN §7.3")]
    fn each_error_has_its_row() {
        let cases = [
            (
                "no_secret_store",
                "my-drive couldn't use your password store",
                "key-round",
                Tone::Warning,
                "",
                false,
            ),
            (
                "keyring_still_locked",
                "The keyring is still locked",
                "key-round",
                Tone::Warning,
                "",
                false,
            ),
            (
                "no_keyring_open",
                "No keyring is open",
                "key-round",
                Tone::Warning,
                "",
                false,
            ),
            (
                "no_default_keyring",
                "Choose a default keyring",
                "key-round",
                Tone::Warning,
                "",
                false,
            ),
            (
                "admin_consent_required",
                "Your organisation has to approve my-drive",
                "shield-exclamation-point",
                Tone::Warning,
                "Copy a request for your administrator",
                false,
            ),
            (
                "blocked_by_policy",
                "Your organisation blocked this sign-in",
                "shield-exclamation-point",
                Tone::Warning,
                "Copy details",
                false,
            ),
            (
                "cancelled_by_user",
                "Sign-in was cancelled",
                "log-in",
                Tone::Muted,
                "",
                false,
            ),
            (
                "timed_out",
                "Sign-in took too long",
                "log-in",
                Tone::Muted,
                "",
                false,
            ),
            (
                "offline",
                "Can't reach Microsoft",
                "cloud-off",
                Tone::Muted,
                "",
                false,
            ),
            (
                "no_drive",
                "This account has no OneDrive yet",
                "cloud-exclamation-point",
                Tone::Warning,
                "",
                false,
            ),
            (
                "different_account",
                "That's a different account",
                "triangle-exclamation-point",
                Tone::Warning,
                "",
                false,
            ),
            (
                "throttled",
                "Microsoft asked my-drive to wait",
                "clock",
                Tone::Muted,
                "",
                false,
            ),
            (
                "permissions_not_granted",
                "my-drive didn't get the permissions it needs",
                "shield-exclamation-point",
                Tone::Warning,
                "Copy details",
                false,
            ),
            (
                "invalid_response",
                "Sign-in didn't work",
                "circle-exclamation-point",
                Tone::Danger,
                "Copy details",
                true,
            ),
            (
                "local_failure",
                "Sign-in couldn't start",
                "circle-exclamation-point",
                Tone::Danger,
                "Copy details",
                true,
            ),
            (
                "provider_error",
                "Sign-in didn't work",
                "circle-exclamation-point",
                Tone::Danger,
                "Copy details",
                false,
            ),
            (
                "too_many_accounts",
                "my-drive can't add more accounts",
                "triangle-exclamation-point",
                Tone::Warning,
                "",
                false,
            ),
            (
                "too_many_sign_ins",
                "Too many sign-ins at once",
                "log-in",
                Tone::Muted,
                "",
                false,
            ),
            (
                "from_a_newer_daemon",
                "Sign-in didn't work",
                "circle-exclamation-point",
                Tone::Danger,
                "Copy details",
                false,
            ),
        ];
        for (code, title, icon, tone, secondary, report) in cases {
            let view = failed_sign_in(&failure(code), ADDING, &clock());
            assert_eq!(view.title, title, "{code}");
            assert_eq!(view.icon, icon, "{code}");
            assert_eq!(view.tone, tone, "{code}");
            assert_eq!(view.secondary.text, secondary, "{code}");
            assert_eq!(view.primary.text, "Try again", "{code}");
            assert_eq!(view.report, report, "{code}");
            assert_eq!(view.details, format!("my-drive error: {code}\nmore"));
            let advanced = matches!(code, "admin_consent_required" | "blocked_by_policy");
            assert_eq!(view.advanced, advanced, "{code}");
            let dismissed = matches!(code, "keyring_still_locked" | "no_keyring_open");
            assert_eq!(view.cancel, dismissed, "{code}");
            // Only one row says Microsoft answered with an error.
            assert_eq!(
                view.body.starts_with("Microsoft answered"),
                code == "provider_error"
            );
        }
    }

    #[test]
    fn the_password_store_s_reasons_differ() {
        let body = |reason| {
            let error = SignInError {
                reason,
                ..failure(codes::NO_SECRET_STORE)
            };
            failed_sign_in(&error, ADDING, &clock()).title
        };
        assert_eq!(
            body(Some(StatusReason::NotRunning)),
            "my-drive needs a password store"
        );
        assert_eq!(
            body(Some(StatusReason::NoEncryption)),
            "Your password store can't take your sign-in safely"
        );
        assert_eq!(body(None), "my-drive couldn't use your password store");
    }

    #[test]
    fn the_words_carry_what_the_daemon_sent() {
        let again = Purpose {
            again: Some(("Work", "ada@example.com")),
            added: None,
        };
        let error = SignInError {
            other_email: Some("bob@example.com".to_owned()),
            ..failure(codes::DIFFERENT_ACCOUNT)
        };
        assert_eq!(
            failed_sign_in(&error, again, &clock()).body,
            "You signed in as \u{2068}bob@example.com\u{2069}. Sign in as \
             \u{2068}ada@example.com\u{2069} to continue."
        );
        let busy = failed_sign_in(&failure(BUSY), again, &clock());
        assert_eq!(busy.title, "\u{2068}Work\u{2069} is busy");
        let consent = failed_sign_in(&failure(codes::ADMIN_CONSENT_REQUIRED), again, &clock());
        assert!(consent.body.ends_with("in Settings › Accounts."));
        assert!(!consent.advanced, "a dialog has no Advanced section");

        let mut error = failure(codes::THROTTLED);
        assert!(
            failed_sign_in(&error, ADDING, &clock())
                .body
                .ends_with("Try again in a few minutes.")
        );
        error.retry_at = Some(NOW + 3600);
        assert!(
            failed_sign_in(&error, ADDING, &clock())
                .body
                .ends_with("Try again after 11:25.")
        );

        let mut error = failure(codes::PERMISSIONS_NOT_GRANTED);
        for (missing, words) in [
            (
                vec!["Files.ReadWrite.All"],
                "to read and change your files.",
            ),
            (vec!["User.Read"], "to read your profile."),
            (
                vec!["User.Read", "Files.ReadWrite.All"],
                "to read and change your files, and read your profile.",
            ),
            (vec!["Mail.Read"], "to do everything it needs."),
        ] {
            error.missing = Some(missing.into_iter().map(ToOwned::to_owned).collect());
            let body = failed_sign_in(&error, ADDING, &clock()).body;
            assert!(body.contains(words), "{body}");
        }
    }

    #[test]
    fn an_account_already_added_can_be_shown_when_it_is_known() {
        let known = Purpose {
            again: None,
            added: Some("ada@example.com"),
        };
        let view = failed_sign_in(&failure(codes::ALREADY_ADDED), known, &clock());
        assert_eq!(
            view.body,
            "\u{2068}ada@example.com\u{2069} is already added."
        );
        assert_eq!(view.primary.action, Some(Action::ShowAccount));
        let view = failed_sign_in(&failure(codes::ALREADY_ADDED), ADDING, &clock());
        assert_eq!(view.primary, Button::default());
    }

    #[test]
    fn an_error_without_details_names_its_code() {
        let error = SignInError {
            code: "odd\u{202E}".to_owned(),
            ..SignInError::default()
        };
        assert_eq!(
            failed_sign_in(&error, ADDING, &clock()).details,
            "my-drive error: odd\\u{202E}"
        );
    }

    #[test]
    fn client_ids_are_trimmed_and_checked() {
        assert_eq!(
            client_id(&format!("  {}\n", CLIENT.to_uppercase())),
            Some(CLIENT.to_owned())
        );
        for bad in ["", "1a2b", &CLIENT.replace('-', ""), &format!("{CLIENT}0")] {
            assert_eq!(client_id(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_administrator_s_request_takes_only_the_address_we_know() {
        let good =
            format!("https://login.microsoftonline.com/{TENANT}/adminconsent?client_id={CLIENT}");
        assert_eq!(
            administrator_request(Some(CLIENT), Some(&good)),
            format!(
                "Please approve the app my-drive (client ID {CLIENT}) for our organisation. It \
                 syncs OneDrive files on Linux and asks for: read and write the user's files, \
                 read the user's profile, stay signed in. Approve it here: {good}"
            )
        );
        // The client ID of an account not added yet is read from the address.
        assert!(administrator_request(None, Some(&good)).contains(CLIENT));
        for bad in [
            format!("{good}&x=1"),
            good.replace("https", "http"),
            good.replace("microsoftonline", "example"),
            good.replace(TENANT, "common"),
        ] {
            let request = administrator_request(None, Some(&bad));
            assert!(request.ends_with("under Enterprise applications."));
            assert!(!request.contains("http"), "{request}");
            assert!(!request.contains("client ID"), "{request}");
        }
    }

    #[test]
    fn sign_out_results_have_their_sentences_and_details() {
        use SignOutResult as Result;
        assert_eq!(
            undeletable(Result::KeyringStillLocked, None),
            Some("Your keyring is still locked.")
        );
        assert_eq!(
            undeletable(Result::NoSecretStore, Some(StatusReason::NotRunning)),
            Some("No password store is running.")
        );
        assert_eq!(
            undeletable(Result::NoSecretStore, Some(StatusReason::NotAnswering)),
            Some("Your password store isn't answering.")
        );
        assert_eq!(
            undeletable(Result::NoDefaultKeyring, None),
            Some("Your password store has no default keyring.")
        );
        assert_eq!(undeletable(Result::Failed, None), None);
        assert_eq!(
            sign_out_details(Result::NoSecretStore, Some(StatusReason::NotRunning)),
            "my-drive error: no_secret_store\nReason: not_running"
        );
        assert_eq!(
            sign_out_details(Result::KeyringStillLocked, None),
            "my-drive error: keyring_still_locked"
        );
    }

    proptest! {
        /// Whatever text the daemon sends, no view holds a character that could reorder or
        /// break the text around it, apart from our own isolates and the lines of details.
        #[test]
        fn no_text_from_outside_reaches_a_view_unescaped(
            code in ".*",
            details in any::<String>(),
            name in any::<String>(),
        ) {
            let error = SignInError {
                code,
                details,
                organisation: Some(name.clone()),
                other_email: Some(name.clone()),
                email: Some(name.clone()),
                ..SignInError::default()
            };
            let view = failed_sign_in(&error, ADDING, &clock());
            for text in [&view.title, &view.body, &view.details] {
                let opened = text.matches('\u{2068}').count();
                prop_assert_eq!(opened, text.matches('\u{2069}').count());
                let rest = text.replace(['\u{2068}', '\u{2069}', '\n'], "");
                prop_assert!(!rest.chars().any(crate::text::is_escaped));
            }
            let isolates = view.details.contains('\u{2068}');
            prop_assert!(!isolates, "{}", view.details);
        }
    }
}
