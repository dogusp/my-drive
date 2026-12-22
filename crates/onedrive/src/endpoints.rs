//! Microsoft's addresses: fixed `https` constants (ARCHITECTURE §5, "The user's own client id":
//! only the client id is configurable).
//!
//! **How tests reach a fake server, and why shipped programs cannot.** The only way to give the
//! client other addresses is [`TestEndpoints`], which exists only with the `test-endpoints`
//! feature. That feature is enabled by this crate's own `[dev-dependencies]` entry, so it is
//! compiled into test builds and nothing else: Cargo's feature resolver (resolver 2 and later)
//! does not carry dev-dependency features into normal builds, and no shipped program lists the
//! feature. Test builds of the whole workspace (`cargo test --workspace`, in either profile) do
//! unify them: once the daemon depends on this crate, its *test* binaries have the feature too,
//! which is harmless, since nothing in them is shipped. What keeps it out of the programs that
//! are shipped is checked, not assumed: CI fails when `cargo tree` shows the feature in a normal
//! build of `my-drived` or `my-drive` (`.github/workflows/ci.yml`, the `deny` job). Two guards
//! remain even then: the addresses must be plain `http` on a loopback address (`127.0.0.1`,
//! `::1` or `localhost`), so a token can never be sent to another machine through them, and the
//! production constructor [`OAuthClient::new`](crate::OAuthClient::new) never reads them.

use std::time::Duration;

use url::Url;

use crate::error::Error;

/// The authority every sign-in uses: Microsoft identity platform v2, tenant `common` (personal,
/// work and school accounts).
pub(crate) const AUTHORITY: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/";

/// Microsoft Graph v1.0.
pub(crate) const GRAPH: &str = "https://graph.microsoft.com/v1.0/";

/// Timing of retries and polling. Fixed in production; shorter for tests so they do not sleep.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Timing {
    /// The first back-off step; each retry doubles it, up to `retry_cap`, then full jitter.
    pub(crate) retry_base: Duration,
    /// The longest back-off step.
    pub(crate) retry_cap: Duration,
    /// The longest `Retry-After` this crate waits by itself, and the longest an account's
    /// throttle holds its other requests; longer ones become [`Error::Throttled`] for the
    /// caller to schedule.
    pub(crate) max_retry_after: Duration,
    /// The shortest wait after a `429` or `503`, whatever `Retry-After` says.
    pub(crate) min_retry_wait: Duration,
    /// How long one of Microsoft's device code seconds (its `interval`, and the 5 seconds
    /// `slow_down` adds) lasts: a second in production, a few milliseconds in tests, so the
    /// tests run the real polling arithmetic without sleeping for it.
    pub(crate) poll_second: Duration,
}

impl Timing {
    const PRODUCTION: Self = Self {
        retry_base: Duration::from_secs(1),
        retry_cap: Duration::from_secs(32),
        max_retry_after: Duration::from_secs(300),
        min_retry_wait: Duration::from_secs(1),
        poll_second: Duration::from_secs(1),
    };
}

/// Where requests go.
#[derive(Clone, Debug)]
pub(crate) struct Endpoints {
    pub(crate) authorize: Url,
    pub(crate) token: Url,
    pub(crate) device_code: Url,
    pub(crate) graph: Url,
    pub(crate) timing: Timing,
    /// Whether these are the test addresses: plain HTTP to loopback, no proxy.
    pub(crate) is_test: bool,
    /// Tests only: the address that stands for a `SharePoint` host, and that host's name.
    pub(crate) sharepoint: Option<(Url, String)>,
}

impl Endpoints {
    /// Microsoft's own addresses.
    pub(crate) fn microsoft() -> Result<Self, Error> {
        Self::from_bases(AUTHORITY, GRAPH, Timing::PRODUCTION, false)
    }

    fn from_bases(
        authority: &str,
        graph: &str,
        timing: Timing,
        is_test: bool,
    ) -> Result<Self, Error> {
        let invalid = |_| Error::InvalidResponse {
            reason: "an endpoint address is not a valid URL",
        };
        let authority = Url::parse(authority).map_err(invalid)?;
        Ok(Self {
            authorize: authority.join("authorize").map_err(invalid)?,
            token: authority.join("token").map_err(invalid)?,
            device_code: authority.join("devicecode").map_err(invalid)?,
            graph: Url::parse(graph).map_err(invalid)?,
            timing,
            is_test,
            sharepoint: None,
        })
    }
}

/// The addresses of a fake Microsoft server, for this crate's integration tests only (see the
/// module documentation for why release builds cannot use it).
#[cfg(feature = "test-endpoints")]
#[derive(Clone, Debug)]
pub struct TestEndpoints {
    /// Stands for `https://login.microsoftonline.com/`, e.g. `http://127.0.0.1:41234/`;
    /// requests go to `{login}common/oauth2/v2.0/{authorize,token,devicecode}`.
    pub login: String,
    /// Stands for `https://graph.microsoft.com/`; requests go to `{graph}v1.0/…`.
    pub graph: String,
}

#[cfg(feature = "test-endpoints")]
impl TestEndpoints {
    /// Checks that both addresses are plain HTTP on a loopback address and builds the
    /// endpoints, with short retry and poll timing.
    pub(crate) fn into_endpoints(self) -> Result<Endpoints, Error> {
        let login = Self::loopback_base(&self.login)?;
        let graph = Self::loopback_base(&self.graph)?;
        let join = |base: &Url, path: &str| {
            base.join(path)
                .map(String::from)
                .map_err(|_| Error::InvalidResponse {
                    reason: "a test endpoint is not a valid URL",
                })
        };
        Endpoints::from_bases(
            &join(&login, "common/oauth2/v2.0/")?,
            &join(&graph, "v1.0/")?,
            Timing {
                retry_base: Duration::from_millis(5),
                retry_cap: Duration::from_millis(20),
                max_retry_after: Duration::from_secs(2),
                min_retry_wait: Duration::from_millis(5),
                poll_second: Duration::from_millis(10),
            },
            true,
        )
    }

    /// `text` as an address on this computer, in plain HTTP.
    pub(crate) fn loopback_base(text: &str) -> Result<Url, Error> {
        let refuse = Error::InvalidResponse {
            reason: "a test endpoint must be http://127.0.0.1, http://[::1] or http://localhost",
        };
        let url = Url::parse(text).map_err(|_| Error::InvalidResponse {
            reason: "a test endpoint is not a valid URL",
        })?;
        let loopback = match url.host() {
            Some(url::Host::Ipv4(address)) => address.is_loopback(),
            Some(url::Host::Ipv6(address)) => address.is_loopback(),
            Some(url::Host::Domain(name)) => name == "localhost",
            None => false,
        };
        if url.scheme() != "http"
            || !loopback
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || !url.path().ends_with('/')
        {
            return Err(refuse);
        }
        Ok(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_endpoints_are_microsofts_https_addresses() {
        let endpoints = Endpoints::microsoft().unwrap();
        assert!(!endpoints.is_test);
        assert!(endpoints.sharepoint.is_none());
        assert_eq!(
            endpoints.authorize.as_str(),
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize"
        );
        assert_eq!(
            endpoints.token.as_str(),
            "https://login.microsoftonline.com/common/oauth2/v2.0/token"
        );
        assert_eq!(
            endpoints.device_code.as_str(),
            "https://login.microsoftonline.com/common/oauth2/v2.0/devicecode"
        );
        assert_eq!(
            endpoints.graph.as_str(),
            "https://graph.microsoft.com/v1.0/"
        );
    }

    #[cfg(feature = "test-endpoints")]
    #[test]
    fn test_endpoints_accept_only_loopback_http() {
        let ok = |login: &str| {
            TestEndpoints {
                login: login.to_owned(),
                graph: "http://127.0.0.1:9/".to_owned(),
            }
            .into_endpoints()
        };
        let endpoints = ok("http://127.0.0.1:8080/").unwrap();
        assert!(endpoints.is_test);
        assert_eq!(
            endpoints.token.as_str(),
            "http://127.0.0.1:8080/common/oauth2/v2.0/token"
        );
        assert_eq!(endpoints.graph.as_str(), "http://127.0.0.1:9/v1.0/");
        assert!(ok("http://[::1]:8080/").is_ok());
        assert!(ok("http://localhost:8080/").is_ok());
        for refused in [
            "https://127.0.0.1:8080/",
            "http://192.168.1.1/",
            "http://example.com/",
            "http://localhost.example.com/",
            "http://user@127.0.0.1/",
            "http://127.0.0.1:8080/no-slash",
            "http://127.0.0.1:8080/?query",
            "file:///tmp/",
            "not a url",
        ] {
            assert!(ok(refused).is_err(), "{refused}");
        }
    }
}
