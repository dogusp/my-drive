//! One signed-in account's tokens: the access token renewed before it expires, a refresh on
//! `401`, rotated refresh tokens handed to the caller, the account checked on every refresh,
//! and the per-account request limits.

use std::fmt;
use std::sync::Arc;

use tokio::sync::{Mutex, Semaphore};
use tokio::time::Instant;

use crate::download::MAX_CONCURRENT_DOWNLOADS;
use crate::error::Error;
use crate::guid::{PERSONAL_ACCOUNTS_TENANT, TenantId};
use crate::http::Throttle;
use crate::identity::{AccountIdentity, AccountKind};
use crate::oauth::{IdClaims, OAuthClient, TokenAnswer, TokenSet};
use crate::secret::{AccessToken, RefreshToken};
use crate::sharepoint::{self, HostTokens, Refusal, UploadProblem};

/// The most parts of files one account uploads at a time.
const MAX_CONCURRENT_UPLOADS: usize = 4;

/// The most renames and moves one account has under way at a time.
const MAX_CONCURRENT_MOVES: usize = 2;

/// The most Graph requests one account has in flight at a time.
pub(crate) const MAX_CONCURRENT_REQUESTS: usize = 4;

/// Called with the new refresh token whenever Microsoft rotates it.
type OnRotate = dyn Fn(&RefreshToken) + Send + Sync;

/// The tokens of one signed-in account. Cheap to clone; clones share the tokens, the throttles
/// and the request limit.
///
/// Microsoft rotates refresh tokens: when a refresh returns a new one, `on_rotate` is called
/// with it before it is used, and the caller stores it in the Secret Service in place of the
/// old one. The callback runs while the session's tokens are locked, so it must return quickly
/// (send the token to the task that writes the Secret Service; do not block).
///
/// Every refresh answer's ID token must name the session's account (its tenant, and its
/// object id when there is one); one that names another account is refused with
/// [`Error::AccountMismatch`], and neither its access token nor its rotated refresh token is
/// used. For a personal account the ID token can only show the personal accounts tenant, so
/// the daemon also reads the identity ([`Graph::account_identity`](crate::Graph::account_identity))
/// and compares it ([`AccountIdentity::ensure_same_account`]) every time it starts, before any
/// sync.
///
/// Once Microsoft gives an answer that asking again cannot change ([`Error::SignInAgain`],
/// [`Error::AdminConsentRequired`], [`Error::BlockedByPolicy`], [`Error::AccountMismatch`],
/// [`Error::PermissionsNotGranted`], and any other OAuth client error such as
/// `invalid_client`), the session stays stopped: every later call returns that error without
/// asking Microsoft again. Being offline or throttled never stops a session.
#[derive(Clone)]
pub struct Session {
    pub(crate) inner: Arc<SessionInner>,
}

pub(crate) struct SessionInner {
    pub(crate) oauth: OAuthClient,
    tokens: Mutex<Tokens>,
    on_rotate: Box<OnRotate>,
    /// The account's tenant and, when known, its object id: what every refresh must name.
    expected: IdClaims,
    /// Graph's throttle for this account.
    pub(crate) throttle: Throttle,
    /// The token endpoint's throttle for this account.
    token_throttle: Throttle,
    pub(crate) permits: Semaphore,
    /// One for each file being fetched, apart from `permits`: a long transfer must not hold up
    /// the account's other requests.
    pub(crate) transfers: Semaphore,
    /// One for each part being uploaded, apart from `permits` for the same reason. A request of
    /// `permits` never waits for one of these, so an upload may look at the drive while it holds one.
    pub(crate) uploads: Semaphore,
    /// One for each rename or move, held from its look at the drive to its answer. Apart from
    /// `permits`, which the looks need: holding one of those while asking for another could wait
    /// for ever.
    pub(crate) moves: Semaphore,
}

struct Tokens {
    access: Option<(AccessToken, Instant)>,
    refresh: RefreshToken,
    /// Counts refreshes, so a `401` for an old access token does not refresh twice.
    generation: u64,
    /// `SharePoint`'s tokens for uploads: in memory only, and gone with the session.
    sharepoint: HostTokens,
    /// The terminal error that stopped this session, returned again on every call.
    stopped: Option<Error>,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("oauth", &self.inner.oauth)
            .finish_non_exhaustive()
    }
}

impl Session {
    /// A session from a sign-in's tokens, with the client that got them. The caller stores
    /// `tokens.refresh_token()` (and `tokens.client_id()`) itself; `on_rotate` is called only
    /// for later rotations.
    pub fn new(
        tokens: TokenSet,
        on_rotate: impl Fn(&RefreshToken) + Send + Sync + 'static,
    ) -> Self {
        Self::build(
            tokens.oauth,
            tokens.id_claims,
            Tokens {
                access: Some((tokens.access_token, tokens.refresh_at)),
                refresh: tokens.refresh_token,
                generation: 0,
                sharepoint: HostTokens::default(),
                stopped: None,
            },
            on_rotate,
        )
    }

    /// A session from a stored refresh token (the daemon starting): the first request
    /// refreshes. `account` is the identity stored with the token; every refresh must name it.
    ///
    /// # Errors
    ///
    /// [`Error::SignInAgain`] when `oauth`'s client id is not `client_id`, the one the refresh
    /// token was stored with ([`TokenSet::client_id`]): a refresh token works only with the
    /// client id it was issued to, so after the client id changed the account signs in again,
    /// and the token is never sent to another app's registration.
    pub fn from_refresh_token(
        oauth: OAuthClient,
        client_id: &crate::ClientId,
        refresh_token: RefreshToken,
        account: &AccountIdentity,
        on_rotate: impl Fn(&RefreshToken) + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        if oauth.client_id() != client_id {
            return Err(Error::SignInAgain { details: None });
        }
        let expected = match account.kind() {
            AccountKind::Personal => IdClaims {
                tenant_id: PERSONAL_ACCOUNTS_TENANT,
                object_id: None,
            },
            AccountKind::WorkOrSchool => IdClaims {
                tenant_id: account.tenant_id().copied().ok_or(Error::InvalidResponse {
                    reason: "a work or school account has no tenant",
                })?,
                object_id: Some(account.user_id().to_owned()),
            },
        };
        Ok(Self::build(
            oauth,
            expected,
            Tokens {
                access: None,
                refresh: refresh_token,
                generation: 0,
                sharepoint: HostTokens::default(),
                stopped: None,
            },
            on_rotate,
        ))
    }

    fn build(
        oauth: OAuthClient,
        expected: IdClaims,
        tokens: Tokens,
        on_rotate: impl Fn(&RefreshToken) + Send + Sync + 'static,
    ) -> Self {
        Self {
            inner: Arc::new(SessionInner {
                oauth,
                tokens: Mutex::new(tokens),
                on_rotate: Box::new(on_rotate),
                expected,
                throttle: Throttle::default(),
                token_throttle: Throttle::default(),
                permits: Semaphore::new(MAX_CONCURRENT_REQUESTS),
                transfers: Semaphore::new(MAX_CONCURRENT_DOWNLOADS),
                uploads: Semaphore::new(MAX_CONCURRENT_UPLOADS),
                moves: Semaphore::new(MAX_CONCURRENT_MOVES),
            }),
        }
    }

    /// The client this session signs in with.
    #[must_use]
    pub fn oauth(&self) -> &OAuthClient {
        &self.inner.oauth
    }

    /// The tenant of the session's account.
    pub(crate) fn tenant_id(&self) -> TenantId {
        self.inner.expected.tenant_id
    }

    /// A valid access token, refreshed first when it expires within five minutes.
    ///
    /// # Errors
    ///
    /// [`Error::SignInAgain`] when the refresh token no longer works, the other terminal
    /// errors listed on [`Session`], and the errors of a refresh ([`Error::Offline`],
    /// [`Error::Throttled`], …).
    pub async fn access_token(&self) -> Result<AccessToken, Error> {
        self.current().await.map(|(token, _)| token)
    }

    /// Refreshes now, whatever the access token's age: checks that the sign-in still works
    /// (DESIGN §5.4, `CheckNow`). An upload permission that was refused is asked for again by
    /// the next upload that needs it.
    ///
    /// # Errors
    ///
    /// As [`access_token`](Self::access_token).
    pub async fn refresh_now(&self) -> Result<(), Error> {
        let mut tokens = self.inner.tokens.lock().await;
        tokens.sharepoint.forget_refusals();
        self.refresh_locked(&mut tokens).await
    }

    /// Whether the session has stopped: Microsoft gave an answer that asking again cannot
    /// change (the list is on [`Session`]), so every call returns that error without asking
    /// Microsoft, and only a new sign-in helps. After an error from any call this tells one that
    /// ended the sign-in from one that only that call met, without repeating the rule. Waits
    /// for a refresh in progress.
    ///
    /// [`Error::SignInAgain`] can also come from Graph refusing a token that was just
    /// refreshed; the session then goes on, and this is `false`.
    pub async fn is_stopped(&self) -> bool {
        self.inner.tokens.lock().await.stopped.is_some()
    }

    /// The access token and its generation.
    pub(crate) async fn current(&self) -> Result<(AccessToken, u64), Error> {
        let mut tokens = self.inner.tokens.lock().await;
        if tokens.stopped.is_none()
            && let Some((token, refresh_at)) = &tokens.access
            && Instant::now() < *refresh_at
        {
            return Ok((token.clone(), tokens.generation));
        }
        self.refresh_locked(&mut tokens).await?;
        match &tokens.access {
            Some((token, _)) => Ok((token.clone(), tokens.generation)),
            None => Err(Error::SignInAgain { details: None }),
        }
    }

    /// Graph refused the access token of `generation`: refresh, unless another request did
    /// already.
    pub(crate) async fn refresh_after_rejection(&self, generation: u64) -> Result<(), Error> {
        let mut tokens = self.inner.tokens.lock().await;
        if tokens.generation != generation && tokens.stopped.is_none() {
            return Ok(());
        }
        self.refresh_locked(&mut tokens).await
    }

    /// The account's tenant and object id: the sign-in's ID token, or the stored identity.
    pub(crate) fn id_claims(&self) -> &IdClaims {
        &self.inner.expected
    }

    /// An access token for uploads to `host`, and its generation: got with the account's refresh
    /// token the first time, and again before it expires.
    ///
    /// `host` is a `SharePoint` host ([`sharepoint::token_host`]), and the token is for it alone.
    /// Being refused ([`Error::UploadPermission`]) changes nothing for the rest of the account. Where
    /// the answer could mean that the whole sign-in ended, a refresh for Graph decides.
    pub(crate) async fn sharepoint_token(&self, host: &str) -> Result<(AccessToken, u64), Error> {
        let mut tokens = self.inner.tokens.lock().await;
        tokens.still_good()?;
        if let Some(known) = tokens.sharepoint.get(host, Instant::now()) {
            return known;
        }
        tracing::debug!("getting an access token for uploads to SharePoint");
        let throttle = &self.inner.token_throttle;
        let asked = self
            .inner
            .oauth
            .sharepoint_token(&tokens.refresh, throttle, host)
            .await;
        let (problem, details) = match asked {
            Ok(Ok(answer)) => {
                let grants_all = answer.grants_all;
                let (token, refresh_at) = self.accept(&mut tokens, answer)?;
                if grants_all {
                    let generation = tokens.sharepoint.keep(host, token.clone(), refresh_at);
                    return Ok((token, generation));
                }
                (UploadProblem::ConsentMissing, None)
            }
            Err(error) => return Err(error),
            Ok(Err(details)) => {
                let details = Box::new(details);
                match sharepoint::classify(&details) {
                    Refusal::ForNow => return Err(Error::Provider { details }),
                    Refusal::Problem(problem) => (problem, Some(details)),
                    Refusal::PerhapsAll(problem) => {
                        self.refresh_locked(&mut tokens).await?;
                        (problem, Some(details))
                    }
                }
            }
        };
        let error = Error::UploadPermission { problem, details };
        tracing::warn!(
            code = error.code(),
            "no access token for uploads to SharePoint"
        );
        tokens.sharepoint.refuse(host, &error, Instant::now());
        Err(error)
    }

    /// `host` refused its token of `generation`: the next upload gets another one.
    pub(crate) async fn sharepoint_rejected(&self, host: &str, generation: u64) {
        let mut tokens = self.inner.tokens.lock().await;
        tokens.sharepoint.rejected(host, generation);
    }

    async fn refresh_locked(&self, tokens: &mut Tokens) -> Result<(), Error> {
        tokens.still_good()?;
        tracing::debug!("refreshing the access token");
        let answer = match self
            .inner
            .oauth
            .refresh(
                &tokens.refresh,
                &self.inner.token_throttle,
                self.inner.expected.tenant_id,
            )
            .await
        {
            Ok(answer) => answer,
            Err(failure) => {
                if failure.terminal || matches!(failure.error, Error::SignInAgain { .. }) {
                    Self::stop(tokens, &failure.error);
                }
                return Err(failure.error);
            }
        };
        tokens.access = Some(self.accept(tokens, answer)?);
        tokens.generation += 1;
        Ok(())
    }

    /// Takes over what the token endpoint gave for the refresh token, whatever it was asked for:
    /// checks that it names the account, and hands over a rotated refresh token before anything
    /// uses it. The access token is the caller's to keep.
    fn accept(
        &self,
        tokens: &mut Tokens,
        answer: TokenAnswer,
    ) -> Result<(AccessToken, Instant), Error> {
        if let Some(claims) = &answer.id_claims
            && !names_the_account(claims, &self.inner.expected)
        {
            tracing::warn!("a refresh signed in as another account; its tokens are not used");
            let error = Error::AccountMismatch;
            Self::stop(tokens, &error);
            return Err(error);
        }
        if let Some(rotated) = answer.refresh_token {
            (self.inner.on_rotate)(&rotated);
            tokens.refresh = rotated;
        }
        Ok((answer.access_token, answer.refresh_at))
    }

    fn stop(tokens: &mut Tokens, error: &Error) {
        tracing::debug!(code = error.code(), "the session stopped");
        tokens.stopped = Some(
            error
                .replay()
                .unwrap_or(Error::SignInAgain { details: None }),
        );
        tokens.access = None;
        tokens.sharepoint.clear();
    }
}

impl Tokens {
    /// The error that stopped the session, if one did.
    fn still_good(&self) -> Result<(), Error> {
        match &self.stopped {
            None => Ok(()),
            Some(stopped) => Err(stopped
                .replay()
                .unwrap_or(Error::SignInAgain { details: None })),
        }
    }
}

/// Whether a refresh's ID token names the expected account: the same tenant, and the same
/// object id whenever both are known.
fn names_the_account(claims: &IdClaims, expected: &IdClaims) -> bool {
    claims.tenant_id == expected.tenant_id
        && match (&claims.object_id, &expected.object_id) {
            (Some(got), Some(wanted)) => got == wanted,
            // A work account's ID token always carries `oid` (parse_id_token refuses one
            // without); a personal one may leave it out.
            _ => expected.tenant_id.is_personal_accounts() || expected.object_id.is_none(),
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claims(tenant: TenantId, object_id: Option<&str>) -> IdClaims {
        IdClaims {
            tenant_id: tenant,
            object_id: object_id.map(str::to_owned),
        }
    }

    #[test]
    fn a_refresh_must_name_the_same_tenant_and_user() {
        let work = TenantId::parse("11111111-2222-3333-4444-555555555555").unwrap();
        let other = TenantId::parse("99999999-2222-3333-4444-555555555555").unwrap();
        let user = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let expected = claims(work, Some(user));
        assert!(names_the_account(&claims(work, Some(user)), &expected));
        assert!(!names_the_account(&claims(other, Some(user)), &expected));
        assert!(!names_the_account(
            &claims(work, Some("ffffffff-bbbb-cccc-dddd-eeeeeeeeeeee")),
            &expected
        ));
        assert!(!names_the_account(&claims(work, None), &expected));

        let personal = claims(PERSONAL_ACCOUNTS_TENANT, None);
        assert!(names_the_account(
            &claims(PERSONAL_ACCOUNTS_TENANT, None),
            &personal
        ));
        assert!(names_the_account(
            &claims(
                PERSONAL_ACCOUNTS_TENANT,
                Some("00000000-0000-0000-0a1b-2c3d4e5f6a7b")
            ),
            &personal
        ));
        assert!(!names_the_account(&claims(work, Some(user)), &personal));
        let personal_known = claims(
            PERSONAL_ACCOUNTS_TENANT,
            Some("00000000-0000-0000-0a1b-2c3d4e5f6a7b"),
        );
        assert!(!names_the_account(
            &claims(
                PERSONAL_ACCOUNTS_TENANT,
                Some("00000000-0000-0000-ffff-2c3d4e5f6a7b")
            ),
            &personal_known
        ));
    }
}
