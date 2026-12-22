//! Microsoft sign-in: the authorisation code flow with PKCE through the system browser and a
//! loopback redirect, the device code flow, and token refresh (ARCHITECTURE §5).
//!
//! my-drive is a public client: no request carries a client secret.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use tokio::time::Instant;
use url::Url;

use crate::cancel::{CancelHandle, CancelWaiter, cancel_pair};
use crate::endpoints::Endpoints;
use crate::error::{
    Error, OAuthStage, ProviderDetails, classify_oauth_error, parse_oauth_error,
    refresh_error_is_terminal,
};
use crate::guid::{ClientId, TenantId};
use crate::http::{self, Idempotent, Throttle};
use crate::loopback::{Limits, LoopbackListener, Redirect, SIGN_IN_TIMEOUT};
use crate::pkce::{Pkce, new_state};
use crate::secret::{
    AccessToken, AuthorizationCode, DeviceCode, PkceVerifier, RefreshToken, State, form_body,
    zeroizing_bytes,
};
use crate::sharepoint;

/// The scopes every sign-in asks for: `openid` (the ID token, whose `tid` tells personal from
/// work and school accounts and names the organisation's tenant), `profile` (the ID token's
/// `oid`, which Microsoft includes only with it), `offline_access` (a refresh token),
/// `User.Read` (`/me`) and `Files.ReadWrite.All` (own files and files shared with the user).
/// SharePoint libraries (`Sites.ReadWrite.All`) come later and only when asked for.
pub const SCOPES: &str = "openid profile offline_access User.Read Files.ReadWrite.All";

/// The scopes the token must carry; a sign-in granting fewer is refused.
const REQUIRED_SCOPES: &[&str] = &["User.Read", "Files.ReadWrite.All"];

/// The fields of a token request that hold a secret.
const SECRET_FIELDS: &[&str] = &["code", "code_verifier", "device_code", "refresh_token"];

/// The redirect URI registered for the built-in client id, and the one a user's own app
/// registration needs ("Mobile and desktop applications"). Microsoft lets the port of a
/// loopback redirect vary, so each sign-in uses `http://localhost:{port}` with a port of its
/// own.
pub const REDIRECT_URI: &str = "http://localhost";

/// The issuer every Microsoft identity platform v2 ID token of tenant `{tid}` carries.
const ISSUER_PREFIX: &str = "https://login.microsoftonline.com/";

/// The longest a device code may stay valid, whatever the answer says.
const MAX_DEVICE_CODE_LIFETIME: Duration = Duration::from_secs(30 * 60);

/// Device code polling, in Microsoft's seconds ([`Timing::poll_second`](crate::endpoints::Timing)):
/// the interval when the answer gives none (RFC 8628 §3.2), the shortest and longest interval
/// used whatever it says, and what `slow_down` adds (RFC 8628 §3.5).
const DEFAULT_POLL_SECONDS: u32 = 5;
const MIN_POLL_SECONDS: u32 = 1;
const MAX_POLL_SECONDS: u32 = 60;
const SLOW_DOWN_SECONDS: u32 = 5;

/// The device code verification addresses Microsoft uses, host and exact path:
/// `microsoft.com/devicelogin` for work and school accounts, `www.microsoft.com/link` for
/// personal ones, and the identity platform's own device page. Nothing else is shown to the
/// user, not even another path on the same host.
pub const VERIFICATION_ADDRESSES: &[(&str, &str)] = &[
    ("microsoft.com", "/devicelogin"),
    ("www.microsoft.com", "/devicelogin"),
    ("microsoft.com", "/link"),
    ("www.microsoft.com", "/link"),
    ("login.microsoftonline.com", "/common/oauth2/deviceauth"),
    ("login.microsoft.com", "/common/oauth2/deviceauth"),
];

/// Talks to Microsoft's sign-in endpoints for one client id. Cheap to clone; clones share one
/// HTTP client. Throttling is per account and per sign-in attempt, not per client: one
/// account's `429` never holds up another account's refresh or a new sign-in.
#[derive(Clone)]
pub struct OAuthClient {
    pub(crate) inner: Arc<OAuthInner>,
}

pub(crate) struct OAuthInner {
    pub(crate) http: reqwest::Client,
    pub(crate) endpoints: Endpoints,
    client_id: ClientId,
}

impl fmt::Debug for OAuthClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthClient")
            .field("client_id", &self.inner.client_id)
            .finish_non_exhaustive()
    }
}

impl OAuthClient {
    /// A client for Microsoft's own endpoints with `client_id` (the built-in
    /// [`BUILTIN_CLIENT_ID`](crate::BUILTIN_CLIENT_ID) or the user's own).
    ///
    /// # Errors
    ///
    /// [`Error::Local`] when the TLS or HTTP client cannot be set up.
    pub fn new(client_id: ClientId) -> Result<Self, Error> {
        Self::with_endpoints(client_id, Endpoints::microsoft()?)
    }

    /// A client for a fake Microsoft server on a loopback address, for this crate's
    /// integration tests only (see [`TestEndpoints`](crate::TestEndpoints)).
    ///
    /// # Errors
    ///
    /// When an address is not plain HTTP on loopback, or the HTTP client cannot be set up.
    #[cfg(feature = "test-endpoints")]
    pub fn for_tests(
        client_id: ClientId,
        endpoints: crate::endpoints::TestEndpoints,
    ) -> Result<Self, Error> {
        Self::with_endpoints(client_id, endpoints.into_endpoints()?)
    }

    /// As [`for_tests`](Self::for_tests), with `address` (plain HTTP on loopback) standing for the
    /// `SharePoint` host named `host`: what is sent there, a token included, goes to `address`.
    ///
    /// # Errors
    ///
    /// As [`for_tests`](Self::for_tests).
    #[cfg(feature = "test-endpoints")]
    #[doc(hidden)]
    pub fn for_tests_with_sharepoint(
        client_id: ClientId,
        endpoints: crate::endpoints::TestEndpoints,
        address: &str,
        host: &str,
    ) -> Result<Self, Error> {
        let address = crate::endpoints::TestEndpoints::loopback_base(address)?;
        let mut endpoints = endpoints.into_endpoints()?;
        endpoints.sharepoint = Some((address, host.to_owned()));
        Self::with_endpoints(client_id, endpoints)
    }

    fn with_endpoints(client_id: ClientId, endpoints: Endpoints) -> Result<Self, Error> {
        Ok(Self {
            inner: Arc::new(OAuthInner {
                http: http::build_client(&endpoints)?,
                endpoints,
                client_id,
            }),
        })
    }

    /// The client id this client signs in with.
    #[must_use]
    pub fn client_id(&self) -> &ClientId {
        &self.inner.client_id
    }

    /// Starts a browser sign-in: opens the loopback listener and builds the sign-in address
    /// with a fresh PKCE verifier and `state`. The caller opens [`BrowserSignIn::sign_in_url`]
    /// in the browser (the daemon uses the OpenURI portal) and awaits
    /// [`BrowserSignIn::finish`]. The 10 minutes start now.
    ///
    /// # Errors
    ///
    /// [`Error::Local`] when no loopback port can be opened or the random number generator
    /// fails.
    pub async fn start_browser_sign_in(
        &self,
        options: &BrowserSignInOptions,
    ) -> Result<BrowserSignIn, Error> {
        let listener = LoopbackListener::bind().await?;
        let redirect_uri = listener.redirect_uri();
        let pkce = Pkce::generate()?;
        let state = new_state()?;
        let mut url = self.inner.endpoints.authorize.clone();
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("client_id", &self.inner.client_id.to_string())
                .append_pair("response_type", "code")
                .append_pair("redirect_uri", &redirect_uri)
                .append_pair("response_mode", "query")
                .append_pair("scope", SCOPES)
                .append_pair("state", state.expose_secret())
                .append_pair("code_challenge", &pkce.challenge)
                .append_pair("code_challenge_method", "S256");
            match options
                .login_hint
                .as_deref()
                .filter(|hint| valid_login_hint(hint))
            {
                Some(hint) => {
                    query.append_pair("login_hint", hint);
                }
                None => {
                    query.append_pair("prompt", "select_account");
                }
            }
        }
        tracing::debug!(port = listener.port(), "browser sign-in started");
        let (cancel, waiter) = cancel_pair();
        Ok(BrowserSignIn {
            oauth: self.clone(),
            url: SignInUrl(url),
            listener,
            state,
            verifier: pkce.verifier,
            redirect_uri,
            cancel,
            waiter,
            deadline: Instant::now() + SIGN_IN_TIMEOUT,
            throttle: Throttle::default(),
        })
    }

    /// Starts a device code sign-in (for the CLI without a browser on the machine). The
    /// verification address is returned only after its host was checked to be Microsoft's.
    ///
    /// # Errors
    ///
    /// The errors of [`Error`] for Microsoft's answer; [`Error::InvalidResponse`] when the
    /// verification address is not on a Microsoft host.
    pub async fn start_device_sign_in(&self) -> Result<DeviceSignIn, Error> {
        let client_id = self.inner.client_id.to_string();
        let throttle = Throttle::default();
        let body = form_body(&[("client_id", &client_id), ("scope", SCOPES)]);
        let response = self
            .post_form(&self.inner.endpoints.device_code, &body, &throttle)
            .await?;
        let status = response.status();
        let body = http::read_body(response).await?;
        if !status.is_success() {
            return Err(oauth_failure(
                &body,
                status.as_u16(),
                OAuthStage::DeviceStart,
            ));
        }
        let parsed = parse_device_code_response(&body)?;
        let timing = self.inner.endpoints.timing;
        let interval = timing.poll_second
            * parsed
                .interval_seconds
                .clamp(MIN_POLL_SECONDS, MAX_POLL_SECONDS);
        let (cancel, waiter) = cancel_pair();
        Ok(DeviceSignIn {
            oauth: self.clone(),
            device_code: parsed.device_code,
            user_code: parsed.user_code,
            verification_uri: parsed.verification_uri,
            expires_at: Instant::now() + parsed.expires_in,
            interval,
            cancel,
            waiter,
            throttle,
        })
    }

    /// Exchanges an authorisation code with its PKCE verifier.
    async fn exchange_code(
        &self,
        code: &AuthorizationCode,
        verifier: &PkceVerifier,
        redirect_uri: &str,
        throttle: &Throttle,
    ) -> Result<TokenSet, Error> {
        let client_id = self.inner.client_id.to_string();
        let answer = self
            .token_request(
                &[
                    ("client_id", &client_id),
                    ("grant_type", "authorization_code"),
                    ("code", code.expose_secret()),
                    ("redirect_uri", redirect_uri),
                    ("code_verifier", verifier.expose_secret()),
                    ("scope", SCOPES),
                ],
                throttle,
                Resource::Graph,
            )
            .await?;
        match answer {
            Ok(tokens) => tokens.into_token_set(self),
            Err(details) => Err(classify_oauth_error(
                details,
                OAuthStage::CodeExchange,
                None,
            )),
        }
    }

    /// Renews the tokens with a refresh token, through the account's own `throttle`. The
    /// answer's refresh token, when there is one, replaces the old one (Microsoft rotates
    /// them). `tenant` is the account's, for classifying Microsoft's errors.
    pub(crate) async fn refresh(
        &self,
        refresh_token: &RefreshToken,
        throttle: &Throttle,
        tenant: TenantId,
    ) -> Result<TokenAnswer, RefreshFailure> {
        let client_id = self.inner.client_id.to_string();
        let answer = self
            .token_request(
                &[
                    ("client_id", &client_id),
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh_token.expose_secret()),
                    ("scope", SCOPES),
                ],
                throttle,
                Resource::Graph,
            )
            .await;
        match answer {
            Ok(Ok(tokens)) => Ok(tokens),
            Ok(Err(details)) => {
                let terminal = refresh_error_is_terminal(&details);
                Err(RefreshFailure {
                    error: classify_oauth_error(details, OAuthStage::Refresh, Some(tenant)),
                    terminal,
                })
            }
            Err(error) => {
                // An answer without the scopes my-drive needs will not get better by asking
                // again: consent was reduced, and only a new sign-in asks for it.
                let terminal = matches!(error, Error::PermissionsNotGranted { .. });
                Err(RefreshFailure { error, terminal })
            }
        }
    }

    /// A token for uploads to `host`, a `SharePoint` host, from the account's refresh token, through
    /// the account's own `throttle`. As with [`refresh`](Self::refresh), a refresh token in the
    /// answer replaces the old one. `Ok(Err(_))` is Microsoft's refusal.
    pub(crate) async fn sharepoint_token(
        &self,
        refresh_token: &RefreshToken,
        throttle: &Throttle,
        host: &str,
    ) -> Result<Result<TokenAnswer, ProviderDetails>, Error> {
        let client_id = self.inner.client_id.to_string();
        self.token_request(
            &[
                ("client_id", &client_id),
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token.expose_secret()),
                ("scope", &sharepoint::scopes(host)),
            ],
            throttle,
            Resource::SharePoint(host),
        )
        .await
    }

    /// One `POST` to the token endpoint: the tokens, or Microsoft's OAuth error as data, without
    /// the secrets that were sent.
    async fn token_request(
        &self,
        form: &[(&str, &str)],
        throttle: &Throttle,
        resource: Resource<'_>,
    ) -> Result<Result<TokenAnswer, ProviderDetails>, Error> {
        let body = form_body(form);
        let response = self
            .post_form(&self.inner.endpoints.token, &body, throttle)
            .await?;
        let status = response.status();
        let body = http::read_body(response).await?;
        if status.is_success() {
            return parse_token_response(&body, &self.inner.client_id, resource).map(Ok);
        }
        let secrets: Vec<&str> = form
            .iter()
            .filter(|(name, _)| SECRET_FIELDS.contains(name))
            .map(|(_, value)| *value)
            .collect();
        match parse_oauth_error(&body, Some(status.as_u16()), &secrets) {
            Some(details) => Ok(Err(details)),
            None => Err(Error::Provider {
                details: Box::new(status_only(status.as_u16())),
            }),
        }
    }

    async fn post_form(
        &self,
        url: &Url,
        body: &zeroize::Zeroizing<Vec<u8>>,
        throttle: &Throttle,
    ) -> Result<reqwest::Response, Error> {
        let inner = &self.inner;
        http::send(
            || {
                inner
                    .http
                    .post(url.clone())
                    .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header(ACCEPT, "application/json")
                    .body(zeroizing_bytes(body.clone()))
            },
            Idempotent::No,
            throttle,
            &inner.endpoints.timing,
        )
        .await
    }
}

/// A login hint goes into the address as a parameter; one that is too long or holds control
/// characters is left out rather than sent.
fn valid_login_hint(hint: &str) -> bool {
    !hint.is_empty() && hint.len() <= 320 && !hint.chars().any(char::is_control)
}

fn status_only(status: u16) -> ProviderDetails {
    ProviderDetails {
        code: format!("http_{status}"),
        http_status: Some(status),
        ..ProviderDetails::default()
    }
}

/// A refresh that failed, and whether asking Microsoft again would give the same answer.
#[derive(Debug)]
pub(crate) struct RefreshFailure {
    pub(crate) error: Error,
    pub(crate) terminal: bool,
}

fn oauth_failure(body: &[u8], status: u16, stage: OAuthStage) -> Error {
    match parse_oauth_error(body, Some(status), &[]) {
        Some(details) => classify_oauth_error(details, stage, None),
        None => Error::Provider {
            details: Box::new(status_only(status)),
        },
    }
}

/// Options of a browser sign-in.
#[derive(Clone, Debug, Default)]
pub struct BrowserSignInOptions {
    /// The account expected to sign in (its e-mail address), when signing in again: Microsoft
    /// then offers that account first. Without one, Microsoft asks which account to use
    /// (`prompt=select_account`). A hint is a convenience, not a check: the identity is
    /// compared afterwards ([`AccountIdentity::ensure_same_account`](crate::AccountIdentity::ensure_same_account)).
    pub login_hint: Option<String>,
}

/// The address the user opens to sign in. It holds the client id, the PKCE challenge and the
/// `state`, nothing pre-authenticated, so it may be copied (DESIGN §7.3, "Copy sign-in
/// address"); its `Debug` still leaves out the query.
#[derive(Clone)]
pub struct SignInUrl(Url);

impl SignInUrl {
    /// The full address, to open or copy.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// The host the browser opens (`login.microsoftonline.com`), for "A sign-in page from
    /// {host} opened in your browser".
    #[must_use]
    pub fn host(&self) -> &str {
        self.0.host_str().unwrap_or_default()
    }
}

impl fmt::Debug for SignInUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "SignInUrl({}://{}{}?…)",
            self.0.scheme(),
            self.0.host_str().unwrap_or_default(),
            self.0.path()
        )
    }
}

/// A browser sign-in in progress: the loopback listener is open.
pub struct BrowserSignIn {
    oauth: OAuthClient,
    url: SignInUrl,
    listener: LoopbackListener,
    state: State,
    verifier: PkceVerifier,
    redirect_uri: String,
    cancel: CancelHandle,
    waiter: CancelWaiter,
    deadline: Instant,
    throttle: Throttle,
}

impl fmt::Debug for BrowserSignIn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrowserSignIn")
            .field("url", &self.url)
            .field("redirect_uri", &self.redirect_uri)
            .finish_non_exhaustive()
    }
}

impl BrowserSignIn {
    /// The address to open in the browser.
    #[must_use]
    pub fn sign_in_url(&self) -> &SignInUrl {
        &self.url
    }

    /// The redirect URI of this attempt, `http://localhost:{port}`.
    #[must_use]
    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    /// A handle that cancels this attempt from elsewhere.
    #[must_use]
    pub fn cancel_handle(&self) -> CancelHandle {
        self.cancel.clone()
    }

    /// Waits for the browser to come back (at most 10 minutes from the start), then exchanges
    /// the code. Dropping the future, or cancelling, closes the listener.
    ///
    /// # Errors
    ///
    /// [`Error::TimedOut`], [`Error::Aborted`], and Microsoft's answers as typed errors:
    /// [`Error::CancelledByUser`], [`Error::AdminConsentRequired`], [`Error::BlockedByPolicy`],
    /// [`Error::Provider`] and the others of [`Error`].
    pub async fn finish(self) -> Result<TokenSet, Error> {
        let Self {
            oauth,
            listener,
            state,
            verifier,
            redirect_uri,
            mut waiter,
            deadline,
            throttle,
            ..
        } = self;
        let redirect = listener
            .wait(state, Limits::DEFAULT, deadline, &mut waiter)
            .await?;
        let code = match redirect {
            Redirect::Code(code) => code,
            Redirect::Error(details) => {
                return Err(classify_oauth_error(details, OAuthStage::Redirect, None));
            }
        };
        tokio::select! {
            result = oauth.exchange_code(&code, &verifier, &redirect_uri, &throttle) => result,
            () = waiter.cancelled() => Err(Error::Aborted),
        }
    }
}

/// A device code sign-in in progress: the user enters [`user_code`](Self::user_code) at
/// [`verification_uri`](Self::verification_uri) on any device.
pub struct DeviceSignIn {
    oauth: OAuthClient,
    device_code: DeviceCode,
    user_code: String,
    verification_uri: Url,
    expires_at: Instant,
    interval: Duration,
    cancel: CancelHandle,
    waiter: CancelWaiter,
    throttle: Throttle,
}

impl fmt::Debug for DeviceSignIn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceSignIn")
            .field("user_code", &self.user_code)
            .field("verification_uri", &self.verification_uri.as_str())
            .finish_non_exhaustive()
    }
}

impl DeviceSignIn {
    /// The code the user types on Microsoft's page.
    #[must_use]
    pub fn user_code(&self) -> &str {
        &self.user_code
    }

    /// Microsoft's verification address, checked: `https` on one of Microsoft's hosts.
    #[must_use]
    pub fn verification_uri(&self) -> &str {
        self.verification_uri.as_str()
    }

    /// How long the code stays valid from now.
    #[must_use]
    pub fn expires_in(&self) -> Duration {
        self.expires_at.saturating_duration_since(Instant::now())
    }

    /// A handle that cancels this attempt from elsewhere.
    #[must_use]
    pub fn cancel_handle(&self) -> CancelHandle {
        self.cancel.clone()
    }

    /// Polls until the user signed in, declined, or the code expired (RFC 8628 §3.4, §3.5:
    /// `authorization_pending` waits, `slow_down` adds 5 seconds to the interval). A poll that
    /// could not connect (nothing was sent) is skipped, not the end of the sign-in: the user
    /// may be signing in on a phone while this computer's network comes and goes.
    ///
    /// # Errors
    ///
    /// [`Error::TimedOut`] when the code expired, [`Error::CancelledByUser`] when the user
    /// declined, [`Error::Aborted`] when cancelled, and the others of [`Error`].
    pub async fn finish(self) -> Result<TokenSet, Error> {
        let Self {
            oauth,
            device_code,
            expires_at,
            mut interval,
            mut waiter,
            throttle,
            ..
        } = self;
        let client_id = oauth.inner.client_id.to_string();
        let timing = oauth.inner.endpoints.timing;
        loop {
            tokio::select! {
                () = tokio::time::sleep(interval) => {}
                () = waiter.cancelled() => return Err(Error::Aborted),
            }
            if Instant::now() >= expires_at {
                return Err(Error::TimedOut);
            }
            let form = [
                ("client_id", client_id.as_str()),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("device_code", device_code.expose_secret()),
            ];
            let poll = oauth.token_request(&form, &throttle, Resource::Graph);
            let answer = tokio::select! {
                answer = poll => answer,
                () = waiter.cancelled() => return Err(Error::Aborted),
            };
            let answer = match answer {
                Ok(answer) => answer,
                Err(Error::Offline { source }) if source.is_connect() => {
                    tracing::debug!("a device code poll could not connect; polling on");
                    continue;
                }
                Err(error) => return Err(error),
            };
            match answer {
                Ok(tokens) => return tokens.into_token_set(&oauth),
                Err(details) if details.code == "authorization_pending" => {}
                Err(details) if details.code == "slow_down" => {
                    interval = slowed_down(interval, &timing);
                }
                Err(details) => {
                    return Err(classify_oauth_error(details, OAuthStage::DevicePoll, None));
                }
            }
        }
    }
}

/// The poll interval after a `slow_down`: 5 (Microsoft's) seconds longer, at most 60.
fn slowed_down(interval: Duration, timing: &crate::endpoints::Timing) -> Duration {
    (interval + timing.poll_second * SLOW_DOWN_SECONDS).min(timing.poll_second * MAX_POLL_SECONDS)
}

/// The tokens of a successful sign-in, and the client that got them: a refresh token works
/// only with the client id it was issued to, so the client goes with the tokens into the
/// [`Session`](crate::Session).
#[derive(Debug)]
pub struct TokenSet {
    pub(crate) oauth: OAuthClient,
    pub(crate) access_token: AccessToken,
    pub(crate) refresh_token: RefreshToken,
    pub(crate) refresh_at: Instant,
    pub(crate) id_claims: IdClaims,
}

impl TokenSet {
    /// The access token.
    #[must_use]
    pub fn access_token(&self) -> &AccessToken {
        &self.access_token
    }

    /// The refresh token, for the Secret Service.
    #[must_use]
    pub fn refresh_token(&self) -> &RefreshToken {
        &self.refresh_token
    }

    /// The client id the tokens were issued to, to be stored with the refresh token: a
    /// stored refresh token is used again only with this client id.
    #[must_use]
    pub fn client_id(&self) -> &ClientId {
        self.oauth.client_id()
    }

    /// The tenant the account signed in to ([`PERSONAL_ACCOUNTS_TENANT`](crate::PERSONAL_ACCOUNTS_TENANT)
    /// for personal accounts).
    #[must_use]
    pub fn tenant_id(&self) -> &TenantId {
        &self.id_claims.tenant_id
    }
}

/// A token endpoint answer.
#[derive(Debug)]
pub(crate) struct TokenAnswer {
    pub(crate) access_token: AccessToken,
    pub(crate) refresh_token: Option<RefreshToken>,
    pub(crate) refresh_at: Instant,
    pub(crate) id_claims: Option<IdClaims>,
    /// Whether the access token opens what it was asked for. For Graph always: an answer without
    /// is an error. A `SharePoint` one without still brings the account's next refresh token.
    pub(crate) grants_all: bool,
}

impl TokenAnswer {
    /// A sign-in's answer must carry a refresh token and an ID token.
    fn into_token_set(self, oauth: &OAuthClient) -> Result<TokenSet, Error> {
        Ok(TokenSet {
            oauth: oauth.clone(),
            access_token: self.access_token,
            refresh_token: self.refresh_token.ok_or(Error::InvalidResponse {
                reason: "the sign-in gave no refresh token",
            })?,
            refresh_at: self.refresh_at,
            id_claims: self.id_claims.ok_or(Error::InvalidResponse {
                reason: "the sign-in gave no ID token",
            })?,
        })
    }
}

/// What this crate reads from the ID token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IdClaims {
    pub(crate) tenant_id: TenantId,
    /// The user's object id, lowercase. Always present for work and school accounts; a
    /// personal account's ID token may leave it out.
    pub(crate) object_id: Option<String>,
}

/// `expires_in` and `interval` are numbers in v2's answers; older answers wrote strings.
#[derive(Deserialize)]
#[serde(untagged)]
enum Seconds {
    Number(u64),
    Text(String),
}

impl Seconds {
    fn get(&self) -> Option<u64> {
        match self {
            Self::Number(n) => Some(*n),
            Self::Text(text) => text.parse().ok(),
        }
    }
}

#[derive(Deserialize)]
struct RawTokenResponse {
    token_type: String,
    #[serde(default)]
    scope: Option<String>,
    expires_in: Seconds,
    access_token: SecretString,
    #[serde(default)]
    refresh_token: Option<SecretString>,
    #[serde(default)]
    id_token: Option<SecretString>,
}

/// What an access token is for.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Resource<'a> {
    /// Microsoft Graph.
    Graph,
    /// Uploads to this `SharePoint` host.
    SharePoint(&'a str),
}

impl Resource<'_> {
    /// What my-drive needs there and `scope`, the scopes granted, does not have.
    fn missing(self, scope: &str) -> Vec<&'static str> {
        let required: &[&'static str] = match self {
            Self::Graph => REQUIRED_SCOPES,
            Self::SharePoint(_) => &[sharepoint::PERMISSION],
        };
        let is = |granted: &str, required: &str| match self {
            Self::Graph => scope_is(granted, required),
            Self::SharePoint(host) => sharepoint::grants(granted, host),
        };
        required
            .iter()
            .copied()
            .filter(|required| !scope.split_ascii_whitespace().any(|one| is(one, required)))
            .collect()
    }
}

/// Parses a token endpoint success answer: a `Bearer` token, its lifetime, the scopes granted
/// (every one my-drive needs of `resource`), the refresh token and the ID token's claims.
pub(crate) fn parse_token_response(
    body: &[u8],
    client_id: &ClientId,
    resource: Resource<'_>,
) -> Result<TokenAnswer, Error> {
    let invalid = |reason| Error::InvalidResponse { reason };
    let raw: RawTokenResponse =
        serde_json::from_slice(body).map_err(|_| invalid("the token answer is not valid"))?;
    if !raw.token_type.eq_ignore_ascii_case("bearer") {
        return Err(invalid("the token is not a bearer token"));
    }
    if raw.access_token.expose_secret().is_empty() {
        return Err(invalid("the access token is empty"));
    }
    let missing = (raw.scope.as_deref()).map_or_else(Vec::new, |scope| resource.missing(scope));
    let grants_all = missing.is_empty();
    if !grants_all && matches!(resource, Resource::Graph) {
        return Err(Error::PermissionsNotGranted { missing });
    }
    let lifetime = Duration::from_secs(
        raw.expires_in
            .get()
            .ok_or(invalid("the token lifetime is not a number"))?
            .min(24 * 3600),
    );
    // Renew ahead of expiry: five minutes before, or halfway for short lifetimes.
    let margin = (lifetime / 2).min(Duration::from_secs(300));
    let id_claims = match &raw.id_token {
        Some(token) => Some(parse_id_token(token.expose_secret(), client_id)?),
        None => None,
    };
    Ok(TokenAnswer {
        access_token: AccessToken::from_secret(raw.access_token),
        refresh_token: raw
            .refresh_token
            .filter(|token| !token.expose_secret().is_empty())
            .map(RefreshToken::from_secret),
        refresh_at: Instant::now() + lifetime.saturating_sub(margin),
        id_claims,
        grants_all,
    })
}

/// Whether a granted scope (`Files.ReadWrite.All`, or with Graph's resource prefix) is `required`.
fn scope_is(granted: &str, required: &str) -> bool {
    let bare = granted
        .rsplit_once('/')
        .map_or(granted, |(resource, scope)| {
            if resource.eq_ignore_ascii_case("https://graph.microsoft.com")
                || resource.eq_ignore_ascii_case("00000003-0000-0000-c000-000000000000")
            {
                scope
            } else {
                granted
            }
        });
    bare.eq_ignore_ascii_case(required)
}

#[derive(Deserialize)]
struct RawIdClaims {
    aud: String,
    iss: String,
    tid: String,
    #[serde(default)]
    oid: Option<String>,
}

/// The longest ID token read.
const ID_TOKEN_CAP: usize = 16 * 1024;

/// Reads `tid` and `oid` from the ID token of a token endpoint answer.
///
/// The signature is not checked: the token came straight from Microsoft's token endpoint over
/// TLS in answer to this client's own request, which OpenID Connect Core §3.1.3.7 accepts in
/// place of the signature for the code flow. What is checked: the audience is this client id,
/// the tenant is a GUID, the issuer is that tenant's v2 issuer, and the object id is there for
/// a work or school account (a personal account's may be missing).
pub(crate) fn parse_id_token(token: &str, client_id: &ClientId) -> Result<IdClaims, Error> {
    let invalid = |reason| Error::InvalidResponse { reason };
    if token.len() > ID_TOKEN_CAP {
        return Err(invalid("the ID token is too large"));
    }
    let mut parts = token.split('.');
    let (Some(_header), Some(payload), Some(_signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(invalid("the ID token is not a JWT"));
    };
    let payload = zeroize::Zeroizing::new(
        URL_SAFE_NO_PAD
            .decode(payload)
            .map_err(|_| invalid("the ID token is not a JWT"))?,
    );
    let claims: RawIdClaims = serde_json::from_slice(&payload)
        .map_err(|_| invalid("the ID token's claims are not valid"))?;
    if ClientId::parse(&claims.aud).ok() != Some(*client_id) {
        return Err(invalid("the ID token is for another app"));
    }
    let tenant_id =
        TenantId::parse(&claims.tid).map_err(|_| invalid("the ID token's tenant is not a GUID"))?;
    if claims.iss != format!("{ISSUER_PREFIX}{tenant_id}/v2.0") {
        return Err(invalid("the ID token's issuer is not Microsoft's"));
    }
    let object_id = match claims.oid {
        Some(oid)
            if !oid.is_empty()
                && oid.len() <= 64
                && oid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') =>
        {
            Some(oid.to_ascii_lowercase())
        }
        Some(_) => return Err(invalid("the ID token's object id is not an id")),
        None if tenant_id.is_personal_accounts() => None,
        None => return Err(invalid("the ID token has no object id")),
    };
    Ok(IdClaims {
        tenant_id,
        object_id,
    })
}

#[derive(Deserialize)]
struct RawDeviceCode {
    device_code: SecretString,
    user_code: String,
    #[serde(default)]
    verification_uri: Option<String>,
    #[serde(default)]
    verification_url: Option<String>,
    expires_in: Seconds,
    #[serde(default)]
    interval: Option<Seconds>,
}

pub(crate) struct DeviceCodeAnswer {
    device_code: DeviceCode,
    user_code: String,
    verification_uri: Url,
    expires_in: Duration,
    interval_seconds: u32,
}

/// Parses the device code endpoint's answer. Microsoft's own `message` is not used: the
/// caller words the instruction itself, with the checked address and code.
pub(crate) fn parse_device_code_response(body: &[u8]) -> Result<DeviceCodeAnswer, Error> {
    let invalid = |reason| Error::InvalidResponse { reason };
    let raw: RawDeviceCode =
        serde_json::from_slice(body).map_err(|_| invalid("the device code answer is not valid"))?;
    if raw.device_code.expose_secret().is_empty() {
        return Err(invalid("the device code is empty"));
    }
    if raw.user_code.is_empty()
        || raw.user_code.len() > 32
        || !raw
            .user_code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err(invalid("the user code is not a code"));
    }
    let address = raw
        .verification_uri
        .or(raw.verification_url)
        .ok_or(invalid(
            "the device code answer has no verification address",
        ))?;
    let verification_uri = checked_verification_uri(&address)?;
    let expires_in = Duration::from_secs(
        raw.expires_in
            .get()
            .ok_or(invalid("the device code lifetime is not a number"))?,
    )
    .min(MAX_DEVICE_CODE_LIFETIME);
    let interval_seconds = raw
        .interval
        .and_then(|i| i.get())
        .map_or(DEFAULT_POLL_SECONDS, |seconds| {
            u32::try_from(seconds).unwrap_or(u32::MAX)
        });
    Ok(DeviceCodeAnswer {
        device_code: DeviceCode::from_secret(raw.device_code),
        user_code: raw.user_code,
        verification_uri,
        expires_in,
        interval_seconds,
    })
}

/// The verification address, only if it is exactly one of [`VERIFICATION_ADDRESSES`]: `https`,
/// a known host and path, no user name, password, port, query or fragment (ARCHITECTURE §5:
/// device codes are what phishing abuses, and the address is shown for the user to type).
pub(crate) fn checked_verification_uri(address: &str) -> Result<Url, Error> {
    let refuse = Error::InvalidResponse {
        reason: "the verification address is not one of Microsoft's",
    };
    let url = Url::parse(address).map_err(|_| Error::InvalidResponse {
        reason: "the verification address is not valid",
    })?;
    let known = match url.host() {
        Some(url::Host::Domain(host)) => VERIFICATION_ADDRESSES
            .iter()
            .any(|&(known_host, path)| host == known_host && url.path() == path),
        _ => false,
    };
    if url.scheme() != "https"
        || !known
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(refuse);
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BUILTIN_CLIENT_ID;
    use proptest::prelude::*;

    const TENANT: &str = "11111111-2222-3333-4444-555555555555";

    fn jwt(claims: &serde_json::Value) -> String {
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
        let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
        format!("{header}.{payload}.c2lnbmF0dXJl")
    }

    fn claims(tid: &str) -> serde_json::Value {
        serde_json::json!({
            "aud": BUILTIN_CLIENT_ID.to_string(),
            "iss": format!("https://login.microsoftonline.com/{tid}/v2.0"),
            "tid": tid,
            "oid": "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE",
            "ver": "2.0",
        })
    }

    #[test]
    fn id_tokens_give_their_tenant_and_object() {
        let parsed = parse_id_token(&jwt(&claims(TENANT)), &BUILTIN_CLIENT_ID).unwrap();
        assert_eq!(parsed.tenant_id.to_string(), TENANT);
        assert_eq!(
            parsed.object_id.as_deref(),
            Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
        );
    }

    #[test]
    fn a_personal_id_token_may_leave_out_the_object_id_and_a_work_one_may_not() {
        let personal = crate::PERSONAL_ACCOUNTS_TENANT.to_string();
        let mut without = claims(&personal);
        without.as_object_mut().unwrap().remove("oid");
        let parsed = parse_id_token(&jwt(&without), &BUILTIN_CLIENT_ID).unwrap();
        assert!(parsed.tenant_id.is_personal_accounts());
        assert_eq!(parsed.object_id, None);

        let mut work_without = claims(TENANT);
        work_without.as_object_mut().unwrap().remove("oid");
        assert!(parse_id_token(&jwt(&work_without), &BUILTIN_CLIENT_ID).is_err());
        let mut odd = claims(TENANT);
        odd["oid"] = "a b".into();
        assert!(parse_id_token(&jwt(&odd), &BUILTIN_CLIENT_ID).is_err());
    }

    #[test]
    fn the_scopes_ask_for_the_profile_and_everything_else_needed() {
        let scopes: Vec<&str> = SCOPES.split(' ').collect();
        assert_eq!(
            scopes,
            [
                "openid",
                "profile",
                "offline_access",
                "User.Read",
                "Files.ReadWrite.All"
            ]
        );
    }

    #[test]
    fn id_tokens_for_another_app_or_issuer_are_refused() {
        let mut other_app = claims(TENANT);
        other_app["aud"] = "1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6f".into();
        let mut other_issuer = claims(TENANT);
        other_issuer["iss"] = "https://evil.example/v2.0".into();
        let mut bad_tenant = claims(TENANT);
        bad_tenant["tid"] = "common".into();
        for token in [
            jwt(&other_app),
            jwt(&other_issuer),
            jwt(&bad_tenant),
            "not.a.jwt.at-all".to_owned(),
            "onlyone".to_owned(),
            format!("a.{}.c", "!!!"),
        ] {
            assert!(
                parse_id_token(&token, &BUILTIN_CLIENT_ID).is_err(),
                "{token}"
            );
        }
    }

    #[test]
    fn token_answers_need_bearer_and_the_scopes() {
        let id = jwt(&claims(TENANT));
        let body = serde_json::json!({
            "token_type": "Bearer",
            "scope": "https://graph.microsoft.com/Files.ReadWrite.All https://graph.microsoft.com/User.Read openid",
            "expires_in": 3599,
            "access_token": "fake-access",
            "refresh_token": "fake-refresh",
            "id_token": id,
        });
        let answer = parse_token_response(
            body.to_string().as_bytes(),
            &BUILTIN_CLIENT_ID,
            Resource::Graph,
        )
        .unwrap();
        assert_eq!(answer.access_token.expose_secret(), "fake-access");
        assert!(answer.refresh_at > Instant::now() + Duration::from_secs(3000));

        let mut fewer = body.clone();
        fewer["scope"] = "User.Read openid".into();
        assert!(matches!(
            parse_token_response(fewer.to_string().as_bytes(), &BUILTIN_CLIENT_ID, Resource::Graph),
            Err(Error::PermissionsNotGranted { missing }) if missing == vec!["Files.ReadWrite.All"]
        ));
        let mut mac = body.clone();
        mac["token_type"] = "MAC".into();
        assert!(
            parse_token_response(
                mac.to_string().as_bytes(),
                &BUILTIN_CLIENT_ID,
                Resource::Graph
            )
            .is_err()
        );
        let mut text_lifetime = body;
        text_lifetime["expires_in"] = "3599".into();
        assert!(
            parse_token_response(
                text_lifetime.to_string().as_bytes(),
                &BUILTIN_CLIENT_ID,
                Resource::Graph
            )
            .is_ok()
        );
    }

    #[test]
    fn verification_addresses_must_be_microsofts() {
        for good in [
            "https://microsoft.com/devicelogin",
            "https://www.microsoft.com/link",
            "https://MICROSOFT.COM/devicelogin",
            "https://login.microsoftonline.com/common/oauth2/deviceauth",
        ] {
            assert!(checked_verification_uri(good).is_ok(), "{good}");
        }
        for bad in [
            "http://microsoft.com/devicelogin",
            "https://microsoft.com.evil.example/devicelogin",
            "https://evil.example/microsoft.com",
            "https://microsoft.com@evil.example/",
            "https://user@microsoft.com/devicelogin",
            "https://microsoft.com:8443/devicelogin",
            "https://microsoft.com./devicelogin",
            "https://micr\u{043e}soft.com/devicelogin",
            "https://aka.ms/devicelogin",
            "https://microsoft.com/devicelogin?otc=ABCD",
            "https://microsoft.com/devicelogin#x",
            "https://microsoft.com/devicelogin/",
            "https://microsoft.com/fwlink/?linkid=1",
            "https://www.microsoft.com/en-us/link",
            "https://login.live.com/oauth20_remoteconnect.srf",
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
            "https://microsoft.com/",
            "https://192.0.2.1/",
            "javascript:alert(1)",
            "",
        ] {
            assert!(checked_verification_uri(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn slow_down_adds_five_seconds_up_to_a_minute() {
        let timing = crate::endpoints::Endpoints::microsoft().unwrap().timing;
        let mut interval = Duration::from_secs(5);
        let mut seen = Vec::new();
        for _ in 0..13 {
            interval = slowed_down(interval, &timing);
            seen.push(interval.as_secs());
        }
        assert_eq!(seen, [10, 15, 20, 25, 30, 35, 40, 45, 50, 55, 60, 60, 60]);
    }

    #[test]
    fn device_code_intervals_are_kept_between_one_second_and_a_minute() {
        let answer = |interval: &str| {
            let body = format!(
                r#"{{"device_code":"fake","user_code":"FAKE1234","verification_uri":"https://microsoft.com/devicelogin","expires_in":900{interval}}}"#
            );
            parse_device_code_response(body.as_bytes())
                .unwrap()
                .interval_seconds
                .clamp(MIN_POLL_SECONDS, MAX_POLL_SECONDS)
        };
        assert_eq!(answer(""), 5);
        assert_eq!(answer(r#","interval":0"#), 1);
        assert_eq!(answer(r#","interval":"7""#), 7);
        assert_eq!(answer(r#","interval":86400"#), 60);
        assert_eq!(answer(r#","interval":99999999999"#), 60);
    }

    #[test]
    fn graph_resource_prefixes_are_understood() {
        assert!(scope_is(
            "https://graph.microsoft.com/User.Read",
            "User.Read"
        ));
        assert!(scope_is("user.read", "User.Read"));
        assert!(scope_is(
            "00000003-0000-0000-c000-000000000000/User.Read",
            "User.Read"
        ));
        assert!(!scope_is("https://evil.example/User.Read", "User.Read"));
        assert!(!scope_is("User.ReadBasic.All", "User.Read"));
    }

    proptest! {
        #[test]
        fn token_parsing_never_panics(body in proptest::collection::vec(any::<u8>(), 0..512)) {
            let _ = parse_token_response(&body, &BUILTIN_CLIENT_ID, Resource::Graph);
            let _ = parse_device_code_response(&body);
        }

        #[test]
        fn id_token_parsing_never_panics(token in "[A-Za-z0-9_.-]{0,300}") {
            let _ = parse_id_token(&token, &BUILTIN_CLIENT_ID);
        }
    }
}
