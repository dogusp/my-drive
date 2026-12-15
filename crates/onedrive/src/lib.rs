//! OneDrive through Microsoft Graph, for my-drive: Microsoft sign-in, tokens, the account's
//! identity and its quota (ARCHITECTURE §5). A library only: no Qt, no D-Bus, no Secret
//! Service; the daemon wires those.
//!
//! # Signing in
//!
//! ```no_run
//! # async fn example() -> Result<(), my_drive_onedrive::Error> {
//! use my_drive_onedrive::{BrowserSignInOptions, ClientId, Graph, OAuthClient, Session};
//!
//! let oauth = OAuthClient::new(ClientId::builtin())?;
//! let attempt = oauth.start_browser_sign_in(&BrowserSignInOptions::default()).await?;
//! // The daemon opens this address through the OpenURI portal; Cancel calls
//! // `attempt.cancel_handle().cancel()`.
//! let _address = attempt.sign_in_url().as_str();
//! let tokens = attempt.finish().await?;
//! // Store `tokens.refresh_token()` in the Secret Service with `tokens.client_id()`, then:
//! let session = Session::new(tokens, |rotated| {
//!     // Microsoft rotated the refresh token: store `rotated` in place of the old one.
//!     let _ = rotated;
//! });
//! let graph = Graph::new(session);
//! let identity = graph.account_identity().await?;
//! // Compared with the stored identity before anything syncs, on every start too:
//! // `stored.ensure_same_account(&identity)?`.
//! let quota = graph.quota().await?;
//! # let _ = (identity, quota);
//! # Ok(())
//! # }
//! ```
//!
//! # What this crate guarantees
//!
//! - **Public client, PKCE `S256`**: no client secret anywhere; a fresh verifier and `state`
//!   from the operating system's CSPRNG for every attempt; the `state` is compared (in constant
//!   time) before the code is used.
//! - **The loopback listener** binds `127.0.0.1` (and `::1` on the same port) only, accepts one
//!   matching `GET` and ignores everything else, and gives up after 10 minutes or when
//!   cancelled ([`loopback`](crate#the-loopback-listener) below).
//! - **Secrets** (tokens, codes, verifiers, device codes) are zeroised on drop, never logged,
//!   and their `Debug` is redacted; `Error`'s `Display` never contains Microsoft's text.
//! - **Transport**: HTTPS through rustls with the system's root store; Microsoft's addresses are
//!   fixed `https` constants; `429`/`503` wait `Retry-After` (at least a second, at most five
//!   minutes; a longer wait is returned as [`Error::Throttled`] for the caller to schedule),
//!   throttled per account; `401` refreshes once, then [`Error::SignInAgain`].
//!
//! # The loopback listener
//!
//! See ARCHITECTURE §5. Wrong path, method, `Host` or `state`, garbage, requests over 8 KiB and
//! clients slower than 10 seconds are answered with a static page and ignored; at most 32
//! connections are served at a time (a new one closes the oldest still sending its request),
//! so idle connections cannot lock the browser out, and the redirect counts the moment it is
//! read.

mod cancel;
mod endpoints;
mod error;
mod graph;
mod guid;
mod http;
mod identity;
mod loopback;
mod oauth;
mod pkce;
mod secret;
mod session;

pub use cancel::CancelHandle;
#[cfg(feature = "test-endpoints")]
pub use endpoints::TestEndpoints;
pub use error::{Error, ProviderDetails};
pub use graph::Graph;
pub use guid::{BUILTIN_CLIENT_ID, ClientId, InvalidGuid, PERSONAL_ACCOUNTS_TENANT, TenantId};
pub use identity::{
    AccountIdentity, AccountKind, DriveType, IdentityParts, InvalidIdentity, Quota, QuotaState,
};
pub use oauth::{
    BrowserSignIn, BrowserSignInOptions, DeviceSignIn, OAuthClient, REDIRECT_URI, SCOPES,
    SignInUrl, TokenSet, VERIFICATION_ADDRESSES,
};
pub use secret::{AccessToken, RefreshToken};
pub use session::Session;

/// Entry points for the fuzz targets (`fuzz/`) and the property tests: the parsers of input
/// that comes from outside, each total (never panics) for any bytes.
#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub mod fuzzing {
    use crate::guid::BUILTIN_CLIENT_ID;
    use crate::secret::State;

    /// The `state` the redirect parser is given.
    pub const STATE: &str = "fuzz-state-0123456789abcdefghijklmnopqrstuv";
    /// The listener port the redirect parser is given.
    pub const PORT: u16 = 41234;

    /// Parses a loopback request head; `true` when it would be accepted.
    #[must_use]
    pub fn redirect_request(head: &[u8]) -> bool {
        matches!(
            crate::loopback::parse_request(head, &State::new(STATE.to_owned()), PORT),
            crate::loopback::Verdict::Accept(_)
        )
    }

    /// Runs every JSON parser of Microsoft's answers on `body`.
    pub fn microsoft_json(body: &[u8]) {
        let _ = crate::oauth::parse_token_response(body, &BUILTIN_CLIENT_ID);
        let _ = crate::oauth::parse_device_code_response(body);
        let _ = crate::error::parse_oauth_error(body, Some(400));
        let _ = crate::error::parse_graph_error(body, 500);
        let _ = crate::graph::parse_me(body);
        let _ = crate::graph::parse_drive(body);
        let _ = crate::graph::parse_quota(body);
        let _ = crate::graph::parse_organisation(body, &crate::PERSONAL_ACCOUNTS_TENANT);
        if let Ok(text) = std::str::from_utf8(body) {
            let _ = crate::oauth::parse_id_token(text, &BUILTIN_CLIENT_ID);
            let _ = crate::oauth::checked_verification_uri(text);
        }
    }
}
