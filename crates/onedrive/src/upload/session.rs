//! An upload session: its address, and what its host answers.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};

use bytes::Bytes;
use reqwest::header::{
    ACCEPT, AUTHORIZATION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, HeaderValue,
};
use reqwest::{Method, StatusCode};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use url::{Host, Url};
use zeroize::Zeroizing;

use crate::endpoints::Endpoints;
use crate::error::{Error, GraphErrorBody, ProviderDetails};
use crate::graph::{Graph, bearer};
use crate::http::{self, Idempotent};
use crate::items::{DriveId, InvalidValue};
use crate::listing::MAX_LINK_LEN;
use crate::quickxor::QuickXorHasher;
use crate::sharepoint;
use crate::timestamp::Timestamp;
use crate::upload::{Upload, is_personal};
use crate::write::FileContent;
use crate::write::request::{Reply, time_limit};

/// The domains file content is uploaded to: `up.1drv.com` (Graph's own examples),
/// `api.onedrive.com` and `microsoftpersonalcontent.com` (personal drives, as public reports show
/// them) and `sharepoint.com` (work and school drives, Microsoft's announcement of 2026-10-08).
const UPLOAD_DOMAINS: &[&str] = &[
    "1drv.com",
    "onedrive.com",
    "microsoftpersonalcontent.com",
    "sharepoint.com",
];

/// The address of an upload session. **Whoever has it can write the file**, without signing in,
/// so it is a secret: `Debug` prints nothing of it, it is wiped when dropped, it is never logged
/// and no error holds it.
///
/// The one place it may be stored is the account's state database (0600, `secure_delete`), with
/// the upload it belongs to, and only until the upload ends or the session expires: it is what
/// lets a large upload go on after a restart.
#[derive(Clone)]
pub struct UploadUrl(SecretString);

impl UploadUrl {
    /// An address from the state database, as [`expose_secret`](Self::expose_secret) gave it.
    ///
    /// # Errors
    ///
    /// [`InvalidValue`] unless it is 1 to [`MAX_LINK_LEN`] bytes of visible ASCII. Where it
    /// points is checked every time it is used.
    pub fn new(address: String) -> Result<Self, InvalidValue> {
        let address = Zeroizing::new(address);
        if address.is_empty() || address.len() > MAX_LINK_LEN {
            Err(InvalidValue::new(
                "an upload address",
                "must be 1 to 16384 bytes long",
            ))
        } else if !address.bytes().all(|byte| byte.is_ascii_graphic()) {
            Err(InvalidValue::new(
                "an upload address",
                "must be visible ASCII",
            ))
        } else {
            Ok(Self(SecretString::from(address.as_str())))
        }
    }

    /// The address itself, for the state database only.
    #[must_use]
    pub fn expose_secret(&self) -> &str {
        self.0.expose_secret()
    }

    /// The address to send to; `None` when it is not one content may go to: `https` on its own
    /// port in one of [`UPLOAD_DOMAINS`], no user name, no fragment. The fake server's in tests.
    pub(crate) fn checked(&self, endpoints: &Endpoints) -> Option<Url> {
        let url = Url::parse(self.expose_secret()).ok()?;
        if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
            return None;
        }
        let microsofts = url.scheme() == "https"
            && url.port().is_none()
            && matches!(url.host(), Some(Host::Domain(name)) if is_upload_host(name));
        let fake = endpoints.is_test
            && (url.origin() == endpoints.graph.origin()
                || sharepoint::token_host(&url, endpoints).is_some());
        (microsofts || fake).then_some(url)
    }
}

impl fmt::Debug for UploadUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("UploadUrl([redacted])")
    }
}

fn is_upload_host(name: &str) -> bool {
    UPLOAD_DOMAINS.iter().any(|domain| {
        name.strip_suffix(domain)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    })
}

/// Everything an upload session is about but its address: **stored with the address, whole, every
/// time it changes**. It ties the address to one content and one place, and says what the server
/// was sent, so that nothing else can ever be added to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadRecord {
    /// The drive.
    pub drive: DriveId,
    /// The upload the session was made for.
    pub upload: Upload,
    /// When the session ends if nothing more is sent, as the server last said: each part moves it.
    /// A stored address is deleted after it.
    /// Whether the session is over is the server's to say, whatever the clock.
    pub expires: Option<Timestamp>,
    /// What the server said it has: the length of that beginning of the file, and its hash.
    pub sent: FileContent,
    /// What it has once the part now on its way has arrived; as `sent` when none is.
    pub sending: FileContent,
    /// Whether the file appears only after a last, empty request (`deferCommit`).
    pub commits: bool,
}

impl UploadRecord {
    pub(super) fn new(drive: &DriveId, upload: &Upload, commits: bool) -> Self {
        let nothing = FileContent {
            size: 0,
            hash: QuickXorHasher::new().finish(),
        };
        Self {
            drive: drive.clone(),
            upload: upload.clone(),
            expires: None,
            sent: nothing,
            sending: nothing,
            commits,
        }
    }

    /// Whether every byte of the file was sent.
    pub(super) fn all_sent(&self) -> bool {
        self.sending == self.upload.content
    }
}

/// An upload session: its address, and what it is about. There is no copying it: an old copy would
/// not know what was sent since.
#[derive(Debug)]
pub struct UploadSession {
    pub(super) url: UploadUrl,
    pub(super) record: UploadRecord,
    /// Made by this process just now: nothing has been sent, so there is nothing to ask.
    pub(super) fresh: bool,
    /// Its address answered `401` by itself, so it is asked with a token from then on.
    needs_token: AtomicBool,
}

impl UploadSession {
    /// The session just made.
    pub(super) fn new(url: UploadUrl, record: UploadRecord) -> Self {
        Self {
            fresh: true,
            ..Self::stored(url, record)
        }
    }

    /// Takes over what the server said of the session.
    pub(super) fn heard(&mut self, state: Option<&SessionState>) {
        if let Some(expires) = state.and_then(|state| state.expires) {
            self.record.expires = Some(expires);
        }
    }

    /// A session from the state database: its address and the newest record stored with it.
    #[must_use]
    pub fn stored(url: UploadUrl, record: UploadRecord) -> Self {
        Self {
            url,
            record,
            fresh: false,
            needs_token: AtomicBool::new(false),
        }
    }

    /// Its address, to store.
    #[must_use]
    pub fn url(&self) -> &UploadUrl {
        &self.url
    }

    /// What it is about, to store with the address.
    #[must_use]
    pub fn record(&self) -> &UploadRecord {
        &self.record
    }
}

/// `createUploadSession`'s answer.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSession {
    upload_url: SecretString,
    #[serde(default)]
    expiration_date_time: Option<String>,
}

/// A new session's address and end.
pub(super) fn parse_session(body: &[u8]) -> Option<(UploadUrl, Option<Timestamp>)> {
    let raw: RawSession = serde_json::from_slice(body).ok()?;
    let url = UploadUrl::new(raw.upload_url.expose_secret().to_owned()).ok()?;
    let expires = raw.expiration_date_time.as_deref();
    Some((url, expires.and_then(Timestamp::parse)))
}

/// A session's state: what a `GET` of its address and a `202` say.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawState {
    #[serde(default)]
    expiration_date_time: Option<String>,
    #[serde(default)]
    next_expected_ranges: Option<Vec<String>>,
}

/// Where a session stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SessionState {
    /// The first byte it still wants; `None` when it wants none.
    pub(super) next: Option<u64>,
    pub(super) expires: Option<Timestamp>,
}

/// `None` when `body` does not say. The ranges may be several and need not be all of them
/// (Graph's page): the lowest start is where to go on.
pub(super) fn parse_state(body: &[u8]) -> Option<SessionState> {
    let raw: RawState = serde_json::from_slice(body).ok()?;
    let starts = raw
        .next_expected_ranges?
        .iter()
        .map(|range| {
            let start = range
                .split_once('-')
                .map_or(range.as_str(), |(start, _)| start);
            let digits = !start.is_empty() && start.bytes().all(|byte| byte.is_ascii_digit());
            digits.then(|| start.parse::<u64>().ok()).flatten()
        })
        .collect::<Option<Vec<u64>>>()?;
    Some(SessionState {
        next: starts.into_iter().min(),
        expires: raw
            .expiration_date_time
            .as_deref()
            .and_then(Timestamp::parse),
    })
}

/// What the session's host answered.
pub(super) enum SessionReply {
    /// `202`, or the answer to a `GET`: it stands there. `None` when it did not say where.
    State(Option<SessionState>),
    /// `200` or `201` to a part or to the commit: the file is there, and this describes it.
    Complete(Zeroizing<Vec<u8>>),
    /// `404` or `410`: the session is over, finished, cancelled or expired.
    Over,
    /// `401`: the address does not open. With the reason when it needs a token this account cannot
    /// get ([`Error::UploadPermission`]).
    NotOpen(Option<Error>),
    /// `416`: it stands elsewhere than this run was told.
    OtherRange,
    /// It said no, for the file's sake: a name taken, a changed item, a full drive.
    Refused {
        details: ProviderDetails,
        error: GraphErrorBody,
    },
    /// Nobody can tell whether it took the part.
    Lost(Error),
}

/// A part of the file on its way.
pub(super) struct Part {
    pub(super) bytes: Bytes,
    pub(super) offset: u64,
    pub(super) total: u64,
}

/// What a request takes along to open the address.
pub(super) struct Key {
    /// The `SharePoint` host that may be given a token.
    host: Option<String>,
    /// Its token, when it has to have one.
    authorization: Option<HeaderValue>,
    generation: u64,
}

/// What is asked of a session's host.
#[derive(Clone, Copy)]
pub(super) enum Ask<'a> {
    /// Where it stands.
    State,
    /// To end the session.
    Cancel,
    /// To take a part that is not the last one.
    Part(&'a Part),
    /// To take the part that makes the file; sent now or not at all.
    LastPart(&'a Part),
    /// To make the file of what it has (`deferCommit`); sent now or not at all.
    Commit,
}

impl Graph {
    /// What opens the session's address: nothing, for every address but one of `SharePoint`'s that
    /// does not open by itself.
    ///
    /// Only `SharePoint`'s hosts are ever given a token, theirs alone, and only for a drive and an
    /// account that are not personal. Graph's own page warns that a token may make an address that
    /// opens by itself answer `401`.
    ///
    /// `Err` is the answer when the account cannot have the token: the address does not open, with
    /// the reason. An address that once opened by itself is only too old, so it gets no
    /// reason: a new session opens again.
    pub(super) async fn session_key(
        &self,
        session: &UploadSession,
    ) -> Result<Result<Key, SessionReply>, Error> {
        let mut key = Key {
            host: None,
            authorization: None,
            generation: 0,
        };
        if is_personal(&session.record.drive) || self.session().tenant_id().is_personal_accounts() {
            return Ok(Ok(key));
        }
        let Some(url) = session.url.checked(self.endpoints()) else {
            return Ok(Ok(key));
        };
        let Some(host) = sharepoint::token_host(&url, self.endpoints()) else {
            return Ok(Ok(key));
        };
        let opened = sharepoint::opens_by_itself(&url);
        if !opened || session.needs_token.load(Ordering::Relaxed) {
            let (token, generation) = match self.session().sharepoint_token(&host).await {
                Ok(token) => token,
                Err(why @ Error::UploadPermission { .. }) => {
                    return Ok(Err(SessionReply::NotOpen((!opened).then_some(why))));
                }
                Err(error) => return Err(error),
            };
            key.authorization = Some(bearer(&token)?);
            key.generation = generation;
        }
        key.host = Some(host);
        Ok(Ok(key))
    }

    /// After a `401` to a request that took `key` along: whether another key may open the address.
    /// A token where there was none, and a new token once (`renewed`).
    pub(super) async fn another_key(
        &self,
        session: &UploadSession,
        key: &Key,
        renewed: &mut bool,
    ) -> bool {
        let Some(host) = &key.host else {
            return false;
        };
        if key.authorization.is_none() {
            session.needs_token.store(true, Ordering::Relaxed);
            return true;
        }
        if *renewed {
            return false;
        }
        *renewed = true;
        self.session()
            .sharepoint_rejected(host, key.generation)
            .await;
        true
    }

    /// Asks the session's host for what may be asked again when its address needs another key:
    /// everything but the request that makes the file.
    pub(super) async fn ask_session(
        &self,
        ask: Ask<'_>,
        session: &UploadSession,
    ) -> Result<SessionReply, Error> {
        let mut renewed = false;
        loop {
            let key = match self.session_key(session).await? {
                Ok(key) => key,
                Err(reply) => return Ok(reply),
            };
            let reply = self.session_request(ask, session, &key, 1).await?;
            if !matches!(reply, SessionReply::NotOpen(_))
                || !self.another_key(session, &key, &mut renewed).await
            {
                return Ok(reply);
            }
        }
    }

    /// Sends one request to the session's own address, with `key`.
    ///
    /// [`Ask::LastPart`] and [`Ask::Commit`] are right only because of what the drive showed a
    /// moment ago. They wait for nothing: the caller holds one of the `uploads` permits since
    /// before it looked, and [`Error::Throttled`] sends it back to look again.
    pub(super) async fn session_request(
        &self,
        ask: Ask<'_>,
        session: &UploadSession,
        key: &Key,
        attempt: u32,
    ) -> Result<SessionReply, Error> {
        let Some(url) = session.url.checked(self.endpoints()) else {
            tracing::warn!("an upload address is not one of Microsoft's; nothing was sent to it");
            return Ok(SessionReply::NotOpen(None));
        };
        let inner = &self.session().inner;
        let client = &inner.oauth.inner.http;
        let timing = &self.endpoints().timing;
        let (method, part) = match ask {
            Ask::State => (Method::GET, None),
            Ask::Cancel => (Method::DELETE, None),
            Ask::Part(part) | Ask::LastPart(part) => (Method::PUT, Some(part)),
            Ask::Commit => (Method::POST, None),
        };
        let limit = time_limit(part.map_or(0, |part| part.bytes.len() as u64));
        let build = || {
            let request = client
                .request(method.clone(), url.clone())
                .header(ACCEPT, "application/json");
            let request = match &key.authorization {
                Some(token) => request.header(AUTHORIZATION, token.clone()),
                None => request,
            };
            match (part, &ask) {
                (Some(part), _) => request
                    .header(CONTENT_TYPE, "application/octet-stream")
                    .header(CONTENT_RANGE, content_range(part))
                    .body(part.bytes.clone()),
                (None, Ask::Commit) => request.header(CONTENT_LENGTH, 0),
                (None, _) => request,
            }
        };
        let sent = if let Ask::LastPart(_) | Ask::Commit = ask {
            http::send_once(limit, build(), &inner.throttle, timing, attempt).await
        } else {
            let _permit = inner.uploads.acquire().await.ok();
            // Asking for the state and ending the session change nothing by being repeated.
            let idempotent = if part.is_none() {
                Idempotent::Yes
            } else {
                Idempotent::No
            };
            http::send_within(limit, build, idempotent, &inner.throttle, timing).await
        };
        let response = match sent {
            Ok(response) => response,
            Err(error @ Error::Offline { .. }) => return Ok(SessionReply::Lost(error)),
            Err(error) => return Err(error),
        };
        let status = response.status();
        if status.is_success() {
            let body = match http::read_body(response).await {
                Ok(body) => body,
                Err(error) => return Ok(SessionReply::Lost(error)),
            };
            let makes_files = part.is_some() || matches!(ask, Ask::Commit);
            let complete = makes_files && status != StatusCode::ACCEPTED;
            return Ok(if complete {
                SessionReply::Complete(body)
            } else {
                SessionReply::State(parse_state(&body))
            });
        }
        let body = http::read_error_body(response).await.unwrap_or_default();
        Ok(match status {
            StatusCode::NOT_FOUND | StatusCode::GONE => SessionReply::Over,
            StatusCode::UNAUTHORIZED => SessionReply::NotOpen(None),
            StatusCode::RANGE_NOT_SATISFIABLE => SessionReply::OtherRange,
            _ => match Reply::failed(status, &body) {
                Reply::Refused { mut details, error } => {
                    // Text of a host that knows the address, on its way to "Show details".
                    details.message.clear();
                    SessionReply::Refused { details, error }
                }
                Reply::Lost(Error::Provider { mut details }) => {
                    details.message.clear();
                    SessionReply::Lost(Error::Provider { details })
                }
                Reply::Lost(error) => SessionReply::Lost(error),
                Reply::Done(_) => SessionReply::State(None),
            },
        })
    }
}

fn content_range(part: &Part) -> String {
    let length = u64::try_from(part.bytes.len()).unwrap_or(u64::MAX);
    let last = part.offset.saturating_add(length).saturating_sub(1);
    format!("bytes {}-{last}/{}", part.offset, part.total)
}

/// Feeds `body` to everything that reads a session's answers.
#[cfg(feature = "fuzzing")]
#[allow(clippy::panic, reason = "a broken rule is the fuzz target's finding")]
pub(crate) fn fuzz_answer(body: &[u8]) {
    let _ = parse_state(body);
    let session = parse_session(body).map(|(url, _)| url);
    let text = std::str::from_utf8(body).unwrap_or_default();
    let Ok(endpoints) = Endpoints::microsoft() else {
        return;
    };
    for address in session.into_iter().chain(UploadUrl::new(text.to_owned())) {
        assert_eq!(format!("{address:?}"), "UploadUrl([redacted])");
        if let Some(url) = address.checked(&endpoints) {
            assert_eq!(url.scheme(), "https");
            assert!(url.host_str().is_some_and(is_upload_host), "a foreign host");
            if let Some(host) = sharepoint::token_host(&url, &endpoints) {
                assert_eq!(url.host_str(), Some(host.as_str()), "another host's token");
                assert!(host.ends_with(".sharepoint.com"), "a token to {host}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn content_goes_to_microsofts_hosts_only() {
        let endpoints = Endpoints::microsoft().unwrap();
        let ok = |address: &str| {
            UploadUrl::new(address.to_owned())
                .is_ok_and(|address| address.checked(&endpoints).is_some())
        };
        for good in [
            "https://sn3302.up.1drv.com/up/fe6987415ace7X4e1eF866337",
            "https://api.onedrive.com/rup/abc/def",
            "https://my.microsoftpersonalcontent.com/personal/x/_api/v2.0/drive/uploadSession?tempauth=y",
            "https://contoso-my.sharepoint.com/personal/x/_api/v2.0/drive/items/1/uploadSession?guid=1&tempauth=v1.e",
        ] {
            assert!(ok(good), "{good}");
        }
        for bad in [
            "",
            "http://sn3302.up.1drv.com/up/x",
            "https://sn3302.up.1drv.com:8443/up/x",
            "https://user@sn3302.up.1drv.com/up/x",
            "https://sn3302.up.1drv.com/up/x#y",
            "https://evil1drv.com/up/x",
            "https://1drv.com.evil.example/up/x",
            "https://evil.example/?https://up.1drv.com",
            "https://evil.example\\@up.1drv.com/x",
            "https://graph.microsoft.com/v1.0/x",
            "https://127.0.0.1/x",
            "https://up.1drv.com/a b",
            "/up/x",
        ] {
            assert!(!ok(bad), "{bad}");
        }
        assert!(!ok(&format!(
            "https://up.1drv.com/{}",
            "x".repeat(MAX_LINK_LEN)
        )));
    }

    #[test]
    fn an_address_never_prints_itself() {
        let (url, expires) = parse_session(
            br#"{"uploadUrl":"https://up.1drv.com/SECRET","expirationDateTime":"2026-12-29T09:21:55.523Z"}"#,
        )
        .unwrap();
        assert!(!format!("{url:?}").contains("SECRET"));
        assert_eq!(url.expose_secret(), "https://up.1drv.com/SECRET");
        assert!(expires.is_some());
        assert!(parse_session(b"{}").is_none());
        assert!(parse_session(br#"{"uploadUrl":""}"#).is_none());
    }

    #[test]
    fn the_lowest_missing_byte_is_where_to_go_on() {
        let next = |ranges: &str| {
            parse_state(format!(r#"{{"nextExpectedRanges":{ranges}}}"#).as_bytes())
                .map(|state| state.next)
        };
        assert_eq!(next(r#"["26-"]"#), Some(Some(26)));
        assert_eq!(next(r#"["77829-99375","12345-55232"]"#), Some(Some(12345)));
        assert_eq!(next("[]"), Some(None));
        for bad in [
            r#"["-5"]"#,
            r#"["x-"]"#,
            r#"["+1-"]"#,
            r#"[""]"#,
            "null",
            "7",
        ] {
            assert_eq!(next(bad), None, "{bad}");
        }
        assert_eq!(parse_state(b"{}"), None);
        assert_eq!(parse_state(b"<html>"), None);
    }

    proptest! {
        #[test]
        fn what_a_host_says_never_panics(body in "\\PC{0,200}") {
            let _ = parse_state(body.as_bytes());
            let _ = parse_session(body.as_bytes());
        }
    }
}
