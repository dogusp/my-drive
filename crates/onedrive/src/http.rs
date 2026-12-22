//! HTTPS: the client, retries with back-off, `Retry-After`, and bounded response bodies.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use reqwest::header::{DATE, HeaderMap, RETRY_AFTER};
use reqwest::{RequestBuilder, Response, StatusCode};
use rustls_platform_verifier::BuilderVerifierExt as _;
use zeroize::Zeroizing;

use crate::endpoints::{Endpoints, Timing};
use crate::error::Error;
use crate::pkce::jitter;
use crate::secret::extend_zeroizing;

/// The most bytes read from any one answer of the token, device code or Graph endpoints. Their
/// documented answers are a few kilobytes; anything larger is refused, not buffered.
pub(crate) const BODY_CAP: usize = 1024 * 1024;

/// The most bytes read from an answer that is an error. Graph's errors are a few hundred bytes;
/// one that is larger is not read, and its status still counts ([`read_error_body`]).
pub(crate) const ERROR_BODY_CAP: usize = 64 * 1024;

/// How many times one request is sent at most (the first try and three retries).
pub(crate) const MAX_ATTEMPTS: u32 = 4;

/// The `User-Agent`: the program and its version, nothing about the user or the machine, in the
/// form Microsoft asks for (`NONISV|company|app/version`; decorated traffic goes first when it
/// throttles). There is no company: the project's name stands in both places.
const USER_AGENT: &str = concat!("NONISV|my-drive|my-drive/", env!("CARGO_PKG_VERSION"));

/// Builds the HTTP client: rustls with the aws-lc-rs provider (post-quantum hybrid key exchange
/// preferred) and the system's root store
/// (`rustls-platform-verifier`, so a corporate proxy's own root works), HTTPS only, no
/// redirects followed, proxies from the environment (`https_proxy`, `no_proxy`). There is no
/// switch that turns certificate verification off. Test endpoints use plain HTTP to loopback
/// and no proxy.
pub(crate) fn build_client(endpoints: &Endpoints) -> Result<reqwest::Client, Error> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let tls_error = |error: rustls::Error| Error::Local {
        context: "the TLS configuration could not be built",
        source: std::io::Error::other(error),
    };
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(tls_error)?
        .with_platform_verifier()
        .map_err(tls_error)?
        .with_no_client_auth();
    tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

    let mut builder = reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .user_agent(USER_AGENT)
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .connect_timeout(Duration::from_secs(30));
    builder = if endpoints.is_test {
        builder.no_proxy()
    } else {
        builder.https_only(true)
    };
    builder.build().map_err(|error| Error::Local {
        context: "the HTTP client could not be built",
        source: std::io::Error::other(error.without_url()),
    })
}

/// When Microsoft asked to wait until. One per account for Graph and one per account (or per
/// sign-in attempt) for the token endpoint, so a `429` slows every request of that account, and
/// only of that account. It never holds a wait longer than the timing's `max_retry_after`:
/// longer waits are returned to the caller to schedule.
#[derive(Debug, Default)]
pub(crate) struct Throttle {
    until: std::sync::Mutex<Option<Instant>>,
}

impl Throttle {
    /// How much of the current wait is left.
    pub(crate) fn remaining(&self) -> Option<Duration> {
        let guard = self
            .until
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .map(|until| until.saturating_duration_since(Instant::now()))
            .filter(|left| !left.is_zero())
    }

    /// The wait that is left, and how long to sleep for it: a little longer, by chance, so that
    /// all the requests that wait do not go out at the same moment.
    pub(crate) fn pause(&self, timing: &Timing) -> Option<(Duration, Duration)> {
        let left = self.remaining()?;
        Some((left, left + jitter(timing.retry_base)))
    }

    pub(crate) fn push_back(&self, until: Instant) {
        let mut guard = self
            .until
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_none_or(|current| current < until) {
            *guard = Some(until);
        }
    }
}

/// Whether a request may be sent again after a transport error. Only reads are: a `POST` that
/// may have reached the server is not repeated (an authorisation code works once).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Idempotent {
    Yes,
    No,
}

/// How long one request (connecting, sending and reading the whole answer) may take. Token,
/// device code and Graph metadata answers are small; file transfers (M3) set their own limits.
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Sends the request `build` makes, again when Microsoft asks for it: `429` and `503` wait
/// `Retry-After` (at least the back-off step, and at least the timing's minimum, so
/// `Retry-After: 0` cannot make a tight loop), or back off with full jitter when it is missing;
/// `500`, `502` and `504` and transport errors of idempotent requests back off. A wait longer
/// than the timing's limit, a fourth refusal, or a wait already pending that is longer than the
/// limit is [`Error::Throttled`] at once: such waits are the caller's to schedule, never held
/// here. Other answers are returned as they are.
pub(crate) async fn send(
    build: impl Fn() -> RequestBuilder,
    idempotent: Idempotent,
    throttle: &Throttle,
    timing: &Timing,
) -> Result<Response, Error> {
    send_within(REQUEST_TIMEOUT, build, idempotent, throttle, timing).await
}

/// As [`send`], with `limit` instead of [`REQUEST_TIMEOUT`] for each time the request is sent:
/// uploads carry megabytes.
pub(crate) async fn send_within(
    limit: Duration,
    build: impl Fn() -> RequestBuilder,
    idempotent: Idempotent,
    throttle: &Throttle,
    timing: &Timing,
) -> Result<Response, Error> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        wait_out(throttle, timing).await?;
        let last = attempt >= MAX_ATTEMPTS;
        let response = match build().timeout(limit).send().await {
            Ok(response) => response,
            Err(error) => {
                if idempotent == Idempotent::Yes
                    && !last
                    && (error.is_connect() || error.is_timeout())
                {
                    tracing::debug!(attempt, "request failed, retrying");
                    tokio::time::sleep(backoff(timing, attempt)).await;
                    continue;
                }
                return Err(Error::offline(error));
            }
        };
        let status = response.status();
        if status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE {
            let wait = asked_to_wait(&response, throttle, timing, attempt);
            if wait > timing.max_retry_after {
                return Err(Error::Throttled {
                    retry_after: Some(wait),
                });
            }
            if last {
                return Err(Error::Throttled {
                    retry_after: Some(wait),
                });
            }
            continue;
        }
        if idempotent == Idempotent::Yes
            && !last
            && matches!(
                status,
                StatusCode::INTERNAL_SERVER_ERROR
                    | StatusCode::BAD_GATEWAY
                    | StatusCode::GATEWAY_TIMEOUT
            )
        {
            tracing::debug!(status = status.as_u16(), attempt, "server error, retrying");
            tokio::time::sleep(backoff(timing, attempt)).await;
            continue;
        }
        return Ok(response);
    }
}

/// Waits as long as Microsoft asked the account to; [`Error::Throttled`] at once when that is
/// longer than this crate waits by itself.
pub(crate) async fn wait_out(throttle: &Throttle, timing: &Timing) -> Result<(), Error> {
    if let Some((left, wait)) = throttle.pause(timing) {
        if left > timing.max_retry_after {
            return Err(Error::Throttled {
                retry_after: Some(left),
            });
        }
        tokio::time::sleep(wait).await;
    }
    Ok(())
}

/// Takes note of a `429` or `503`; how long to wait.
fn asked_to_wait(
    response: &Response,
    throttle: &Throttle,
    timing: &Timing,
    attempt: u32,
) -> Duration {
    let wait = retry_after(response.headers(), SystemTime::now())
        .unwrap_or(Duration::ZERO)
        .max(backoff(timing, attempt))
        .max(timing.min_retry_wait);
    tracing::debug!(
        status = response.status().as_u16(),
        wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
        attempt,
        "Microsoft asked to wait"
    );
    // The account's other requests wait too, but never longer than this crate waits by itself: a
    // longer wait is the caller's to schedule.
    throttle.push_back(Instant::now() + wait.min(timing.max_retry_after));
    wait
}

/// Sends `request` now or not at all, and once: for a request that is right only because of what
/// was read a moment ago. [`Error::Throttled`] when a wait is pending (nothing was sent then) or
/// Microsoft asks for one with its answer: the caller waits ([`wait_out`]) and reads again.
pub(crate) async fn send_once(
    limit: Duration,
    request: RequestBuilder,
    throttle: &Throttle,
    timing: &Timing,
    attempt: u32,
) -> Result<Response, Error> {
    if let Some(left) = throttle.remaining() {
        return Err(Error::Throttled {
            retry_after: Some(left),
        });
    }
    let sent = request.timeout(limit).send().await;
    let response = sent.map_err(Error::offline)?;
    let status = response.status();
    if status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE {
        return Err(Error::Throttled {
            retry_after: Some(asked_to_wait(&response, throttle, timing, attempt)),
        });
    }
    Ok(response)
}

/// Exponential back-off with full jitter: a random wait up to `base · 2^(attempt-1)`, at most
/// `cap`.
pub(crate) fn backoff(timing: &Timing, attempt: u32) -> Duration {
    let factor = 1u32 << attempt.saturating_sub(1).min(16);
    jitter(
        timing
            .retry_base
            .saturating_mul(factor)
            .min(timing.retry_cap),
    )
}

/// The longest wait `Retry-After` is taken to ask for: a day. Longer is as good as "much later";
/// the value is capped, not refused, in both forms.
const RETRY_AFTER_CAP: Duration = Duration::from_secs(86_400);

/// `Retry-After` as delay-seconds or an HTTP date (RFC 9110 §10.2.3), at most a day. A date in
/// the past is a zero wait; anything unreadable is `None`.
pub(crate) fn retry_after(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    let wait = if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        Duration::from_secs(value.parse::<u64>().unwrap_or(u64::MAX))
    } else {
        let date = httpdate::parse_http_date(value).ok()?;
        date.duration_since(now).unwrap_or(Duration::ZERO)
    };
    Some(wait.min(RETRY_AFTER_CAP))
}

/// The server's own time of its answer (`Date`), when there is one that can be read.
pub(crate) fn date(headers: &HeaderMap) -> Option<SystemTime> {
    httpdate::parse_http_date(headers.get(DATE)?.to_str().ok()?.trim()).ok()
}

/// Reads the whole body into a zeroising buffer, refusing more than [`BODY_CAP`] bytes.
pub(crate) async fn read_body(response: Response) -> Result<Zeroizing<Vec<u8>>, Error> {
    read_body_capped(response, BODY_CAP).await
}

/// Reads the whole body into a zeroising buffer, refusing more than `cap` bytes: a
/// `Content-Length` over it is refused before anything is read, and a body without one stops
/// at the first chunk that would pass it.
pub(crate) async fn read_body_capped(
    mut response: Response,
    cap: usize,
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let expected = response
        .content_length()
        .and_then(|length| usize::try_from(length).ok())
        .unwrap_or(0);
    if expected > cap {
        return Err(Error::InvalidResponse {
            reason: "the answer is too large",
        });
    }
    let mut body = Zeroizing::new(Vec::with_capacity(expected.max(1024)));
    while let Some(chunk) = response.chunk().await.map_err(Error::offline)? {
        if body.len() + chunk.len() > cap {
            return Err(Error::InvalidResponse {
                reason: "the answer is too large",
            });
        }
        extend_zeroizing(&mut body, &chunk);
    }
    Ok(body)
}

/// Reads the body of an answer whose status is an error. One larger than [`ERROR_BODY_CAP`] is
/// taken as empty instead of refused: the status says what matters (a `410` is a resync
/// whatever its body holds), so a body must not be able to hide it.
pub(crate) async fn read_error_body(response: Response) -> Result<Zeroizing<Vec<u8>>, Error> {
    match read_body_capped(response, ERROR_BODY_CAP).await {
        Err(Error::InvalidResponse { .. }) => {
            tracing::debug!("the body of an error answer is too large; only its status counts");
            Ok(Zeroizing::new(Vec::new()))
        }
        read => read,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use reqwest::header::HeaderValue;

    fn headers(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[test]
    fn retry_after_seconds_and_dates() {
        let now = httpdate::parse_http_date("Tue, 15 Dec 2026 10:00:00 GMT").unwrap();
        assert_eq!(
            retry_after(&headers("120"), now),
            Some(Duration::from_secs(120))
        );
        assert_eq!(
            retry_after(&headers(" 7 "), now),
            Some(Duration::from_secs(7))
        );
        assert_eq!(retry_after(&headers("0"), now), Some(Duration::ZERO));
        assert_eq!(
            retry_after(&headers("99999999999999999999999"), now),
            Some(Duration::from_secs(86_400))
        );
        assert_eq!(
            retry_after(&headers("Tue, 15 Dec 2026 10:01:30 GMT"), now),
            Some(Duration::from_secs(90))
        );
        assert_eq!(
            retry_after(&headers("Tue, 15 Dec 2026 09:00:00 GMT"), now),
            Some(Duration::ZERO)
        );
        assert_eq!(
            retry_after(&headers("Fri, 31 Dec 9999 23:59:59 GMT"), now),
            Some(Duration::from_secs(86_400))
        );
        assert_eq!(retry_after(&headers("-5"), now), None);
        assert_eq!(retry_after(&headers("soon"), now), None);
        assert_eq!(retry_after(&headers(""), now), None);
        assert_eq!(retry_after(&HeaderMap::new(), now), None);
    }

    #[test]
    fn backoff_grows_and_stays_under_the_cap() {
        let timing = Timing {
            retry_base: Duration::from_secs(1),
            retry_cap: Duration::from_secs(32),
            max_retry_after: Duration::from_secs(300),
            min_retry_wait: Duration::from_secs(1),
            poll_second: Duration::from_secs(1),
        };
        for attempt in 1..40 {
            assert!(backoff(&timing, attempt) <= Duration::from_secs(32));
        }
        for _ in 0..100 {
            assert!(backoff(&timing, 1) <= Duration::from_secs(1));
        }
    }

    #[test]
    fn the_throttle_only_moves_later() {
        let throttle = Throttle::default();
        let now = Instant::now();
        throttle.push_back(now + Duration::from_secs(10));
        throttle.push_back(now + Duration::from_secs(5));
        let left = throttle.remaining().unwrap();
        assert!(left > Duration::from_secs(9) && left <= Duration::from_secs(10));
        assert_eq!(Throttle::default().remaining(), None);
    }

    #[test]
    fn those_who_wait_do_not_wake_together() {
        let throttle = Throttle::default();
        throttle.push_back(Instant::now() + Duration::from_secs(10));
        let mut timing = timing();
        timing.retry_base = Duration::from_secs(1);
        let extra: Vec<_> = (0..32)
            .map(|_| {
                let (left, wait) = throttle.pause(&timing).unwrap();
                wait.checked_sub(left).unwrap()
            })
            .collect();
        assert!(extra.iter().all(|extra| *extra <= timing.retry_base));
        assert!(extra.iter().any(|other| *other != extra[0]));
    }

    fn timing() -> Timing {
        Timing {
            retry_base: Duration::from_millis(5),
            retry_cap: Duration::from_millis(20),
            max_retry_after: Duration::from_secs(2),
            min_retry_wait: Duration::from_millis(5),
            poll_second: Duration::from_millis(10),
        }
    }

    #[tokio::test]
    async fn a_pending_wait_longer_than_the_limit_is_returned_at_once() {
        let throttle = Throttle::default();
        throttle.push_back(Instant::now() + Duration::from_secs(60));
        let endpoints = Endpoints::microsoft().unwrap();
        let client = build_client(&endpoints).unwrap();
        let started = Instant::now();
        // An address that is never reached: were the request sent, it would fail (the client
        // is HTTPS only), not be throttled.
        let result = send(
            || client.get("http://127.0.0.1:9/"),
            Idempotent::Yes,
            &throttle,
            &timing(),
        )
        .await;
        assert!(
            matches!(result, Err(Error::Throttled { retry_after: Some(left) }) if left > Duration::from_secs(50)),
            "{result:?}"
        );
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    proptest! {
        #[test]
        fn retry_after_is_never_more_than_a_day(seconds in any::<u64>()) {
            let wait = retry_after(&headers(&seconds.to_string()), SystemTime::now()).unwrap();
            prop_assert!(wait <= Duration::from_secs(86_400));
            prop_assert_eq!(wait, Duration::from_secs(seconds.min(86_400)));
        }

        #[test]
        fn retry_after_never_panics(value in "[ -~]{0,40}") {
            if let Ok(header) = HeaderValue::from_str(&value) {
                let mut map = HeaderMap::new();
                map.insert(RETRY_AFTER, header);
                let _ = retry_after(&map, SystemTime::now());
            }
        }
    }
}
