//! One download at work: asking Graph or the content's host, going on after a break, and the
//! checks on what came.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_RANGE, LOCATION, RANGE};
use reqwest::{RequestBuilder, Response, StatusCode};
use tokio::io::{AsyncWrite, AsyncWriteExt as _};

use super::answer::{ContentAddress, ContentRange, is_html, is_plain, strong_tag};
use super::{
    Checked, DownloadError, Downloaded, FileVersion, Next, Partial, Progress, Refusal, RemoteFile,
    State,
};
use crate::error::{Error, GraphErrorBody};
use crate::graph::{Graph, bearer};
use crate::http::{self, MAX_ATTEMPTS, REQUEST_TIMEOUT};
use crate::item::ItemAnswer;
use crate::items::{DriveItem, FileHash, ItemKind};
use crate::listing::{drive_address, provider};
use crate::quickxor::{QuickXorHash, QuickXorHasher};

/// How many addresses in a row may be refused without a byte arriving before the download gives
/// up. The first refusal is an address that expired; a fresh one refused too is something else.
const MAX_REFUSED_ADDRESSES: u32 = 2;

/// How long ago a file has to have changed before bytes that Graph does not describe are taken
/// for what it serves, and not for the version before: an hour.
const SETTLED_MILLIS: i64 = 60 * 60 * 1000;

/// Graph's code for a file it found malware in (the `OneDrive` error codes page).
const MALWARE: &str = "malwareDetected";

/// The slowest a download may be: [`Pace::PRODUCTION`]. A host that sends a byte now and then
/// never stalls and never ends either.
struct Pace {
    /// How long is looked at at a time.
    window: Duration,
    /// How many bytes have to come in that time.
    least: u64,
    since: Instant,
    /// Time in this window that was not the host's: writing, and waits it was asked for.
    ours: Duration,
    bytes: u64,
}

impl Pace {
    /// 1 KiB a second over three minutes: a tenth of what the slowest mobile networks give.
    const PRODUCTION: (Duration, u64) = (Duration::from_secs(180), 180 * 1024);
    const TEST: (Duration, u64) = (Duration::from_secs(3), 100);

    fn new((window, least): (Duration, u64)) -> Self {
        Self {
            window,
            least,
            since: Instant::now(),
            ours: Duration::ZERO,
            bytes: 0,
        }
    }

    /// Whether the host keeps up; a finished window begins the next one.
    fn holds(&mut self) -> bool {
        if self.since.elapsed().saturating_sub(self.ours) < self.window {
            return true;
        }
        let enough = self.bytes >= self.least;
        *self = Self::new((self.window, self.least));
        enough
    }
}

/// `future`'s output, or [`DownloadError::Cancelled`] once `cancel` completes.
pub(super) async fn or_cancel<T>(
    cancel: Pin<&mut impl Future<Output = ()>>,
    future: impl Future<Output = T>,
) -> Result<T, DownloadError> {
    tokio::select! {
        biased;
        () = cancel => Err(DownloadError::Cancelled),
        output = future => Ok(output),
    }
}

/// The file as Graph has it now.
struct Now {
    item: Box<DriveItem>,
    version: FileVersion,
    /// Graph's own time of saying so.
    at: Option<SystemTime>,
}

impl Now {
    /// Whether the last change is so long ago that a content host behind Graph has caught up.
    /// Both times are Graph's: this machine's clock may be wrong. What is not known is `false`.
    fn is_settled(&self) -> bool {
        let at = self
            .at
            .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
            .and_then(|at| i64::try_from(at.as_millis()).ok());
        match (self.item.last_modified, at) {
            (Some(changed), Some(at)) => at
                .checked_sub(changed.unix_millis())
                .is_some_and(|age| age >= SETTLED_MILLIS),
            _ => false,
        }
    }
}

/// The version being fetched, its size settled.
struct Target {
    size: u64,
    version: FileVersion,
}

/// How one answer's body ended.
enum End {
    /// Every byte it was to bring arrived.
    Complete,
    /// It broke, stalled or ended early.
    Short(Option<Error>),
    /// It went on past its end; nothing past it was written.
    Long,
}

/// The whole content as one unbroken answer with a length brought it.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Served {
    size: u64,
    hash: QuickXorHash,
    /// Whether it came as `text/html`: an error or sign-in page, unless the file is one.
    html: bool,
}

pub(super) struct Transfer<'a, W: ?Sized, P, C> {
    graph: &'a Graph,
    file: RemoteFile<'a>,
    pub(super) partial: &'a mut Partial,
    writer: &'a mut W,
    progress: P,
    cancel: Pin<&'a mut C>,
    /// Where Graph redirected to, while it does.
    address: Option<ContentAddress>,
    /// How Graph gives content.
    form: Form,
    /// Whether Graph refused the token of the last request to it.
    token_refused: bool,
    /// Tries in a row that brought nothing new.
    failures: u32,
    /// Refused addresses in a row, as above.
    refused_addresses: u32,
    /// Whether the try in progress wrote something new.
    arrived: Arrived,
    pace: Pace,
    /// How many bytes there will be, for [`Progress`].
    total: u64,
    /// Whether the content already had a length that is not the file's.
    wrong_length_seen: bool,
    /// `Some(html)` while everything written came in one unbroken `200` with a length.
    unbroken: Option<bool>,
}

/// How Graph answers `/content`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    /// With a redirect, or not known yet: `/content` gets no `Range`, as documented.
    Redirect,
    /// With the content itself (work and school drives from April 2027): the `Range` goes to
    /// `/content`, there is no other place for it.
    Direct,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Arrived {
    Nothing,
    Something,
}

impl<'a, W, P, C> Transfer<'a, W, P, C>
where
    W: AsyncWrite + Unpin + Send + ?Sized,
    P: FnMut(Progress) + Send,
    C: Future<Output = ()> + Send,
{
    pub(super) fn new(
        graph: &'a Graph,
        file: RemoteFile<'a>,
        partial: &'a mut Partial,
        writer: &'a mut W,
        progress: P,
        cancel: Pin<&'a mut C>,
    ) -> Self {
        let pace = if graph.endpoints().is_test {
            Pace::TEST
        } else {
            Pace::PRODUCTION
        };
        Self {
            graph,
            file,
            partial,
            writer,
            progress,
            cancel,
            address: None,
            form: Form::Redirect,
            token_refused: false,
            failures: 0,
            refused_addresses: 0,
            arrived: Arrived::Nothing,
            pace: Pace::new(pace),
            total: 0,
            wrong_length_seen: false,
            unbroken: None,
        }
    }

    pub(super) async fn run(&mut self) -> Result<Downloaded, DownloadError> {
        let target = self.target().await?;
        self.total = target.size;
        let begun_as = self.partial.version.replace(target.version.clone());
        if begun_as.is_some_and(|version| !version.same_content(&target.version))
            && self.partial.received() > 0
        {
            // Fetched as another version: nothing of it counts before it is compared.
            self.partial.one_source = false;
            self.partial.source_tag = None;
            self.partial.next = Next::Whole;
        }
        if self.partial.received() > target.size {
            return Err(DownloadError::PartialUnusable);
        }
        // Without a hash nothing at the end would find a wrong byte in bytes of unknown origin,
        // so they are compared now, even when they are all there.
        let compare = target.version.hash.known().is_none() && !self.partial.one_source;
        if compare {
            self.partial.next = Next::Whole;
        }
        while self.partial.received() < target.size || (compare && !self.partial.one_source) {
            if let Some(served) = self.step(&target).await? {
                return Ok(served);
            }
        }
        self.finish(target).await
    }

    /// The version to fetch. With a size and a hash, the bytes themselves will prove which
    /// version they are; otherwise Graph is asked what is there now.
    async fn target(&mut self) -> Result<Target, DownloadError> {
        let wanted = self.file.version;
        if let (Some(size), Some(_)) = (wanted.size, wanted.hash.known()) {
            return Ok(Target {
                size,
                version: wanted.clone(),
            });
        }
        let current = self.current().await?.version;
        if !wanted.same_content(&current) {
            return Err(changed(current));
        }
        let size = current.size.or(wanted.size).ok_or(Error::InvalidResponse {
            reason: "Graph does not say how large a file is",
        })?;
        Ok(Target {
            size,
            version: current,
        })
    }

    /// The file and its version as Graph has them now.
    async fn current(&mut self) -> Result<Now, DownloadError> {
        let asked = self.graph.item_dated(self.file.drive, self.file.item);
        let (answer, at) = self.on_our_time(asked).await??;
        match answer {
            ItemAnswer::Present(item) => match FileVersion::of(&item) {
                Some(version) => Ok(Now { item, version, at }),
                None => Err(DownloadError::Refused {
                    refusal: Refusal::NotAFile,
                    details: None,
                }),
            },
            ItemAnswer::Gone(_) => Err(DownloadError::Gone),
            ItemAnswer::Unusable(_) => Err(Error::InvalidResponse {
                reason: "the file's name, parent or drive cannot be used",
            }
            .into()),
        }
    }

    /// The file as Graph has it now, when it is still the target's version.
    async fn unchanged(&mut self, target: &Target) -> Result<Now, DownloadError> {
        let now = self.current().await?;
        if target.version.same_content(&now.version) {
            Ok(now)
        } else {
            Err(changed(now.version))
        }
    }

    /// What it means that the content sent is not the target's: the file changed or is gone, or
    /// else `otherwise`; or the error that kept this from being found out.
    async fn explain(&mut self, target: &Target, otherwise: DownloadError) -> DownloadError {
        match self.unchanged(target).await {
            Ok(_) => otherwise,
            Err(error) => error,
        }
    }

    /// `future`'s output, the time it took not counted against the content's host.
    async fn on_our_time<T>(
        &mut self,
        future: impl Future<Output = T>,
    ) -> Result<T, DownloadError> {
        let started = Instant::now();
        let output = or_cancel(self.cancel.as_mut(), future).await;
        self.pace.ours += started.elapsed();
        output
    }

    /// One request for content and what came of it: `None` means go on.
    async fn step(&mut self, target: &Target) -> Result<Option<Downloaded>, DownloadError> {
        let from = self.partial.received();
        let ranged = from > 0 && self.partial.next == Next::Rest;
        let Some(response) = self.open(target, ranged.then_some(from)).await? else {
            return Ok(None);
        };
        match response.status() {
            StatusCode::OK => self.take_whole(response, target).await,
            StatusCode::PARTIAL_CONTENT => self.take_range(response, target).await.map(|()| None),
            // The range is not there: the whole content will tell.
            _ => {
                self.partial.next = Next::Whole;
                self.failed(DownloadError::Interrupted).await.map(|()| None)
            }
        }
    }

    /// Asks for the content, from byte `from` on when given: from the address at hand, or from
    /// Graph, which redirects or gives the content itself. `Some` is a `200`, or a `206` or `416`
    /// when a range was asked for; `None` means ask again.
    async fn open(
        &mut self,
        target: &Target,
        from: Option<u64>,
    ) -> Result<Option<Response>, DownloadError> {
        self.arrived = Arrived::Nothing;
        self.wait_for_throttle().await?;
        let response = match self.address.clone() {
            Some(address) => self.ask_host(&address, target, from).await?,
            None => self.ask_graph(target, from).await?,
        };
        let Some(response) = response else {
            return Ok(None);
        };
        match response.status() {
            StatusCode::RANGE_NOT_SATISFIABLE | StatusCode::PARTIAL_CONTENT if from.is_none() => {
                tracing::debug!("a range nobody asked for");
                self.failed(DownloadError::Interrupted).await?;
                Ok(None)
            }
            StatusCode::RANGE_NOT_SATISFIABLE => Ok(Some(response)),
            _ if !is_plain(response.headers()) => Err(Error::InvalidResponse {
                reason: "the content was sent compressed, which was not asked for",
            }
            .into()),
            _ => Ok(Some(response)),
        }
    }

    /// Sends `request` and waits for the answer's head only: the body has no limit but
    /// [`Self::patience`] between its pieces.
    async fn send(&mut self, request: RequestBuilder) -> Result<Option<Response>, DownloadError> {
        let sent = tokio::time::timeout(self.patience(), request.send());
        let error = match or_cancel(self.cancel.as_mut(), sent).await? {
            Ok(Ok(response)) => return Ok(Some(response)),
            Ok(Err(error)) => Error::offline(error).into(),
            Err(_) => DownloadError::Interrupted,
        };
        self.failed(error).await?;
        Ok(None)
    }

    /// Asks the host Graph redirected to. Never `Authorization`: the address is its own
    /// permission, and the host is not Graph.
    async fn ask_host(
        &mut self,
        address: &ContentAddress,
        target: &Target,
        from: Option<u64>,
    ) -> Result<Option<Response>, DownloadError> {
        let mut request = self.client().get(address.url());
        if let Some(from) = from {
            request = request.header(RANGE, format!("bytes={from}-"));
        }
        let Some(response) = self.send(request).await? else {
            return Ok(None);
        };
        let status = response.status();
        match status {
            StatusCode::OK | StatusCode::PARTIAL_CONTENT | StatusCode::RANGE_NOT_SATISFIABLE => {
                return Ok(Some(response));
            }
            _ if asks_to_wait(status) => self.throttled(&response)?,
            _ if may_pass(status) => self.failed(host_error(status)).await?,
            // An expired address. Microsoft documents no status for one, and a redirect here
            // would be to a sign-in page: every refusal gets a fresh address, twice.
            _ if status.is_redirection()
                || matches!(status.as_u16(), 400 | 401 | 403 | 404 | 410) =>
            {
                tracing::debug!(status = status.as_u16(), "a download address was refused");
                self.address = None;
                self.refused_addresses += 1;
                if self.refused_addresses > MAX_REFUSED_ADDRESSES {
                    return Err(self.explain(target, host_error(status)).await);
                }
            }
            _ => return Err(host_error(status)),
        }
        Ok(None)
    }

    /// `GET /drives/{drive-id}/items/{item-id}/content`, with the access token, which goes to
    /// Graph alone. A redirect is kept as the address to ask next.
    async fn ask_graph(
        &mut self,
        target: &Target,
        from: Option<u64>,
    ) -> Result<Option<Response>, DownloadError> {
        let graph = self.graph;
        let session = graph.session();
        let endpoints = graph.endpoints();
        let path = ["items", self.file.item.as_str(), "content"];
        let url = drive_address(endpoints, self.file.drive, &path, None)?;
        let (token, generation) = self.on_our_time(session.current()).await??;
        let mut request = self
            .client()
            .get(url)
            .header(AUTHORIZATION, bearer(&token)?)
            .header(ACCEPT, "*/*");
        if let (Form::Direct, Some(from)) = (self.form, from) {
            request = request.header(RANGE, format!("bytes={from}-"));
        }
        let response = {
            // Held until the answer begins: a long transfer must not hold up the account's
            // other requests, and has a permit of its own.
            let _permit = self
                .on_our_time(session.inner.permits.acquire())
                .await?
                .ok();
            self.send(request).await?
        };
        let Some(response) = response else {
            return Ok(None);
        };
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED {
            let error = self.read_error(response).await?;
            if self.token_refused {
                return Err(Error::SignInAgain {
                    details: Some(Box::new(error.details(status.as_u16()))),
                }
                .into());
            }
            self.token_refused = true;
            self.on_our_time(session.refresh_after_rejection(generation))
                .await??;
            return Ok(None);
        }
        self.token_refused = false;
        if status.is_redirection() {
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or(Error::InvalidResponse {
                    reason: "Graph redirected a download to nowhere",
                })?;
            self.form = Form::Redirect;
            self.address = Some(ContentAddress::parse(location, endpoints.is_test)?);
            return Ok(None);
        }
        match status {
            StatusCode::OK | StatusCode::PARTIAL_CONTENT | StatusCode::RANGE_NOT_SATISFIABLE => {
                let known = self.form == Form::Direct;
                self.form = Form::Direct;
                // Asked without the range, since the form was not known: ask for it now.
                Ok((known || from.is_none()).then_some(response))
            }
            _ if asks_to_wait(status) => self.throttled(&response).map(|()| None),
            _ => {
                let error = self.read_error(response).await?;
                Err(if may_pass(status) {
                    self.failed(provider(error.details(status.as_u16())).into())
                        .await?;
                    return Ok(None);
                } else {
                    self.refused(target, status, &error).await
                })
            }
        }
    }

    async fn read_error(&mut self, response: Response) -> Result<GraphErrorBody, DownloadError> {
        let read = tokio::time::timeout(self.patience(), http::read_error_body(response));
        Ok(match or_cancel(self.cancel.as_mut(), read).await? {
            Ok(Ok(body)) => GraphErrorBody::parse(&body),
            // The status says enough.
            Ok(Err(_)) | Err(_) => GraphErrorBody::parse(b""),
        })
    }

    /// What Graph's refusal of the content means.
    async fn refused(
        &mut self,
        target: &Target,
        status: StatusCode,
        error: &GraphErrorBody,
    ) -> DownloadError {
        let details = error.details(status.as_u16());
        let refusal = if error.codes().any(|code| code == MALWARE) {
            return DownloadError::Refused {
                refusal: Refusal::Malware,
                details: Some(Box::new(details)),
            };
        } else if status == StatusCode::FORBIDDEN {
            DownloadError::Refused {
                refusal: Refusal::AccessDenied,
                details: Some(Box::new(details)),
            }
        } else {
            provider(details).into()
        };
        if status.is_client_error() {
            // Gone, changed, not a file, or refused: the item itself says which.
            self.explain(target, refusal).await
        } else {
            refusal
        }
    }

    /// The whole content (`200`): what is written already is compared with its start, and the
    /// rest is written. `Some` when it is not what Graph describes and was accepted all the same.
    async fn take_whole(
        &mut self,
        response: Response,
        target: &Target,
    ) -> Result<Option<Downloaded>, DownloadError> {
        let announced = response.content_length();
        let written = self.partial.received();
        if let Some(length) = announced
            && length != target.size
        {
            return self.wrong_length(response, length, target).await;
        }
        let tag = strong_tag(response.headers());
        self.unbroken = (written == 0 && announced.is_some()).then(|| is_html(response.headers()));
        if written == 0 {
            self.partial.source_tag.clone_from(&tag);
            self.partial.one_source = true;
        }
        match self
            .take_body(response, written, target.size, tag, target)
            .await?
        {
            End::Complete => Ok(None),
            End::Short(error) => {
                self.unbroken = None;
                self.failed(error.map_or(DownloadError::Interrupted, DownloadError::from))
                    .await
                    .map(|()| None)
            }
            End::Long => {
                self.partial.state = State::Damaged;
                let now = self.unchanged(target).await?;
                Err(differs(target, None, None, !now.is_settled()))
            }
        }
    }

    /// A range (`206`), which continues the partial only when it is where it was asked for and
    /// nothing says it comes from other bytes; without a hash to settle it at the end, only
    /// when the host's strong tags say it comes from the same ones.
    async fn take_range(
        &mut self,
        response: Response,
        target: &Target,
    ) -> Result<(), DownloadError> {
        let from = self.partial.received();
        let range = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(ContentRange::parse);
        let Some(range) = range.filter(|range| range.first == from) else {
            tracing::debug!("a range answer is not the range asked for");
            self.partial.next = Next::Whole;
            return self.failed(DownloadError::Interrupted).await;
        };
        let same_tag = matches!(
            (&self.partial.source_tag, strong_tag(response.headers())),
            (Some(ours), Some(theirs)) if *ours == theirs
        );
        let other_tag = !same_tag
            && self.partial.source_tag.is_some()
            && strong_tag(response.headers()).is_some();
        let until = range.last + 1;
        let length_fits = response
            .content_length()
            .is_none_or(|length| length == until - from);
        if range.total.is_some_and(|total| total != target.size)
            || until > target.size
            || !length_fits
            || other_tag
            || (!same_tag && target.version.hash.known().is_none())
        {
            // Not a failure by itself: the whole content is asked for next, and judged.
            self.partial.next = Next::Whole;
            return Ok(());
        }
        self.unbroken = None;
        self.partial.one_source &= same_tag;
        match self.take_body(response, 0, until, None, target).await? {
            End::Complete => Ok(()),
            End::Short(error) => {
                self.failed(error.map_or(DownloadError::Interrupted, DownloadError::from))
                    .await
            }
            End::Long => {
                self.partial.next = Next::Whole;
                self.failed(DownloadError::Interrupted).await
            }
        }
    }

    /// The next piece of a body, `Ok(None)` at its end.
    async fn piece(
        &mut self,
        response: &mut Response,
    ) -> Result<Result<Option<Bytes>, Option<Error>>, DownloadError> {
        let read = tokio::time::timeout(self.patience(), response.chunk());
        let piece = match or_cancel(self.cancel.as_mut(), read).await? {
            Ok(Ok(piece)) => Ok(piece),
            Ok(Err(error)) => Err(Some(Error::offline(error))),
            Err(_) => Err(None),
        };
        if let Ok(Some(piece)) = &piece {
            self.pace.bytes += length(piece);
            self.keep_pace()?;
        }
        Ok(piece)
    }

    /// Reads a body: its first `compare` bytes against what is written, the rest to the writer
    /// until the partial holds `until` bytes. `tag` becomes the partial's once the comparison
    /// held.
    async fn take_body(
        &mut self,
        mut response: Response,
        compare: u64,
        until: u64,
        mut tag: Option<String>,
        target: &Target,
    ) -> Result<End, DownloadError> {
        let sized = response.content_length().is_some();
        let mut seen = QuickXorHasher::new();
        let mut comparing = compare > 0;
        loop {
            // With a length announced the client ends the body there by itself; without one,
            // one more read tells a longer body.
            if !comparing && self.partial.received() == until && sized {
                return Ok(End::Complete);
            }
            let mut chunk = match self.piece(&mut response).await? {
                Ok(Some(chunk)) => chunk,
                ended => {
                    return Ok(if !comparing && self.partial.received() == until {
                        End::Complete
                    } else {
                        End::Short(ended.err().flatten())
                    });
                }
            };
            if comparing {
                let left = usize::try_from(compare - seen.byte_count()).unwrap_or(usize::MAX);
                let head = chunk.split_to(left.min(chunk.len()));
                seen.update(&head);
                if seen.byte_count() < compare {
                    continue;
                }
                if seen.finish() != self.partial.hasher.finish() {
                    tracing::debug!("the partial is not the start of the content");
                    self.partial.state = State::Damaged;
                    return Err(self.explain(target, DownloadError::PartialUnusable).await);
                }
                comparing = false;
                // What is written is this source's start: ranges of it may follow.
                self.partial.one_source = true;
                self.partial.source_tag = tag.take();
                self.partial.next = Next::Rest;
            }
            if length(&chunk) > until - self.partial.received() {
                return Ok(End::Long);
            }
            self.write(&chunk).await?;
        }
    }

    async fn write(&mut self, chunk: &Bytes) -> Result<(), DownloadError> {
        if chunk.is_empty() {
            return Ok(());
        }
        // Until the write is known to be whole, the writer holds something unknown: also when
        // this future is dropped half way.
        let state = std::mem::replace(&mut self.partial.state, State::Damaged);
        let started = Instant::now();
        self.writer
            .write_all(chunk)
            .await
            .map_err(DownloadError::Write)?;
        self.pace.ours += started.elapsed();
        self.partial.hasher.update(chunk);
        self.partial.state = state;
        self.arrived = Arrived::Something;
        self.failures = 0;
        self.refused_addresses = 0;
        (self.progress)(Progress {
            received: self.partial.received(),
            total: self.total,
        });
        Ok(())
    }

    pub(super) async fn flush(&mut self) -> Result<(), DownloadError> {
        let state = std::mem::replace(&mut self.partial.state, State::Damaged);
        self.writer.flush().await.map_err(DownloadError::Write)?;
        self.partial.state = state;
        Ok(())
    }

    /// The whole content is `length` bytes for a file of another size. A cache may lag behind a
    /// change, so it is asked for once more; when it stays so while the file does not change, it
    /// may be what Graph always serves for the file.
    async fn wrong_length(
        &mut self,
        response: Response,
        announced: u64,
        target: &Target,
    ) -> Result<Option<Downloaded>, DownloadError> {
        let now = self.unchanged(target).await?;
        let refused = differs(target, Some(announced), None, !now.is_settled());
        if !self.wrong_length_seen {
            self.wrong_length_seen = true;
            self.address = None;
            drop(response);
            return self.failed(refused).await.map(|()| None);
        }
        if self.partial.received() > 0 {
            // Only one unbroken answer could be accepted: that takes a new start.
            self.partial.state = State::Damaged;
            return Err(DownloadError::PartialUnusable);
        }
        let html = is_html(response.headers());
        if !may_be_served(announced, html, target, &now) {
            return Err(refused);
        }
        self.partial.state = State::Damaged;
        self.total = announced;
        match self.take_body(response, 0, announced, None, target).await? {
            End::Complete => {}
            End::Short(Some(error)) => return Err(error.into()),
            End::Short(None) | End::Long => return Err(DownloadError::Interrupted),
        }
        let first = Served {
            size: announced,
            hash: self.partial.hasher.finish(),
            html,
        };
        self.accept_served(first, target).await.map(Some)
    }

    /// `first`, all of it written, is not what Graph describes. It is accepted as what Graph
    /// serves for the file only when a second, separate fetch brings the same, the file is the
    /// same before and after that, and it last changed long enough ago
    /// ([`Checked::AsServed`]): a host that is behind Graph sends the version before, twice the
    /// same too.
    async fn accept_served(
        &mut self,
        first: Served,
        target: &Target,
    ) -> Result<Downloaded, DownloadError> {
        let refuse = |later| differs(target, Some(first.size), Some(first.hash), later);
        let before = self.unchanged(target).await?;
        if self.file.held == Some(first.hash) {
            tracing::debug!("the version before was sent");
            return Err(refuse(true));
        }
        if !may_be_served(first.size, first.html, target, &before) {
            return Err(refuse(!before.is_settled()));
        }
        // Began when the change was already long ago, so this is the fetch that counts.
        let second = self.fetch_again(first.size, target).await?;
        let after = self.unchanged(target).await?;
        let (old, new) = (&before.version, &after.version);
        let still = old.ctag == new.ctag && old.size == new.size && old.hash == new.hash;
        if !still || !after.is_settled() || second != Some(first) {
            return Err(refuse(!still || !after.is_settled()));
        }
        tracing::info!(
            item = self.file.item.as_str(),
            described = target.size,
            served = first.size,
            "a file is served otherwise than Graph describes it"
        );
        Ok(Downloaded {
            size: first.size,
            hash: first.hash,
            checked: Checked::AsServed {
                described: Box::new(after.version),
                served_size: first.size,
                served_hash: first.hash,
            },
        })
    }

    /// The whole content once more from a fresh address, hashed and not written; `None` when it
    /// does not come as one answer of `size` bytes.
    async fn fetch_again(
        &mut self,
        size: u64,
        target: &Target,
    ) -> Result<Option<Served>, DownloadError> {
        self.address = None;
        self.failures = 0;
        loop {
            let Some(mut response) = self.open(target, None).await? else {
                continue;
            };
            if response.content_length() != Some(size) {
                return Ok(None);
            }
            let html = is_html(response.headers());
            let mut hasher = QuickXorHasher::new();
            let ended = loop {
                match self.piece(&mut response).await? {
                    Ok(Some(chunk)) => hasher.update(&chunk),
                    Ok(None) => break None,
                    Err(error) => break error,
                }
            };
            if hasher.byte_count() == size {
                return Ok(Some(Served {
                    size,
                    hash: hasher.finish(),
                    html,
                }));
            }
            self.failed(ended.map_or(DownloadError::Interrupted, DownloadError::from))
                .await?;
        }
    }

    /// Every byte is written: are they the version's?
    async fn finish(&mut self, target: Target) -> Result<Downloaded, DownloadError> {
        let hash = self.partial.hasher.finish();
        let (wanted, checked) = match target.version.hash {
            FileHash::Known(wanted) => (Some(wanted), Checked::Hash),
            FileHash::Missing | FileHash::Malformed => {
                // The tags say whether the file stayed the same; Graph may have the hash by now.
                match self.unchanged(&target).await?.version.hash {
                    FileHash::Known(wanted) => (Some(wanted), Checked::Hash),
                    FileHash::Missing => (None, Checked::SizeOnlyHashMissing),
                    FileHash::Malformed => (None, Checked::SizeOnlyHashMalformed),
                }
            }
        };
        if wanted.is_none_or(|wanted| wanted == hash) {
            return Ok(Downloaded {
                size: target.size,
                hash,
                checked,
            });
        }
        // The bytes are wrong whatever the reason turns out to be, even if asking fails.
        self.partial.state = State::Damaged;
        let Some(html) = self.unbroken else {
            // One of the pieces may be of another version, or damaged; even pieces of one
            // content say nothing about what Graph always serves. One unbroken answer can: start
            // again, which the caller does [`MAX_RESTARTS`](super::MAX_RESTARTS) times at most.
            return Err(self.explain(&target, DownloadError::PartialUnusable).await);
        };
        let first = Served {
            size: target.size,
            hash,
            html,
        };
        self.accept_served(first, &target).await
    }

    /// A try that failed: waits before the next one, or gives up with `error` after
    /// [`MAX_ATTEMPTS`] in a row without a new byte.
    async fn failed(&mut self, error: DownloadError) -> Result<(), DownloadError> {
        if self.arrived == Arrived::Nothing {
            self.failures += 1;
        }
        if self.failures >= MAX_ATTEMPTS {
            return Err(error);
        }
        if let Err(too_slow) = self.keep_pace() {
            // With nothing at all arriving, `error` says more.
            return Err(if self.arrived == Arrived::Nothing {
                error
            } else {
                too_slow
            });
        }
        tracing::debug!(attempt = self.failures, %error, "a download was interrupted");
        // Never at once: a host that breaks off after every byte would be asked without a pause.
        let timing = &self.graph.endpoints().timing;
        let wait = timing.min_retry_wait + http::backoff(timing, self.failures.max(1));
        or_cancel(self.cancel.as_mut(), tokio::time::sleep(wait)).await
    }

    fn keep_pace(&mut self) -> Result<(), DownloadError> {
        if self.pace.holds() {
            return Ok(());
        }
        tracing::debug!("a download is too slow to end");
        Err(DownloadError::Interrupted)
    }

    /// Asked to wait: the account's other requests wait too, as for Graph ([`http::send`]).
    fn throttled(&mut self, response: &Response) -> Result<(), DownloadError> {
        self.failures += 1;
        let timing = &self.graph.endpoints().timing;
        let wait = http::retry_after(response.headers(), SystemTime::now())
            .unwrap_or(Duration::ZERO)
            .max(http::backoff(timing, self.failures))
            .max(timing.min_retry_wait);
        tracing::debug!(
            status = response.status().as_u16(),
            wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
            "a download was asked to wait"
        );
        let throttle = &self.graph.session().inner.throttle;
        throttle.push_back(Instant::now() + wait.min(timing.max_retry_after));
        if wait > timing.max_retry_after || self.failures >= MAX_ATTEMPTS {
            return Err(Error::Throttled {
                retry_after: Some(wait),
            }
            .into());
        }
        Ok(())
    }

    async fn wait_for_throttle(&mut self) -> Result<(), DownloadError> {
        let graph = self.graph;
        let timing = &graph.endpoints().timing;
        let started = Instant::now();
        while let Some((left, wait)) = graph.session().inner.throttle.pause(timing) {
            if left > timing.max_retry_after {
                return Err(Error::Throttled {
                    retry_after: Some(left),
                }
                .into());
            }
            or_cancel(self.cancel.as_mut(), tokio::time::sleep(wait)).await?;
        }
        self.pace.ours += started.elapsed();
        Ok(())
    }

    fn client(&self) -> &'a reqwest::Client {
        &self.graph.session().inner.oauth.inner.http
    }

    /// How long the host may stay silent, before its answer and between two pieces of it.
    fn patience(&self) -> Duration {
        if self.graph.endpoints().is_test {
            Duration::from_secs(2)
        } else {
            REQUEST_TIMEOUT
        }
    }
}

fn length(piece: &Bytes) -> u64 {
    u64::try_from(piece.len()).unwrap_or(u64::MAX)
}

/// Whether `size` bytes, sent as HTML or not, can be what Graph serves for the file: an empty
/// answer and an error page are what a fault looks like, a change would not be seen without a
/// `cTag`, and soon after one the bytes may be the version before.
fn may_be_served(size: u64, html: bool, target: &Target, now: &Now) -> bool {
    let item = &now.item;
    let is_html_file = || {
        let by_type = matches!(&item.kind, ItemKind::File { mime_type: Some(mime), .. }
            if mime.to_ascii_lowercase().starts_with("text/html"));
        by_type
            || Path::new(item.name.as_str())
                .extension()
                .is_some_and(|end| {
                    end.eq_ignore_ascii_case("html") || end.eq_ignore_ascii_case("htm")
                })
    };
    (size > 0 || target.size == 0)
        && (!html || is_html_file())
        && now.version.ctag.is_some()
        && now.is_settled()
}

fn differs(
    target: &Target,
    size: Option<u64>,
    hash: Option<QuickXorHash>,
    try_later: bool,
) -> DownloadError {
    DownloadError::ContentDiffers {
        expected: Box::new(target.version.clone()),
        size,
        hash,
        try_later,
    }
}

fn changed(current: FileVersion) -> DownloadError {
    DownloadError::Changed {
        current: Box::new(current),
    }
}

/// Throttled; `509` is "Bandwidth Limit Exceeded" in Graph's list of statuses.
fn asks_to_wait(status: StatusCode) -> bool {
    matches!(status.as_u16(), 429 | 503 | 509)
}

/// A fault that another try may not meet.
fn may_pass(status: StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 500 | 502 | 504)
}

/// An error status of the content's host. Its body is not read: it is not Graph's, and may
/// quote the address.
fn host_error(status: StatusCode) -> DownloadError {
    provider(GraphErrorBody::parse(b"").details(status.as_u16())).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_host_is_told_from_a_slow_disk() {
        let limits = (Duration::from_secs(10), 100);
        let past = |bytes, ours| {
            let mut pace = Pace::new(limits);
            pace.since = Instant::now().checked_sub(Duration::from_secs(11)).unwrap();
            pace.bytes = bytes;
            pace.ours = Duration::from_secs(ours);
            pace
        };
        assert!(Pace::new(limits).holds());
        assert!(!past(99, 0).holds());
        assert!(past(100, 0).holds());
        // Ten of the eleven seconds went into writing.
        assert!(past(0, 10).holds());
        // A window that held does not carry its bytes over.
        let mut pace = past(1000, 0);
        assert!(pace.holds());
        assert_eq!(pace.bytes, 0);
    }
}
