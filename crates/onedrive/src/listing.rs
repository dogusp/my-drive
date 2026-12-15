//! Reading the drive: a folder's children and the drive's delta, page by page (ARCHITECTURE
//! §5, "Reading the drive").
//!
//! - Every address is built from the fixed Graph base: `/drives/{drive-id}/…`, each id
//!   percent-encoded as one path segment. The links Graph returns (`@odata.nextLink`,
//!   `@odata.deltaLink`) are followed only when they are `https` on `graph.microsoft.com`
//!   under `/v1.0/`, with no user name, port or fragment: checked when a page is read and
//!   again before the access token is sent with one.
//! - A page is fetched, capped ([`PAGE_BODY_CAP`]), checked whole and returned; nothing is
//!   kept between pages. The caller (the state database) stores each page with its link.
//! - Throttling, retries, the request limit and `401` refreshes are the session's
//!   ([`Graph`]), as for every other Graph call.

use std::fmt;

use reqwest::StatusCode;
use serde::Deserialize;
use url::Url;

use crate::endpoints::Endpoints;
use crate::error::{Error, ProviderDetails};
use crate::graph::{Answer, Graph};
use crate::items::{
    BoundedItems, DriveId, DriveItem, InvalidValue, ItemChange, ItemId, Lenient, convert_all,
};

/// How many items a page is asked for (`$top`): Graph's documented default page size for
/// children.
pub const PAGE_SIZE: u32 = 200;

/// The most bytes read from one page. 200 items with the fields asked for take tens of
/// kilobytes; this also holds a page whose server ignored `$select` and `$top`, and refuses
/// anything larger without reading it.
pub const PAGE_BODY_CAP: usize = 8 * 1024 * 1024;

/// The longest link accepted, in bytes (the state database's limit too).
pub const MAX_LINK_LEN: usize = 16 * 1024;

/// The fields asked for (`$select`): only what the tree and the sync engine use. Graph keeps
/// the query in the links it returns, so later pages carry the same selection.
const SELECT: &str = "id,name,size,eTag,cTag,lastModifiedDateTime,fileSystemInfo,parentReference,file,folder,package,remoteItem,root,deleted";

/// A link of Graph's paging: an `@odata.nextLink` or `@odata.deltaLink`, kept as it is.
///
/// It is not a credential (Graph still asks for the access token), but it is the account's
/// position in its change feed and holds an opaque token, so it is never logged: `Debug`
/// prints only its length. It is checked against Graph's address before anything is sent to
/// it.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct GraphLink(String);

impl GraphLink {
    /// `link` as it is (a stored one, for example).
    ///
    /// # Errors
    ///
    /// [`InvalidValue`] unless `link` is 1 to [`MAX_LINK_LEN`] bytes of visible ASCII. Where
    /// it points is checked when it is used.
    pub fn new(link: &str) -> Result<Self, InvalidValue> {
        if link.is_empty() || link.len() > MAX_LINK_LEN {
            Err(InvalidValue::new("a link", "must be 1 to 16384 bytes long"))
        } else if !link.bytes().all(|byte| byte.is_ascii_graphic()) {
            Err(InvalidValue::new("a link", "must be visible ASCII"))
        } else {
            Ok(Self(link.to_owned()))
        }
    }

    /// The link, to store.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for GraphLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GraphLink({} bytes)", self.0.len())
    }
}

/// Where a delta request starts.
#[derive(Clone, Copy, Debug)]
pub enum DeltaFrom<'a> {
    /// A full enumeration of the drive from the start: the first one, and after a
    /// [`DeltaAnswer::Resync`].
    Start,
    /// A link from an earlier page: the next page of a sequence in progress
    /// ([`DeltaPageLink::Next`]) or the changes since a completed one
    /// ([`DeltaPageLink::Final`]).
    Link(&'a GraphLink),
}

/// Where a delta page leaves the sequence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeltaPageLink {
    /// More pages follow (`@odata.nextLink`).
    Next(GraphLink),
    /// The sequence is complete (`@odata.deltaLink`): this link asks for the changes after it.
    Final(GraphLink),
}

/// One page of the drive's delta: items in Graph's order, then where to go on.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DeltaPage {
    /// Each item's latest state; an id listed twice keeps its last state.
    pub items: Vec<ItemChange>,
    /// Where the sequence goes on.
    pub link: DeltaPageLink,
}

/// What a delta request gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeltaAnswer {
    /// A page.
    Page(DeltaPage),
    /// Graph cannot give the changes since this link (`410 Gone`, or one of the resync
    /// codes): the caller starts a full enumeration ([`DeltaFrom::Start`]) and compares what it
    /// lists with its base. Nothing is deleted because of a resync alone; ARCHITECTURE §5 says
    /// what each kind allows.
    Resync(ResyncKind),
}

/// What Graph said about a resync, from its error codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ResyncKind {
    /// `resyncChangesApplyDifferences` (or `resyncApplyDifferences`): Graph's state is
    /// trustworthy for items the client had synced; local changes it does not know are
    /// uploaded.
    ApplyDifferences,
    /// `resyncChangesUploadDifferences` (or `resyncUploadDifferences`): Graph may be behind;
    /// local items it did not list are uploaded and differing files keep both copies.
    UploadDifferences,
    /// `410 Gone` or `resyncRequired` without either of the above: treated as
    /// [`UploadDifferences`](Self::UploadDifferences), the more careful one.
    Unspecified,
}

/// Where a children request starts.
#[derive(Clone, Copy, Debug)]
pub enum ChildrenFrom<'a> {
    /// The drive's root folder.
    Root,
    /// A folder, by id.
    Folder(&'a ItemId),
    /// The `next` link of an earlier page.
    Link(&'a GraphLink),
}

/// One page of a folder's children.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ChildrenPage {
    /// The children on this page.
    pub items: Vec<DriveItem>,
    /// The next page's link (`@odata.nextLink`), or `None` on the last page.
    pub next: Option<GraphLink>,
}

impl Graph {
    /// One page of `drive`'s delta (`GET /drives/{drive-id}/root/delta`): a full enumeration
    /// from [`DeltaFrom::Start`], or the page a link from an earlier page names.
    ///
    /// The caller loops: it stores each page with its link, follows [`DeltaPageLink::Next`]
    /// until a page ends with [`DeltaPageLink::Final`], and asks that final link for the next
    /// changes later. A [`DeltaAnswer::Resync`] starts over from [`DeltaFrom::Start`].
    ///
    /// # Errors
    ///
    /// [`Error::InvalidResponse`] when the link does not point at Graph, or the page is
    /// larger than [`PAGE_BODY_CAP`], holds more than
    /// [`MAX_PAGE_ITEMS`](crate::MAX_PAGE_ITEMS) items, has neither or both links, or an item
    /// the tree cannot take (the `items` module says which); [`Error::Provider`] for any other
    /// error Graph answers (a `404` means `drive` is not there); and the errors of every Graph
    /// call ([`Error::Throttled`], [`Error::Offline`], [`Error::SignInAgain`], …).
    pub async fn delta_page(
        &self,
        drive: &DriveId,
        from: DeltaFrom<'_>,
    ) -> Result<DeltaAnswer, Error> {
        let endpoints = self.endpoints();
        let url = match from {
            DeltaFrom::Start => drive_url(endpoints, drive, &["root", "delta"])?,
            DeltaFrom::Link(link) => link_url(link, endpoints)?,
        };
        match self.get_url(url, PAGE_BODY_CAP).await? {
            Answer::Ok(body) => {
                let page = parse_delta_page(&body, drive, endpoints)?;
                tracing::debug!(
                    items = page.items.len(),
                    complete = matches!(page.link, DeltaPageLink::Final(_)),
                    "read a delta page"
                );
                Ok(DeltaAnswer::Page(page))
            }
            Answer::Failed { details, body } => {
                let status = details.http_status.unwrap_or(0);
                if let Some(kind) = resync_kind(status, &body) {
                    tracing::info!(?kind, "Graph asked for a full resync of the drive");
                    return Ok(DeltaAnswer::Resync(kind));
                }
                Err(provider(details))
            }
        }
    }

    /// One page of a folder's children (`GET /drives/{drive-id}/items/{item-id}/children`,
    /// or `…/root/children`), [`PAGE_SIZE`] at a time. Deleted items, which a listing does
    /// not normally hold, are left out.
    ///
    /// Delta is how the tree is kept (Graph documents a children listing as not guaranteed
    /// complete while the folder changes); this is for looking at one folder now.
    ///
    /// # Errors
    ///
    /// As [`delta_page`](Self::delta_page), without the resync: a `404` means the folder is
    /// not there.
    pub async fn children_page(
        &self,
        drive: &DriveId,
        from: ChildrenFrom<'_>,
    ) -> Result<ChildrenPage, Error> {
        let endpoints = self.endpoints();
        let url = match from {
            ChildrenFrom::Root => drive_url(endpoints, drive, &["root", "children"])?,
            ChildrenFrom::Folder(folder) => {
                drive_url(endpoints, drive, &["items", folder.as_str(), "children"])?
            }
            ChildrenFrom::Link(link) => link_url(link, endpoints)?,
        };
        match self.get_url(url, PAGE_BODY_CAP).await? {
            Answer::Ok(body) => {
                let page = parse_children_page(&body, drive, endpoints)?;
                tracing::debug!(items = page.items.len(), "read a page of children");
                Ok(page)
            }
            Answer::Failed { details, .. } => Err(provider(details)),
        }
    }
}

fn provider(details: ProviderDetails) -> Error {
    Error::Provider {
        details: Box::new(details),
    }
}

/// A path segment percent-encoded so it stays one segment: everything but ASCII letters,
/// digits and `-._~!` is encoded (`/`, `%`, `?`, `#`, `:` and `\` included), so no id can add a
/// segment, a query or Graph's `:path:` syntax.
fn encode_segment(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len() * 3);
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~!".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(b"0123456789ABCDEF"[usize::from(byte >> 4)]));
            encoded.push(char::from(b"0123456789ABCDEF"[usize::from(byte & 0xF)]));
        }
    }
    encoded
}

/// `{graph}drives/{drive}/{rest…}?$select=…&$top=…`, each segment encoded, checked to be on
/// Graph exactly as built.
fn drive_url(endpoints: &Endpoints, drive: &DriveId, rest: &[&str]) -> Result<Url, Error> {
    let mut path = String::from(endpoints.graph.path());
    path.push_str("drives/");
    path.push_str(&encode_segment(drive.as_str()));
    for segment in rest {
        if *segment == "." || *segment == ".." {
            return Err(Error::InvalidResponse {
                reason: "a Graph address could not be built",
            });
        }
        path.push('/');
        path.push_str(&encode_segment(segment));
    }
    let mut url = endpoints.graph.clone();
    url.set_path(&path);
    url.set_query(Some(&format!("$select={SELECT}&$top={PAGE_SIZE}")));
    if url.path() != path || on_graph(&url, endpoints).is_err() {
        return Err(Error::InvalidResponse {
            reason: "a Graph address could not be built",
        });
    }
    Ok(url)
}

/// Whether `url` is on Graph: the base's scheme, host and port, no user name or password, no
/// fragment, and a path under the base's (`/v1.0/`).
fn on_graph(url: &Url, endpoints: &Endpoints) -> Result<(), Error> {
    let base = &endpoints.graph;
    let refuse = Error::InvalidResponse {
        reason: "a link does not point at Microsoft Graph",
    };
    if url.scheme() != base.scheme()
        || url.host_str() != base.host_str()
        || url.port_or_known_default() != base.port_or_known_default()
        || url.port() != base.port()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || !url.path().starts_with(base.path())
        || url.cannot_be_a_base()
    {
        return Err(refuse);
    }
    Ok(())
}

/// The address a link names, refused unless it is on Graph (checked before the access token
/// is sent with it).
pub(crate) fn link_url(link: &GraphLink, endpoints: &Endpoints) -> Result<Url, Error> {
    let url = Url::parse(link.as_str()).map_err(|_| Error::InvalidResponse {
        reason: "a link is not a valid address",
    })?;
    on_graph(&url, endpoints)?;
    Ok(url)
}

/// A link Graph sent, checked.
fn checked_link(text: &str, endpoints: &Endpoints) -> Result<GraphLink, Error> {
    let link = GraphLink::new(text).map_err(|_| Error::InvalidResponse {
        reason: "a link is empty, too long, or not visible ASCII",
    })?;
    link_url(&link, endpoints)?;
    Ok(link)
}

#[derive(Deserialize)]
struct RawPage {
    value: BoundedItems,
    #[serde(default, rename = "@odata.nextLink")]
    next_link: Option<String>,
    #[serde(default, rename = "@odata.deltaLink")]
    delta_link: Option<String>,
}

fn read_page(body: &[u8]) -> Result<RawPage, Error> {
    serde_json::from_slice(body).map_err(|_| Error::InvalidResponse {
        reason: "a page of drive items is not valid",
    })
}

/// Parses a delta page of `drive`: exactly one of the two links, both on Graph, and every
/// item checked.
pub(crate) fn parse_delta_page(
    body: &[u8],
    drive: &DriveId,
    endpoints: &Endpoints,
) -> Result<DeltaPage, Error> {
    let raw = read_page(body)?;
    let link = match (raw.next_link, raw.delta_link) {
        (Some(next), None) => DeltaPageLink::Next(checked_link(&next, endpoints)?),
        (None, Some(delta)) => DeltaPageLink::Final(checked_link(&delta, endpoints)?),
        (None, None) => {
            return Err(Error::InvalidResponse {
                reason: "a delta page has neither a next link nor a delta link",
            });
        }
        (Some(_), Some(_)) => {
            return Err(Error::InvalidResponse {
                reason: "a delta page has both a next link and a delta link",
            });
        }
    };
    Ok(DeltaPage {
        items: convert_all(raw.value.0, drive)?,
        link,
    })
}

/// Parses a page of children of `drive`: an optional next link on Graph, every item
/// checked, deleted items left out.
pub(crate) fn parse_children_page(
    body: &[u8],
    drive: &DriveId,
    endpoints: &Endpoints,
) -> Result<ChildrenPage, Error> {
    let raw = read_page(body)?;
    let next = raw
        .next_link
        .map(|next| checked_link(&next, endpoints))
        .transpose()?;
    let items = convert_all(raw.value.0, drive)?
        .into_iter()
        .filter_map(|item| match item {
            ItemChange::Present(item) => Some(item),
            ItemChange::Deleted(_) => None,
        })
        .collect();
    Ok(ChildrenPage { items, next })
}

/// Graph's error, with its chain of inner errors (`innerError`, or `innererror` in the
/// OneDrive API's spelling).
#[derive(Deserialize)]
struct RawErrorBody {
    #[serde(default)]
    error: Lenient<RawError>,
}

#[derive(Deserialize)]
struct RawError {
    #[serde(default)]
    code: Lenient<String>,
    #[serde(default, rename = "innerError", alias = "innererror")]
    inner: Lenient<Box<RawError>>,
}

/// How many inner errors are looked into at most.
const MAX_INNER_ERRORS: usize = 16;

/// Whether a failed delta request asks for a resync, and which kind: any resync code in the
/// error or its inner errors, or `410 Gone` whatever it holds (Graph documents `410` for
/// exactly this). The more careful kind wins when both appear.
pub(crate) fn resync_kind(status: u16, body: &[u8]) -> Option<ResyncKind> {
    let mut codes = Vec::new();
    if let Ok(parsed) = serde_json::from_slice::<RawErrorBody>(body) {
        let mut current = parsed.error.0.map(Box::new);
        while let Some(error) = current {
            if codes.len() == MAX_INNER_ERRORS {
                break;
            }
            if let Some(code) = error.code.0 {
                codes.push(code);
            }
            current = error.inner.0;
        }
    }
    let has = |names: &[&str]| {
        codes
            .iter()
            .any(|code| names.iter().any(|name| code.eq_ignore_ascii_case(name)))
    };
    if has(&["resyncChangesUploadDifferences", "resyncUploadDifferences"]) {
        Some(ResyncKind::UploadDifferences)
    } else if has(&["resyncChangesApplyDifferences", "resyncApplyDifferences"]) {
        Some(ResyncKind::ApplyDifferences)
    } else if status == StatusCode::GONE.as_u16() || has(&["resyncRequired"]) {
        Some(ResyncKind::Unspecified)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn graph() -> Endpoints {
        Endpoints::microsoft().unwrap()
    }

    fn drive() -> DriveId {
        DriveId::new("0a1b2c3d4e5f6a7b").unwrap()
    }

    #[test]
    fn addresses_stay_on_graph_with_each_id_one_segment() {
        let url = drive_url(&graph(), &drive(), &["root", "delta"]).unwrap();
        assert_eq!(
            url.as_str(),
            format!(
                "https://graph.microsoft.com/v1.0/drives/0a1b2c3d4e5f6a7b/root/delta?$select={SELECT}&$top=200"
            )
        );
        let work = DriveId::new("b!AbC-_x").unwrap();
        let folder = ItemId::new("A1B2!10").unwrap();
        let url = drive_url(&graph(), &work, &["items", folder.as_str(), "children"]).unwrap();
        assert_eq!(url.path(), "/v1.0/drives/b!AbC-_x/items/A1B2!10/children");
        // Nothing in an id can leave its segment, start a query or use Graph's path syntax.
        let hostile = DriveId::new("x/../../me%2F..?a#b:c\\d").unwrap();
        let url = drive_url(&graph(), &hostile, &["root", "delta"]).unwrap();
        assert_eq!(url.host_str(), Some("graph.microsoft.com"));
        assert_eq!(
            url.path(),
            "/v1.0/drives/x%2F..%2F..%2Fme%252F..%3Fa%23b%3Ac%5Cd/root/delta"
        );
        assert_eq!(url.query(), Some(&*format!("$select={SELECT}&$top=200")));
        assert!(drive_url(&graph(), &drive(), &["items", "..", "children"]).is_err());
    }

    #[test]
    fn links_must_point_at_graph() {
        let ok = |text: &str| link_url(&GraphLink::new(text).unwrap(), &graph());
        assert!(ok("https://graph.microsoft.com/v1.0/drives/x/root/delta?token=abc").is_ok());
        assert!(ok("https://graph.microsoft.com/v1.0/me/drive/root/delta(token='abc')").is_ok());
        assert!(ok("https://graph.microsoft.com:443/v1.0/me/drive/root/delta").is_ok());
        for refused in [
            "http://graph.microsoft.com/v1.0/x",
            "https://graph.microsoft.com.evil.example/v1.0/x",
            "https://evil.example/v1.0/x",
            "https://user@graph.microsoft.com/v1.0/x",
            "https://user:pw@graph.microsoft.com/v1.0/x",
            "https://graph.microsoft.com:8443/v1.0/x",
            "https://graph.microsoft.com/beta/x",
            "https://graph.microsoft.com/v1.0/../beta/x",
            "https://graph.microsoft.com/v1.0/%2e%2e/beta/x",
            "https://graph.microsoft.com/v1.0x/x",
            "https://graph.microsoft.com/v1.0/x#fragment",
            "https://127.0.0.1/v1.0/x",
            "/v1.0/x",
            "data:text/plain,x",
        ] {
            let result = GraphLink::new(refused)
                .map_err(|_| ())
                .and_then(|link| link_url(&link, &graph()).map_err(|_| ()));
            assert!(result.is_err(), "{refused}");
        }
        assert!(GraphLink::new("").is_err());
        assert!(GraphLink::new("https://graph.microsoft.com/v1.0/a b").is_err());
        assert!(GraphLink::new(&"a".repeat(MAX_LINK_LEN + 1)).is_err());
    }

    #[test]
    fn links_never_print_themselves() {
        let link = GraphLink::new("https://graph.microsoft.com/v1.0/x?token=SECRET").unwrap();
        assert!(!format!("{link:?}").contains("SECRET"));
    }

    #[test]
    fn a_delta_page_has_exactly_one_link() {
        let page = |links: &str| {
            parse_delta_page(
                format!(r#"{{"value":[]{links}}}"#).as_bytes(),
                &drive(),
                &graph(),
            )
        };
        let next =
            r#","@odata.nextLink":"https://graph.microsoft.com/v1.0/drives/x/root/delta?token=1""#;
        let delta =
            r#","@odata.deltaLink":"https://graph.microsoft.com/v1.0/drives/x/root/delta?token=2""#;
        assert!(matches!(page(next).unwrap().link, DeltaPageLink::Next(_)));
        assert!(matches!(page(delta).unwrap().link, DeltaPageLink::Final(_)));
        assert!(page("").is_err());
        assert!(page(&format!("{next}{delta}")).is_err());
        assert!(page(r#","@odata.deltaLink":"https://evil.example/v1.0/x""#).is_err());
        assert!(page(r#","@odata.deltaLink":7"#).is_err());
        assert!(
            parse_delta_page(
                br#"{"@odata.deltaLink":"https://graph.microsoft.com/v1.0/x"}"#,
                &drive(),
                &graph()
            )
            .is_err()
        );
    }

    #[test]
    fn resync_codes_are_read_from_the_whole_chain() {
        let body = |top: &str, inner: &str| {
            format!(
                r#"{{"error":{{"code":"{top}","message":"m","innerError":{{"code":"{inner}","date":"x"}}}}}}"#
            )
        };
        assert_eq!(
            resync_kind(
                410,
                body("resyncRequired", "resyncChangesApplyDifferences").as_bytes()
            ),
            Some(ResyncKind::ApplyDifferences)
        );
        assert_eq!(
            resync_kind(
                410,
                body("resyncRequired", "resyncChangesUploadDifferences").as_bytes()
            ),
            Some(ResyncKind::UploadDifferences)
        );
        assert_eq!(
            resync_kind(410, br#"{"error":{"code":"resyncApplyDifferences","innererror":{"code":"resyncUploadDifferences"}}}"#),
            Some(ResyncKind::UploadDifferences)
        );
        assert_eq!(
            resync_kind(410, body("resyncRequired", "other").as_bytes()),
            Some(ResyncKind::Unspecified)
        );
        assert_eq!(resync_kind(410, b"not json"), Some(ResyncKind::Unspecified));
        assert_eq!(resync_kind(410, b""), Some(ResyncKind::Unspecified));
        assert_eq!(
            resync_kind(400, body("invalidRequest", "resyncRequired").as_bytes()),
            Some(ResyncKind::Unspecified)
        );
        assert_eq!(
            resync_kind(400, body("invalidRequest", "badArgument").as_bytes()),
            None
        );
        assert_eq!(resync_kind(404, b"{}"), None);
        // A chain deeper than the limit is read up to it, never followed for ever.
        let mut deep = String::from(r#"{"code":"resyncChangesApplyDifferences"}"#);
        for _ in 0..60 {
            deep = format!(r#"{{"code":"x","innerError":{deep}}}"#);
        }
        let deep = format!(r#"{{"error":{deep}}}"#);
        assert_eq!(resync_kind(400, deep.as_bytes()), None);
    }

    /// One generated item: its index, its parent's index (lower, so the tree is a tree), its
    /// name, and what it is.
    #[derive(Clone, Debug)]
    enum Generated {
        Folder {
            parent: usize,
            name: String,
        },
        File {
            parent: usize,
            name: String,
            size: u64,
            hash: [u8; 20],
        },
        Deleted {
            parent: Option<usize>,
            name: Option<String>,
        },
    }

    fn generated_items() -> impl Strategy<Value = Vec<Generated>> {
        let name = "[^/\\x00]{1,40}";
        proptest::collection::vec(
            prop_oneof![
                (any::<prop::sample::Index>(), name).prop_map(|(parent, name)| (
                    0,
                    parent,
                    Some(name),
                    0,
                    [0; 20]
                )),
                (
                    any::<prop::sample::Index>(),
                    name,
                    any::<u64>(),
                    any::<[u8; 20]>()
                )
                    .prop_map(|(parent, name, size, hash)| (
                        1,
                        parent,
                        Some(name),
                        size,
                        hash
                    )),
                (any::<prop::sample::Index>(), proptest::option::of(name))
                    .prop_map(|(parent, name)| (2, parent, name, 0, [0; 20])),
            ],
            0..120,
        )
        .prop_map(|raw| {
            raw.into_iter()
                .enumerate()
                .map(|(index, (which, parent, name, size, hash))| {
                    // Index 0 is the root; item `index + 1` has a parent among 0..=index.
                    let parent = parent.index(index + 1);
                    match (which, name) {
                        (0, Some(name)) => Generated::Folder { parent, name },
                        (1, Some(name)) => Generated::File {
                            parent,
                            name,
                            size: size >> 1,
                            hash,
                        },
                        (_, name) => Generated::Deleted {
                            parent: Some(parent),
                            name,
                        },
                    }
                })
                .collect()
        })
    }

    fn item_id(index: usize) -> String {
        format!("A1B2C3D4E5F6A7B!{}", index + 100)
    }

    fn render(index: usize, item: &Generated) -> serde_json::Value {
        let parent = |parent: usize| serde_json::json!({"driveId": "A1B2C3D4E5F6A7B", "driveType": "personal", "id": item_id(parent)});
        match item {
            Generated::Folder { parent: p, name } => serde_json::json!({
                "id": item_id(index + 1), "name": name, "folder": {"childCount": 0},
                "parentReference": parent(*p), "eTag": "e", "unknown": [1, {"x": null}]
            }),
            Generated::File {
                parent: p,
                name,
                size,
                hash,
            } => serde_json::json!({
                "id": item_id(index + 1), "name": name, "size": size,
                "file": {"hashes": {"quickXorHash": crate::QuickXorHash::from_bytes(*hash).to_string()}},
                "parentReference": parent(*p),
                "fileSystemInfo": {"lastModifiedDateTime": "2026-12-15T10:20:30.456Z"}
            }),
            Generated::Deleted { parent: p, name } => {
                let mut value = serde_json::json!({"id": item_id(index + 1), "deleted": {}});
                if let Some(p) = p {
                    value["parentReference"] = parent(*p);
                }
                if let Some(name) = name {
                    value["name"] = name.clone().into();
                }
                value
            }
        }
    }

    fn matches_generated(index: usize, item: &ItemChange, generated: &Generated) -> bool {
        let parent_is = |parent: &Option<crate::ParentReference>, wanted: usize| {
            parent
                .as_ref()
                .is_some_and(|parent| parent.id.as_str() == item_id(wanted))
        };
        match (item, generated) {
            (ItemChange::Present(item), Generated::Folder { parent, name }) => {
                item.id.as_str() == item_id(index + 1)
                    && item.name.as_str() == name
                    && parent_is(&item.parent, *parent)
                    && item.kind
                        == crate::ItemKind::Folder {
                            child_count: Some(0),
                        }
            }
            (
                ItemChange::Present(item),
                Generated::File {
                    parent,
                    name,
                    size,
                    hash,
                },
            ) => {
                item.id.as_str() == item_id(index + 1)
                    && item.name.as_str() == name
                    && parent_is(&item.parent, *parent)
                    && item.size == Some(*size)
                    && item.modified.map(crate::Timestamp::unix_millis) == Some(1_797_330_030_456)
                    && matches!(&item.kind, crate::ItemKind::File { hash: crate::FileHash::Known(known), .. } if known.as_bytes() == hash)
            }
            (ItemChange::Deleted(item), Generated::Deleted { parent, name }) => {
                item.id.as_str() == item_id(index + 1)
                    && item.name.as_ref().map(crate::ItemName::as_str) == name.as_deref()
                    && parent.is_none_or(|parent| parent_is(&item.parent, parent))
            }
            _ => false,
        }
    }

    proptest! {
        /// Any tree cut into pages anywhere reads back, page after page, as the same items in
        /// the same order, every page but the last pointing at the next and the last ending
        /// the sequence.
        #[test]
        fn pages_assemble_into_the_whole_sequence(
            items in generated_items(),
            cuts in proptest::collection::vec(any::<prop::sample::Index>(), 0..8),
        ) {
            let endpoints = graph();
            let mut rendered = vec![serde_json::json!({"id": item_id(0), "name": "root", "root": {}, "folder": {}})];
            rendered.extend(items.iter().enumerate().map(|(index, item)| render(index, item)));
            let mut bounds: Vec<usize> = cuts.iter().map(|cut| cut.index(rendered.len() + 1)).collect();
            bounds.push(0);
            bounds.push(rendered.len());
            bounds.sort_unstable();
            bounds.dedup();
            if bounds.len() == 1 {
                bounds.push(rendered.len()); // one empty page
            }
            let pages = bounds.len() - 1;
            let mut read = Vec::new();
            for page in 0..pages {
                let link = format!("https://graph.microsoft.com/v1.0/drives/A1B2C3D4E5F6A7B/root/delta?token=t{page}");
                let key = if page + 1 == pages { "@odata.deltaLink" } else { "@odata.nextLink" };
                let body = serde_json::json!({
                    "value": rendered[bounds[page]..bounds[page + 1]].to_vec(),
                    key: link,
                });
                let parsed = parse_delta_page(body.to_string().as_bytes(), &drive(), &endpoints).unwrap();
                match (&parsed.link, page + 1 == pages) {
                    (DeltaPageLink::Next(next), false) | (DeltaPageLink::Final(next), true) => {
                        prop_assert_eq!(next.as_str(), link.as_str());
                    }
                    (other, last) => prop_assert!(false, "{:?} on page {} (last {})", other, page, last),
                }
                read.extend(parsed.items);
            }
            prop_assert_eq!(read.len(), items.len() + 1);
            let ItemChange::Present(root) = &read[0] else {
                return Err(TestCaseError::fail("the root came back deleted"));
            };
            prop_assert_eq!(&root.kind, &crate::ItemKind::Root);
            for (index, (item, generated)) in read[1..].iter().zip(&items).enumerate() {
                prop_assert!(matches_generated(index, item, generated), "{:?} != {:?}", item, generated);
            }
        }

        #[test]
        fn every_built_address_is_on_graph(drive in "[!-~]{1,40}", item in "[!-~]{1,40}") {
            prop_assume!(drive != "." && drive != ".." && item != "." && item != "..");
            let drive = DriveId::new(&drive).unwrap();
            let url = drive_url(&graph(), &drive, &["items", &item, "children"]).unwrap();
            prop_assert_eq!(url.host_str(), Some("graph.microsoft.com"));
            prop_assert_eq!(url.scheme(), "https");
            let segments: Vec<&str> = url.path_segments().unwrap().collect();
            prop_assert_eq!(segments.len(), 6, "{}", url);
            prop_assert_eq!(segments[0], "v1.0");
            prop_assert_eq!(segments[1], "drives");
            prop_assert_eq!(segments[3], "items");
            prop_assert_eq!(segments[5], "children");
            prop_assert_eq!(url.query(), Some(&*format!("$select={SELECT}&$top=200")));
        }

        #[test]
        fn resync_parsing_never_panics(status in any::<u16>(), body in proptest::collection::vec(any::<u8>(), 0..512)) {
            let _ = resync_kind(status, &body);
        }
    }
}
