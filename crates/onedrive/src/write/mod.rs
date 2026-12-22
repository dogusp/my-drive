//! Writing to the drive: folders, renames and moves, times, the recycle bin (ARCHITECTURE §5,
//! "Writing to the drive"). Uploads are in [`upload`](crate::upload).
//!
//! **No write is blind.** What creates something fails when the name is taken; what changes an
//! item names the version it knows (`If-Match`) and fails when the item is another one by now.
//! Nothing here can remove an item but to the recycle bin.
//!
//! **Asking again is always safe.** An answer can be lost after the work was done, and a crash
//! can lose what an answer said. Nothing is marked on the server and nothing but the request's own
//! parameters has to be kept: run the same call again with the same ones. Because every write has
//! a condition, one that was done already is refused the second time, and this module then looks
//! at the drive and answers [`Written::AlreadyThere`]. Within one call a lost answer is looked up
//! the same way at once.

#[cfg(feature = "test-endpoints")]
pub mod probing;
pub(crate) mod request;

use reqwest::Method;
use reqwest::header::HeaderValue;
use serde_json::json;

use crate::error::{Error, ProviderDetails};
use crate::graph::{Answer, Graph, bearer};
use crate::http;
use crate::item::ItemAnswer;
use crate::items::{
    DriveId, DriveItem, FileHash, InvalidValue, ItemChange, ItemId, ItemKind, ItemName, RawItem,
    convert,
};
use crate::listing::{ChildrenFrom, SELECT, drive_address};
use crate::names::{NameFor, NameProblem, check_name};
use crate::quickxor::QuickXorHash;
use crate::timestamp::Timestamp;
use request::{Answered, FAIL_WHEN_TAKEN, Fault, Payload, Reply, child_address, classify};

/// The longest `eTag` or `cTag` sent, in bytes.
const MAX_TAG_LEN: usize = 1024;

/// The most pages of one folder read to find a name in it (two million items).
const MAX_LISTING_PAGES: usize = 10_000;

/// Where an item is to be: a folder, by id, and a name in it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Destination {
    /// The folder. The root's own id for the root: Graph takes no other name for it in a move.
    pub parent: ItemId,
    /// The name.
    pub name: ItemName,
}

/// An `eTag` or `cTag`, checked so it can be sent as `If-Match`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct VersionTag(String);

impl VersionTag {
    fn new(tag: &str) -> Option<Self> {
        // A weak tag (`W/"…"`) never matches in `If-Match` (RFC 9110 §13.1.1), and says itself that
        // two versions may share it: as good as none.
        let plain = tag.trim_matches('"');
        let valid = tag.len() <= MAX_TAG_LEN
            && !plain.is_empty()
            && !tag.starts_with("W/")
            && plain
                .bytes()
                .all(|byte| byte.is_ascii_graphic() && byte != b'"');
        valid.then(|| Self(tag.to_owned()))
    }

    /// The tag as `If-Match` holds it: "`ETags` must be quoted strings" (the `OneDrive` error
    /// codes page), and some of Graph's come without the quotes. Quoted, `*` ("any version")
    /// loses its meaning too.
    pub(crate) fn header(&self) -> Result<HeaderValue, Error> {
        let quoted = self.0.ends_with('"') && self.0.starts_with('"');
        let text = if quoted {
            self.0.clone()
        } else {
            format!("\"{}\"", self.0)
        };
        HeaderValue::from_str(&text).map_err(|_| Error::InvalidResponse {
            reason: "a version tag holds characters a header cannot",
        })
    }
}

/// A file's content, known by its size and hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileContent {
    /// Its length in bytes.
    pub size: u64,
    /// Its `quickXorHash`.
    pub hash: QuickXorHash,
}

/// Whether an item's content is a given one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Match {
    Same,
    Different,
    /// Graph gave no hash, or no size, to tell by.
    Unknown,
}

impl FileContent {
    pub(crate) fn compare(&self, item: &DriveItem) -> Match {
        let ItemKind::File { hash, .. } = item.kind else {
            return Match::Different;
        };
        match (item.size, hash) {
            (Some(size), _) if size != self.size => Match::Different,
            // There is only one empty file.
            (Some(0), _) => Match::Same,
            (_, FileHash::Known(hash)) if hash == self.hash => Match::Same,
            (_, FileHash::Known(_)) => Match::Different,
            _ => Match::Unknown,
        }
    }
}

/// The version of an item the caller knows and has compared its change with: a write that would
/// touch any other is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownVersion {
    etag: Option<VersionTag>,
    ctag: Option<VersionTag>,
    content: Option<FileContent>,
}

impl KnownVersion {
    /// From the item's tags, as Graph gave them, and its content when that is known.
    ///
    /// `content` is what the item held at that version (the base's size and hash). Graph
    /// sometimes gives an item a new `eTag` without anything having happened to it; with
    /// `content` such a change does not stop an upload.
    ///
    /// # Errors
    ///
    /// [`InvalidValue`] when neither tag can be used: without one no write could tell that the
    /// item changed.
    pub fn new(
        etag: Option<&str>,
        ctag: Option<&str>,
        content: Option<FileContent>,
    ) -> Result<Self, InvalidValue> {
        let etag = etag.and_then(VersionTag::new);
        let ctag = ctag.and_then(VersionTag::new);
        if etag.is_none() && ctag.is_none() {
            return Err(InvalidValue::new(
                "a known version",
                "needs an eTag or a cTag",
            ));
        }
        Ok(Self {
            etag,
            ctag,
            content,
        })
    }

    /// The version `item` is.
    ///
    /// # Errors
    ///
    /// As [`new`](Self::new).
    pub fn of(item: &DriveItem) -> Result<Self, InvalidValue> {
        let content = match (item.size, &item.kind) {
            (Some(size), ItemKind::File { hash, .. }) => {
                hash.known().map(|hash| FileContent { size, hash })
            }
            _ => None,
        };
        Self::new(item.etag.as_deref(), item.ctag.as_deref(), content)
    }

    /// The tag that changes with the content alone, when it is known: what an upload must not
    /// overwrite. A rename elsewhere does not stop one.
    pub(crate) fn content_tag(&self) -> Option<&VersionTag> {
        self.ctag.as_ref().or(self.etag.as_ref())
    }

    /// The tag that changes with anything.
    pub(crate) fn item_tag(&self) -> Option<&VersionTag> {
        self.etag.as_ref().or(self.ctag.as_ref())
    }

    /// Whether `item` is, by one of its tags, at this version.
    pub(crate) fn has_a_tag_of(&self, item: &DriveItem) -> bool {
        let same = |known: &Option<VersionTag>, now: &Option<String>| {
            known.is_some() && *known == now.as_deref().and_then(VersionTag::new)
        };
        same(&self.ctag, &item.ctag) || same(&self.etag, &item.etag)
    }

    /// Whether `item` still holds the content of this version.
    #[must_use]
    pub fn holds_content_of(&self, item: &DriveItem) -> bool {
        let tag = |tag: &Option<String>| tag.as_deref().and_then(VersionTag::new);
        let same = match (&self.ctag, tag(&item.ctag)) {
            (Some(known), Some(now)) => *known == now,
            _ => self.etag.is_some() && self.etag == tag(&item.etag),
        };
        same || self
            .content
            .is_some_and(|content| content.compare(item) == Match::Same)
    }
}

/// Whether `item`'s content is known to be that of `known`; a folder has none.
fn vouched(known: &KnownVersion, item: &DriveItem) -> bool {
    !matches!(item.kind, ItemKind::File { .. }) || known.holds_content_of(item)
}

/// Why a write was not done. Nothing was changed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WriteRefusal {
    /// The item is not the version the caller knew. Read the change, decide again.
    Changed {
        /// The item now, when it could be read.
        current: Option<Box<DriveItem>>,
    },
    /// Another item has the name (in the same or another letter case).
    NameTaken {
        /// That item, when it was found. It may be the item itself: `OneDrive` may refuse to
        /// change only the letter case of a name.
        existing: Option<Box<DriveItem>>,
    },
    /// `OneDrive` cannot hold the name: by our own rules, with the reason, or by the server's.
    NameNotAllowed(Option<NameProblem>),
    /// The whole path is too long, or too deep.
    PathTooLong,
    /// The file is larger than `OneDrive` takes.
    TooLarge,
    /// A folder or the drive holds as many items as it can.
    TooManyItems,
    /// The drive is full. An upload keeps its session
    /// ([`UploadEnd::Later`](crate::UploadEnd::Later)).
    QuotaFull,
    /// The account may not do this here (a read-only folder, a policy of the organisation).
    NoPermission(Box<ProviderDetails>),
    /// The item is locked (open in Office, checked out) or read-only for now: try again later. An
    /// upload keeps its session ([`UploadEnd::Later`](crate::UploadEnd::Later)).
    Locked,
    /// The item to change is not in the drive any more (proven as [`Graph::item`] proves it).
    Gone,
    /// The folder it was to go into is not there. **Not a proof that anything may be deleted**:
    /// look at the drive's changes. For the drive's root it means that the root has another id by
    /// now (reported to happen) or that this is another drive, never that the tree is gone; this
    /// crate cannot tell, since it is not told which folder is the root.
    ParentGone,
    /// The server says the content is malware.
    Malware,
    /// The local file is not the one the upload was started for any more. Nothing of the mix
    /// became a file; start again with the new content.
    LocalChanged,
    /// No upload session can carry this: the file is empty, or the session's address does not
    /// open without a token (`SharePoint` from April 2027) or is not Microsoft's. Use
    /// [`Graph::upload_small`] when the content is at most
    /// [`SMALL_UPLOAD_MAX`](crate::SMALL_UPLOAD_MAX). A larger file starts again with a new
    /// session, later; when that one does not open either, the file cannot be uploaded for now
    /// and is reported.
    NoSession,
    /// Anything else the server refused.
    Rejected(Box<ProviderDetails>),
}

/// What came of a write.
///
/// An `Err` instead of this means that nothing is known to have been done (offline, throttled,
/// the sign-in): the same call again, now or after a restart, is safe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Written {
    /// Done, and the answer was checked: the id, the folder, the name, and for a file the size
    /// and hash. A hash Graph does not give even when asked again is [`FileHash::Missing`] in the
    /// item; then the size was compared, never nothing.
    Done(Box<DriveItem>),
    /// The drive holds exactly what was asked for, and this answer did not come from the server's
    /// confirmation: an earlier attempt did it, or somebody else did the same.
    AlreadyThere(Box<DriveItem>),
    /// The upload is done, and the service made another content of it: `SharePoint` writes into
    /// Office files. **Record it as synced**: this item as the remote side of the base, the file
    /// that was sent (its size and hash) as the local side, and transfer nothing until one side
    /// changes from what is recorded for it. Taken for a failure or a conflict it would come back
    /// with every upload, for ever.
    ///
    /// Said only of the version this upload made: from the server's own answer to it, or from the
    /// item read again while it has the same tags as in that answer. Any other content is
    /// somebody's later change ([`WriteRefusal::Changed`], [`WriteRefusal::NameTaken`]).
    Altered(Box<DriveItem>),
    /// The server said "done" for an item with another name, folder or id than was asked for
    /// (reported for names like `v1.0.0`). What was asked for is not there; the wrong item is
    /// left alone.
    Misplaced {
        /// The item it made.
        id: ItemId,
        /// Its name, when it has one.
        name: Option<ItemName>,
        /// Its folder, when known.
        parent: Option<ItemId>,
    },
    /// Not done.
    Refused(WriteRefusal),
}

/// What came of [`Graph::relocate`] and [`Graph::set_modified`]: writes that leave the content
/// alone, and whose answer nevertheless describes an item with a content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Relocated {
    /// Done, and the item holds the content of the version that was known.
    Done(Box<DriveItem>),
    /// The drive showed it already (as [`Written::AlreadyThere`]), with the known content.
    AlreadyThere(Box<DriveItem>),
    /// The item is where, or as, it was asked for, but **its content is not known to be the known
    /// version's**: somebody may have changed it. Record the name and the folder only; keep the
    /// base's content, and take the item's as a change made in the drive.
    OtherContent(Box<DriveItem>),
    /// As [`Written::Misplaced`].
    Misplaced {
        /// The item the server described.
        id: ItemId,
        /// Its name, when it has one.
        name: Option<ItemName>,
        /// Its folder, when known.
        parent: Option<ItemId>,
    },
    /// Not done.
    Refused(WriteRefusal),
}

impl Relocated {
    fn new(known: &KnownVersion, written: Written) -> Self {
        match written {
            Written::Done(item) if vouched(known, &item) => Self::Done(item),
            Written::AlreadyThere(item) if vouched(known, &item) => Self::AlreadyThere(item),
            Written::Done(item) | Written::AlreadyThere(item) | Written::Altered(item) => {
                Self::OtherContent(item)
            }
            Written::Misplaced { id, name, parent } => Self::Misplaced { id, name, parent },
            Written::Refused(refusal) => Self::Refused(refusal),
        }
    }
}

/// What came of [`Graph::recycle`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recycled {
    /// The item is in the recycle bin.
    Done,
    /// The item is not in the drive any more: an earlier attempt, or somebody else.
    AlreadyGone,
    /// Not done.
    Refused(WriteRefusal),
}

/// What [`Graph::relocate`] changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Relocation {
    /// Another name in the same folder.
    Rename(ItemName),
    /// The same name in another folder.
    Move(ItemId),
    /// Both, in one step.
    MoveAndRename(Destination),
}

impl Relocation {
    fn name(&self) -> Option<&ItemName> {
        match self {
            Self::Rename(name) => Some(name),
            Self::Move(_) => None,
            Self::MoveAndRename(to) => Some(&to.name),
        }
    }

    fn parent(&self) -> Option<&ItemId> {
        match self {
            Self::Rename(_) => None,
            Self::Move(parent) => Some(parent),
            Self::MoveAndRename(to) => Some(&to.parent),
        }
    }

    fn is_done(&self, item: &DriveItem) -> bool {
        self.name().is_none_or(|name| *name == item.name)
            && self.parent().is_none_or(|parent| is_in(item, parent))
    }
}

/// Ids are compared without letter case: personal ones are reported in either.
pub(crate) fn same_id(a: &ItemId, b: &ItemId) -> bool {
    a.as_str().eq_ignore_ascii_case(b.as_str())
}

fn is_in(item: &DriveItem, parent: &ItemId) -> bool {
    item.parent
        .as_ref()
        .is_some_and(|given| same_id(&given.id, parent))
}

pub(crate) fn is_at(item: &DriveItem, to: &Destination) -> bool {
    item.name == to.name && is_in(item, &to.parent)
}

pub(crate) fn misplaced(item: DriveItem) -> Written {
    tracing::warn!(
        item = item.id.as_str(),
        "the server wrote another item than it was asked to; it is left where it is"
    );
    Written::Misplaced {
        id: item.id,
        name: Some(item.name),
        parent: item.parent.map(|parent| parent.id),
    }
}

/// The error of an answer that said "done" for something that cannot be found.
pub(crate) const UNCONFIRMED: Error = Error::InvalidResponse {
    reason: "a write was confirmed, but the drive does not show it",
};

pub(crate) const THROTTLED: Error = Error::Throttled { retry_after: None };

impl Graph {
    /// Creates a folder (`POST …/items/{parent-id}/children`, the name in the body).
    ///
    /// A folder that already has the name is [`Written::AlreadyThere`]: it is what was asked for,
    /// and it may hold items. Anything else with the name is [`WriteRefusal::NameTaken`].
    ///
    /// # Errors
    ///
    /// Nothing is known to have been done; the same call again is safe ([`Written`]).
    pub async fn create_folder(&self, drive: &DriveId, to: &Destination) -> Result<Written, Error> {
        if let Err(problem) = check_name(to.name.as_str().as_bytes(), NameFor::Folder) {
            return Ok(Written::Refused(WriteRefusal::NameNotAllowed(Some(
                problem,
            ))));
        }
        let url = drive_address(
            self.endpoints(),
            drive,
            &["items", to.parent.as_str(), "children"],
            None,
        )?;
        let body = json!({
            "name": to.name.as_str(),
            "folder": {},
            "@microsoft.graph.conflictBehavior": "fail",
        });
        let lost = match self
            .write(Method::POST, url, None, Payload::json(&body))
            .await?
        {
            Reply::Done(answer) => match self.confirmed(drive, &answer).await {
                Some(item) if is_at(&item, to) && is_folder(&item) => {
                    return Ok(Written::Done(Box::new(item)));
                }
                Some(item) => return Ok(misplaced(item)),
                None => UNCONFIRMED,
            },
            Reply::Refused { details, error } => match classify(details, &error) {
                Fault::Taken => {
                    return Ok(self
                        .folder_there(drive, to)
                        .await?
                        .unwrap_or(Written::Refused(WriteRefusal::NameTaken { existing: None })));
                }
                Fault::NotFound(error) => {
                    return self.parent_missing(drive, &to.parent, error).await;
                }
                fault => return refused(fault),
            },
            Reply::Lost(error) => error,
        };
        // A lookup that fails says no more than the lost answer did.
        match self.folder_there(drive, to).await {
            Ok(Some(written)) => Ok(written),
            Ok(None) | Err(_) => Err(lost),
        }
    }

    /// Renames or moves an item, or both in one step (`PATCH …/items/{item-id}` with
    /// `If-Match`). Its content, its id and its versions stay.
    ///
    /// Who has the name is looked up first: that Graph refuses a taken name is documented for new
    /// items, not for this request (`conflictBehavior=fail` is sent all the same). Nothing waits
    /// between that look and the request; told to wait, it looks again.
    ///
    /// # Errors
    ///
    /// Nothing is known to have been done; the same call again is safe ([`Written`]).
    pub async fn relocate(
        &self,
        drive: &DriveId,
        item: &ItemId,
        known: &KnownVersion,
        to: &Relocation,
        what: NameFor,
    ) -> Result<Relocated, Error> {
        self.relocated(drive, item, known, to, what)
            .await
            .map(|written| Relocated::new(known, written))
    }

    async fn relocated(
        &self,
        drive: &DriveId,
        item: &ItemId,
        known: &KnownVersion,
        to: &Relocation,
        what: NameFor,
    ) -> Result<Written, Error> {
        let mut body = serde_json::Map::new();
        if let Some(name) = to.name() {
            if let Err(problem) = check_name(name.as_str().as_bytes(), what) {
                return Ok(Written::Refused(WriteRefusal::NameNotAllowed(Some(
                    problem,
                ))));
            }
            body.insert("name".to_owned(), json!(name.as_str()));
        }
        if let Some(parent) = to.parent() {
            body.insert(
                "parentReference".to_owned(),
                json!({ "id": parent.as_str() }),
            );
        }
        let url = drive_address(
            self.endpoints(),
            drive,
            &["items", item.as_str()],
            Some(FAIL_WHEN_TAKEN),
        )?;
        let payload = Payload::json(&body.into());
        let inner = &self.session().inner;
        let refused = |refusal| Ok(Written::Refused(refusal));
        let mut refreshed = false;
        let mut attempt = 0;
        let reply = loop {
            attempt += 1;
            // Everything that can wait comes before the looks; after a wait it looks again.
            http::wait_out(&inner.throttle, &self.endpoints().timing).await?;
            let (token, generation) = self.session().current().await?;
            let authorization = bearer(&token)?;
            let permit = inner.moves.acquire().await.ok();
            let now = match self.item(drive, item).await? {
                ItemAnswer::Present(now) if to.is_done(&now) => {
                    return Ok(Written::AlreadyThere(now));
                }
                ItemAnswer::Present(now) => now,
                ItemAnswer::Gone(_) => return refused(WriteRefusal::Gone),
                ItemAnswer::Unusable(_) => return refused(WriteRefusal::Changed { current: None }),
            };
            if let Some(existing) = self.in_the_way(drive, item, to, &now).await? {
                return refused(WriteRefusal::NameTaken {
                    existing: Some(existing),
                });
            }
            let tag = known.item_tag();
            let sent = self
                .write_once(&Method::PATCH, &url, &authorization, tag, &payload, attempt)
                .await;
            drop(permit);
            match sent {
                Err(Error::Throttled { .. }) if attempt < http::MAX_ATTEMPTS => {}
                Err(error) => return Err(error),
                Ok(Answered::Reply(reply)) => break reply,
                Ok(Answered::Unauthorised(error, status)) if refreshed => {
                    return Err(Error::SignInAgain {
                        details: Some(Box::new(error.details(status))),
                    });
                }
                Ok(Answered::Unauthorised(..)) => {
                    self.session().refresh_after_rejection(generation).await?;
                    refreshed = true;
                }
            }
        };
        let is_done = |now: &DriveItem| to.is_done(now);
        let taken = match self.patched(drive, item, reply, is_done, is_done).await? {
            Patched::Written(written) => return Ok(written),
            Patched::Taken => self.item(drive, item).await?,
            Patched::NotFound(error) => {
                return match to.parent() {
                    Some(parent) => self.parent_missing(drive, parent, error).await,
                    None => Err(error),
                };
            }
        };
        // Refused because of the name: by whom, in the folder it was to be in.
        let now = match taken {
            ItemAnswer::Present(now) if to.is_done(&now) => return Ok(Written::AlreadyThere(now)),
            ItemAnswer::Present(now) => now,
            ItemAnswer::Gone(_) => return Ok(Written::Refused(WriteRefusal::Gone)),
            ItemAnswer::Unusable(_) => {
                return Ok(Written::Refused(WriteRefusal::NameTaken { existing: None }));
            }
        };
        let existing = self.in_the_way(drive, item, to, &now).await?;
        Ok(Written::Refused(WriteRefusal::NameTaken { existing }))
    }

    /// Who has the name `item` (now `now`) is to get, unless it is `item` itself.
    async fn in_the_way(
        &self,
        drive: &DriveId,
        item: &ItemId,
        to: &Relocation,
        now: &DriveItem,
    ) -> Result<Option<Box<DriveItem>>, Error> {
        let name = to.name().unwrap_or(&now.name);
        let Some(parent) = to.parent().or(now.parent.as_ref().map(|parent| &parent.id)) else {
            return Err(Error::InvalidResponse {
                reason: "the drive's root cannot be renamed or moved",
            });
        };
        let existing = self.child(drive, parent, name).await?;
        Ok(existing
            .filter(|existing| !same_id(&existing.id, item))
            .map(Box::new))
    }

    /// Gives a file the time it was last modified on this computer
    /// (`fileSystemInfo.lastModifiedDateTime`), and nothing else. For a file whose time alone
    /// changed: an upload session carries the time with the content. The item in the answer says
    /// which time the service kept.
    ///
    /// # Errors
    ///
    /// Nothing is known to have been done; the same call again is safe ([`Written`]).
    pub async fn set_modified(
        &self,
        drive: &DriveId,
        item: &ItemId,
        known: &KnownVersion,
        modified: Timestamp,
    ) -> Result<Relocated, Error> {
        let url = drive_address(self.endpoints(), drive, &["items", item.as_str()], None)?;
        let body = json!({ "fileSystemInfo": file_times(modified) });
        let reply = self
            .write(Method::PATCH, url, known.item_tag(), Payload::json(&body))
            .await?;
        let is_done = |now: &DriveItem| has_time(now, modified);
        match self.patched(drive, item, reply, |_| true, is_done).await? {
            Patched::Written(written) => Ok(Relocated::new(known, written)),
            // The request names nothing.
            Patched::Taken => Ok(Relocated::Refused(WriteRefusal::NameTaken {
                existing: None,
            })),
            Patched::NotFound(error) => Err(error),
        }
    }

    /// Moves an item to the drive's recycle bin (`DELETE …/items/{item-id}` with `If-Match`),
    /// where the user can restore it. This crate has no call that deletes for good.
    ///
    /// A folder goes with everything in it, what somebody added a moment ago included: a folder's
    /// `eTag` does not say that its content changed. All of it can be restored from the bin.
    ///
    /// # Errors
    ///
    /// Nothing is known to have been done; the same call again is safe ([`Written`]).
    pub async fn recycle(
        &self,
        drive: &DriveId,
        item: &ItemId,
        known: &KnownVersion,
    ) -> Result<Recycled, Error> {
        let url = drive_address(self.endpoints(), drive, &["items", item.as_str()], None)?;
        let lost = match self
            .write(Method::DELETE, url, known.item_tag(), Payload::Nothing)
            .await?
        {
            Reply::Done(_) => return Ok(Recycled::Done),
            Reply::Lost(error) => error,
            Reply::Refused { details, error } => match classify(details, &error) {
                Fault::NotFound(error) => error,
                Fault::Changed => {
                    return Ok(match self.item(drive, item).await? {
                        ItemAnswer::Gone(_) => Recycled::AlreadyGone,
                        ItemAnswer::Present(now) => {
                            Recycled::Refused(WriteRefusal::Changed { current: Some(now) })
                        }
                        ItemAnswer::Unusable(_) => {
                            Recycled::Refused(WriteRefusal::Changed { current: None })
                        }
                    });
                }
                Fault::Taken => return Err(UNCONFIRMED),
                Fault::Throttled => return Err(THROTTLED),
                Fault::Refused(refusal) => return Ok(Recycled::Refused(refusal)),
            },
        };
        match self.item(drive, item).await {
            Ok(ItemAnswer::Gone(_)) => Ok(Recycled::AlreadyGone),
            _ => Err(lost),
        }
    }

    /// What a `PATCH` of `item` came to, but for a name that is taken. `accept` checks the item
    /// a confirmation describes, `is_done` whether the drive shows the work of a lost one.
    async fn patched(
        &self,
        drive: &DriveId,
        item: &ItemId,
        reply: Reply,
        accept: impl Fn(&DriveItem) -> bool,
        is_done: impl Fn(&DriveItem) -> bool,
    ) -> Result<Patched, Error> {
        let written = |written| Ok(Patched::Written(written));
        let lost = match reply {
            Reply::Done(answer) => match self.confirmed(drive, &answer).await {
                Some(now) if same_id(&now.id, item) && accept(&now) => {
                    return written(Written::Done(Box::new(now)));
                }
                Some(now) => return written(misplaced(now)),
                None => UNCONFIRMED,
            },
            Reply::Refused { details, error } => match classify(details, &error) {
                Fault::Taken => return Ok(Patched::Taken),
                Fault::Changed => {
                    return written(match self.item(drive, item).await? {
                        ItemAnswer::Present(now) if is_done(&now) => Written::AlreadyThere(now),
                        ItemAnswer::Present(now) => {
                            Written::Refused(WriteRefusal::Changed { current: Some(now) })
                        }
                        ItemAnswer::Unusable(_) => {
                            Written::Refused(WriteRefusal::Changed { current: None })
                        }
                        ItemAnswer::Gone(_) => Written::Refused(WriteRefusal::Gone),
                    });
                }
                Fault::NotFound(error) => {
                    return match self.item(drive, item).await? {
                        ItemAnswer::Gone(_) => written(Written::Refused(WriteRefusal::Gone)),
                        _ => Ok(Patched::NotFound(error)),
                    };
                }
                fault => return refused(fault).map(Patched::Written),
            },
            Reply::Lost(error) => error,
        };
        match self.item(drive, item).await {
            Ok(ItemAnswer::Present(now)) if is_done(&now) => written(Written::AlreadyThere(now)),
            Ok(ItemAnswer::Gone(_)) => written(Written::Refused(WriteRefusal::Gone)),
            _ => Err(lost),
        }
    }

    /// `404` for something in `parent`: [`WriteRefusal::ParentGone`] when that is proven, `error`
    /// otherwise.
    pub(crate) async fn parent_missing(
        &self,
        drive: &DriveId,
        parent: &ItemId,
        error: Error,
    ) -> Result<Written, Error> {
        match self.item(drive, parent).await? {
            ItemAnswer::Gone(_) => Ok(Written::Refused(WriteRefusal::ParentGone)),
            _ => Err(error),
        }
    }

    /// The folder `to` names, or who has its name; `None` when nobody has.
    async fn folder_there(
        &self,
        drive: &DriveId,
        to: &Destination,
    ) -> Result<Option<Written>, Error> {
        let existing = self.child(drive, &to.parent, &to.name).await?;
        Ok(existing.map(|item| {
            if is_at(&item, to) && is_folder(&item) {
                Written::AlreadyThere(Box::new(item))
            } else {
                Written::Refused(WriteRefusal::NameTaken {
                    existing: Some(Box::new(item)),
                })
            }
        }))
    }

    /// The item a write's answer describes. Asked for again by its id when the answer leaves out
    /// what has to be checked (Graph's examples show answers without a parent or a hash); `None`
    /// when it describes none.
    pub(crate) async fn confirmed(&self, drive: &DriveId, answer: &[u8]) -> Option<DriveItem> {
        let described = read_item(answer, drive)?;
        let complete = |item: &DriveItem| {
            !matches!(
                item.kind,
                ItemKind::File {
                    hash: FileHash::Missing,
                    ..
                } | ItemKind::Unknown
            )
        };
        let (id, partial) = match described {
            ItemChange::Present(item) if complete(&item) => return Some(item),
            ItemChange::Present(item) => (item.id.clone(), Some(item)),
            ItemChange::Unusable(item) => (item.id, None),
            ItemChange::Deleted(_) => return None,
        };
        match self.item(drive, &id).await {
            Ok(ItemAnswer::Present(item)) => Some(*item),
            Ok(ItemAnswer::Gone(_)) => None,
            _ => partial,
        }
    }

    /// The item of `parent` that has `name`, or that `OneDrive` takes for the same name (another
    /// letter case); an exact match first.
    ///
    /// Asked for by its path, and the answer checked. Where that cannot be trusted (names like
    /// `v1.0.0`, which the service is reported to resolve to another item), the folder is listed.
    pub(crate) async fn child(
        &self,
        drive: &DriveId,
        parent: &ItemId,
        name: &ItemName,
    ) -> Result<Option<DriveItem>, Error> {
        if !looks_like_an_api_version(name.as_str()) {
            let query = format!("$select={SELECT}");
            let url = child_address(
                self.endpoints(),
                drive,
                parent.as_str(),
                name.as_str(),
                None,
                Some(&query),
            )?;
            match self.get_url(url, http::BODY_CAP, None).await? {
                Answer::Ok(body) => {
                    if let Some(ItemChange::Present(item)) = read_item(&body, drive)
                        && is_in(&item, parent)
                        && same_name(&item.name, name)
                    {
                        return Ok(Some(item));
                    }
                }
                Answer::Failed { details, error } => match classify(details, &error) {
                    Fault::NotFound(_) => return Ok(None),
                    Fault::Throttled => return Err(THROTTLED),
                    // Whatever it had against the path, the listing does not name it.
                    _ => {}
                },
            }
        }
        let mut found = None;
        let mut next = None;
        for _ in 0..MAX_LISTING_PAGES {
            let from = next
                .as_ref()
                .map_or(ChildrenFrom::Folder(parent), ChildrenFrom::Link);
            let page = match self.children_page(drive, from).await {
                // No folder, so nobody in it.
                Err(Error::Provider { details }) if details.http_status == Some(404) => {
                    return Ok(None);
                }
                page => page?,
            };
            for item in page.items {
                if item.name == *name {
                    return Ok(Some(item));
                }
                if found.is_none() && same_name(&item.name, name) {
                    found = Some(item);
                }
            }
            next = page.next;
            if next.is_none() {
                return Ok(found);
            }
        }
        Err(Error::InvalidResponse {
            reason: "a folder's listing never ends",
        })
    }
}

/// What [`Graph::patched`] found.
enum Patched {
    Written(Written),
    Taken,
    /// Something is not there, and it is not the item itself.
    NotFound(Error),
}

/// One item of `drive` from an answer's body; `None` when it is none.
pub(crate) fn read_item(body: &[u8], drive: &DriveId) -> Option<ItemChange> {
    let raw: RawItem = serde_json::from_slice(body).ok()?;
    convert(raw, drive).ok()
}

/// `fileSystemInfo` with the modification time. The creation time is left to the service: what
/// Linux calls the birth time is when this inode was made, which every download and every save
/// by rename changes.
pub(crate) fn file_times(modified: Timestamp) -> serde_json::Value {
    json!({ "lastModifiedDateTime": modified.to_rfc3339() })
}

/// Whether `item` has the time `modified`; work drives keep whole seconds.
pub(crate) fn has_time(item: &DriveItem, modified: Timestamp) -> bool {
    item.modified
        .is_some_and(|time| time.unix_millis().abs_diff(modified.unix_millis()) < 1000)
}

/// The outcome of a fault that needs no question to the drive.
pub(crate) fn refused(fault: Fault) -> Result<Written, Error> {
    match fault {
        Fault::Refused(refusal) => Ok(Written::Refused(refusal)),
        Fault::Changed => Ok(Written::Refused(WriteRefusal::Changed { current: None })),
        Fault::Taken => Ok(Written::Refused(WriteRefusal::NameTaken { existing: None })),
        Fault::NotFound(error) => Err(error),
        Fault::Throttled => Err(THROTTLED),
    }
}

fn is_folder(item: &DriveItem) -> bool {
    matches!(item.kind, ItemKind::Folder { .. })
}

/// Whether `OneDrive`, which ignores letter case, takes two names for the same.
fn same_name(a: &ItemName, b: &ItemName) -> bool {
    a == b || a.as_str().to_lowercase() == b.as_str().to_lowercase()
}

/// `v1.0.0`, `V2`: names whose path the service is reported to take for one of its own.
fn looks_like_an_api_version(name: &str) -> bool {
    matches!(name.as_bytes(), [b'v' | b'V', digit, ..] if digit.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn if_match_is_always_a_quoted_tag() {
        let header = |tag: &str| {
            VersionTag::new(tag).map(|tag| tag.header().unwrap().to_str().unwrap().to_owned())
        };
        assert_eq!(header("\"{GUID},3\"").as_deref(), Some("\"{GUID},3\""));
        assert_eq!(header("aNjZENTND").as_deref(), Some("\"aNjZENTND\""));
        assert_eq!(header("W/\"x\""), None);
        // "Any version" would make every write a blind one.
        assert_eq!(header("*").as_deref(), Some("\"*\""));
        for bad in ["", "\"\"", "\"", "a b", "a\nb", "a\"b", "\"a\", \"b\"", "é"] {
            assert_eq!(header(bad), None, "{bad:?}");
        }
        assert_eq!(header(&"x".repeat(MAX_TAG_LEN + 1)), None);
    }

    #[test]
    fn a_version_without_a_tag_is_refused() {
        assert!(KnownVersion::new(None, None, None).is_err());
        assert!(KnownVersion::new(Some(""), Some(""), None).is_err());
        assert!(KnownVersion::new(None, Some("c"), None).is_ok());
    }

    #[test]
    fn names_of_api_versions_are_seen() {
        for name in ["v1.0.0", "V2", "v0"] {
            assert!(looks_like_an_api_version(name));
        }
        for name in ["v", "version", "a1", "1.0"] {
            assert!(!looks_like_an_api_version(name));
        }
    }
}
