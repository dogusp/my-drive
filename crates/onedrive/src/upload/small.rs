//! Content sent in one request (`PUT …/content`), for what no session can carry.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use bytes::Bytes;
use http_body::{Body, Frame, SizeHint};
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, IF_MATCH};
use tokio::sync::mpsc;
use url::Url;
use zeroize::Zeroizing;

use super::{MAX_STALLS, Reader, Upload, UploadRecord, UploadSource, UploadTo, refused_here};
use crate::error::{Error, GraphErrorBody};
use crate::graph::{Graph, bearer};
use crate::http;
use crate::items::DriveId;
use crate::listing::drive_address;
use crate::write::request::{
    Answered, FAIL_WHEN_TAKEN, Reply, child_address, classify, time_limit,
};
use crate::write::{
    FileContent, KnownVersion, Relocated, UNCONFIRMED, WriteRefusal, Written, has_time,
};

/// The most content [`Graph::upload_small`] takes: Graph's limit for the request ("up to 250
/// MB", counted here as the smaller 250,000,000 bytes).
pub const SMALL_UPLOAD_MAX: u64 = 250_000_000;

/// How much is read at a time.
const PIECE: u64 = 1024 * 1024;

/// The most that is held back until the last look, and the size of the pieces before it.
const END_PIECE: u64 = 64 * 1024;

/// From here to the end the pieces are small, so little is under way during the last look.
const NEAR_END: u64 = 2 * PIECE;

/// What came of one try.
enum Tried {
    Made(Zeroizing<Vec<u8>>),
    /// It was not sent whole, because of this; the server has no file of it.
    Stopped(Written),
    /// The access token is too old.
    Unauthorised(GraphErrorBody, u16),
    Reply(Reply),
}

impl Graph {
    /// Uploads content of at most [`SMALL_UPLOAD_MAX`] bytes in one request (`PUT …/content`): for
    /// empty files, which no session takes, and where a session cannot be used
    /// ([`WriteRefusal::NoSession`]).
    ///
    /// Everything else goes through a session, small files too: Graph documents its `If-Match`
    /// and its conflict behaviour, neither of which it documents for this request, and it sets
    /// the time together with the content and goes on after a broken connection. So here the
    /// conditions are sent, and the drive is read as well: before the request, and again when all
    /// but the last 64 KiB was given to the connection. When the item changed or the name was taken by then, or
    /// the file that was read is not the one the upload was started with, the request is broken
    /// off, and an unfinished request makes no file.
    ///
    /// The time is set by a second request. When that one fails the content is there with the
    /// time of the upload: the item in the answer says which, and
    /// [`set_modified`](Self::set_modified) sets it later.
    ///
    /// # Errors
    ///
    /// Nothing is known to have been done; the same call again is safe ([`Written`]).
    pub async fn upload_small<S: UploadSource + ?Sized>(
        &self,
        drive: &DriveId,
        upload: &Upload,
        source: &Arc<S>,
    ) -> Result<Written, Error> {
        if let Some(refusal) = refused_here(upload) {
            return Ok(Written::Refused(refusal));
        }
        if upload.content.size > SMALL_UPLOAD_MAX {
            return Ok(Written::Refused(WriteRefusal::TooLarge));
        }
        let written = self.put_until_settled(drive, upload, source).await?;
        Ok(self.with_time(drive, upload, written).await)
    }

    async fn put_until_settled<S: UploadSource + ?Sized>(
        &self,
        drive: &DriveId,
        upload: &Upload,
        source: &Arc<S>,
    ) -> Result<Written, Error> {
        let inner = &self.session().inner;
        let mut refreshed = false;
        let mut attempt = 0;
        let lost = loop {
            attempt += 1;
            http::wait_out(&inner.throttle, &self.endpoints().timing).await?;
            let (token, generation) = self.session().current().await?;
            let authorization = bearer(&token)?;
            // Everything that can wait has: now the look, and the request right after it.
            let permit = inner.uploads.acquire().await.ok();
            if let Some(written) = self.settled(drive, upload).await? {
                return Ok(written);
            }
            let tried = self
                .put_content(drive, upload, source, authorization, attempt)
                .await;
            drop(permit);
            match tried {
                Err(Error::Throttled { .. }) if attempt < MAX_STALLS => {}
                Err(error) => return Err(error),
                Ok(Tried::Stopped(written)) => return Ok(written),
                Ok(Tried::Unauthorised(error, status)) => {
                    if refreshed {
                        return Err(Error::SignInAgain {
                            details: Some(Box::new(error.details(status))),
                        });
                    }
                    self.session().refresh_after_rejection(generation).await?;
                    refreshed = true;
                }
                Ok(Tried::Made(answer)) => match self.made(drive, upload, &answer).await? {
                    Some(written) => return Ok(written),
                    None => break UNCONFIRMED,
                },
                Ok(Tried::Reply(Reply::Refused { details, error })) => {
                    return self
                        .fault_of(drive, upload, classify(details, &error))
                        .await;
                }
                Ok(Tried::Reply(Reply::Lost(error))) => break error,
                Ok(Tried::Reply(Reply::Done(_))) => break UNCONFIRMED,
            }
        };
        let mut record = UploadRecord::new(drive, upload, false);
        record.sending = upload.content;
        match self.settled_soon(&record).await {
            Ok(Some(written)) => Ok(written),
            Ok(None) | Err(_) => Err(lost),
        }
    }

    fn content_address(&self, drive: &DriveId, upload: &Upload) -> Result<Url, Error> {
        let endpoints = self.endpoints();
        match &upload.to {
            UploadTo::New(to) => child_address(
                endpoints,
                drive,
                to.parent.as_str(),
                to.name.as_str(),
                Some("content"),
                Some(FAIL_WHEN_TAKEN),
            ),
            UploadTo::Replace { item, .. } => {
                drive_address(endpoints, drive, &["items", item.as_str(), "content"], None)
            }
        }
    }

    /// Sends the content, now or not at all. The caller has just looked at the drive.
    async fn put_content<S: UploadSource + ?Sized>(
        &self,
        drive: &DriveId,
        upload: &Upload,
        source: &Arc<S>,
        authorization: reqwest::header::HeaderValue,
        attempt: u32,
    ) -> Result<Tried, Error> {
        let inner = &self.session().inner;
        let size = upload.content.size;
        let mut request = inner
            .oauth
            .inner
            .http
            .put(self.content_address(drive, upload)?)
            .header(AUTHORIZATION, authorization)
            .header(ACCEPT, "application/json")
            .header(CONTENT_TYPE, "application/octet-stream");
        if let UploadTo::Replace { known, .. } = &upload.to
            && let Some(tag) = known.content_tag()
        {
            request = request.header(IF_MATCH, tag.header()?);
        }
        let (pieces, body) = mpsc::channel(1);
        request = request.body(if size == 0 {
            reqwest::Body::from(Bytes::new())
        } else {
            reqwest::Body::wrap(Content {
                pieces: body,
                left: size,
            })
        });
        let timing = &self.endpoints().timing;
        let request = http::send_once(time_limit(size), request, &inner.throttle, timing, attempt);
        let (sent, stopped) = tokio::join!(
            request,
            feed(upload.content, source, pieces, self.settled(drive, upload))
        );
        // Broken off by us: whatever the connection says of it.
        if let Some(written) = stopped? {
            return Ok(Tried::Stopped(written));
        }
        let response = match sent {
            Ok(response) => response,
            Err(error @ Error::Offline { .. }) => return Ok(Tried::Reply(Reply::Lost(error))),
            Err(error) => return Err(error),
        };
        Ok(match Answered::read(response).await {
            Answered::Unauthorised(error, status) => Tried::Unauthorised(error, status),
            Answered::Reply(Reply::Done(body)) => Tried::Made(body),
            Answered::Reply(reply) => Tried::Reply(reply),
        })
    }

    /// Gives a file that is there the time it should have; whatever goes wrong leaves it as it is.
    async fn with_time(&self, drive: &DriveId, upload: &Upload, written: Written) -> Written {
        let (Written::Done(item) | Written::AlreadyThere(item) | Written::Altered(item)) = &written
        else {
            return written;
        };
        let Some(modified) = upload.modified.filter(|time| !has_time(item, *time)) else {
            return written;
        };
        let Ok(known) = KnownVersion::of(item) else {
            return written;
        };
        if let Ok(Relocated::Done(item) | Relocated::AlreadyThere(item)) =
            self.set_modified(drive, &item.id, &known, modified).await
        {
            match written {
                Written::Done(_) => Written::Done(item),
                Written::Altered(_) => Written::Altered(item),
                _ => Written::AlreadyThere(item),
            }
        } else {
            tracing::debug!(
                item = item.id.as_str(),
                "an uploaded file's time was not set"
            );
            written
        }
    }
}

/// Hands the content to the request piece by piece. Before the last piece the content is checked
/// and `look` asks the drive; `Some`, or an error, when the request was broken off instead.
async fn feed<S: UploadSource + ?Sized>(
    content: FileContent,
    source: &Arc<S>,
    pieces: mpsc::Sender<Result<Bytes, io::Error>>,
    look: impl Future<Output = Result<Option<Written>, Error>>,
) -> Result<Option<Written>, Error> {
    let changed = || Ok(Some(Written::Refused(WriteRefusal::LocalChanged)));
    // An error in the body closes the connection before the promised length.
    let broken_off = || Err(io::ErrorKind::Interrupted.into());
    let mut reader = Reader::new(Arc::clone(source));
    loop {
        let rest = content.size - reader.content().size;
        if rest == 0 {
            return Ok(None);
        }
        let last = rest <= END_PIECE;
        let stop = match reader.next(piece_length(rest)).await {
            Ok(None) => changed(),
            Ok(Some(_)) if last && reader.content() != content => changed(),
            Ok(Some(_)) => Ok(None),
            Err(error) => Err(error),
        };
        if !matches!(stop, Ok(None)) {
            let _ = pieces.send(broken_off()).await;
            return stop;
        }
        // There is room for one piece, so this waits until the connection took the one before.
        let Ok(room) = pieces.reserve().await else {
            // The server answered before it had everything, or the connection broke.
            return Ok(None);
        };
        if last {
            let stop = look.await;
            let stopped = !matches!(stop, Ok(None));
            room.send(if stopped {
                broken_off()
            } else {
                Ok(reader.last)
            });
            return stop;
        }
        room.send(Ok(reader.last.clone()));
    }
}

/// How long the next piece is when `rest` is still to be read.
fn piece_length(rest: u64) -> u64 {
    if rest <= END_PIECE {
        rest
    } else if rest <= NEAR_END {
        (rest - END_PIECE).min(END_PIECE)
    } else {
        (rest - NEAR_END).min(PIECE)
    }
}

/// A request's body that is read while it is sent; its length is promised at the start.
struct Content {
    pieces: mpsc::Receiver<Result<Bytes, io::Error>>,
    left: u64,
}

impl Body for Content {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        if self.left == 0 {
            return Poll::Ready(None);
        }
        self.pieces.poll_recv(context).map(|piece| {
            Some(match piece {
                Some(Ok(piece)) => {
                    self.left = self.left.saturating_sub(piece.len() as u64);
                    Ok(Frame::data(piece))
                }
                Some(Err(error)) => Err(error),
                // Never taken for the end of the file.
                None => Err(io::ErrorKind::UnexpectedEof.into()),
            })
        })
    }

    fn is_end_stream(&self) -> bool {
        self.left == 0
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use super::*;
    use crate::quickxor::QuickXorHash;

    /// On a slow connection the look comes after everything but the last small piece was taken.
    #[tokio::test]
    async fn nothing_waits_in_front_of_the_last_look() {
        for size in [1, 64 * 1024, 64 * 1024 + 1, 5 * 1024 * 1024 + 3_usize] {
            let bytes = vec![7; size];
            let content = FileContent {
                size: size as u64,
                hash: QuickXorHash::of(&bytes),
            };
            let taken = AtomicU64::new(0);
            let (pieces, mut body) = mpsc::channel::<Result<Bytes, io::Error>>(1);
            let connection = async {
                let mut lengths = Vec::new();
                loop {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                    let Some(piece) = body.recv().await else {
                        return lengths;
                    };
                    let length = piece.unwrap().len() as u64;
                    taken.fetch_add(length, Ordering::SeqCst);
                    lengths.push(length);
                }
            };
            let look = async {
                Ok::<_, Error>(None).inspect(|_: &Option<Written>| {
                    let left = content.size - taken.load(Ordering::SeqCst);
                    assert!(
                        (1..=END_PIECE).contains(&left),
                        "{left} of {size} not taken"
                    );
                })
            };
            let source = Arc::new(bytes);
            let (fed, lengths) = tokio::join!(feed(content, &source, pieces, look), connection);
            assert_eq!(fed.unwrap(), None);
            assert_eq!(lengths.iter().sum::<u64>(), content.size);
            let mut left = content.size;
            for length in lengths {
                assert!(
                    length <= END_PIECE || left > NEAR_END,
                    "{length} with {left} left"
                );
                left -= length;
            }
        }
    }
}
