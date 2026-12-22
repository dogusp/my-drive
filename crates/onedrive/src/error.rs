//! Errors, typed so the daemon can pick the row of DESIGN §7.3's error table for each.
//!
//! Microsoft's own code and message are kept as data ([`ProviderDetails`]) for "Show details"
//! and never become part of an error's `Display`, so they cannot reach the user any other way.

use std::fmt::Write as _;
use std::io;
use std::time::Duration;

use serde::Deserialize;
use zeroize::Zeroizing;

use crate::guid::TenantId;
use crate::sharepoint::{PERMISSION, UploadProblem};

/// What can go wrong while signing in or talking to Microsoft Graph.
///
/// | Variant | [`code`](Self::code) | DESIGN §7.3 row |
/// | --- | --- | --- |
/// | [`AdminConsentRequired`](Self::AdminConsentRequired) | `admin_consent_required` | Organisation must approve |
/// | [`BlockedByPolicy`](Self::BlockedByPolicy) | `blocked_by_policy` | Blocked by policy |
/// | [`CancelledByUser`](Self::CancelledByUser) | `cancelled_by_user` | Cancelled in the browser |
/// | [`TimedOut`](Self::TimedOut) | `timed_out` | Took too long (10 minutes) |
/// | [`Offline`](Self::Offline) | `offline` | Offline |
/// | [`DifferentAccount`](Self::DifferentAccount) | `different_account` | Different account (signing in again only) |
/// | [`DriveReplaced`](Self::DriveReplaced) | `drive_replaced` | none at sign-in: from a saved sign-in it is the account page's "OneDrive replaced" (§5.2); signing in again it is a success, and an account without a folder takes the new drive |
/// | [`NoDrive`](Self::NoDrive) | `no_drive` | No OneDrive (work or school) |
/// | [`Aborted`](Self::Aborted) | `aborted` | none: the caller cancelled, the flow returns to Ready |
/// | [`SignInAgain`](Self::SignInAgain), [`AccountMismatch`](Self::AccountMismatch) | `sign_in_again`, `account_mismatch` | none at sign-in: the account page asks to sign in again |
/// | [`Throttled`](Self::Throttled) | `throttled` | Microsoft asked to wait (with the time, when Microsoft gave one); outside a sign-in the caller waits `retry_after` and tries again |
/// | [`Provider`](Self::Provider) | `provider_error` | Any other |
/// | [`InvalidResponse`](Self::InvalidResponse) | `invalid_response` | Unreadable answer |
/// | [`PermissionsNotGranted`](Self::PermissionsNotGranted) | `permissions_not_granted` | Permissions missing |
/// | [`UploadPermission`](Self::UploadPermission) | `upload_consent_missing`, `upload_admin_approval_required`, `upload_permission_not_registered`, `upload_blocked_by_policy` | none: only from an upload; the sign-in and everything else go on |
/// | [`Local`](Self::Local) | `local_failure` | Couldn't start (a failure on this computer) |
///
/// [`details_text`](Self::details_text) gives the text behind "Show details" for every
/// variant that has something to show.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The organisation lets only apps its administrator approved reach work files
    /// (`AADSTS90094`, `90095`, `900941`). Never for a personal account.
    #[error("the organisation has to approve this app before its users can sign in")]
    AdminConsentRequired {
        /// The organisation's tenant id, only when it came from a structured source (an
        /// account signed in before, [`Error::with_known_account`]); never parsed out of text.
        tenant_id: Option<TenantId>,
        /// The organisation's display name, only from a structured field (Graph's
        /// `organization.displayName` stored with the account); never parsed out of text.
        organisation: Option<String>,
        /// Microsoft's answer.
        details: Box<ProviderDetails>,
    },
    /// A conditional access or similar policy of the organisation refused this app, device or
    /// user (`AADSTS53000`–`53004`, `530003`, `530032`, `50097`, `50105`).
    #[error("the organisation's policy blocked this sign-in")]
    BlockedByPolicy {
        /// Microsoft's answer.
        details: Box<ProviderDetails>,
    },
    /// The user cancelled on Microsoft's page (`access_denied`), or declined a device code.
    #[error("the sign-in was cancelled on Microsoft's page")]
    CancelledByUser {
        /// Microsoft's answer, when it sent one.
        details: Option<Box<ProviderDetails>>,
    },
    /// The caller cancelled this attempt ([`CancelHandle::cancel`](crate::CancelHandle::cancel)).
    #[error("the sign-in attempt was cancelled")]
    Aborted,
    /// The sign-in page or device code waited 10 minutes (or the device code's own lifetime)
    /// without an answer.
    #[error("the sign-in took too long")]
    TimedOut,
    /// Microsoft could not be reached: no network, DNS, TLS or a connection that broke.
    #[error("Microsoft could not be reached")]
    Offline {
        /// The transport error, without any address.
        #[source]
        source: reqwest::Error,
    },
    /// Microsoft asked to wait (`429` or `503` with `Retry-After`) longer than this crate waits
    /// by itself, or kept asking after several attempts.
    #[error("Microsoft asked to wait before trying again")]
    Throttled {
        /// How long Microsoft asked to wait, when it said.
        retry_after: Option<Duration>,
    },
    /// The refresh token no longer works (expired, revoked, password changed, consent
    /// withdrawn, new requirements) or Graph refused a freshly refreshed token: the user has
    /// to sign in again.
    #[error("the account has to sign in again")]
    SignInAgain {
        /// Microsoft's answer, when it sent one.
        details: Option<Box<ProviderDetails>>,
    },
    /// The sign-in that was meant to renew an account signed in as another one
    /// ([`AccountIdentity::ensure_same_account`](crate::AccountIdentity::ensure_same_account)).
    #[error("signed in as a different account")]
    DifferentAccount {
        /// The e-mail address (or user principal name) of the account that signed in, for
        /// "You signed in as {other}".
        signed_in_as: String,
    },
    /// The same user signed in, but their OneDrive is now another drive (an organisation
    /// deleted and recreated it): [`AccountIdentity::ensure_same_account`](crate::AccountIdentity::ensure_same_account).
    /// Nothing is synced: a folder bound to the old drive is never compared with the new one.
    #[error("the account's OneDrive was replaced by another drive")]
    DriveReplaced {
        /// The account's e-mail address (or user principal name).
        email: String,
    },
    /// A refresh with a stored refresh token signed in as another account than the one it was
    /// stored for (the ID token names another tenant or user). The token is not used and the
    /// rotation it brought is not stored; the account has to sign in again.
    #[error("the stored sign-in belongs to another account")]
    AccountMismatch,
    /// The account signed in, but it has no OneDrive: Graph answers `404` for `/me/drive`, and
    /// for a work or school account also `403 accessDenied` or `400 BadRequest` (no SharePoint
    /// licence; ARCHITECTURE §5).
    /// Microsoft creates a work or school OneDrive the first time the user opens it on the web,
    /// and some organisations give none (DESIGN §7.3, "No OneDrive").
    #[error("the account has no OneDrive yet")]
    NoDrive {
        /// The account's e-mail address, when it was read before the drive was asked for.
        email: Option<String>,
        /// Microsoft's answer.
        details: Box<ProviderDetails>,
    },
    /// Microsoft answered with an error this crate does not single out.
    #[error("Microsoft answered with an error")]
    Provider {
        /// Microsoft's answer.
        details: Box<ProviderDetails>,
    },
    /// Microsoft's answer did not have the documented shape.
    #[error("Microsoft's answer could not be understood: {reason}")]
    InvalidResponse {
        /// What was wrong, a fixed sentence.
        reason: &'static str,
    },
    /// The sign-in succeeded without a permission my-drive needs.
    #[error("the sign-in did not grant every permission my-drive needs")]
    PermissionsNotGranted {
        /// The missing scopes.
        missing: Vec<&'static str>,
    },
    /// This upload needs `SharePoint`'s own permission, which this account does not have. Only an
    /// upload gives this, only for a file too large for [`Graph::upload_small`](crate::Graph::upload_small),
    /// and only where `SharePoint` does not open its upload addresses by themselves
    /// (ARCHITECTURE §5). It never ends the sign-in: everything else goes on. The answer is kept for
    /// an hour, or until [`Session::refresh_now`](crate::Session::refresh_now).
    #[error("this upload needs a permission for SharePoint: {problem}")]
    UploadPermission {
        /// What is in the way, and so who can change it.
        problem: UploadProblem,
        /// Microsoft's answer, when it was a refusal.
        details: Option<Box<ProviderDetails>>,
    },
    /// Something on this computer failed (the loopback listener, the random number generator,
    /// the TLS set-up).
    #[error("{context}")]
    Local {
        /// What failed, a fixed sentence.
        context: &'static str,
        /// The system's error.
        #[source]
        source: io::Error,
    },
}

impl Error {
    /// A stable code for this error, the same in every version: for the daemon's D-Bus
    /// errors, logs and tests. Never shown as the error's text.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::AdminConsentRequired { .. } => "admin_consent_required",
            Self::BlockedByPolicy { .. } => "blocked_by_policy",
            Self::CancelledByUser { .. } => "cancelled_by_user",
            Self::Aborted => "aborted",
            Self::TimedOut => "timed_out",
            Self::Offline { .. } => "offline",
            Self::Throttled { .. } => "throttled",
            Self::SignInAgain { .. } => "sign_in_again",
            Self::DifferentAccount { .. } => "different_account",
            Self::DriveReplaced { .. } => "drive_replaced",
            Self::AccountMismatch => "account_mismatch",
            Self::NoDrive { .. } => "no_drive",
            Self::Provider { .. } => "provider_error",
            Self::InvalidResponse { .. } => "invalid_response",
            Self::PermissionsNotGranted { .. } => "permissions_not_granted",
            Self::UploadPermission { problem, .. } => problem.code(),
            Self::Local { .. } => "local_failure",
        }
    }

    /// Plain text for "Show details" and "Copy details" (DESIGN §7.3): Microsoft's answer
    /// when the error carries one ([`ProviderDetails::to_text`]), otherwise what this crate
    /// knows (the reason an answer was refused, the missing permissions, the system's error,
    /// the wait asked for). `None` when there is nothing more to say than the error itself.
    /// The text may hold Microsoft's words: show it as plain text.
    #[must_use]
    pub fn details_text(&self) -> Option<String> {
        if let Some(details) = self.details() {
            return Some(details.to_text());
        }
        let mut text = format!("Error: {}\n", self.code());
        match self {
            Self::InvalidResponse { reason } => {
                let _ = writeln!(text, "Reason: {reason}");
            }
            Self::PermissionsNotGranted { missing } => {
                let _ = writeln!(text, "Missing permissions: {}", missing.join(", "));
            }
            Self::UploadPermission { problem, .. } => {
                let _ = writeln!(text, "Permission: SharePoint {PERMISSION}, {problem}");
            }
            Self::Local { context, source } => {
                let _ = writeln!(text, "What failed: {context}");
                let _ = writeln!(text, "System error: {source}");
                if let Some(code) = source.raw_os_error() {
                    let _ = writeln!(text, "OS error: {code}");
                }
            }
            Self::Throttled { retry_after } => match retry_after {
                Some(wait) => {
                    let _ = writeln!(text, "Retry after: {} seconds", wait.as_secs());
                }
                None => {
                    let _ = writeln!(text, "Retry after: not given");
                }
            },
            Self::Offline { source } => {
                let _ = writeln!(text, "Transport error: {source}");
                let mut cause = std::error::Error::source(source);
                while let Some(inner) = cause {
                    let _ = writeln!(text, "Caused by: {inner}");
                    cause = std::error::Error::source(inner);
                }
            }
            _ => return None,
        }
        Some(text)
    }

    /// A copy of this error, for the errors a session remembers ([`Session`](crate::Session)
    /// returns a terminal refresh error again on every call); `None` for the two that hold a
    /// system error ([`Error::Offline`], [`Error::Local`]), which are never terminal.
    pub(crate) fn replay(&self) -> Option<Self> {
        Some(match self {
            Self::AdminConsentRequired {
                tenant_id,
                organisation,
                details,
            } => Self::AdminConsentRequired {
                tenant_id: *tenant_id,
                organisation: organisation.clone(),
                details: details.clone(),
            },
            Self::BlockedByPolicy { details } => Self::BlockedByPolicy {
                details: details.clone(),
            },
            Self::CancelledByUser { details } => Self::CancelledByUser {
                details: details.clone(),
            },
            Self::Aborted => Self::Aborted,
            Self::TimedOut => Self::TimedOut,
            Self::Throttled { retry_after } => Self::Throttled {
                retry_after: *retry_after,
            },
            Self::SignInAgain { details } => Self::SignInAgain {
                details: details.clone(),
            },
            Self::DifferentAccount { signed_in_as } => Self::DifferentAccount {
                signed_in_as: signed_in_as.clone(),
            },
            Self::DriveReplaced { email } => Self::DriveReplaced {
                email: email.clone(),
            },
            Self::AccountMismatch => Self::AccountMismatch,
            Self::NoDrive { email, details } => Self::NoDrive {
                email: email.clone(),
                details: details.clone(),
            },
            Self::Provider { details } => Self::Provider {
                details: details.clone(),
            },
            Self::InvalidResponse { reason } => Self::InvalidResponse { reason },
            Self::PermissionsNotGranted { missing } => Self::PermissionsNotGranted {
                missing: missing.clone(),
            },
            Self::UploadPermission { problem, details } => Self::UploadPermission {
                problem: *problem,
                details: details.clone(),
            },
            Self::Offline { .. } | Self::Local { .. } => return None,
        })
    }

    /// Microsoft's code and message, for "Show details", when the error carries them.
    #[must_use]
    pub fn details(&self) -> Option<&ProviderDetails> {
        match self {
            Self::AdminConsentRequired { details, .. }
            | Self::BlockedByPolicy { details }
            | Self::NoDrive { details, .. }
            | Self::Provider { details } => Some(details),
            Self::CancelledByUser { details }
            | Self::SignInAgain { details }
            | Self::UploadPermission { details, .. } => details.as_deref(),
            _ => None,
        }
    }

    /// Fills in the organisation of [`Error::AdminConsentRequired`] from an account that
    /// signed in before (renewing a sign-in, changing the client id), when the error does not
    /// carry them already. A personal account has no organisation to approve anything: for one,
    /// the error becomes [`Error::Provider`] with the same details. Other errors are returned
    /// unchanged.
    #[must_use]
    pub fn with_known_account(self, account: &crate::AccountIdentity) -> Self {
        match self {
            Self::AdminConsentRequired { details, .. }
                if account.kind() == crate::AccountKind::Personal =>
            {
                Self::Provider { details }
            }
            Self::AdminConsentRequired {
                tenant_id,
                organisation,
                details,
            } => Self::AdminConsentRequired {
                tenant_id: tenant_id.or_else(|| account.tenant_id().copied()),
                organisation: organisation.or_else(|| account.organisation().map(str::to_owned)),
                details,
            },
            other => other,
        }
    }

    pub(crate) fn offline(source: reqwest::Error) -> Self {
        Self::Offline {
            source: source.without_url(),
        }
    }
}

/// The most text kept from any one field Microsoft sent, in bytes.
const TEXT_CAP: usize = 2048;
/// The most `AADSTS` codes kept from one answer.
const CODES_CAP: usize = 16;

/// Microsoft's answer to a failed request, kept as data for "Show details" (DESIGN §7.3).
///
/// Every text field is Microsoft's, capped at 2 KiB, and has to be shown as plain text: it is
/// text from outside.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ProviderDetails {
    /// The error code: OAuth's `error` (`invalid_grant`, `access_denied`) or Graph's
    /// `error.code` (`InvalidAuthenticationToken`).
    pub code: String,
    /// Microsoft's message: OAuth's `error_description` or Graph's `error.message`.
    pub message: String,
    /// The Microsoft Entra `AADSTS` numbers, from the structured `error_codes` field, or from
    /// the code that opens `error_description` on a browser redirect, which has no other field.
    pub error_codes: Vec<u32>,
    /// The HTTP status, when the answer came over HTTP (not through the browser).
    pub http_status: Option<u16>,
    /// Microsoft Entra's `trace_id` or Graph's `request-id`, which an administrator can look up.
    pub trace_id: Option<String>,
    /// Microsoft Entra's `correlation_id` or Graph's `client-request-id`.
    pub correlation_id: Option<String>,
    /// When Microsoft says it happened, as it wrote it.
    pub timestamp: Option<String>,
}

impl ProviderDetails {
    /// Plain text for "Copy details": one `Name: value` line per field that is set.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(text, "Error: {}", self.code);
        if !self.error_codes.is_empty() {
            let codes: Vec<String> = self
                .error_codes
                .iter()
                .map(|code| format!("AADSTS{code}"))
                .collect();
            let _ = writeln!(text, "Codes: {}", codes.join(", "));
        }
        if !self.message.is_empty() {
            let _ = writeln!(text, "Message: {}", self.message);
        }
        if let Some(status) = self.http_status {
            let _ = writeln!(text, "HTTP status: {status}");
        }
        for (name, value) in [
            ("Trace ID", &self.trace_id),
            ("Correlation ID", &self.correlation_id),
            ("Timestamp", &self.timestamp),
        ] {
            if let Some(value) = value {
                let _ = writeln!(text, "{name}: {value}");
            }
        }
        text
    }

    pub(crate) fn has_code(&self, codes: &[u32]) -> bool {
        self.error_codes.iter().any(|code| codes.contains(code))
    }
}

/// The start of `text`, at most [`TEXT_CAP`] bytes, cut on a character boundary.
fn cap_str(text: &str) -> String {
    let mut end = text.len().min(TEXT_CAP);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Cuts `text` to at most [`TEXT_CAP`] bytes on a character boundary.
pub(crate) fn cap_text(text: String) -> String {
    if text.len() > TEXT_CAP {
        cap_str(&text)
    } else {
        text
    }
}

/// The `AADSTS` number that opens a Microsoft Entra `error_description`
/// (`"AADSTS65001: The user or administrator has not consented…"`): the digits right after the
/// prefix at the very start, ended by `:`. Anything else gives `None`; the text itself is never
/// used for anything but this classification.
pub(crate) fn leading_aadsts_code(description: &str) -> Option<u32> {
    let rest = description.strip_prefix("AADSTS")?;
    let digits_end = rest.find(|c: char| !c.is_ascii_digit())?;
    if digits_end == 0 || digits_end > 9 || !rest[digits_end..].starts_with(':') {
        return None;
    }
    rest[..digits_end].parse().ok()
}

/// The OAuth 2.0 error answer of Microsoft Entra's token and device code endpoints
/// (RFC 6749 §5.2 plus Microsoft's fields).
#[derive(Deserialize)]
struct OAuthErrorBody {
    error: String,
    #[serde(default)]
    error_description: Option<String>,
    #[serde(default)]
    error_codes: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    trace_id: Option<String>,
    #[serde(default)]
    correlation_id: Option<String>,
    #[serde(default)]
    timestamp: Option<String>,
}

/// What stands in an answer's text for a secret this crate sent.
const REMOVED: &str = "[removed]";

/// `text` without any of `secrets`, as they are, as a form encodes them, or as an address does.
fn without_secrets(text: String, secrets: &[&str]) -> String {
    let mut forms: Vec<Zeroizing<String>> = secrets
        .iter()
        .filter(|secret| !secret.is_empty())
        .flat_map(|secret| {
            let form: Zeroizing<String> =
                Zeroizing::new(form_urlencoded::byte_serialize(secret.as_bytes()).collect());
            let in_address = Zeroizing::new(form.replace('+', "%20"));
            let in_address = Zeroizing::new(in_address.replace('*', "%2A"));
            let in_address = Zeroizing::new(in_address.replace("%7E", "~"));
            [Zeroizing::new((*secret).to_owned()), form, in_address]
        })
        .collect();
    // One may be the beginning of another: the longest goes first, so nothing of it is left.
    forms.sort_by_key(|form| std::cmp::Reverse(form.len()));
    forms.iter().fold(text, |text, form| {
        if text.contains(form.as_str()) {
            Zeroizing::new(text).replace(form.as_str(), REMOVED)
        } else {
            text
        }
    })
}

/// Parses an OAuth error body. `None` when it is not one (the caller then reports the status).
///
/// `secrets` are the ones the request carried (the authorisation code, the PKCE verifier, the
/// device code, the refresh token). An error may quote them, and its text goes to "Show details"
/// and the clipboard, while nobody outside this crate knows the values to look for. So they are
/// taken out here, before the text is cut to its cap: a secret cut in two would not be found.
pub(crate) fn parse_oauth_error(
    body: &[u8],
    http_status: Option<u16>,
    secrets: &[&str],
) -> Option<ProviderDetails> {
    let clean = |text| cap_text(without_secrets(text, secrets));
    let parsed: OAuthErrorBody = serde_json::from_slice(body).ok()?;
    if parsed.error.is_empty() {
        return None;
    }
    let error_codes: Vec<u32> = parsed
        .error_codes
        .unwrap_or_default()
        .iter()
        .filter_map(|value| value.as_u64().and_then(|n| u32::try_from(n).ok()))
        .take(CODES_CAP)
        .collect();
    Some(ProviderDetails {
        code: clean(parsed.error),
        message: clean(parsed.error_description.unwrap_or_default()),
        error_codes,
        http_status,
        trace_id: parsed.trace_id.map(clean),
        correlation_id: parsed.correlation_id.map(clean),
        timestamp: parsed.timestamp.map(clean),
    })
}

/// How many levels of a Graph error (the error, its `innerError`, that one's, and on) are
/// looked into at most.
const MAX_ERROR_DEPTH: usize = 16;

/// Graph's error answer, `{"error": {"code", "message", "innerError": {...}}}`, parsed once and
/// then only walked by reference: reading each `innerError` into a value of its own copied
/// everything below it once per level, which a hostile body could turn into many seconds.
pub(crate) struct GraphErrorBody(serde_json::Value);

impl GraphErrorBody {
    /// Parses `body`; one that is not JSON is an error with nothing in it.
    pub(crate) fn parse(body: &[u8]) -> Self {
        Self(serde_json::from_slice(body).unwrap_or_default())
    }

    /// The error and its chain of inner errors, the outermost first.
    fn levels(&self) -> impl Iterator<Item = &serde_json::Value> {
        std::iter::successors(self.0.get("error"), |error| {
            // The OneDrive API spells it in lower case.
            error.get("innerError").or_else(|| error.get("innererror"))
        })
        .take(MAX_ERROR_DEPTH)
    }

    /// Every `code` of the error and its inner errors, the outermost first.
    pub(crate) fn codes(&self) -> impl Iterator<Item = &str> {
        self.levels()
            .filter_map(|error| error.get("code")?.as_str())
    }

    /// The details to show; when the body is not a Graph error, only the HTTP status.
    pub(crate) fn details(&self, http_status: u16) -> ProviderDetails {
        fn text(object: Option<&serde_json::Value>, key: &str) -> Option<String> {
            object?.get(key)?.as_str().map(cap_str)
        }
        let mut levels = self.levels();
        let error = levels.next();
        let inner = levels.next();
        let Some(code) = text(error, "code") else {
            return ProviderDetails {
                code: format!("http_{http_status}"),
                http_status: Some(http_status),
                ..ProviderDetails::default()
            };
        };
        ProviderDetails {
            code,
            message: text(error, "message").unwrap_or_default(),
            error_codes: Vec::new(),
            http_status: Some(http_status),
            trace_id: text(inner, "request-id"),
            correlation_id: text(inner, "client-request-id"),
            timestamp: text(inner, "date"),
        }
    }
}

/// Where an OAuth error came from: the same answer means different things in each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OAuthStage {
    /// The browser's redirect to the loopback listener.
    Redirect,
    /// Exchanging an authorisation code.
    CodeExchange,
    /// Asking the device code endpoint for a code.
    DeviceStart,
    /// Polling for a device code sign-in.
    DevicePoll,
    /// Renewing tokens with a refresh token.
    Refresh,
}

/// Microsoft Entra errors meaning only an administrator of the organisation can approve the
/// app (Microsoft's "AADSTS error codes" reference): 90094 admin consent required, 90095 admin
/// consent required with the request workflow, 900941 admin consent required (the app asks
/// for permissions that need it). 65001 ("not consented") is not among them: a user who may
/// consent sees the consent page again by signing in, so at refresh it means "sign in again".
pub(crate) const ADMIN_CONSENT_CODES: &[u32] = &[90094, 90095, 900_941];

/// "The user or administrator has not consented": at refresh, consent was withdrawn.
pub(crate) const CONSENT_MISSING: u32 = 65001;

/// Microsoft Entra errors meaning a policy of the organisation refused the sign-in: 50097
/// device authentication required, 50105 user not assigned to the app, 53000 device not
/// compliant, 53001 device not domain joined, 53002 app not approved, 53003 blocked by
/// conditional access, 53004 proof-up blocked, 530003 managed device required, 530032 blocked
/// by a security policy.
pub(crate) const POLICY_CODES: &[u32] = &[
    50097, 50105, 53000, 53001, 53002, 53003, 53004, 530_003, 530_032,
];

/// Turns Microsoft's OAuth error into the matching [`Error`]. `tenant` is the account's tenant
/// when it is known from a structured source (the session's ID token): it fills
/// [`Error::AdminConsentRequired`]'s tenant, and the personal accounts tenant never gets that
/// error, since there is no organisation to approve anything.
pub(crate) fn classify_oauth_error(
    details: ProviderDetails,
    stage: OAuthStage,
    tenant: Option<TenantId>,
) -> Error {
    let details = Box::new(details);
    let personal = tenant.is_some_and(|tenant| tenant.is_personal_accounts());
    if details.has_code(ADMIN_CONSENT_CODES) && !personal {
        return Error::AdminConsentRequired {
            tenant_id: tenant,
            organisation: None,
            details,
        };
    }
    if details.has_code(POLICY_CODES) {
        return Error::BlockedByPolicy { details };
    }
    if stage == OAuthStage::Refresh && details.has_code(&[CONSENT_MISSING]) {
        return Error::SignInAgain {
            details: Some(details),
        };
    }
    match (details.code.as_str(), stage) {
        ("access_denied" | "authorization_declined", _) => Error::CancelledByUser {
            details: Some(details),
        },
        ("expired_token", OAuthStage::DevicePoll) => Error::TimedOut,
        ("invalid_grant" | "interaction_required" | "login_required", OAuthStage::Refresh) => {
            Error::SignInAgain {
                details: Some(details),
            }
        }
        _ => Error::Provider { details },
    }
}

/// Whether Microsoft's OAuth error to a refresh will be the same answer next time: every
/// error it sent as a client error (`4xx` with an OAuth body), except the ones it documents as
/// temporary. Transport failures, throttling, server errors and answers that are not OAuth
/// errors are not.
pub(crate) fn refresh_error_is_terminal(details: &ProviderDetails) -> bool {
    let client_error = details
        .http_status
        .is_some_and(|status| (400..500).contains(&status) && status != 408 && status != 429);
    client_error
        && !matches!(
            details.code.as_str(),
            "temporarily_unavailable" | "server_error"
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn leading_codes_only_in_microsofts_format() {
        assert_eq!(
            leading_aadsts_code("AADSTS65001: The user or administrator has not consented"),
            Some(65001)
        );
        assert_eq!(leading_aadsts_code("AADSTS530032: Blocked"), Some(530_032));
        for text in [
            "",
            "AADSTS",
            "AADSTS:",
            "AADSTS65001",
            "AADSTS65001 no colon",
            " AADSTS65001: leading space",
            "Error AADSTS65001: not at the start",
            "AADSTS9999999999: too long",
            "aadsts65001: lowercase",
            "AADSTS-1: negative",
        ] {
            assert_eq!(leading_aadsts_code(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_quoted_secret_is_removed_from_every_field_whole() {
        let code = "0.AX/secret+co*de=";
        // The second secret begins with the first, and one stands across the cap.
        let longer = "0.AX/secret+co*de=-and-more";
        let padding = "x".repeat(TEXT_CAP - 5);
        let body = serde_json::json!({
            "error": format!("bad {code}"),
            "error_description": format!("{longer} 0.AX%2Fsecret%2Bco*de%3D 0.AX%2Fsecret%2Bco%2Ade%3D {padding}"),
            "trace_id": code,
            "correlation_id": format!("{padding}{code}"),
            "timestamp": format!("at {longer}"),
        });
        let details =
            parse_oauth_error(body.to_string().as_bytes(), None, &["", code, longer]).unwrap();
        let shown = format!("{details:?}{}", details.to_text());
        for part in ["0.AX", "secret", "and-more"] {
            assert!(!shown.contains(part), "{part}");
        }
        assert_eq!(details.code, "bad [removed]");
        assert!(
            details
                .message
                .starts_with("[removed] [removed] [removed] xxx")
        );
        assert_eq!(details.trace_id.as_deref(), Some("[removed]"));
        assert_eq!(details.timestamp.as_deref(), Some("at [removed]"));
    }

    #[test]
    fn oauth_errors_parse_with_microsofts_fields() {
        let body = br#"{"error":"invalid_grant","error_description":"AADSTS65001: The user or administrator has not consented to use the application.","error_codes":[65001],"timestamp":"2026-12-15 10:00:00Z","trace_id":"00000000-0000-0000-0000-00000000aaaa","correlation_id":"00000000-0000-0000-0000-00000000bbbb","suberror":"consent_required"}"#;
        let details = parse_oauth_error(body, Some(400), &[]).unwrap();
        assert_eq!(details.code, "invalid_grant");
        assert_eq!(details.error_codes, vec![65001]);
        assert_eq!(details.http_status, Some(400));
        assert_eq!(
            details.trace_id.as_deref(),
            Some("00000000-0000-0000-0000-00000000aaaa")
        );
        // 65001 is not an administrator's matter: at a code exchange it is Microsoft's error
        // as it is, at a refresh the consent was withdrawn and signing in again asks for it.
        assert!(matches!(
            classify_oauth_error(details.clone(), OAuthStage::CodeExchange, None),
            Error::Provider { .. }
        ));
        assert!(matches!(
            classify_oauth_error(details, OAuthStage::Refresh, None),
            Error::SignInAgain { details: Some(_) }
        ));
    }

    #[test]
    fn only_administrator_codes_need_the_organisation_and_never_for_personal_accounts() {
        let details = |codes: &[u32]| ProviderDetails {
            code: "invalid_grant".to_owned(),
            error_codes: codes.to_vec(),
            http_status: Some(400),
            ..ProviderDetails::default()
        };
        let work = TenantId::parse("11111111-2222-3333-4444-555555555555").unwrap();
        for code in [90094, 90095, 900_941] {
            for stage in [
                OAuthStage::Redirect,
                OAuthStage::CodeExchange,
                OAuthStage::DeviceStart,
                OAuthStage::DevicePoll,
                OAuthStage::Refresh,
            ] {
                assert!(
                    matches!(
                        classify_oauth_error(details(&[code]), stage, Some(work)),
                        Error::AdminConsentRequired { tenant_id: Some(t), .. } if t == work
                    ),
                    "{code} {stage:?}"
                );
                assert!(
                    !matches!(
                        classify_oauth_error(
                            details(&[code]),
                            stage,
                            Some(crate::PERSONAL_ACCOUNTS_TENANT)
                        ),
                        Error::AdminConsentRequired { .. }
                    ),
                    "{code} {stage:?} personal"
                );
            }
        }
        assert!(matches!(
            classify_oauth_error(details(&[65001]), OAuthStage::Redirect, Some(work)),
            Error::Provider { .. }
        ));
    }

    #[test]
    fn terminal_refresh_errors_are_client_errors_microsoft_does_not_call_temporary() {
        let details = |code: &str, status| ProviderDetails {
            code: code.to_owned(),
            http_status: Some(status),
            ..ProviderDetails::default()
        };
        for (code, status) in [
            ("invalid_client", 401),
            ("invalid_client", 400),
            ("unauthorized_client", 400),
            ("invalid_grant", 400),
            ("invalid_request", 400),
            ("invalid_scope", 400),
        ] {
            assert!(refresh_error_is_terminal(&details(code, status)), "{code}");
        }
        for (code, status) in [
            ("temporarily_unavailable", 400),
            ("server_error", 400),
            ("invalid_grant", 500),
            ("invalid_grant", 503),
            ("slow_down", 429),
            ("invalid_request", 408),
        ] {
            assert!(!refresh_error_is_terminal(&details(code, status)), "{code}");
        }
        assert!(!refresh_error_is_terminal(&ProviderDetails::default()));
    }

    #[test]
    fn every_error_has_a_stable_code_and_the_quiet_ones_have_details() {
        let invalid = Error::InvalidResponse {
            reason: "the token answer is not valid",
        };
        assert_eq!(invalid.code(), "invalid_response");
        assert_eq!(
            invalid.details_text().unwrap(),
            "Error: invalid_response\nReason: the token answer is not valid\n"
        );
        let missing = Error::PermissionsNotGranted {
            missing: vec!["User.Read", "Files.ReadWrite.All"],
        };
        assert_eq!(missing.code(), "permissions_not_granted");
        assert!(
            missing
                .details_text()
                .unwrap()
                .contains("Missing permissions: User.Read, Files.ReadWrite.All")
        );
        let local = Error::Local {
            context: "the sign-in listener could not be opened",
            source: io::Error::from_raw_os_error(24),
        };
        assert_eq!(local.code(), "local_failure");
        let text = local.details_text().unwrap();
        assert!(text.contains("What failed: the sign-in listener could not be opened"));
        assert!(text.contains("OS error: 24"));
        let throttled = Error::Throttled {
            retry_after: Some(Duration::from_secs(120)),
        };
        assert_eq!(throttled.code(), "throttled");
        assert!(
            throttled
                .details_text()
                .unwrap()
                .contains("Retry after: 120 seconds")
        );
        assert!(
            Error::Throttled { retry_after: None }
                .details_text()
                .unwrap()
                .contains("not given")
        );
        assert_eq!(Error::Aborted.details_text(), None);
        let provider = Error::Provider {
            details: Box::new(ProviderDetails {
                code: "invalid_client".to_owned(),
                ..ProviderDetails::default()
            }),
        };
        assert_eq!(provider.code(), "provider_error");
        assert!(
            provider
                .details_text()
                .unwrap()
                .starts_with("Error: invalid_client")
        );
        let codes = [
            Error::AdminConsentRequired {
                tenant_id: None,
                organisation: None,
                details: Box::default(),
            }
            .code(),
            Error::BlockedByPolicy {
                details: Box::default(),
            }
            .code(),
            Error::CancelledByUser { details: None }.code(),
            Error::Aborted.code(),
            Error::TimedOut.code(),
            Error::Throttled { retry_after: None }.code(),
            Error::SignInAgain { details: None }.code(),
            Error::DifferentAccount {
                signed_in_as: String::new(),
            }
            .code(),
            Error::DriveReplaced {
                email: String::new(),
            }
            .code(),
            Error::AccountMismatch.code(),
            Error::NoDrive {
                email: None,
                details: Box::default(),
            }
            .code(),
            provider.code(),
            invalid.code(),
            missing.code(),
            local.code(),
        ];
        let mut unique = codes.to_vec();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), codes.len());
    }

    #[test]
    fn replayed_errors_are_equal_copies() {
        let error = Error::SignInAgain {
            details: Some(Box::new(ProviderDetails {
                code: "invalid_grant".to_owned(),
                ..ProviderDetails::default()
            })),
        };
        let copy = error.replay().unwrap();
        assert_eq!(copy.code(), error.code());
        assert_eq!(copy.details(), error.details());
        assert!(
            Error::Local {
                context: "x",
                source: io::Error::other("y")
            }
            .replay()
            .is_none()
        );
    }

    #[test]
    fn classification_follows_the_design_rows() {
        let details = |code: &str, codes: &[u32]| ProviderDetails {
            code: code.to_owned(),
            error_codes: codes.to_vec(),
            ..ProviderDetails::default()
        };
        let classify = |code, codes, stage| classify_oauth_error(details(code, codes), stage, None);
        assert!(matches!(
            classify("access_denied", &[53003], OAuthStage::Redirect),
            Error::BlockedByPolicy { .. }
        ));
        assert!(matches!(
            classify("access_denied", &[65004], OAuthStage::Redirect),
            Error::CancelledByUser { .. }
        ));
        assert!(matches!(
            classify("access_denied", &[90094], OAuthStage::Redirect),
            Error::AdminConsentRequired { .. }
        ));
        assert!(matches!(
            classify("invalid_grant", &[70008], OAuthStage::Refresh),
            Error::SignInAgain { .. }
        ));
        assert!(matches!(
            classify("invalid_grant", &[70008], OAuthStage::CodeExchange),
            Error::Provider { .. }
        ));
        assert!(matches!(
            classify("interaction_required", &[50076], OAuthStage::Refresh),
            Error::SignInAgain { .. }
        ));
        assert!(matches!(
            classify("expired_token", &[], OAuthStage::DevicePoll),
            Error::TimedOut
        ));
        assert!(matches!(
            classify("authorization_declined", &[], OAuthStage::DevicePoll),
            Error::CancelledByUser { .. }
        ));
        assert!(matches!(
            classify("invalid_client", &[700_016], OAuthStage::CodeExchange),
            Error::Provider { .. }
        ));
    }

    #[test]
    fn graph_errors_parse_or_fall_back_to_the_status() {
        let body = br#"{"error":{"code":"InvalidAuthenticationToken","message":"Access token has expired.","innerError":{"date":"2026-12-15T10:00:00","request-id":"00000000-0000-0000-0000-00000000cccc","client-request-id":"00000000-0000-0000-0000-00000000dddd"}}}"#;
        let details = GraphErrorBody::parse(body).details(401);
        assert_eq!(details.code, "InvalidAuthenticationToken");
        assert_eq!(details.message, "Access token has expired.");
        assert_eq!(
            details.trace_id.as_deref(),
            Some("00000000-0000-0000-0000-00000000cccc")
        );
        let fallback = GraphErrorBody::parse(b"<html>gateway</html>").details(502);
        assert_eq!(fallback.code, "http_502");
        assert_eq!(fallback.http_status, Some(502));
    }

    #[test]
    fn display_never_contains_microsofts_text() {
        let error = Error::Provider {
            details: Box::new(ProviderDetails {
                code: "weird_code".to_owned(),
                message: "<script>secret text</script>".to_owned(),
                ..ProviderDetails::default()
            }),
        };
        let shown = error.to_string();
        assert!(!shown.contains("weird_code") && !shown.contains("script"));
        let text = error.details().unwrap().to_text();
        assert!(text.contains("Error: weird_code"));
        assert!(text.contains("Message: <script>secret text</script>"));
    }

    #[test]
    fn long_text_is_capped_on_a_character_boundary() {
        let capped = cap_text("é".repeat(TEXT_CAP));
        assert!(capped.len() <= TEXT_CAP);
        assert!(capped.chars().all(|c| c == 'é'));
    }

    proptest! {
        #[test]
        fn error_parsers_never_panic(body in proptest::collection::vec(any::<u8>(), 0..512)) {
            let _ = parse_oauth_error(&body, Some(400), &["a"]);
            let _ = GraphErrorBody::parse(&body).details(500);
        }

        #[test]
        fn aadsts_prefix_never_panics(text in ".{0,40}") {
            let _ = leading_aadsts_code(&text);
        }

        #[test]
        fn aadsts_prefix_reads_any_code(code in 0u32..1_000_000_000, rest in ".{0,20}") {
            let text = format!("AADSTS{code}:{rest}");
            prop_assert_eq!(leading_aadsts_code(&text), Some(code));
        }
    }
}
