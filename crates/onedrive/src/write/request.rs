//! Sending a write to Graph, and what its answer means.

use bytes::Bytes;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue, IF_MATCH};
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use url::Url;
use zeroize::Zeroizing;

use crate::endpoints::Endpoints;
use crate::error::{Error, GraphErrorBody, ProviderDetails};
use crate::graph::{Graph, bearer};
use crate::http::{self, Idempotent};
use crate::items::DriveId;
use crate::listing::{encode_segment, on_graph, provider};
use crate::write::{VersionTag, WriteRefusal};

/// Makes a creation fail when the name is taken. In the address, as Graph's driveItem page asks;
/// without it a `PUT` replaces.
pub(crate) const FAIL_WHEN_TAKEN: &str = "@microsoft.graph.conflictBehavior=fail";

/// What a write carries.
#[derive(Clone)]
pub(crate) enum Payload {
    Nothing,
    Json(Bytes),
}

impl Payload {
    pub(crate) fn json(value: &serde_json::Value) -> Self {
        Self::Json(Bytes::from(value.to_string()))
    }
}

/// What came of a write.
pub(crate) enum Reply {
    /// Graph did it; its answer.
    Done(Zeroizing<Vec<u8>>),
    /// Graph refused it: nothing was done.
    Refused {
        details: ProviderDetails,
        error: GraphErrorBody,
    },
    /// Nobody can tell from here whether it was done: the connection broke, or the server failed
    /// on the way. The drive has to be asked.
    Lost(Error),
}

impl Reply {
    /// The reply an error status is.
    pub(crate) fn failed(status: StatusCode, body: &[u8]) -> Self {
        let error = GraphErrorBody::parse(body);
        let details = error.details(status.as_u16());
        // 501, 507 and 509 say "no"; every other server error, and a request that timed out, may
        // have come after the work was done.
        let definite = matches!(status.as_u16(), 501 | 507 | 509);
        if (status.is_server_error() && !definite) || status == StatusCode::REQUEST_TIMEOUT {
            Self::Lost(provider(details))
        } else {
            Self::Refused { details, error }
        }
    }
}

/// What Graph answered to one request.
pub(crate) enum Answered {
    Reply(Reply),
    /// The access token is too old; nothing was done.
    Unauthorised(GraphErrorBody, u16),
}

impl Answered {
    pub(crate) async fn read(response: Response) -> Self {
        let status = response.status();
        if status.is_success() {
            return Self::Reply(match http::read_body(response).await {
                Ok(body) => Reply::Done(body),
                Err(error) => Reply::Lost(error),
            });
        }
        // The status is known: a body that cannot be read must not turn it into a loss.
        let body = http::read_error_body(response).await.unwrap_or_default();
        if status == StatusCode::UNAUTHORIZED {
            Self::Unauthorised(GraphErrorBody::parse(&body), status.as_u16())
        } else {
            Self::Reply(Reply::failed(status, &body))
        }
    }
}

/// How long a request that carries `bytes` may take: the usual minute, and the time 16 KiB/s
/// take, below which a connection counts as broken.
pub(crate) fn time_limit(bytes: u64) -> std::time::Duration {
    http::REQUEST_TIMEOUT.saturating_add(std::time::Duration::from_secs(bytes / (16 * 1024)))
}

impl Graph {
    /// Sends one write to Graph: never sent twice after an answer was lost, only when Graph said
    /// that it did not take it (`429`, `503`, an old access token).
    ///
    /// # Errors
    ///
    /// Only errors that mean nothing was sent, or that Graph did not take it.
    pub(crate) async fn write(
        &self,
        method: Method,
        url: Url,
        if_match: Option<&VersionTag>,
        payload: Payload,
    ) -> Result<Reply, Error> {
        let inner = &self.session().inner;
        let if_match = if_match.map(VersionTag::header).transpose()?;
        let limit = time_limit(match &payload {
            Payload::Nothing => 0,
            Payload::Json(body) => body.len() as u64,
        });
        let _permit = inner.permits.acquire().await.ok();
        let mut refreshed = false;
        loop {
            let (token, generation) = self.session().current().await?;
            let authorization = bearer(&token)?;
            let sent = http::send_within(
                limit,
                || self.write_request(&method, &url, &authorization, if_match.as_ref(), &payload),
                Idempotent::No,
                &inner.throttle,
                &self.endpoints().timing,
            )
            .await;
            let response = match sent {
                Ok(response) => response,
                Err(error @ Error::Offline { .. }) => return Ok(Reply::Lost(error)),
                Err(error) => return Err(error),
            };
            match Answered::read(response).await {
                Answered::Reply(reply) => return Ok(reply),
                Answered::Unauthorised(error, status) if refreshed => {
                    return Err(Error::SignInAgain {
                        details: Some(Box::new(error.details(status))),
                    });
                }
                Answered::Unauthorised(..) => {
                    self.session().refresh_after_rejection(generation).await?;
                    refreshed = true;
                }
            }
        }
    }

    /// Sends one write now or not at all, for one that is right only because of what the drive
    /// showed a moment ago. It takes no permit and waits for nothing: the caller did both before
    /// it looked, and [`Error::Throttled`] and [`Answered::Unauthorised`] send it back to look
    /// again.
    pub(crate) async fn write_once(
        &self,
        method: &Method,
        url: &Url,
        authorization: &HeaderValue,
        if_match: Option<&VersionTag>,
        payload: &Payload,
        attempt: u32,
    ) -> Result<Answered, Error> {
        let if_match = if_match.map(VersionTag::header).transpose()?;
        let request = self.write_request(method, url, authorization, if_match.as_ref(), payload);
        let inner = &self.session().inner;
        let timing = &self.endpoints().timing;
        let limit = http::REQUEST_TIMEOUT;
        match http::send_once(limit, request, &inner.throttle, timing, attempt).await {
            Ok(response) => Ok(Answered::read(response).await),
            Err(error @ Error::Offline { .. }) => Ok(Answered::Reply(Reply::Lost(error))),
            Err(error) => Err(error),
        }
    }

    fn write_request(
        &self,
        method: &Method,
        url: &Url,
        authorization: &HeaderValue,
        if_match: Option<&HeaderValue>,
        payload: &Payload,
    ) -> RequestBuilder {
        let client = &self.session().inner.oauth.inner.http;
        let mut request = client
            .request(method.clone(), url.clone())
            .header(AUTHORIZATION, authorization.clone())
            .header(ACCEPT, "application/json");
        if let Some(tag) = if_match {
            request = request.header(IF_MATCH, tag.clone());
        }
        match payload.clone() {
            Payload::Nothing => request,
            Payload::Json(body) => request.header(CONTENT_TYPE, "application/json").body(body),
        }
    }
}

/// `{graph}drives/{drive}/items/{parent}:/{name}[:/{action}]`: a name below a folder's id, the
/// one way Graph has to upload a new file. The colons are Graph's; one in the name would be
/// encoded.
pub(crate) fn child_address(
    endpoints: &Endpoints,
    drive: &DriveId,
    parent: &str,
    name: &str,
    action: Option<&str>,
    query: Option<&str>,
) -> Result<Url, Error> {
    let refuse = || Error::InvalidResponse {
        reason: "a Graph address could not be built",
    };
    if name.is_empty() || name == "." || name == ".." {
        return Err(refuse());
    }
    let mut path = format!(
        "{}drives/{}/items/{}:/{}",
        endpoints.graph.path(),
        encode_segment(drive.as_str()),
        encode_segment(parent),
        encode_segment(name)
    );
    if let Some(action) = action {
        path.push_str(":/");
        path.push_str(action);
    }
    let mut url = endpoints.graph.clone();
    url.set_path(&path);
    url.set_query(query);
    if url.path() != path || on_graph(&url, endpoints).is_err() {
        return Err(refuse());
    }
    Ok(url)
}

/// What a refusal of Graph's means, before the drive was asked for more.
#[derive(Debug)]
pub(crate) enum Fault {
    /// `If-Match` did not match.
    Changed,
    /// The name is taken.
    Taken,
    /// Something the request names is not there; which, the drive has to say.
    NotFound(Error),
    /// Nothing more to ask.
    Refused(WriteRefusal),
    /// Later.
    Throttled,
}

/// Sorts Graph's refusal by the codes of the error and its inner errors, and by the status when
/// no code says more. Never by the message.
pub(crate) fn classify(details: ProviderDetails, error: &GraphErrorBody) -> Fault {
    let has = |names: &[&str]| {
        error
            .codes()
            .any(|code| names.iter().any(|name| code.eq_ignore_ascii_case(name)))
    };
    let status = details.http_status.unwrap_or(0);
    let boxed = |details: ProviderDetails| Box::new(details);
    // The specific codes first: they come under general statuses (`409` for a changed item,
    // `403` for a full drive, `400` for a name).
    if has(&["nameAlreadyExists"]) {
        Fault::Taken
    } else if has(&["resourceModified", "entityTagDoesNotMatch"]) {
        Fault::Changed
    } else if has(&["quotaLimitReached", "insufficientStorage"]) {
        Fault::Refused(WriteRefusal::QuotaFull)
    } else if has(&["malwareDetected", "virusSuspicious"]) {
        Fault::Refused(WriteRefusal::Malware)
    } else if has(&["maxFileSizeExceeded", "maxStreamSizeExceeded"]) {
        Fault::Refused(WriteRefusal::TooLarge)
    } else if has(&[
        "childItemCountExceeded",
        "maxItemCountExceeded",
        "maxDocumentCountExceeded",
        "maxFolderCountExceeded",
    ]) {
        Fault::Refused(WriteRefusal::TooManyItems)
    } else if has(&["pathIsTooLong", "pathTooDeep"]) {
        Fault::Refused(WriteRefusal::PathTooLong)
    } else if has(&["invalidPath"]) {
        Fault::Refused(WriteRefusal::NameNotAllowed(None))
    } else if has(&[
        "resourceLocked",
        "lockMismatch",
        "lockOwnerMismatch",
        "serviceReadOnly",
    ]) {
        Fault::Refused(WriteRefusal::Locked)
    } else if has(&["activityLimitReached", "throttledRequest"]) {
        Fault::Throttled
    } else {
        match status {
            403 => Fault::Refused(WriteRefusal::NoPermission(boxed(details))),
            404 | 410 => Fault::NotFound(provider(details)),
            412 => Fault::Changed,
            413 => Fault::Refused(WriteRefusal::TooLarge),
            423 => Fault::Refused(WriteRefusal::Locked),
            507 => Fault::Refused(WriteRefusal::QuotaFull),
            429 | 503 | 509 => Fault::Throttled,
            _ => Fault::Refused(WriteRefusal::Rejected(boxed(details))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fault(status: u16, body: &str) -> Fault {
        let error = GraphErrorBody::parse(body.as_bytes());
        classify(error.details(status), &error)
    }

    #[test]
    fn refusals_are_sorted_by_code_then_status() {
        let code =
            |code: &str| format!(r#"{{"error":{{"code":"{code}","message":"locked quota"}}}}"#);
        let inner = |code: &str| {
            format!(r#"{{"error":{{"code":"invalidRequest","innererror":{{"code":"{code}"}}}}}}"#)
        };
        assert!(matches!(
            fault(409, &code("nameAlreadyExists")),
            Fault::Taken
        ));
        // Both spellings of a changed item, and the `409` reported for it.
        assert!(matches!(
            fault(409, &code("resourceModified")),
            Fault::Changed
        ));
        assert!(matches!(fault(412, ""), Fault::Changed));
        assert!(matches!(
            fault(404, &code("itemNotFound")),
            Fault::NotFound(_)
        ));
        assert!(matches!(fault(410, ""), Fault::NotFound(_)));
        assert!(matches!(fault(509, ""), Fault::Throttled));
        for (status, body, refusal) in [
            (507, String::new(), WriteRefusal::QuotaFull),
            (403, code("quotaLimitReached"), WriteRefusal::QuotaFull),
            (413, String::new(), WriteRefusal::TooLarge),
            (400, inner("maxFileSizeExceeded"), WriteRefusal::TooLarge),
            (
                400,
                inner("invalidPath"),
                WriteRefusal::NameNotAllowed(None),
            ),
            (400, inner("pathIsTooLong"), WriteRefusal::PathTooLong),
            (
                400,
                inner("childItemCountExceeded"),
                WriteRefusal::TooManyItems,
            ),
            (423, String::new(), WriteRefusal::Locked),
            (409, code("resourceLocked"), WriteRefusal::Locked),
            (400, code("malwareDetected"), WriteRefusal::Malware),
        ] {
            match fault(status, &body) {
                Fault::Refused(got) => assert_eq!(got, refusal, "{status} {body}"),
                other => panic!("{status} {body}: {other:?}"),
            }
        }
        assert!(matches!(
            fault(403, &code("accessDenied")),
            Fault::Refused(WriteRefusal::NoPermission(_))
        ));
        // A conflict nobody can name is not taken for a taken name; nor is a message read.
        assert!(matches!(
            fault(409, &code("generalException")),
            Fault::Refused(WriteRefusal::Rejected(_))
        ));
    }

    #[test]
    fn only_a_clear_no_counts_as_not_done() {
        for status in [400, 403, 404, 409, 412, 413, 423, 501, 507, 509] {
            let status = StatusCode::from_u16(status).unwrap();
            assert!(
                matches!(Reply::failed(status, b""), Reply::Refused { .. }),
                "{status}"
            );
        }
        for status in [408, 500, 502, 504, 520] {
            let status = StatusCode::from_u16(status).unwrap();
            assert!(
                matches!(Reply::failed(status, b""), Reply::Lost(_)),
                "{status}"
            );
        }
    }

    #[test]
    fn a_name_stays_one_segment_below_its_folder() {
        let endpoints = Endpoints::microsoft().unwrap();
        let drive = DriveId::new("0a1b2c3d4e5f6a7b").unwrap();
        let address = |name| {
            child_address(
                &endpoints,
                &drive,
                "P!1",
                name,
                Some("content"),
                Some(FAIL_WHEN_TAKEN),
            )
        };
        assert_eq!(
            address("50% #1:x.txt").unwrap().as_str(),
            "https://graph.microsoft.com/v1.0/drives/0a1b2c3d4e5f6a7b/items/P!1:/50%25%20%231%3Ax.txt:/content?@microsoft.graph.conflictBehavior=fail"
        );
        assert!(
            address("../x")
                .unwrap()
                .path()
                .ends_with("/P!1:/..%2Fx:/content")
        );
        assert!(address("..").is_err());
        assert!(address("").is_err());
    }
}
