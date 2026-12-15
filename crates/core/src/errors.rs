//! How every failure of a sign-in becomes the `{code, details, …}` the window shows (DESIGN
//! §7.3, §7.8), and what each error of the password store means for an account.
//!
//! `details` always starts with "my-drive error: {code}" and holds nothing secret: it is built
//! from Microsoft's error fields ([`my_drive_onedrive::Error::details_text`]), the fixed sentences
//! of this crate and the system's error text, never from a token, a code or an address with a
//! query.

use std::fmt::Write as _;

use my_drive_ipc::types::{SignInError, StatusReason, codes};
use my_drive_onedrive::{ClientId, Error as ProviderError};
use my_drive_secrets::Error as StoreError;

/// A failed sign-in, boxed: [`SignInError`] is large, and it travels through every step.
pub(crate) type Failure = Box<SignInError>;

/// The reason a password store error gives for "missing" (DESIGN §5.2, "Which password store
/// row shows").
pub(crate) fn missing_reason(error: &StoreError) -> StatusReason {
    match error {
        StoreError::NoService(_) => StatusReason::NotRunning,
        StoreError::EncryptionUnsupported(_) => StatusReason::NoEncryption,
        _ => StatusReason::NotAnswering,
    }
}

/// The first line of every `details`, and the error chain after it.
fn details(code: &str, body: Option<String>) -> String {
    let mut text = format!("my-drive error: {code}\n");
    if let Some(body) = body {
        text.push_str(&body);
        if !text.ends_with('\n') {
            text.push('\n');
        }
    }
    text
}

/// What failed and the system's error, as `details` lines.
fn chain(what: &str, error: &(dyn std::error::Error + 'static)) -> String {
    let mut text = format!("What failed: {what}\nError: {error}\n");
    let mut cause = error.source();
    while let Some(inner) = cause {
        let _ = writeln!(text, "Caused by: {inner}");
        cause = inner.source();
    }
    text
}

/// A sign-in error with only a code and details.
fn plain(code: &str, body: Option<String>) -> SignInError {
    SignInError {
        code: code.to_owned(),
        details: details(code, body),
        ..SignInError::default()
    }
}

/// The sign-in was cancelled here.
pub(crate) fn aborted() -> Failure {
    Box::new(plain(codes::ABORTED, None))
}

/// Something on this computer failed: `what` a fixed sentence.
pub(crate) fn local(what: &str, error: &(dyn std::error::Error + 'static)) -> Failure {
    Box::new(plain(codes::LOCAL_FAILURE, Some(chain(what, error))))
}

/// The account is added already, as `account`.
pub(crate) fn already_added(account: &str) -> Failure {
    Box::new(SignInError {
        account_id: Some(account.to_owned()),
        ..plain(codes::ALREADY_ADDED, None)
    })
}

/// A store error met while the store was being made ready or the sign-in saved. `creating`:
/// the daemon had asked the store to create a keyring.
pub(crate) fn from_store(error: &StoreError, creating: bool) -> Failure {
    Box::new(match error {
        StoreError::Cancelled => *aborted(),
        StoreError::Dismissed | StoreError::Locked if creating => plain(
            codes::NO_KEYRING_OPEN,
            Some(chain("the password store's keyring", error)),
        ),
        StoreError::Dismissed | StoreError::Locked => plain(
            codes::KEYRING_STILL_LOCKED,
            Some(chain("unlocking the keyring", error)),
        ),
        StoreError::NoKeyring => plain(
            codes::NO_DEFAULT_KEYRING,
            Some(chain("finding the default keyring", error)),
        ),
        other => SignInError {
            reason: Some(missing_reason(other)),
            ..plain(
                codes::NO_SECRET_STORE,
                Some(chain("using the password store", other)),
            )
        },
    })
}

/// An error of Microsoft's side or of the sign-in itself. `client_id` builds the administrator
/// consent address.
pub(crate) fn from_provider(error: &ProviderError, client_id: &ClientId) -> Failure {
    let code = error.code();
    let mut result = Box::new(plain(code, error.details_text()));
    match error {
        ProviderError::Aborted => return aborted(),
        ProviderError::AdminConsentRequired {
            tenant_id,
            organisation,
            ..
        } => {
            result.organisation.clone_from(organisation);
            result.admin_consent_address =
                tenant_id.and_then(|tenant| tenant.admin_consent_address(client_id));
        }
        ProviderError::Throttled { retry_after } => {
            result.retry_at = retry_after.map(|wait| {
                crate::unix_now().saturating_add(i64::try_from(wait.as_secs()).unwrap_or(i64::MAX))
            });
        }
        ProviderError::PermissionsNotGranted { missing } => {
            result.missing = Some(missing.iter().map(|scope| (*scope).to_owned()).collect());
        }
        ProviderError::DifferentAccount { signed_in_as } => {
            result.other_email = Some(signed_in_as.clone());
        }
        ProviderError::NoDrive { email, .. } => {
            result.email.clone_from(email);
        }
        _ => {}
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_drive_onedrive::TenantId;
    use std::time::Duration;

    #[test]
    fn every_details_starts_with_its_code() {
        let errors = [
            from_store(&StoreError::Locked, false),
            from_store(&StoreError::Dismissed, true),
            from_store(&StoreError::NoKeyring, false),
            from_store(&StoreError::TimedOut, false),
            from_store(&StoreError::Cancelled, false),
            from_provider(&ProviderError::TimedOut, &ClientId::builtin()),
            local("opening a file", &std::io::Error::other("disk on fire")),
            already_added("x"),
        ];
        for error in errors {
            assert!(
                error
                    .details
                    .starts_with(&format!("my-drive error: {}\n", error.code)),
                "{error:?}"
            );
        }
    }

    #[test]
    fn store_errors_pick_the_design_rows() {
        assert_eq!(
            from_store(&StoreError::Locked, false).code,
            "keyring_still_locked"
        );
        assert_eq!(
            from_store(&StoreError::Dismissed, false).code,
            "keyring_still_locked"
        );
        assert_eq!(
            from_store(&StoreError::Dismissed, true).code,
            "no_keyring_open"
        );
        assert_eq!(
            from_store(&StoreError::NoKeyring, true).code,
            "no_default_keyring"
        );
        assert_eq!(from_store(&StoreError::Cancelled, true).code, "aborted");
        let missing = from_store(&StoreError::TimedOut, false);
        assert_eq!(missing.code, "no_secret_store");
        assert_eq!(missing.reason, Some(StatusReason::NotAnswering));
        let missing = from_store(&StoreError::Protocol("x"), false);
        assert_eq!(missing.reason, Some(StatusReason::NotAnswering));
    }

    #[test]
    fn provider_errors_carry_their_fields() {
        let tenant = TenantId::parse("11111111-2222-3333-4444-555555555555").unwrap();
        let consent = from_provider(
            &ProviderError::AdminConsentRequired {
                tenant_id: Some(tenant),
                organisation: Some("Contoso".to_owned()),
                details: Box::default(),
            },
            &ClientId::builtin(),
        );
        assert_eq!(consent.code, "admin_consent_required");
        assert_eq!(consent.organisation.as_deref(), Some("Contoso"));
        assert_eq!(
            consent.admin_consent_address.as_deref(),
            Some(
                "https://login.microsoftonline.com/11111111-2222-3333-4444-555555555555/\
                 adminconsent?client_id=ad35f57e-d23f-4a68-a1fb-42d6b1c559c8"
            )
        );
        let throttled = from_provider(
            &ProviderError::Throttled {
                retry_after: Some(Duration::from_secs(600)),
            },
            &ClientId::builtin(),
        );
        assert!(throttled.retry_at.unwrap() >= crate::unix_now() + 599);
        let missing = from_provider(
            &ProviderError::PermissionsNotGranted {
                missing: vec!["User.Read"],
            },
            &ClientId::builtin(),
        );
        assert_eq!(missing.missing, Some(vec!["User.Read".to_owned()]));
        assert!(missing.details.contains("Missing permissions: User.Read"));
        let other = from_provider(
            &ProviderError::DifferentAccount {
                signed_in_as: "b@example.com".to_owned(),
            },
            &ClientId::builtin(),
        );
        assert_eq!(other.other_email.as_deref(), Some("b@example.com"));
        assert_eq!(
            from_provider(&ProviderError::Aborted, &ClientId::builtin()).code,
            "aborted"
        );
    }
}
