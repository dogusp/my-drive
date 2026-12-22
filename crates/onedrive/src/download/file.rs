//! A temporary file being downloaded into, with everything it is owed.

use std::fmt;
use std::fs::File;
use std::future::Future;
use std::io::{self, Seek as _, SeekFrom};

use tokio::io::AsyncSeekExt as _;

use super::{DownloadError, Downloaded, Partial, Progress, RemoteFile};
use crate::graph::Graph;
use crate::quickxor::QuickXorHasher;

/// A temporary file and what is known of its content, kept together so that the two cannot
/// disagree. It takes any [`File`] open for reading and writing; making the file, recording,
/// syncing, naming and removing it stay the caller's.
///
/// ```no_run
/// # async fn example(graph: my_drive_onedrive::Graph, remote: my_drive_onedrive::RemoteFile<'_>, file: std::fs::File) -> Result<(), Box<dyn std::error::Error>> {
/// use my_drive_onedrive::PartialFile;
///
/// // A new file, or the one a restart left behind.
/// let mut partial = PartialFile::open(file).await?;
/// let done = partial
///     .download(&graph, remote, |_progress| {}, std::future::pending())
///     .await?; // After an error: call again, now or later.
/// let file = partial.into_file().await?;
/// file.sync_all()?;
/// assert_eq!(file.metadata()?.len(), done.size); // Then rename it into place.
/// # Ok(())
/// # }
/// ```
pub struct PartialFile {
    file: tokio::fs::File,
    partial: Partial,
}

impl PartialFile {
    /// Takes `file` as it is: what it holds is read back, whatever its cursor was, and the
    /// download goes on behind it. It is compared with the source before it counts.
    ///
    /// # Errors
    ///
    /// The file's, when it cannot be read.
    pub async fn open(mut file: File) -> io::Result<Self> {
        let read = tokio::task::spawn_blocking(move || {
            file.seek(SeekFrom::Start(0))?;
            let mut hasher = QuickXorHasher::new();
            let read = hasher.update_from_reader(&file)?;
            // Where the reading ended, also when something else was appended meanwhile.
            file.seek(SeekFrom::Start(read))?;
            Ok::<_, io::Error>((file, hasher))
        });
        let (file, hasher) = read.await.map_err(io::Error::other)??;
        Ok(Self {
            file: tokio::fs::File::from_std(file),
            partial: Partial::from_written(hasher),
        })
    }

    /// How many bytes are written.
    #[must_use]
    pub fn received(&self) -> u64 {
        self.partial.received()
    }

    /// Whether the next [`download`](Self::download) goes on from what is written. When not, it
    /// starts again from nothing: for the caller that counts
    /// [`MAX_RESTARTS`](super::MAX_RESTARTS).
    #[must_use]
    pub fn can_continue(&self) -> bool {
        self.partial.can_continue()
    }

    /// Fetches `remote` into the file, as [`Graph::download`]: from where the last call ended, or
    /// from nothing, the file emptied first, when what is written cannot be continued.
    ///
    /// # Errors
    ///
    /// [`DownloadError`]. Every one of them allows calling again; whether that makes sense is
    /// the error's to say.
    pub async fn download(
        &mut self,
        graph: &Graph,
        remote: RemoteFile<'_>,
        progress: impl FnMut(Progress) + Send,
        cancel: impl Future<Output = ()> + Send,
    ) -> Result<Downloaded, DownloadError> {
        if !self.partial.can_continue() {
            self.empty().await.map_err(DownloadError::Write)?;
        }
        let done = graph
            .download(remote, &mut self.partial, &mut self.file, progress, cancel)
            .await?;
        let length = self
            .file
            .metadata()
            .await
            .map_err(DownloadError::Write)?
            .len();
        if length != done.size {
            // Someone else wrote to it. The partial is finished, so the next call starts again.
            return Err(DownloadError::Write(io::Error::new(
                io::ErrorKind::InvalidData,
                "the temporary file is not as long as what was written to it",
            )));
        }
        Ok(done)
    }

    /// Empties the file and moves back to its start: without the second the next write would
    /// leave a hole of zeros.
    async fn empty(&mut self) -> io::Result<()> {
        self.file.set_len(0).await?;
        self.file.seek(SeekFrom::Start(0)).await?;
        self.partial = Partial::new();
        Ok(())
    }

    /// The file, once every write to it has ended.
    ///
    /// # Errors
    ///
    /// The file's, when the last write failed.
    pub async fn into_file(mut self) -> io::Result<File> {
        tokio::io::AsyncWriteExt::flush(&mut self.file).await?;
        Ok(self.file.into_std().await)
    }
}

impl fmt::Debug for PartialFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PartialFile")
            .field("partial", &self.partial)
            .finish_non_exhaustive()
    }
}
