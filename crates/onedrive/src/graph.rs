//! Microsoft Graph: the account's identity (`/me`, `/me/drive`, `/organization`) and its quota;
//! the drive's items are read in `listing`, through the same requests.

use std::time::SystemTime;

use reqwest::StatusCode;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderName, HeaderValue};
use serde::Deserialize;
use url::Url;
use zeroize::Zeroizing;

use crate::endpoints::Endpoints;
use crate::error::{Error, GraphErrorBody, ProviderDetails};
use crate::guid::TenantId;
use crate::http::{self, Idempotent};
use crate::identity::{AccountIdentity, AccountKind, DriveType, IdentityParts, Quota, RawQuota};
use crate::secret::{AccessToken, zeroizing_bytes};
use crate::session::Session;

/// `/me`, only the fields used.
const ME: &str = "me?$select=id,displayName,mail,userPrincipalName";
/// `/me/drive`, only the fields used.
const DRIVE: &str = "me/drive?$select=id,driveType";
/// `/me/drive`'s quota.
const DRIVE_QUOTA: &str = "me/drive?$select=quota";
/// The signed-in user's organisation (work and school accounts).
const ORGANISATION: &str = "organization?$select=id,displayName";

/// Microsoft Graph for one signed-in account. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Graph {
    session: Session,
}

/// `Prefer`, which Graph reads for optional behaviour (ARCHITECTURE §5, "Headers").
const PREFER: HeaderName = HeaderName::from_static("prefer");

/// A Graph answer: the body of a success, or Microsoft's error, its details and as parsed.
pub(crate) enum Answer {
    Ok(Zeroizing<Vec<u8>>),
    Failed {
        details: ProviderDetails,
        error: GraphErrorBody,
    },
}

impl Graph {
    /// Graph through `session`'s tokens.
    #[must_use]
    pub fn new(session: Session) -> Self {
        Self { session }
    }

    /// The session behind this client.
    #[must_use]
    pub fn session(&self) -> &Session {
        &self.session
    }

    /// The account's canonical identity (ARCHITECTURE §5): `/me`, `/me/drive`, the ID token's
    /// tenant and, for work and school accounts, the organisation's name.
    ///
    /// # Errors
    ///
    /// [`Error::NoDrive`] when the account has no OneDrive yet; [`Error::InvalidResponse`] when
    /// the answers disagree (a work account whose Graph user is not the ID token's, or a drive
    /// type that does not match the account); and the errors of every Graph call. The
    /// organisation's name is only shown: when it cannot be read the identity has none, and
    /// only [`Error::SignInAgain`] (or another error that stopped the session) fails the call.
    pub async fn account_identity(&self) -> Result<AccountIdentity, Error> {
        let me = match self.get(ME).await? {
            Answer::Ok(body) => parse_me(&body)?,
            Answer::Failed { details, .. } => {
                return Err(Error::Provider {
                    details: Box::new(details),
                });
            }
        };
        let claims = self.session.id_claims().clone();
        let kind = account_kind(claims.tenant_id);
        if kind == AccountKind::WorkOrSchool
            && !claims
                .object_id
                .as_deref()
                .is_some_and(|oid| me.id.eq_ignore_ascii_case(oid))
        {
            return Err(Error::InvalidResponse {
                reason: "Graph's user is not the one who signed in",
            });
        }
        let drive = match self.get(DRIVE).await? {
            Answer::Ok(body) => parse_drive(&body)?,
            Answer::Failed { details, .. } => {
                return Err(drive_failure(details, kind, Some(me.email)));
            }
        };
        let organisation = match kind {
            AccountKind::Personal => None,
            AccountKind::WorkOrSchool => self.organisation_name(&claims.tenant_id).await?,
        };
        AccountIdentity::new(IdentityParts {
            kind,
            user_id: me.id,
            tenant_id: (kind == AccountKind::WorkOrSchool).then_some(claims.tenant_id),
            drive_id: drive.id,
            drive_type: drive.drive_type,
            email: me.email,
            display_name: me.display_name,
            organisation,
        })
        .map_err(|invalid| Error::InvalidResponse {
            reason: invalid.reason,
        })
    }

    /// The drive's quota, raw (DESIGN §5.5 decides what to show).
    ///
    /// # Errors
    ///
    /// [`Error::NoDrive`] when the account has no OneDrive, and the errors of every Graph call.
    pub async fn quota(&self) -> Result<Quota, Error> {
        match self.get(DRIVE_QUOTA).await? {
            Answer::Ok(body) => parse_quota(&body),
            Answer::Failed { details, .. } => Err(drive_failure(
                details,
                account_kind(self.session.tenant_id()),
                None,
            )),
        }
    }

    /// The organisation's display name, or `None` whatever went wrong reading it, except an
    /// error that stopped the session (the account has to sign in again either way).
    async fn organisation_name(&self, tenant: &TenantId) -> Result<Option<String>, Error> {
        let answer = match self.get(ORGANISATION).await {
            Ok(Answer::Ok(body)) => parse_organisation(&body, tenant),
            Ok(Answer::Failed { .. }) => Ok(None),
            Err(error) => Err(error),
        };
        match answer {
            Ok(name) => Ok(name),
            Err(error @ (Error::SignInAgain { .. } | Error::AccountMismatch)) => Err(error),
            Err(error) => {
                // The name is only shown; without it the window says "Your organisation".
                tracing::debug!(
                    code = error.code(),
                    "the organisation's name could not be read"
                );
                Ok(None)
            }
        }
    }

    /// Where this client's requests go.
    pub(crate) fn endpoints(&self) -> &Endpoints {
        &self.session.inner.oauth.inner.endpoints
    }

    /// A `GET` of `path_and_query` under Graph's base, its answer capped at
    /// [`BODY_CAP`](http::BODY_CAP).
    async fn get(&self, path_and_query: &str) -> Result<Answer, Error> {
        let url =
            self.endpoints()
                .graph
                .join(path_and_query)
                .map_err(|_| Error::InvalidResponse {
                    reason: "a Graph address could not be built",
                })?;
        self.get_url(url, http::BODY_CAP, None).await
    }

    /// A `GET` of `url` (on Graph: the caller checked it) with the access token: waits for a
    /// request slot, retries what Microsoft asks to retry, refreshes once on `401` and then
    /// gives up with [`Error::SignInAgain`]. Reads at most `cap` bytes of a success and
    /// [`ERROR_BODY_CAP`](http::ERROR_BODY_CAP) of an error. `prefer` is the `Prefer` header, if
    /// any.
    pub(crate) async fn get_url(
        &self,
        url: Url,
        cap: usize,
        prefer: Option<&'static str>,
    ) -> Result<Answer, Error> {
        let (answer, _) = self.get_url_dated(url, cap, prefer).await?;
        Ok(answer)
    }

    /// As [`get_url`](Self::get_url), with Graph's own time of the answer (its `Date` header),
    /// when it sent one that can be read.
    pub(crate) async fn get_url_dated(
        &self,
        url: Url,
        cap: usize,
        prefer: Option<&'static str>,
    ) -> Result<(Answer, Option<SystemTime>), Error> {
        let inner = &self.session.inner;
        let endpoints = &inner.oauth.inner.endpoints;
        // The semaphore is never closed; were it, the request would simply go without a slot.
        let _permit = inner.permits.acquire().await.ok();
        let mut refreshed = false;
        loop {
            let (token, generation) = self.session.current().await?;
            let authorization = bearer(&token)?;
            let response = http::send(
                || {
                    let request = inner
                        .oauth
                        .inner
                        .http
                        .get(url.clone())
                        .header(AUTHORIZATION, authorization.clone())
                        .header(ACCEPT, "application/json");
                    match prefer {
                        Some(prefer) => request.header(PREFER, prefer),
                        None => request,
                    }
                },
                Idempotent::Yes,
                &inner.throttle,
                &endpoints.timing,
            )
            .await?;
            let status = response.status();
            let date = http::date(response.headers());
            if status.is_success() {
                let body = http::read_body_capped(response, cap).await?;
                return Ok((Answer::Ok(body), date));
            }
            let error = GraphErrorBody::parse(&http::read_error_body(response).await?);
            let details = error.details(status.as_u16());
            if status == StatusCode::UNAUTHORIZED {
                if refreshed {
                    return Err(Error::SignInAgain {
                        details: Some(Box::new(details)),
                    });
                }
                tracing::debug!("Graph refused the access token; refreshing once");
                self.session.refresh_after_rejection(generation).await?;
                refreshed = true;
                continue;
            }
            return Ok((Answer::Failed { details, error }, date));
        }
    }
}

/// Personal for the personal accounts tenant, work or school for any other.
fn account_kind(tenant: TenantId) -> AccountKind {
    if tenant.is_personal_accounts() {
        AccountKind::Personal
    } else {
        AccountKind::WorkOrSchool
    }
}

/// What a failed `/me/drive` means. `404` is "no drive" for every account. For a work or
/// school account two more answers are: `403` with Graph's code `accessDenied` (the
/// organisation gives this user no OneDrive) and `400` with Graph's code `BadRequest` (the
/// organisation has no SharePoint Online licence; the request is a fixed, valid one, so a
/// `400` cannot be about it). They are told apart by status and Graph's `error.code`, never by
/// the message text. Everything else is [`Error::Provider`].
fn drive_failure(details: ProviderDetails, kind: AccountKind, email: Option<String>) -> Error {
    let work = kind == AccountKind::WorkOrSchool;
    let no_drive = match (details.http_status, details.code.as_str()) {
        (Some(404), _) => true,
        (Some(403), code) => work && code.eq_ignore_ascii_case("accessDenied"),
        (Some(400), code) => work && code.eq_ignore_ascii_case("BadRequest"),
        _ => false,
    };
    if no_drive {
        Error::NoDrive {
            email,
            details: Box::new(details),
        }
    } else {
        Error::Provider {
            details: Box::new(details),
        }
    }
}

/// `Authorization: Bearer …`, marked sensitive (HTTP/2 never indexes it, `Debug` hides it) and
/// built in a buffer that is wiped when the client drops it.
pub(crate) fn bearer(token: &AccessToken) -> Result<HeaderValue, Error> {
    let mut value = Zeroizing::new(Vec::with_capacity(7 + token.expose_secret().len()));
    value.extend_from_slice(b"Bearer ");
    value.extend_from_slice(token.expose_secret().as_bytes());
    let mut header = HeaderValue::from_maybe_shared(zeroizing_bytes(value)).map_err(|_| {
        Error::InvalidResponse {
            reason: "the access token holds characters a header cannot",
        }
    })?;
    header.set_sensitive(true);
    Ok(header)
}

/// What is read from `/me`.
#[derive(Debug)]
pub(crate) struct Me {
    pub(crate) id: String,
    pub(crate) email: String,
    pub(crate) display_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawMe {
    id: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    mail: Option<String>,
    #[serde(default)]
    user_principal_name: Option<String>,
}

/// Parses `/me`: the e-mail address is `mail`, or `userPrincipalName` without one (personal
/// accounts often have no `mail`).
pub(crate) fn parse_me(body: &[u8]) -> Result<Me, Error> {
    let raw: RawMe = serde_json::from_slice(body).map_err(|_| Error::InvalidResponse {
        reason: "Graph's user is not valid",
    })?;
    let email = raw
        .mail
        .filter(|mail| !mail.trim().is_empty())
        .or(raw.user_principal_name.filter(|upn| !upn.trim().is_empty()))
        .ok_or(Error::InvalidResponse {
            reason: "Graph's user has no e-mail address or user principal name",
        })?;
    Ok(Me {
        id: raw.id,
        email,
        display_name: raw.display_name,
    })
}

/// What is read from `/me/drive`.
#[derive(Debug)]
pub(crate) struct Drive {
    pub(crate) id: String,
    pub(crate) drive_type: DriveType,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDrive {
    id: String,
    drive_type: String,
}

/// Parses `/me/drive`'s id and type (`personal` or `business`; a user's own drive is never a
/// `documentLibrary`).
pub(crate) fn parse_drive(body: &[u8]) -> Result<Drive, Error> {
    let raw: RawDrive = serde_json::from_slice(body).map_err(|_| Error::InvalidResponse {
        reason: "Graph's drive is not valid",
    })?;
    let drive_type = match raw.drive_type.as_str() {
        "personal" => DriveType::Personal,
        "business" => DriveType::Business,
        _ => {
            return Err(Error::InvalidResponse {
                reason: "the account's drive is neither personal nor business",
            });
        }
    };
    Ok(Drive {
        id: raw.id,
        drive_type,
    })
}

#[derive(Deserialize)]
struct RawDriveQuota {
    #[serde(default)]
    quota: Option<RawQuota>,
}

/// Parses `/me/drive?$select=quota`; a drive without a `quota` object reports nothing.
pub(crate) fn parse_quota(body: &[u8]) -> Result<Quota, Error> {
    let raw: RawDriveQuota = serde_json::from_slice(body).map_err(|_| Error::InvalidResponse {
        reason: "Graph's quota is not valid",
    })?;
    Ok(raw.quota.map(Quota::from).unwrap_or_default())
}

#[derive(Deserialize)]
struct RawOrganisations {
    value: Vec<RawOrganisation>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawOrganisation {
    id: String,
    #[serde(default)]
    display_name: Option<String>,
}

/// The display name of the organisation whose id is `tenant`: a structured field, and only
/// when the organisation Graph returned is the one the ID token named.
pub(crate) fn parse_organisation(body: &[u8], tenant: &TenantId) -> Result<Option<String>, Error> {
    let raw: RawOrganisations =
        serde_json::from_slice(body).map_err(|_| Error::InvalidResponse {
            reason: "Graph's organisation is not valid",
        })?;
    Ok(raw
        .value
        .into_iter()
        .find(|organisation| TenantId::parse(&organisation.id).ok() == Some(*tenant))
        .and_then(|organisation| organisation.display_name)
        .filter(|name| !name.trim().is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn me_prefers_mail_and_falls_back_to_the_principal_name() {
        let me = parse_me(br#"{"id":"0a1b2c3d4e5f6a7b","displayName":"Test Person","mail":null,"userPrincipalName":"person@example.com"}"#).unwrap();
        assert_eq!(me.email, "person@example.com");
        let me =
            parse_me(br#"{"id":"x","mail":"a@example.com","userPrincipalName":"b@example.com"}"#)
                .unwrap();
        assert_eq!(me.email, "a@example.com");
        assert!(parse_me(br#"{"id":"x","mail":"","userPrincipalName":null}"#).is_err());
    }

    #[test]
    fn drives_are_personal_or_business() {
        assert_eq!(
            parse_drive(br#"{"id":"b!x","driveType":"business"}"#)
                .unwrap()
                .drive_type,
            DriveType::Business
        );
        assert!(parse_drive(br#"{"id":"b!x","driveType":"documentLibrary"}"#).is_err());
    }

    #[test]
    fn the_organisation_name_comes_only_from_the_matching_tenant() {
        let tenant = TenantId::parse("11111111-2222-3333-4444-555555555555").unwrap();
        let body = br#"{"value":[{"id":"99999999-2222-3333-4444-555555555555","displayName":"Other"},{"id":"11111111-2222-3333-4444-555555555555","displayName":"Contoso Test"}]}"#;
        assert_eq!(
            parse_organisation(body, &tenant).unwrap().as_deref(),
            Some("Contoso Test")
        );
        let other =
            br#"{"value":[{"id":"99999999-2222-3333-4444-555555555555","displayName":"Other"}]}"#;
        assert_eq!(parse_organisation(other, &tenant).unwrap(), None);
    }

    #[test]
    fn a_missing_drive_is_told_by_status_and_code() {
        let details = |status, code: &str| ProviderDetails {
            code: code.to_owned(),
            message: "Tenant does not have a SPO license.".to_owned(),
            http_status: Some(status),
            ..ProviderDetails::default()
        };
        let work = AccountKind::WorkOrSchool;
        let personal = AccountKind::Personal;
        for (status, code, kind, no_drive) in [
            (404, "itemNotFound", work, true),
            (404, "itemNotFound", personal, true),
            (403, "accessDenied", work, true),
            (403, "accessDenied", personal, false),
            (403, "Authorization_RequestDenied", work, false),
            (400, "BadRequest", work, true),
            (400, "BadRequest", personal, false),
            (400, "invalidRequest", work, false),
            (500, "generalException", work, false),
        ] {
            let error = drive_failure(details(status, code), kind, None);
            assert_eq!(
                matches!(error, Error::NoDrive { .. }),
                no_drive,
                "{status} {code} {kind:?}"
            );
        }
    }

    #[test]
    fn a_drive_without_quota_reports_nothing() {
        assert_eq!(parse_quota(b"{}").unwrap(), Quota::default());
    }

    #[test]
    fn the_bearer_header_is_sensitive() {
        let header = bearer(&AccessToken::new("abc".to_owned())).unwrap();
        assert!(header.is_sensitive());
        assert_eq!(header.as_bytes(), b"Bearer abc");
        assert!(!format!("{header:?}").contains("abc"));
        assert!(bearer(&AccessToken::new("a\nb".to_owned())).is_err());
    }
}
