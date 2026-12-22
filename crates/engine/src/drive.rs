//! The drive's side, as much of it as downloading needs. [`OneDrive`] is the real one; the trait is
//! there for the tests' stand-in.

use std::{future::Future, time::Duration};

use my_drive_onedrive as provider;
use my_drive_state::{
    Answer, DeltaItem, InvalidValue, ItemId, ItemKind, RemoteEntry, UnusableItem, UnusableReason,
};
use tokio::io::AsyncWrite;

/// How many requests about items run at a time.
pub(crate) const QUESTIONS_AT_A_TIME: usize = 4;

/// Why the drive cannot be asked now. None of these says anything about a file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum DriveError {
    /// It cannot be reached.
    #[error("the drive cannot be reached")]
    Offline,
    /// It asks to wait.
    #[error("the drive asks to wait")]
    Throttled(Option<Duration>),
    /// The account has to sign in again.
    #[error("the account has to sign in again")]
    SignInAgain,
    /// Any other failure, with what was said.
    #[error("the drive failed: {0}")]
    Failed(String),
}

/// A file to fetch.
#[derive(Debug, Clone)]
pub struct Wanted {
    /// Its id.
    pub item: ItemId,
    /// The version wanted, and no other.
    pub version: provider::FileVersion,
    /// The hash of another, older version that is here ([`provider::RemoteFile::held`]).
    pub held: Option<provider::QuickXorHash>,
}

/// What was fetched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fetched {
    /// Bytes written in all.
    pub size: u64,
    /// Their hash.
    pub hash: provider::QuickXorHash,
}

/// Why a file was not fetched.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FetchError {
    /// It was called off.
    #[error("called off")]
    Cancelled,
    /// Another version is there now, or none: the change feed will tell.
    #[error("the file changed on the drive")]
    Changed,
    /// The drive does not give it, and asking again does not help.
    #[error("the drive refuses to give the file")]
    Refused,
    /// What is sent is not the file. With `try_later` that may pass.
    #[error("what the drive sends is not the file it lists")]
    Differs {
        /// Whether waiting may help.
        try_later: bool,
    },
    /// What is written cannot be gone on with: start again from nothing.
    #[error("the partial file cannot be continued")]
    StartAgain,
    /// The writer failed.
    #[error("the file could not be written")]
    Write,
    /// The connection kept breaking.
    #[error("the download kept being interrupted")]
    Interrupted,
    /// The drive cannot be asked now.
    #[error(transparent)]
    Drive(#[from] DriveError),
}

/// The drive a root is synced with. Every call can be dropped at any await.
pub trait Drive: Send + Sync + 'static {
    /// Asks for one item by its id. [`Answer::NotFound`] is proof that it is gone, and is given for
    /// nothing less.
    fn ask(&self, item: &ItemId) -> impl Future<Output = Result<Answer, DriveError>> + Send;

    /// Writes what is missing of a file to `writer`, from [`provider::Partial::received`] on, and
    /// checks the whole.
    fn fetch<W>(
        &self,
        file: &Wanted,
        partial: &mut provider::Partial,
        writer: &mut W,
        progress: impl FnMut(u64) + Send,
        cancel: impl Future<Output = ()> + Send,
    ) -> impl Future<Output = Result<Fetched, FetchError>> + Send
    where
        W: AsyncWrite + Unpin + Send;
}

/// A drive of a Microsoft account.
#[derive(Debug, Clone)]
pub struct OneDrive {
    graph: provider::Graph,
    drive: provider::DriveId,
}

impl OneDrive {
    /// The drive `drive`, reached as `graph` is signed in.
    #[must_use]
    pub fn new(graph: provider::Graph, drive: provider::DriveId) -> Self {
        Self { graph, drive }
    }
}

fn failure(error: provider::Error) -> DriveError {
    match error {
        provider::Error::Offline { .. } => DriveError::Offline,
        provider::Error::Throttled { retry_after } => DriveError::Throttled(retry_after),
        provider::Error::SignInAgain { .. } | provider::Error::AccountMismatch => {
            DriveError::SignInAgain
        }
        other => DriveError::Failed(other.to_string()),
    }
}

fn unusable_id(_: impl std::error::Error) -> DriveError {
    DriveError::Failed("an id cannot be used".to_owned())
}

impl Drive for OneDrive {
    async fn ask(&self, item: &ItemId) -> Result<Answer, DriveError> {
        let id = provider::ItemId::new(item.as_str()).map_err(unusable_id)?;
        match self.graph.item(&self.drive, &id).await.map_err(failure)? {
            provider::ItemAnswer::Gone(_) => Ok(Answer::NotFound),
            provider::ItemAnswer::Present(item) => present(*item),
            provider::ItemAnswer::Unusable(item) => unusable(*item),
        }
        .map_err(|error: InvalidValue| unusable_id(error))
    }

    async fn fetch<W>(
        &self,
        file: &Wanted,
        partial: &mut provider::Partial,
        writer: &mut W,
        mut progress: impl FnMut(u64) + Send,
        cancel: impl Future<Output = ()> + Send,
    ) -> Result<Fetched, FetchError>
    where
        W: AsyncWrite + Unpin + Send,
    {
        let id = provider::ItemId::new(file.item.as_str()).map_err(unusable_id)?;
        let wanted = provider::RemoteFile {
            drive: &self.drive,
            item: &id,
            version: &file.version,
            held: file.held,
        };
        self.graph
            .download(
                wanted,
                partial,
                writer,
                |so_far| progress(so_far.received),
                cancel,
            )
            .await
            .map(|done| Fetched {
                size: done.size,
                hash: done.hash,
            })
            .map_err(|error| match error {
                provider::DownloadError::Cancelled => FetchError::Cancelled,
                provider::DownloadError::Changed { .. } | provider::DownloadError::Gone => {
                    FetchError::Changed
                }
                provider::DownloadError::Refused { .. } => FetchError::Refused,
                provider::DownloadError::ContentDiffers { try_later, .. } => {
                    FetchError::Differs { try_later }
                }
                provider::DownloadError::PartialUnusable => FetchError::StartAgain,
                provider::DownloadError::Write(_) => FetchError::Write,
                provider::DownloadError::Interrupted => FetchError::Interrupted,
                provider::DownloadError::Provider(error) => FetchError::Drive(failure(error)),
                _ => FetchError::Drive(DriveError::Failed("an unknown answer".to_owned())),
            })
    }
}

fn id(id: &provider::ItemId) -> Result<ItemId, InvalidValue> {
    ItemId::new(id.as_str())
}

fn present(item: provider::DriveItem) -> Result<Answer, InvalidValue> {
    let kind = match &item.kind {
        provider::ItemKind::Root => ItemKind::Root,
        provider::ItemKind::Folder { .. } => ItemKind::Folder,
        provider::ItemKind::File { .. } => ItemKind::File,
        provider::ItemKind::Package { .. } => ItemKind::Package,
        provider::ItemKind::Shortcut(_) => ItemKind::Shortcut,
        _ => ItemKind::Unknown,
    };
    Ok(Answer::Item(DeltaItem::Present(RemoteEntry {
        id: id(&item.id)?,
        parent: match &item.parent {
            Some(parent) if kind != ItemKind::Root => Some(id(&parent.id)?),
            _ => None,
        },
        name: item.name.as_str().to_owned(),
        hash: match &item.kind {
            provider::ItemKind::File { hash, .. } => hash.known().map(|hash| hash.to_string()),
            _ => None,
        },
        kind,
        size: item.size,
        etag: item.etag,
        ctag: item.ctag,
        modified_ms: item.modified.map(provider::Timestamp::unix_millis),
    })))
}

fn unusable(item: provider::UnusableItem) -> Result<Answer, InvalidValue> {
    Ok(Answer::Item(DeltaItem::Unusable(UnusableItem {
        id: id(&item.id)?,
        reason: match item.reason {
            provider::UnusableReason::NoParent => UnusableReason::NoParent,
            provider::UnusableReason::InvalidParent => UnusableReason::InvalidParent,
            provider::UnusableReason::OwnParent => UnusableReason::OwnParent,
            provider::UnusableReason::OtherDrive => UnusableReason::OtherDrive,
            _ => UnusableReason::Name,
        },
        name: item.name,
        parent: item.parent.as_ref().map(id).transpose()?,
    })))
}
