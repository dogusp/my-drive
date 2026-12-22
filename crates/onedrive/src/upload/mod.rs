//! Uploading file content (ARCHITECTURE §5, "Writing to the drive").
//!
//! An upload is described once ([`Upload`]: where to, what content, which time) and carried by an
//! upload session: [`Graph::start_upload`] makes one, [`Graph::continue_upload`] sends the parts,
//! from the start or from wherever the server got to. The file appears, whole, with the last
//! request; until then the drive shows what it showed before.
//!
//! **What a caller keeps** to go on after a crash: the [`Upload`], recorded before anything is
//! sent, and the session's address with its [`UploadRecord`], stored before `continue_upload` is
//! called and at each step it reports, and deleted when the upload ends. Without them the same
//! `start_upload` again is just as safe; it only sends everything again.
//!
//! **One session, one content.** Everything sent is hashed on the way, and the request that makes
//! the file goes out only when the hash is the one the upload was started with. A stored session
//! is continued only when the beginning of the local file has the hash of what was sent, up to
//! exactly where the server stands. So a file that is saved while it uploads, or between two
//! runs, never becomes a mix of two versions.
//!
//! **The request that makes the file is sent at once after a look at the drive** (for new content
//! of an existing item), and holds its place in the queue since before that look. Nothing waits
//! or repeats in between: told to wait, it looks again.

mod session;
mod small;

use std::io;
use std::sync::Arc;

use bytes::Bytes;
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;

use crate::error::Error;
use crate::graph::Graph;
use crate::http;
use crate::item::ItemAnswer;
use crate::items::{DriveId, DriveItem, ItemChange, ItemId, ItemKind};
use crate::listing::drive_address;
use crate::names::{NameFor, check_name};
use crate::quickxor::QuickXorHasher;
use crate::timestamp::Timestamp;
use crate::write::request::{Fault, Payload, Reply, child_address, classify};
use crate::write::{
    Destination, FileContent, KnownVersion, Match, UNCONFIRMED, WriteRefusal, Written, file_times,
    is_at, misplaced, read_item, refused, same_id,
};
use session::{Ask, Part, SessionReply, parse_session};

#[cfg(feature = "fuzzing")]
pub(crate) use session::fuzz_answer;
pub use session::{UploadRecord, UploadSession, UploadUrl};
pub use small::SMALL_UPLOAD_MAX;

/// Every part of an upload session but the last is a multiple of this (Graph: 320 KiB).
const PART_UNIT: u64 = 320 * 1024;

/// The largest part sent at once: 32 units. Graph allows less than 60 MiB; this is what is held
/// in memory, and what a broken connection sends again.
const PART_MAX: u64 = 32 * PART_UNIT;

/// The largest file `OneDrive` takes (250 GB, Microsoft's restrictions page).
pub const LARGEST_FILE: u64 = 250 * 1024 * 1024 * 1024;

/// How many times in a row an upload may fail to get further before it is left for later, and how
/// often the drive is asked for a file that should be there.
const MAX_STALLS: u32 = http::MAX_ATTEMPTS;

/// Where the content of an upload comes from: read at any position, in any order.
pub trait UploadSource: Send + Sync + 'static {
    /// Fills `buffer` with the content from `offset` on.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::UnexpectedEof`] when the content ends before that.
    fn read_exact_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<()>;
}

impl UploadSource for std::fs::File {
    fn read_exact_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<()> {
        std::os::unix::fs::FileExt::read_exact_at(self, buffer, offset)
    }
}

impl UploadSource for Vec<u8> {
    fn read_exact_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<()> {
        let part = usize::try_from(offset)
            .ok()
            .and_then(|start| self.get(start..start.checked_add(buffer.len())?))
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        buffer.copy_from_slice(part);
        Ok(())
    }
}

/// Where an upload goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UploadTo {
    /// A new file. Never replaces anything: a name that is taken is [`WriteRefusal::NameTaken`].
    New(Destination),
    /// New content for a file, while it holds the content of the version we knew.
    Replace {
        /// The file.
        item: ItemId,
        /// The version the new content was made from.
        known: KnownVersion,
    },
}

/// One upload: everything needed to do it, and to recognise it after it was done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upload {
    /// Where it goes.
    pub to: UploadTo,
    /// The content, hashed before the upload starts.
    pub content: FileContent,
    /// When the file was last modified on this computer.
    pub modified: Option<Timestamp>,
}

/// What came of [`Graph::start_upload`].
#[derive(Debug)]
pub enum UploadStart {
    /// The session to continue. Store its address and its record before going on.
    Session(Box<UploadSession>),
    /// No session: the content is there already, or cannot go there.
    Ended(Written),
}

/// What came of [`Graph::continue_upload`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UploadEnd {
    /// The upload ended. Delete the address.
    Written(Written),
    /// The session is over (it expired, or was cancelled), or it holds something else than the
    /// local file, and the drive does not have the content: delete the address and start the
    /// upload again.
    StartAgain,
    /// The server refuses the file for now ([`WriteRefusal::Locked`],
    /// [`WriteRefusal::QuotaFull`]) and keeps what it has. **Keep the address** and continue the
    /// same session later.
    Later(WriteRefusal),
}

/// What came of [`Graph::cancel_upload`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cancelled {
    /// The session is over, and what it held is thrown away.
    Ended,
    /// Its address does not open, or is not one of Microsoft's: nothing was ended here. What the
    /// server has of it goes when the session expires.
    LeftToExpire,
}

/// How a round of an upload went.
enum Step {
    End(UploadEnd),
    /// Everything is there; only the commit is missing.
    AllThere,
    /// The server wants the bytes from here on.
    At(u64),
    /// It got no further, for this reason.
    Stalled(Error),
}

impl Graph {
    /// Makes an upload session (`createUploadSession`).
    ///
    /// For a new file the session fails when the name is taken, now or when it completes; for new
    /// content it is made only while the item is the known version (`If-Match`, the `cTag` when it
    /// is known). When only the item's tags changed and its content is still the known one, the
    /// current version is used: nothing is overwritten that was not known.
    ///
    /// # Errors
    ///
    /// Nothing was changed; the same call again is safe ([`Written`]).
    pub async fn start_upload(
        &self,
        drive: &DriveId,
        upload: &Upload,
    ) -> Result<UploadStart, Error> {
        let ended = |refusal| Ok(UploadStart::Ended(Written::Refused(refusal)));
        if let Some(refusal) = refused_here(upload) {
            return ended(refusal);
        }
        if upload.content.size == 0 {
            return ended(WriteRefusal::NoSession);
        }
        let mut item = serde_json::Map::new();
        if let Some(modified) = upload.modified {
            item.insert("fileSystemInfo".to_owned(), file_times(modified));
        }
        if is_personal(drive) {
            // Only personal drives know it: a full drive is then said now, not at the end.
            item.insert("fileSize".to_owned(), json!(upload.content.size));
        }
        let behaviour = "@microsoft.graph.conflictBehavior".to_owned();
        let (url, mut tag, commits) = match &upload.to {
            UploadTo::New(to) => {
                item.insert(behaviour, json!("fail"));
                item.insert("name".to_owned(), json!(to.name.as_str()));
                let (parent, name) = (to.parent.as_str(), to.name.as_str());
                let action = Some("createUploadSession");
                let url = child_address(self.endpoints(), drive, parent, name, action, None)?;
                // Graph documents that a name taken meanwhile stops the last part.
                (url, None, false)
            }
            UploadTo::Replace { item: id, known } => {
                // About the item itself, which has its own name.
                item.insert(behaviour, json!("replace"));
                let path = ["items", id.as_str(), "createUploadSession"];
                let url = drive_address(self.endpoints(), drive, &path, None)?;
                // Graph documents the empty request that ends such a session for work and school
                // drives alone (ARCHITECTURE §5 says why the other way is not used).
                (url, known.content_tag().cloned(), !is_personal(drive))
            }
        };
        let mut body = json!({ "item": item });
        if commits {
            body["deferCommit"] = json!(true);
        }
        let mut again = true;
        loop {
            let reply = self
                .write(
                    Method::POST,
                    url.clone(),
                    tag.as_ref(),
                    Payload::json(&body),
                )
                .await?;
            return match reply {
                Reply::Done(answer) => {
                    let (url, expires) = parse_session(&answer).ok_or(Error::InvalidResponse {
                        reason: "an upload session has no address that can be used",
                    })?;
                    let mut record = UploadRecord::new(drive, upload, commits);
                    record.expires = expires;
                    let session = UploadSession::new(url, record);
                    Ok(UploadStart::Session(Box::new(session)))
                }
                // A session nobody knows of shows nothing in the drive and ends by itself.
                Reply::Lost(error) => Err(error),
                Reply::Refused { details, error } => {
                    let fault = classify(details, &error);
                    if let (Fault::Changed, UploadTo::Replace { item, known }, true) =
                        (&fault, &upload.to, again)
                        && let ItemAnswer::Present(now) = self.item(drive, item).await?
                        && upload.content.compare(&now) != Match::Same
                        && known.holds_content_of(&now)
                        && let Ok(current) = KnownVersion::of(&now)
                    {
                        // The eTag, which changes with everything: exactly the item just read.
                        tag = current.item_tag().cloned();
                        again = false;
                        continue;
                    }
                    let written = self.fault_of(drive, upload, fault).await?;
                    Ok(UploadStart::Ended(written))
                }
            };
        }
    }

    /// Sends what `session` does not have yet of its file, checks what the server made of it, and
    /// says how it ended.
    ///
    /// The content is checked against the upload's hash before the request that makes the file,
    /// and for [`UploadTo::Replace`] the item is read once more right before it: Graph checks
    /// `If-Match` when the session is made and does not document that it does at the end. That
    /// request is a last part of at most 320 KiB, followed on work and school drives by an empty
    /// one (`deferCommit`), so a change elsewhere has only the time of one short request to slip
    /// in; the version it would replace stays in the file's version history.
    ///
    /// `progress` is called **before** each part goes out; store the record with the address
    /// before it returns. Dropping the future is safe at any point; the session stays and can be
    /// continued, or ended with [`cancel_upload`](Self::cancel_upload). `session` itself always
    /// knows what was sent: it can be continued as it is, or from its stored address and record.
    ///
    /// # Errors
    ///
    /// The session is still good ([`Error::Offline`], [`Error::Throttled`], …): keep its address
    /// and continue later. [`Error::Local`] when the local file cannot be read.
    /// [`Error::UploadPermission`] when the address opens only with a permission this account does
    /// not have, and the file is too large to go without a session; a smaller one is
    /// [`WriteRefusal::NoSession`].
    pub async fn continue_upload<S: UploadSource + ?Sized>(
        &self,
        session: &mut UploadSession,
        source: &Arc<S>,
        progress: &(dyn Fn(&UploadRecord) + Send + Sync),
    ) -> Result<UploadEnd, Error> {
        let mut reader = Reader::new(Arc::clone(source));
        let mut part_max = PART_MAX;
        // The furthest the server got, and how often in a row it got no further.
        let mut best = 0;
        let mut stalls = 0;
        // Only the first call may send without asking first where the server stands.
        let mut step = if std::mem::take(&mut session.fresh) {
            Step::At(0)
        } else {
            self.stands(session).await?
        };
        loop {
            step = match step {
                Step::End(end) => return Ok(end),
                Step::At(from) => {
                    if from > best {
                        best = from;
                        stalls = 0;
                    }
                    self.send_part(session, &mut reader, from, part_max, progress)
                        .await?
                }
                Step::AllThere if session.record.commits && session.record.all_sent() => {
                    self.make_file(session, None).await?
                }
                Step::AllThere => Step::End(self.session_over(session).await?),
                Step::Stalled(error) => {
                    stalls += 1;
                    if stalls >= MAX_STALLS {
                        return Err(error);
                    }
                    if matches!(&error, Error::Offline { source } if source.is_timeout()) {
                        // The connection is too slow for parts of this size.
                        part_max = smaller(part_max);
                    }
                    tracing::debug!(stalls, "asking an upload session where it stands");
                    self.back_off(stalls).await;
                    self.stands(session).await?
                }
            };
        }
    }

    /// Asks the session where it stands.
    async fn stands(&self, session: &mut UploadSession) -> Result<Step, Error> {
        let size = session.record.upload.content.size;
        Ok(match self.ask_session(Ask::State, session).await? {
            SessionReply::State(Some(state)) => {
                session.heard(Some(&state));
                let next = state.next.filter(|next| *next < size);
                next.map_or(Step::AllThere, Step::At)
            }
            SessionReply::State(None) | SessionReply::Complete(_) => {
                return Err(Error::InvalidResponse {
                    reason: "an upload session does not say what it has",
                });
            }
            SessionReply::Over | SessionReply::OtherRange => {
                Step::End(self.session_over(session).await?)
            }
            SessionReply::NotOpen(why) => Step::End(self.not_open(session, why).await?),
            SessionReply::Lost(error) => return Err(error),
            SessionReply::Refused { details, error } => {
                let fault = classify(details, &error);
                Step::End(self.session_refused(session, fault).await?)
            }
        })
    }

    /// Sends the part from `from` on.
    async fn send_part<S: UploadSource + ?Sized>(
        &self,
        session: &mut UploadSession,
        reader: &mut Reader<S>,
        from: u64,
        part_max: u64,
        progress: &(dyn Fn(&UploadRecord) + Send + Sync),
    ) -> Result<Step, Error> {
        let content = session.record.upload.content;
        if !reader.stand_at(from, &session.record).await? {
            tracing::debug!("an upload session holds what the local file does not begin with");
            self.end_quietly(session).await;
            return Ok(Step::End(UploadEnd::StartAgain));
        }
        let small_last = matches!(session.record.upload.to, UploadTo::Replace { .. });
        let length = part_length(from, content.size, small_last, part_max);
        let sent = reader.content();
        let Some(bytes) = reader.next(length).await? else {
            return Ok(Step::End(self.local_changed(session).await));
        };
        let sending = reader.content();
        let last = sending.size == content.size;
        if last && sending != content {
            return Ok(Step::End(self.local_changed(session).await));
        }
        let before = session.record.sending;
        if before.size == sending.size && before != sending {
            // Other bytes went out for this very part. They may still arrive, and the server's
            // position would not tell them from these.
            tracing::debug!("the file changed between two tries to send a part");
            self.end_quietly(session).await;
            return Ok(Step::End(UploadEnd::StartAgain));
        }
        session.record.sent = sent;
        session.record.sending = sending;
        progress(&session.record);
        let part = Part {
            bytes,
            offset: from,
            total: content.size,
        };
        if last {
            return self.make_file(session, Some(&part)).await;
        }
        let reply = self.ask_session(Ask::Part(&part), session).await?;
        self.after_part(session, from, reply).await
    }

    /// Sends the request that makes the file: the last part, or the commit after it. The drive is
    /// looked at right before, each time.
    async fn make_file(
        &self,
        session: &mut UploadSession,
        part: Option<&Part>,
    ) -> Result<Step, Error> {
        let inner = &self.session().inner;
        let timing = &self.endpoints().timing;
        let mut attempt = 0;
        let mut renewed = false;
        let reply = loop {
            attempt += 1;
            http::wait_out(&inner.throttle, timing).await?;
            // Also before the look: getting a token takes time.
            let key = match self.session_key(session).await? {
                Ok(key) => key,
                Err(reply) => break reply,
            };
            // Taken before the look: what waits in this queue has not looked yet.
            let permit = inner.uploads.acquire().await.ok();
            if let UploadTo::Replace { .. } = session.record.upload.to
                && let Some(written) = self
                    .settled(&session.record.drive, &session.record.upload)
                    .await?
            {
                drop(permit);
                self.end_quietly(session).await;
                return Ok(Step::End(UploadEnd::Written(written)));
            }
            let ask = part.map_or(Ask::Commit, Ask::LastPart);
            let reply = self.session_request(ask, session, &key, attempt).await;
            drop(permit);
            match reply {
                Err(Error::Throttled { .. }) if attempt < MAX_STALLS => {}
                // Nothing was done: with another key it is asked again, after another look.
                Ok(SessionReply::NotOpen(_))
                    if self.another_key(session, &key, &mut renewed).await => {}
                reply => break reply?,
            }
        };
        if let Some(part) = part {
            return self.after_part(session, part.offset, reply).await;
        }
        Ok(match reply {
            SessionReply::Complete(answer) => Step::End(self.completed(session, &answer).await?),
            SessionReply::Over => Step::End(self.session_over(session).await?),
            SessionReply::NotOpen(why) => Step::End(self.not_open(session, why).await?),
            SessionReply::Refused { details, error } => {
                let fault = classify(details, &error);
                Step::End(self.session_refused(session, fault).await?)
            }
            SessionReply::Lost(error) => match self.settled_soon(&session.record).await {
                Ok(Some(written)) => Step::End(UploadEnd::Written(written)),
                _ => Step::Stalled(error),
            },
            SessionReply::State(_) | SessionReply::OtherRange => {
                match self.settled_soon(&session.record).await? {
                    Some(written) => Step::End(UploadEnd::Written(written)),
                    None => Step::Stalled(UNCONFIRMED),
                }
            }
        })
    }

    /// What the answer to a part that began at `from` means.
    async fn after_part(
        &self,
        session: &mut UploadSession,
        from: u64,
        reply: SessionReply,
    ) -> Result<Step, Error> {
        if let SessionReply::State(state) = &reply {
            session.heard(state.as_ref());
        }
        let session = &*session;
        let record = &session.record;
        let stalled = |reason| Ok(Step::Stalled(Error::InvalidResponse { reason }));
        // What the answer to the last part of a session to commit looks like is not documented.
        let commit_next = record.commits && record.all_sent();
        match reply {
            SessionReply::State(state) => match state.and_then(|state| state.next) {
                Some(next) if next > from && next < record.upload.content.size => {
                    Ok(Step::At(next))
                }
                None if commit_next => Ok(Step::AllThere),
                _ => stalled("an upload session does not get any further"),
            },
            SessionReply::Complete(answer)
                if commit_next && read_item(&answer, &record.drive).is_none() =>
            {
                Ok(Step::AllThere)
            }
            SessionReply::Complete(answer) => {
                Ok(Step::End(self.completed(session, &answer).await?))
            }
            // `416`: the server holds bytes this run did not send, or not from where it said. It
            // is not known to be the beginning of this file.
            SessionReply::Over | SessionReply::OtherRange => {
                Ok(Step::End(self.session_over(session).await?))
            }
            SessionReply::NotOpen(why) => Ok(Step::End(self.not_open(session, why).await?)),
            SessionReply::Refused { details, error } => {
                let fault = classify(details, &error);
                Ok(Step::End(self.session_refused(session, fault).await?))
            }
            SessionReply::Lost(error) => Ok(Step::Stalled(error)),
        }
    }

    /// Ends a session and throws away what it holds. Nothing in the drive changes.
    ///
    /// # Errors
    ///
    /// The host could not be reached or refused; the session then ends by itself at its expiry.
    pub async fn cancel_upload(&self, session: &UploadSession) -> Result<Cancelled, Error> {
        match self.ask_session(Ask::Cancel, session).await? {
            SessionReply::Lost(error) => Err(error),
            SessionReply::Refused { details, .. } => Err(crate::listing::provider(details)),
            SessionReply::NotOpen(_) => Ok(Cancelled::LeftToExpire),
            _ => Ok(Cancelled::Ended),
        }
    }

    /// What the drive says of `upload`: `Some` when its content is there already or can no longer
    /// go there, `None` when it can.
    async fn settled(&self, drive: &DriveId, upload: &Upload) -> Result<Option<Written>, Error> {
        match &upload.to {
            UploadTo::New(to) => {
                let Some(existing) = self.child(drive, &to.parent, &to.name).await? else {
                    return Ok(None);
                };
                let ours = is_at(&existing, to) && upload.content.compare(&existing) == Match::Same;
                let existing = Box::new(existing);
                Ok(Some(if ours {
                    Written::AlreadyThere(existing)
                } else {
                    Written::Refused(WriteRefusal::NameTaken {
                        existing: Some(existing),
                    })
                }))
            }
            UploadTo::Replace { item, known } => Ok(match self.item(drive, item).await? {
                ItemAnswer::Present(now) if upload.content.compare(&now) == Match::Same => {
                    Some(Written::AlreadyThere(now))
                }
                ItemAnswer::Present(now) if known.holds_content_of(&now) => None,
                ItemAnswer::Present(now) => Some(Written::Refused(WriteRefusal::Changed {
                    current: Some(now),
                })),
                ItemAnswer::Unusable(_) => {
                    Some(Written::Refused(WriteRefusal::Changed { current: None }))
                }
                ItemAnswer::Gone(_) => Some(Written::Refused(WriteRefusal::Gone)),
            }),
        }
    }

    /// As [`settled`](Self::settled), asked a few times with a wait between when every byte was
    /// sent: the service may still be making the file.
    async fn settled_soon(&self, record: &UploadRecord) -> Result<Option<Written>, Error> {
        let mut round = 1;
        loop {
            let settled = self.settled(&record.drive, &record.upload).await?;
            if settled.is_some() || !record.all_sent() || round >= MAX_STALLS {
                return Ok(settled);
            }
            self.back_off(round).await;
            round += 1;
        }
    }

    async fn back_off(&self, round: u32) {
        let timing = &self.endpoints().timing;
        // Full jitter may choose no wait at all.
        let wait = http::backoff(timing, round).max(timing.min_retry_wait);
        tokio::time::sleep(wait).await;
    }

    /// What a refusal means for `upload`, with a look at the drive where that says more.
    async fn fault_of(
        &self,
        drive: &DriveId,
        upload: &Upload,
        fault: Fault,
    ) -> Result<Written, Error> {
        match (fault, &upload.to) {
            (fault @ (Fault::Taken | Fault::Changed), _) => {
                match self.settled(drive, upload).await? {
                    Some(written) => Ok(written),
                    None => refused(fault),
                }
            }
            (Fault::NotFound(error), UploadTo::New(to)) => {
                self.parent_missing(drive, &to.parent, error).await
            }
            (Fault::NotFound(error), UploadTo::Replace { item, .. }) => {
                match self.item(drive, item).await? {
                    ItemAnswer::Gone(_) => Ok(Written::Refused(WriteRefusal::Gone)),
                    _ => Err(error),
                }
            }
            (fault, _) => refused(fault),
        }
    }

    /// The server refused to go on. The session is ended, except when waiting may help.
    async fn session_refused(
        &self,
        session: &UploadSession,
        fault: Fault,
    ) -> Result<UploadEnd, Error> {
        let UploadRecord { drive, upload, .. } = &session.record;
        match self.fault_of(drive, upload, fault).await? {
            Written::Refused(refusal @ (WriteRefusal::Locked | WriteRefusal::QuotaFull)) => {
                Ok(UploadEnd::Later(refusal))
            }
            written => {
                self.end_quietly(session).await;
                Ok(UploadEnd::Written(written))
            }
        }
    }

    /// The server made the file and says what it made.
    async fn completed(&self, session: &UploadSession, answer: &[u8]) -> Result<UploadEnd, Error> {
        let UploadRecord { drive, upload, .. } = &session.record;
        match self.made(drive, upload, answer).await? {
            Some(written) => Ok(UploadEnd::Written(written)),
            // Reported: a `201` that describes the session instead of the file.
            None => self.session_over(session).await,
        }
    }

    /// Compares the file an answer says was made with the one that was asked for; `None` when the
    /// answer describes no item.
    ///
    /// Answers may leave out the parent or the hash (Graph's examples do), and the item is then
    /// read again. By then somebody may have changed it, so a content that is not ours counts
    /// as what the service made of ours only while the item has the tags of the answer.
    async fn made(
        &self,
        drive: &DriveId,
        upload: &Upload,
        answer: &[u8],
    ) -> Result<Option<Written>, Error> {
        let (id, own) = match read_item(answer, drive) {
            Some(ItemChange::Present(item)) => (item.id.clone(), Some(Box::new(item))),
            Some(ItemChange::Unusable(item)) => (item.id, None),
            Some(ItemChange::Deleted(_)) | None => return Ok(None),
        };
        if let Some(own) = &own {
            match upload.content.compare(own) {
                _ if !placed(upload, own) => {}
                Match::Same => return Ok(Some(Written::Done(own.clone()))),
                Match::Different => return Ok(Some(altered(own.clone()))),
                Match::Unknown => {}
            }
        }
        // What the answer says of the version it made, also when the item in it cannot be used.
        let said: Said = serde_json::from_slice(answer).unwrap_or_default();
        let sized = said.size == Some(upload.content.size);
        let now = match self.item(drive, &id).await {
            Ok(ItemAnswer::Present(now)) => now,
            answer => {
                return match (own, answer) {
                    (Some(own), _) if !placed(upload, &own) => Ok(Some(misplaced(*own))),
                    (Some(own), _) if sized => Ok(Some(Written::Done(own))),
                    (_, Err(error)) => Err(error),
                    _ => Err(UNCONFIRMED),
                };
            }
        };
        if !placed(upload, &now) {
            return Ok(Some(misplaced(*now)));
        }
        let tagged = said.etag.is_some() || said.ctag.is_some();
        let same_version = KnownVersion::new(said.etag.as_deref(), said.ctag.as_deref(), None)
            .is_ok_and(|made| made.has_a_tag_of(&now));
        match upload.content.compare(&now) {
            Match::Same => Ok(Some(Written::Done(now))),
            Match::Different if same_version => Ok(Some(altered(now))),
            // No hash anywhere: the sizes have to do, and the answer's says nothing of an item
            // that is another version by now.
            Match::Unknown
                if (same_version && (sized || now.size.is_some())) || (sized && !tagged) =>
            {
                Ok(Some(Written::Done(now)))
            }
            Match::Unknown => Err(UNCONFIRMED),
            Match::Different => Ok(Some(Written::Refused(match upload.to {
                UploadTo::New(_) => WriteRefusal::NameTaken {
                    existing: Some(now),
                },
                UploadTo::Replace { .. } => WriteRefusal::Changed { current: Some(now) },
            }))),
        }
    }

    /// The session has nothing more to say: the drive says whether it made the file.
    async fn session_over(&self, session: &UploadSession) -> Result<UploadEnd, Error> {
        let settled = self.settled_soon(&session.record).await?;
        self.end_quietly(session).await;
        Ok(settled.map_or(UploadEnd::StartAgain, UploadEnd::Written))
    }

    /// The address does not open (any more), which does not say what it did before. `why` is an
    /// error only for a file no other way can take.
    async fn not_open(
        &self,
        session: &UploadSession,
        why: Option<Error>,
    ) -> Result<UploadEnd, Error> {
        let settled = self.settled_soon(&session.record).await?;
        if let (None, Some(why)) = (&settled, why)
            && session.record.upload.content.size > SMALL_UPLOAD_MAX
        {
            return Err(why);
        }
        Ok(UploadEnd::Written(
            settled.unwrap_or(Written::Refused(WriteRefusal::NoSession)),
        ))
    }

    async fn local_changed(&self, session: &UploadSession) -> UploadEnd {
        self.end_quietly(session).await;
        UploadEnd::Written(Written::Refused(WriteRefusal::LocalChanged))
    }

    /// Ends a session that will not be used again; one that cannot be reached ends by itself.
    async fn end_quietly(&self, session: &UploadSession) {
        if let Err(error) = self.cancel_upload(session).await {
            tracing::debug!(code = error.code(), "an upload session was left to expire");
        }
    }
}

/// What the answer to an upload says of the version it made.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Said {
    #[serde(rename = "eTag")]
    etag: Option<String>,
    #[serde(rename = "cTag")]
    ctag: Option<String>,
    size: Option<u64>,
}

/// What needs no server to refuse.
fn refused_here(upload: &Upload) -> Option<WriteRefusal> {
    if let UploadTo::New(to) = &upload.to
        && let Err(problem) = check_name(to.name.as_str().as_bytes(), NameFor::File)
    {
        return Some(WriteRefusal::NameNotAllowed(Some(problem)));
    }
    (upload.content.size > LARGEST_FILE).then_some(WriteRefusal::TooLarge)
}

/// Whether `item` is the file that was asked for, whatever it holds.
fn placed(upload: &Upload, item: &DriveItem) -> bool {
    matches!(item.kind, ItemKind::File { .. })
        && match &upload.to {
            UploadTo::New(to) => is_at(item, to),
            UploadTo::Replace { item: id, .. } => same_id(&item.id, id),
        }
}

fn altered(item: Box<DriveItem>) -> Written {
    tracing::info!(
        item = item.id.as_str(),
        "the service made another content of an uploaded file"
    );
    Written::Altered(item)
}

/// Whether `drive` is a personal one: up to 16 hexadecimal digits, never a work drive's `b!…`.
fn is_personal(drive: &DriveId) -> bool {
    let id = drive.as_str();
    id.len() <= 16 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// How long the part from `from` on is: a multiple of [`PART_UNIT`] and at most `part_max`, or
/// the rest. With `small_last` the last part is one unit at most.
fn part_length(from: u64, size: u64, small_last: bool, part_max: u64) -> u64 {
    let rest = size - from;
    let last_max = if small_last { PART_UNIT } else { part_max };
    if rest <= last_max {
        return rest;
    }
    // What leaves at least one byte for the last part.
    let whole = (rest - 1) / PART_UNIT * PART_UNIT;
    whole.min(part_max)
}

/// The next smaller size of part, for a connection that took too long for this one.
fn smaller(part_max: u64) -> u64 {
    (part_max / 2 / PART_UNIT * PART_UNIT).max(PART_UNIT)
}

/// Reads the content piece by piece. Its hash is always that of what was handed out for the
/// beginning of the file, not of what the file holds by now.
struct Reader<S: ?Sized> {
    source: Arc<S>,
    hasher: QuickXorHasher,
    /// Before the last piece, and that piece: the server may have taken some of it only.
    before: QuickXorHasher,
    last: Bytes,
}

impl<S: UploadSource + ?Sized> Reader<S> {
    fn new(source: Arc<S>) -> Self {
        Self {
            source,
            hasher: QuickXorHasher::new(),
            before: QuickXorHasher::new(),
            last: Bytes::new(),
        }
    }

    /// The beginning of the file up to here.
    fn content(&self) -> FileContent {
        FileContent {
            size: self.hasher.byte_count(),
            hash: self.hasher.finish(),
        }
    }

    /// Goes to `from`, where the server stands; `false` when it cannot be shown that the server
    /// has the beginning of this file up to there.
    async fn stand_at(&mut self, from: u64, record: &UploadRecord) -> Result<bool, Error> {
        if from == self.hasher.byte_count() {
            return Ok(true);
        }
        if from == 0 {
            *self = Self::new(Arc::clone(&self.source));
            return Ok(true);
        }
        if let Some(taken) = from.checked_sub(self.before.byte_count())
            && let Some(taken) = usize::try_from(taken)
                .ok()
                .and_then(|to| self.last.get(..to))
        {
            let mut hasher = self.before.clone();
            hasher.update(taken);
            self.hasher = hasher;
            self.last = self.last.slice(..taken.len());
            return Ok(true);
        }
        // Sent by an earlier run: the record knows the hash at two places.
        let Some(known) = [record.sent, record.sending]
            .into_iter()
            .find(|known| known.size == from)
        else {
            return Ok(false);
        };
        if self.hasher.byte_count() > 0 {
            // This run sent something else since.
            return Ok(false);
        }
        while self.hasher.byte_count() < from {
            let length = (from - self.hasher.byte_count()).min(PART_MAX);
            if self.next(length).await?.is_none() {
                return Ok(false);
            }
        }
        Ok(self.content() == known)
    }

    /// The next `length` bytes, hashed; `None` when the content ends earlier. Off the runtime's
    /// threads.
    async fn next(&mut self, length: u64) -> Result<Option<Bytes>, Error> {
        let source = Arc::clone(&self.source);
        let mut hasher = self.hasher.clone();
        let read = tokio::task::spawn_blocking(move || {
            // At most PART_MAX.
            let length = usize::try_from(length).map_err(io::Error::other)?;
            let mut buffer = vec![0; length];
            source.read_exact_at(&mut buffer, hasher.byte_count())?;
            hasher.update(&buffer);
            Ok((Bytes::from(buffer), hasher))
        })
        .await
        .unwrap_or_else(|panic| Err(io::Error::other(panic)));
        match read {
            Ok((bytes, hasher)) => {
                self.before = std::mem::replace(&mut self.hasher, hasher);
                self.last = bytes.clone();
                Ok(Some(bytes))
            }
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
            Err(source) => Err(Error::Local {
                context: "the file to upload could not be read",
                source,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::QuickXorHash;
    use proptest::prelude::*;

    #[test]
    fn a_small_file_is_one_part() {
        let length = |size, small_last| part_length(0, size, small_last, PART_MAX);
        assert_eq!(length(1, true), 1);
        assert_eq!(length(PART_UNIT, true), PART_UNIT);
        assert_eq!(length(PART_UNIT + 1, true), PART_UNIT);
        assert_eq!(length(PART_UNIT + 1, false), PART_UNIT + 1);
        assert_eq!(length(PART_MAX, false), PART_MAX);
        assert_eq!(length(PART_MAX + 1, false), PART_MAX);
    }

    #[test]
    fn parts_shrink_to_one_unit_and_stay_whole_units() {
        let mut units = Vec::new();
        let mut part_max = PART_MAX;
        while part_max > PART_UNIT {
            part_max = smaller(part_max);
            assert_eq!(part_max % PART_UNIT, 0);
            units.push(part_max / PART_UNIT);
        }
        assert_eq!(units, [16, 8, 4, 2, 1]);
        assert_eq!(smaller(PART_UNIT), PART_UNIT);
        assert_eq!(smaller(3 * PART_UNIT), PART_UNIT);
    }

    fn record(content: &[u8]) -> UploadRecord {
        let upload = Upload {
            to: UploadTo::New(Destination {
                parent: ItemId::new("P").unwrap(),
                name: crate::ItemName::new("n").unwrap(),
            }),
            content: FileContent {
                size: content.len() as u64,
                hash: QuickXorHash::of(content),
            },
            modified: None,
        };
        UploadRecord::new(&DriveId::new("0a").unwrap(), &upload, false)
    }

    fn run<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(future)
    }

    proptest! {
        /// Graph's rules for the parts, from any position a server may name.
        #[test]
        fn parts_follow_graphs_rules(
            size in 1..200_u64 << 20,
            start in any::<u64>(),
            small_last in any::<bool>(),
            units in 1..=32_u64,
        ) {
            let part_max = units * PART_UNIT;
            let mut at = start % size;
            while at < size {
                let length = part_length(at, size, small_last, part_max);
                prop_assert!((1..=part_max).contains(&length));
                prop_assert!(at + length <= size);
                if at + length < size {
                    prop_assert_eq!(length % PART_UNIT, 0);
                } else if small_last {
                    prop_assert!(length <= PART_UNIT);
                }
                at += length;
            }
        }

        /// Wherever the server says it stands, the reader's hash is of the bytes the server has,
        /// or the reader says that it cannot know.
        #[test]
        fn the_hash_is_of_what_the_server_has(
            content in proptest::collection::vec(any::<u8>(), 1..300),
            steps in proptest::collection::vec((any::<u64>(), any::<u64>()), 1..12),
        ) {
            let size = content.len() as u64;
            let record = record(&content);
            let mut reader = Reader::new(Arc::new(content.clone()));
            let mut server = 0_u64;
            for (stands, length) in steps {
                // Anywhere in what it was sent.
                let from = stands % (server + 1);
                if !run(reader.stand_at(from, &record)).unwrap() {
                    // Only when it lost more than the last part.
                    prop_assert!(from > 0);
                    return Ok(());
                }
                if from == size {
                    break;
                }
                let part = run(reader.next(length % (size - from) + 1)).unwrap().unwrap();
                server = from + part.len() as u64;
                let end = usize::try_from(server).unwrap();
                prop_assert_eq!(&part[..], &content[end - part.len()..end]);
                prop_assert_eq!(reader.content().size, server);
                prop_assert_eq!(reader.content().hash, QuickXorHash::of(&content[..end]));
            }
        }
    }

    /// The file changed between two reads and back: what was sent counts, not what is there.
    #[test]
    fn a_part_the_server_took_half_of_is_hashed_as_it_was_sent() {
        struct Flips(std::sync::Mutex<Vec<u8>>);
        impl UploadSource for Flips {
            fn read_exact_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<()> {
                self.0.lock().unwrap().read_exact_at(buffer, offset)
            }
        }
        let source = Arc::new(Flips(std::sync::Mutex::new(b"wrong".to_vec())));
        let mut reader = Reader::new(Arc::clone(&source));
        run(reader.next(5)).unwrap().unwrap();
        *source.0.lock().unwrap() = b"right".to_vec();
        assert!(run(reader.stand_at(3, &record(b"right"))).unwrap());
        run(reader.next(2)).unwrap().unwrap();
        assert_eq!(reader.content().hash, QuickXorHash::of(b"wroht"));
    }
}
