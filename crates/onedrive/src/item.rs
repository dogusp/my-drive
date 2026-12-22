//! One item by its id, and the proof that it is gone (ARCHITECTURE §5, "One item by id").
//!
//! The engine deletes a local copy of an item that delta merely left out only after
//! [`Graph::item`] says [`ItemAnswer::Gone`], so that answer is given on proof alone; whatever
//! is less is an error, which deletes nothing.

use std::time::SystemTime;

use reqwest::StatusCode;

use crate::endpoints::Endpoints;
use crate::error::{Error, GraphErrorBody, ProviderDetails};
use crate::graph::{Answer, Graph};
use crate::http;
use crate::items::{
    DriveId, DriveItem, ItemChange, ItemId, ItemKind, RawItem, UnusableItem, convert_all,
};
use crate::listing::{SELECT, drive_address, provider};

/// Graph's code for an item that is not there ("The resource could not be found", the
/// `OneDrive` error codes page).
const ITEM_NOT_FOUND: &str = "itemNotFound";

/// What Graph says of one item ([`Graph::item`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemAnswer {
    /// The item exists as described; a shortcut is one too ([`ItemKind::Shortcut`]).
    Present(Box<DriveItem>),
    /// The item exists, but its name, parent or drive cannot be used: to be reported, never
    /// taken for gone.
    Unusable(Box<UnusableItem>),
    /// The item is not in the drive any more, and this is how that is known.
    Gone(GoneProof),
}

/// How it is known that an item is gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GoneProof {
    /// Graph answered `404` with the code `itemNotFound` and no other, then showed the drive's
    /// root, and then answered the same for the item again: the drive is there and readable, and
    /// the item is not in it.
    NotFound,
    /// Graph answered with the item itself, carrying the `deleted` facet: the statement delta
    /// makes for a deleted item (it is in the recycle bin).
    Deleted,
}

impl Graph {
    /// The item `item` of `drive` as it is now (`GET /drives/{drive-id}/items/{item-id}`, with
    /// the fields delta is asked for).
    ///
    /// [`ItemAnswer::Gone`] is proof that a local copy may follow into the trash. It is given in
    /// two cases only ([`GoneProof`]). Graph has the same code, `itemNotFound`, for a drive that
    /// is not there, so a `404` counts only when the drive's root is found after it and the item is
    /// missing once more after that: a drive that was away for a moment is no deletion. A
    /// `404` with another code, an inner code that says something else, a body that is empty,
    /// too large or not Graph's, a `403`, a `410`, throttling, being offline: each is an error,
    /// and nothing may be deleted because of it.
    ///
    /// Do not ask about the drive's root: root ids are reported to change, and a root that is
    /// gone is a drive to look at, never a tree to delete.
    ///
    /// The id in the answer is written as Graph wrote it, which may differ in letter case.
    ///
    /// # Errors
    ///
    /// [`Error::Provider`] for any error of Graph that is not that proof, the drive's own `404`
    /// included; [`Error::InvalidResponse`] when the answer is not the item asked for; and the
    /// errors of every Graph call ([`Error::Throttled`], [`Error::Offline`],
    /// [`Error::SignInAgain`], …).
    pub async fn item(&self, drive: &DriveId, item: &ItemId) -> Result<ItemAnswer, Error> {
        let (answer, _) = self.item_dated(drive, item).await?;
        Ok(answer)
    }

    /// As [`item`](Self::item), with Graph's own time of the answer, when it gave one.
    pub(crate) async fn item_dated(
        &self,
        drive: &DriveId,
        item: &ItemId,
    ) -> Result<(ItemAnswer, Option<SystemTime>), Error> {
        let missing = match self.ask_item(drive, item).await? {
            Asked::There(answer, date) => return Ok((answer, date)),
            Asked::NotFound(missing) => missing,
        };
        // The same code is the drive's when the drive is not there: the root tells them apart.
        match self.item_body(drive, &["root"]).await?.0 {
            Answer::Ok(body) => {
                let root = parse_root(&body, drive)?;
                if root.as_str().eq_ignore_ascii_case(item.as_str()) {
                    // It is there and it is not: no proof of anything.
                    return Err(provider(missing));
                }
            }
            Answer::Failed { details, .. } => {
                tracing::warn!(
                    status = details.http_status,
                    code = details.code.as_str(),
                    "an item was not found, and neither was its drive"
                );
                return Err(provider(details));
            }
        }
        // The drive may have been away for the first request alone, and be back for the root.
        Ok(match self.ask_item(drive, item).await? {
            Asked::There(answer, date) => {
                tracing::warn!(item = item.as_str(), "an item was missing for a moment");
                (answer, date)
            }
            Asked::NotFound(_) => {
                tracing::debug!(item = item.as_str(), "the item is not in the drive");
                (ItemAnswer::Gone(GoneProof::NotFound), None)
            }
        })
    }

    async fn ask_item(&self, drive: &DriveId, item: &ItemId) -> Result<Asked, Error> {
        match self.item_body(drive, &["items", item.as_str()]).await? {
            (Answer::Ok(body), date) => {
                parse_item(&body, drive, item).map(|answer| Asked::There(answer, date))
            }
            (Answer::Failed { details, error }, _) if says_not_found(&details, &error) => {
                Ok(Asked::NotFound(details))
            }
            (Answer::Failed { details, .. }, _) => Err(provider(details)),
        }
    }

    async fn item_body(
        &self,
        drive: &DriveId,
        path: &[&str],
    ) -> Result<(Answer, Option<SystemTime>), Error> {
        let endpoints: &Endpoints = self.endpoints();
        let query = format!("$select={SELECT}");
        let url = drive_address(endpoints, drive, path, Some(&query))?;
        self.get_url_dated(url, http::BODY_CAP, None).await
    }
}

/// One answer about an item.
enum Asked {
    /// The item, and Graph's time of the answer.
    There(ItemAnswer, Option<SystemTime>),
    /// Graph's `itemNotFound`, which is no proof yet.
    NotFound(ProviderDetails),
}

/// Whether Graph's error names the item as missing: `404`, and `itemNotFound` as the code of the
/// error and of every inner error that has one.
fn says_not_found(details: &ProviderDetails, error: &GraphErrorBody) -> bool {
    details.http_status == Some(StatusCode::NOT_FOUND.as_u16())
        && details.code == ITEM_NOT_FOUND
        && error.codes().all(|code| code == ITEM_NOT_FOUND)
}

fn one(body: &[u8], drive: &DriveId) -> Result<ItemChange, Error> {
    let raw: RawItem = serde_json::from_slice(body).map_err(|_| Error::InvalidResponse {
        reason: "a drive item is not valid",
    })?;
    convert_all(vec![raw], drive)?
        .pop()
        .ok_or(Error::InvalidResponse {
            reason: "a drive item is not valid",
        })
}

/// Parses Graph's answer for the item `asked` of `drive`.
pub(crate) fn parse_item(
    body: &[u8],
    drive: &DriveId,
    asked: &ItemId,
) -> Result<ItemAnswer, Error> {
    let item = one(body, drive)?;
    // Personal ids are reported in either letter case; any other difference is another item.
    if !item.id().as_str().eq_ignore_ascii_case(asked.as_str()) {
        return Err(Error::InvalidResponse {
            reason: "Graph answered with another item than the one asked for",
        });
    }
    Ok(match item {
        ItemChange::Present(item) => ItemAnswer::Present(Box::new(item)),
        ItemChange::Unusable(item) => ItemAnswer::Unusable(Box::new(item)),
        ItemChange::Deleted(_) => ItemAnswer::Gone(GoneProof::Deleted),
    })
}

/// The id of the drive's root, when `body` is that.
fn parse_root(body: &[u8], drive: &DriveId) -> Result<ItemId, Error> {
    match one(body, drive)? {
        ItemChange::Present(DriveItem {
            id,
            kind: ItemKind::Root,
            ..
        }) => Ok(id),
        _ => Err(Error::InvalidResponse {
            reason: "the drive's root is not a root",
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn not_found(status: u16, body: &str) -> bool {
        let error = GraphErrorBody::parse(body.as_bytes());
        says_not_found(&error.details(status), &error)
    }

    #[test]
    fn only_graphs_own_item_not_found_counts() {
        assert!(not_found(404, r#"{"error":{"code":"itemNotFound"}}"#));
        assert!(not_found(
            404,
            r#"{"error":{"code":"itemNotFound","innerError":{"date":"x","request-id":"y"}}}"#
        ));
        assert!(not_found(
            404,
            r#"{"error":{"code":"itemNotFound","innererror":{"code":"itemNotFound"}}}"#
        ));
        for (status, body) in [
            (404, ""),
            (404, "{}"),
            (404, "<html>Not Found</html>"),
            (404, r#"{"code":"itemNotFound"}"#),
            (404, r#"{"error":"itemNotFound"}"#),
            (404, r#"{"error":{"message":"itemNotFound"}}"#),
            (404, r#"{"error":{"code":"ResourceNotFound"}}"#),
            (404, r#"{"error":{"code":"ItemNotFound "}}"#),
            (404, r#"{"error":{"innerError":{"code":"itemNotFound"}}}"#),
            (
                404,
                r#"{"error":{"code":"itemNotFound","innerError":{"code":"accessRestricted"}}}"#,
            ),
            (403, r#"{"error":{"code":"itemNotFound"}}"#),
            (400, r#"{"error":{"code":"itemNotFound"}}"#),
            (410, r#"{"error":{"code":"itemNotFound"}}"#),
            (503, r#"{"error":{"code":"itemNotFound"}}"#),
        ] {
            assert!(!not_found(status, body), "{status} {body}");
        }
    }
}
