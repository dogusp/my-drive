//! Raw requests for the live tests, which find out what Graph does where its pages do not say.
//! They skip every look and every condition of this crate, so no shipped program has them
//! (feature `test-endpoints`; CI checks that no shipped program enables it).

use bytes::Bytes;
use reqwest::Method;
use reqwest::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, IF_MATCH};

use crate::error::Error;
use crate::graph::{Graph, bearer};
use crate::http;
use crate::listing::on_graph;
use crate::upload::UploadUrl;

/// A status and a body.
pub type RawAnswer = (u16, String);

const NO_ADDRESS: Error = Error::InvalidResponse {
    reason: "not an address to probe",
};

/// Sends `body` (JSON) to `path` below Graph's version, percent-encoded by the caller.
///
/// # Errors
///
/// When the address is not on Graph, or the request failed.
pub async fn graph(
    graph: &Graph,
    method: &str,
    path: &str,
    if_match: Option<&str>,
    body: String,
) -> Result<RawAnswer, Error> {
    let endpoints = graph.endpoints();
    let url = endpoints.graph.join(path).map_err(|_| NO_ADDRESS)?;
    on_graph(&url, endpoints)?;
    let method = Method::from_bytes(method.as_bytes()).map_err(|_| NO_ADDRESS)?;
    let session = graph.session();
    let (token, _) = session.current().await?;
    let client = &session.inner.oauth.inner.http;
    let mut request = client
        .request(method, url)
        .header(AUTHORIZATION, bearer(&token)?)
        .header(CONTENT_TYPE, "application/json")
        .timeout(http::REQUEST_TIMEOUT)
        .body(body);
    if let Some(tag) = if_match {
        request = request.header(IF_MATCH, tag);
    }
    answer(request).await
}

/// Gets a token for uploads to `address`, as an upload does, and says for which host; `None` when
/// the address is not one of `SharePoint`'s.
///
/// # Errors
///
/// [`Error::UploadPermission`] says what is missing; and the errors of a refresh.
pub async fn sharepoint_token(graph: &Graph, address: &UploadUrl) -> Result<Option<String>, Error> {
    let endpoints = graph.endpoints();
    let url = address.checked(endpoints).ok_or(NO_ADDRESS)?;
    let Some(host) = crate::sharepoint::token_host(&url, endpoints) else {
        return Ok(None);
    };
    graph.session().sharepoint_token(&host).await?;
    Ok(Some(host))
}

/// Sends a whole file as the one part of a session, or, without content, the empty request that
/// commits it.
///
/// # Errors
///
/// When the address is not one of Microsoft's, or the request failed.
pub async fn session(
    graph: &Graph,
    address: &UploadUrl,
    content: Option<Vec<u8>>,
) -> Result<RawAnswer, Error> {
    let url = address.checked(graph.endpoints()).ok_or(NO_ADDRESS)?;
    let client = &graph.session().inner.oauth.inner.http;
    let request = match content {
        None => client.post(url).header(CONTENT_LENGTH, 0),
        Some(content) => {
            let (last, total) = (content.len().saturating_sub(1), content.len());
            client
                .put(url)
                .header(CONTENT_RANGE, format!("bytes 0-{last}/{total}"))
                .body(Bytes::from(content))
        }
    };
    answer(request.timeout(http::REQUEST_TIMEOUT)).await
}

async fn answer(request: reqwest::RequestBuilder) -> Result<RawAnswer, Error> {
    let response = request.send().await.map_err(Error::offline)?;
    let status = response.status().as_u16();
    let body = http::read_body(response).await?;
    Ok((status, String::from_utf8_lossy(&body).into_owned()))
}
