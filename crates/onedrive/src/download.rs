//! Fetching a file's content (ARCHITECTURE §5, "Downloads").
//!
//! [`Graph::download`] writes the bytes of one version of a file to a writer, and says "done" only
//! when they are that version's: their number is the version's size and their `QuickXorHash` is
//! Graph's. When Graph has no usable hash, or serves something else than it describes, the
//! answer says so ([`Checked`]).
//!
//! # What the caller does with the partial file
//!
//! [`PartialFile`] does all of this for a [`std::fs::File`], and is the way to use this module; what
//! follows is for a caller with a writer of its own. The bytes go in order to the end of whatever
//! the writer is; it is never moved, cut, synced, renamed or deleted here. The caller:
//!
//! - gives a writer standing at byte [`Partial::received`] of a temporary file of its own, never
//!   the user's file;
//! - after `Ok`, checks that the file's length is [`Downloaded::size`], syncs it, and only then
//!   renames it into place;
//! - after an error, asks [`Partial::can_continue`], and nothing else: `true` means that the same
//!   [`Partial`] and writer go on, now or later; `false` means cutting the file to nothing, moving
//!   the writer back to its start (cutting alone would leave a hole) and [`Partial::new`];
//! - after a restart, or after dropping the call's future before it ended, reads the temporary
//!   file from its start through a [`QuickXorHasher`] and goes on with [`Partial::from_written`],
//!   the writer at the end of what was read. Bytes a crash damaged are found by the hash at the
//!   end, or, without one, by comparing them with the source again;
//! - starts one version of a file again at most [`MAX_RESTARTS`] times, then reports the file and
//!   waits for the item to change.

mod answer;
mod file;
mod transfer;

use std::fmt;
use std::future::Future;
use std::io;
use std::pin::pin;

use tokio::io::AsyncWrite;

use crate::error::{Error, ProviderDetails};
use crate::graph::Graph;
use crate::items::{DriveId, DriveItem, FileHash, ItemId, ItemKind};
use crate::quickxor::{QuickXorHash, QuickXorHasher};

#[cfg(feature = "fuzzing")]
pub(crate) use answer::fuzz as fuzz_answer;
pub use file::PartialFile;
use transfer::{Transfer, or_cancel};

/// The most files one account fetches at a time.
pub const MAX_CONCURRENT_DOWNLOADS: usize = 4;

/// How often one version of a file is started again from nothing at most, for the caller that
/// counts: after that the source keeps giving pieces that do not make up the file, and asking on
/// would fetch it for ever.
pub const MAX_RESTARTS: u32 = 3;

/// One version of a file: what Graph says of its content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileVersion {
    /// Its size in bytes.
    pub size: Option<u64>,
    /// Its `QuickXorHash`, or why there is none.
    pub hash: FileHash,
    /// Its `eTag`: changes with the content or the metadata.
    pub etag: Option<String>,
    /// Its `cTag`: changes with the content.
    pub ctag: Option<String>,
}

impl FileVersion {
    /// The version `item` describes; `None` unless it is a file.
    #[must_use]
    pub fn of(item: &DriveItem) -> Option<Self> {
        let ItemKind::File { hash, .. } = &item.kind else {
            return None;
        };
        Some(Self {
            size: item.size,
            hash: *hash,
            etag: item.etag.clone(),
            ctag: item.ctag.clone(),
        })
    }

    /// Whether both are known to be the same content. Two known sizes that differ are not;
    /// then the first of the hash, the `cTag` and the `eTag` that both have decides. With none
    /// of them the answer is `false`: not known to be the same.
    #[must_use]
    pub fn same_content(&self, other: &Self) -> bool {
        if let (Some(a), Some(b)) = (self.size, other.size)
            && a != b
        {
            return false;
        }
        if let (Some(a), Some(b)) = (self.hash.known(), other.hash.known()) {
            return a == b;
        }
        if let (Some(a), Some(b)) = (&self.ctag, &other.ctag) {
            return a == b;
        }
        matches!((&self.etag, &other.etag), (Some(a), Some(b)) if a == b)
    }
}

/// The file to fetch, and the version of it that is wanted.
#[derive(Clone, Copy, Debug)]
pub struct RemoteFile<'a> {
    /// The drive it is in.
    pub drive: &'a DriveId,
    /// Its id.
    pub item: &'a ItemId,
    /// The version wanted. A download never gives another one.
    pub version: &'a FileVersion,
    /// The hash of the bytes the caller holds of **another**, earlier version of the file, if any:
    /// after a [`Checked::AsServed`] download the hash of what was served. Bytes that Graph does
    /// not describe and that have this hash are the old version, sent by a host that is behind,
    /// and are refused. When the version wanted is the one already held, leave it out.
    pub held: Option<QuickXorHash>,
}

/// What of a file has been written so far, and of which version. It is kept across calls to
/// [`Graph::download`], which go on where it ends; the module documentation says what the caller
/// owes the file behind it. There is one for each file being written, so it cannot be cloned.
pub struct Partial {
    /// Everything written.
    hasher: QuickXorHasher,
    /// The version it was fetched as; `None` when that is not known.
    version: Option<FileVersion>,
    /// The host's strong `ETag` for those bytes.
    source_tag: Option<String>,
    /// Whether every byte is known to come from the same content of the host: one answer, answers
    /// with the same strong tag, or a comparison with the whole.
    one_source: bool,
    /// What to ask the host for.
    next: Next,
    state: State,
}

/// What to ask the host for next.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    /// What is missing, as a range.
    Rest,
    /// The whole content, its start to be compared with what is written: a range of it cannot be
    /// trusted to continue the partial.
    Whole,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    /// The writer holds exactly the bytes counted, and nothing says that they are wrong.
    Good,
    /// The bytes are wrong, or the writer may hold something else than is counted.
    Damaged,
    /// The download is finished.
    Finished,
}

impl Partial {
    /// Nothing written yet.
    #[must_use]
    pub fn new() -> Self {
        Self::from_written(QuickXorHasher::new())
    }

    /// The bytes a temporary file holds, read back from it through `hasher`.
    #[must_use]
    pub fn from_written(hasher: QuickXorHasher) -> Self {
        Self {
            one_source: hasher.byte_count() == 0,
            hasher,
            version: None,
            source_tag: None,
            next: Next::Rest,
            state: State::Good,
        }
    }

    /// How many bytes are written.
    #[must_use]
    pub fn received(&self) -> u64 {
        self.hasher.byte_count()
    }

    /// Whether a download can go on from here: the one question to ask after an error. `false`
    /// once a write failed or was cut off, the bytes turned out wrong, or the download finished.
    #[must_use]
    pub fn can_continue(&self) -> bool {
        self.state == State::Good
    }
}

impl Default for Partial {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Partial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Partial")
            .field("received", &self.received())
            .field("can_continue", &self.can_continue())
            .finish_non_exhaustive()
    }
}

/// How far a download is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    /// Bytes written, those of earlier calls included.
    pub received: u64,
    /// How many there will be.
    pub total: u64,
}

/// A finished download.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Downloaded {
    /// Bytes written in all: what the temporary file's length has to be.
    pub size: u64,
    /// Their hash, computed here.
    pub hash: QuickXorHash,
    /// What the bytes were checked against.
    pub checked: Checked,
}

/// What a finished download was checked against.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Checked {
    /// Size and hash, both Graph's.
    Hash,
    /// The size only: Graph gives no hash for the file. The file did not change while it was
    /// fetched, by its tags.
    SizeOnlyHashMissing,
    /// The size only, as above: Graph gave a hash that is not one.
    SizeOnlyHashMalformed,
    /// Not checked against Graph's size and hash: the bytes are **not** what Graph describes. They are
    /// what it serves for the file, twice the same, at least an hour after the file last changed.
    /// Known for
    /// protected files, some old Office files and Live Photos (`.heic`, of which only the still
    /// picture is sent). ARCHITECTURE §5, "Files served otherwise than described", has the
    /// engine's duties; the first is never to upload the file because the two differ.
    AsServed {
        /// What Graph says of the file.
        described: Box<FileVersion>,
        /// How many bytes it serves.
        served_size: u64,
        /// Their hash.
        served_hash: QuickXorHash,
    },
}

/// Why Graph does not give a file's content.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Refusal {
    /// Microsoft found malware in it (`malwareDetected`).
    Malware,
    /// The item has no content of its own: a folder, a package such as a `OneNote` notebook, or
    /// a shortcut to another drive's item.
    NotAFile,
    /// The account may see the file but not download it (`403`).
    AccessDenied,
}

/// Why a download did not finish. Whether the partial may be continued is
/// [`Partial::can_continue`]'s to say.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DownloadError {
    /// The caller cancelled.
    #[error("the download was cancelled")]
    Cancelled,
    /// Another version of the file is there now (or it cannot be shown to be the same one). The
    /// bytes so far belong to neither for certain: start again with `current`.
    #[error("the file changed on the server")]
    Changed {
        /// The version that is there now.
        current: Box<FileVersion>,
    },
    /// The item is gone, with the proof [`Graph::item`] asks for.
    #[error("the file is no longer in the drive")]
    Gone,
    /// Graph does not give the content; asking again does not help.
    #[error("the provider refused to give the file's content")]
    Refused {
        /// Why.
        refusal: Refusal,
        /// Microsoft's answer, when it sent one.
        details: Option<Box<ProviderDetails>>,
    },
    /// The file did not change, and yet what is sent for it is not what Graph says it is, nor
    /// something that could be shown to be what Graph always serves for it
    /// ([`Checked::AsServed`]). The bytes are not the file. `try_later` says what to do.
    #[error("the content the provider sent does not match its own description of the file")]
    ContentDiffers {
        /// What Graph says.
        expected: Box<FileVersion>,
        /// How many bytes were sent or announced, when that is what differs.
        size: Option<u64>,
        /// The hash of what was sent, when that is what differs.
        hash: Option<QuickXorHash>,
        /// Whether waiting may help. `true`: the content's host may be behind Graph, because the
        /// file changed less than an hour ago by Graph's clock (or that cannot be told), or
        /// because the bytes are those of [`RemoteFile::held`]; try again in an hour, then ever
        /// more rarely. `false`: report the file, and try again when the item changes.
        try_later: bool,
    },
    /// What is written is not the start of this version, was cut off in a write, or belongs to a
    /// finished download. Start again from nothing, at most [`MAX_RESTARTS`] times for one version.
    #[error("the partial file cannot be continued")]
    PartialUnusable,
    /// The connection kept breaking or stalling, answers kept ending early, or bytes came so
    /// slowly that the download would not end.
    #[error("the download kept being interrupted")]
    Interrupted,
    /// The writer failed (a full disk, for example).
    #[error("the downloaded bytes could not be written")]
    Write(#[source] io::Error),
    /// Any error of a provider call ([`Error::Offline`], [`Error::Throttled`],
    /// [`Error::SignInAgain`], …).
    #[error(transparent)]
    Provider(#[from] Error),
}

impl DownloadError {
    /// Whether the error says nothing against the bytes written so far.
    fn spares_partial(&self) -> bool {
        matches!(
            self,
            Self::Cancelled | Self::Interrupted | Self::Provider(_)
        )
    }
}

impl Graph {
    /// Writes `file`'s content from byte [`Partial::received`] on to `writer`, and checks the
    /// whole of it. `Ok` means that the writer holds exactly the wanted version, flushed (not
    /// synced to the disk); [`Checked`] says how that is known. [`PartialFile::download`] is this
    /// with a temporary file looked after.
    ///
    /// Broken connections, answers cut short, throttling, server errors and an expired address
    /// are met here, going on from the last byte written; bytes of two versions are never
    /// joined, also when `partial` was begun as another version than `file.version`. `progress` is
    /// called after every piece (at most a few hundred kilobytes), on this task: it must be quick.
    /// The download stops when `cancel` completes ([`std::future::pending`] for never), though not
    /// in the middle of a write.
    ///
    /// At most [`MAX_CONCURRENT_DOWNLOADS`] run at a time for one account; others wait their turn.
    /// The memory it takes does not depend on the file's size.
    ///
    /// # Errors
    ///
    /// [`DownloadError`]; [`Partial::can_continue`] says what to do with the partial file.
    pub async fn download<W>(
        &self,
        file: RemoteFile<'_>,
        partial: &mut Partial,
        writer: &mut W,
        progress: impl FnMut(Progress) + Send,
        cancel: impl Future<Output = ()> + Send,
    ) -> Result<Downloaded, DownloadError>
    where
        W: AsyncWrite + Unpin + Send + ?Sized,
    {
        if !partial.can_continue() {
            return Err(DownloadError::PartialUnusable);
        }
        let mut cancel = pin!(cancel);
        // The semaphore is never closed; were it, the download would go without a permit.
        let _permit = or_cancel(cancel.as_mut(), self.session().inner.transfers.acquire())
            .await?
            .ok();
        let mut transfer = Transfer::new(self, file, partial, writer, progress, cancel);
        let mut result = transfer.run().await;
        // A buffering writer (`tokio::fs::File`) reports a failed write only now, and the partial
        // must not count bytes that never arrived. An error that is already there is the one to
        // tell.
        if (result.is_ok() || transfer.partial.can_continue())
            && let Err(error) = transfer.flush().await
        {
            tracing::debug!(%error, "a download's last bytes could not be written");
            if result.is_ok() {
                result = Err(error);
            }
        }
        match &result {
            Ok(_) => {
                partial.state = State::Finished;
                tracing::debug!(item = file.item.as_str(), "downloaded a file");
            }
            Err(error) => {
                if !error.spares_partial() {
                    partial.state = State::Damaged;
                }
                tracing::debug!(
                    item = file.item.as_str(),
                    received = partial.received(),
                    %error,
                    "a download stopped"
                );
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(
        size: Option<u64>,
        hash: Option<u8>,
        ctag: Option<&str>,
        etag: Option<&str>,
    ) -> FileVersion {
        FileVersion {
            size,
            hash: hash.map_or(FileHash::Missing, |byte| {
                FileHash::Known(QuickXorHash::from_bytes([byte; 20]))
            }),
            etag: etag.map(str::to_owned),
            ctag: ctag.map(str::to_owned),
        }
    }

    #[test]
    fn versions_compare_by_the_best_both_have() {
        let base = version(Some(5), Some(1), Some("c1"), Some("e1"));
        for (other, same) in [
            (version(Some(5), Some(1), Some("c2"), Some("e2")), true),
            (version(Some(6), Some(1), Some("c1"), Some("e1")), false),
            (version(Some(5), Some(2), Some("c1"), Some("e1")), false),
            (version(Some(5), None, Some("c1"), Some("e2")), true),
            (version(Some(5), None, Some("c2"), Some("e1")), false),
            (version(Some(5), None, None, Some("e1")), true),
            (version(Some(5), None, None, Some("e2")), false),
            (version(None, None, Some("c1"), None), true),
            (version(Some(5), None, None, None), false),
        ] {
            assert_eq!(base.same_content(&other), same, "{other:?}");
            assert_eq!(other.same_content(&base), same, "{other:?}");
        }
    }

    #[test]
    fn a_malformed_hash_is_never_equal() {
        let mut one = version(Some(5), None, None, None);
        one.hash = FileHash::Malformed;
        assert!(!one.same_content(&one.clone()));
    }
}
