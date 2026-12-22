//! Reading a file's content, and knowing that it stayed the same while it was read.
//!
//! A program that writes into a file through a memory map moves the file's times only with the first
//! write to each page after the system wrote that page to the disk. Every later write to it changes
//! the content and nothing else, for as long as the page waits to be written, and writing it back
//! moves no time either. So a file is first written to the disk here: from then on the next write
//! to any page moves the times again, and shows. (Not on a file system in memory, which has no disk
//! to write to; a sync root is never on one.)

use std::{
    collections::BTreeMap,
    fs::File,
    io::Write,
    os::{
        fd::{AsFd, OwnedFd},
        unix::fs::FileExt as _,
    },
    sync::{Mutex, PoisonError},
};

use rustix::{
    fs::{Mode, OFlags},
    io::Errno,
};

use crate::{
    error::{During as _, Error, Unexpected},
    item::{FileState, Identity, Stat, Synced, wait_past},
    name::{Name, RelPath},
    root::SyncRoot,
    steps::step,
    sys::{Asked, Lease},
};

/// How often a file is looked at again when it changes while it is written to the disk.
const ATTEMPTS: usize = 3;

/// How much is read at a time.
const CHUNK: usize = 128 * 1024;

/// A user's file, open for reading.
#[derive(Debug)]
pub struct LocalFile {
    file: File,
    state: FileState,
    folder: RelPath,
    name: Name,
    /// Which parts were read: where each begins and ends, none touching another.
    read: Mutex<BTreeMap<u64, u64>>,
}

impl SyncRoot {
    /// Opens the file `path` for reading; with `expected`, only when it is that file, untouched.
    /// What programs have written to it is written to the disk first (see the module's reason:
    /// without that an edit through a memory map could go unnoticed for ever).
    ///
    /// # Errors
    ///
    /// [`Error::Changed`], [`Error::NotFound`], [`Error::NotAFile`], [`Error::NotAFolder`],
    /// [`Error::OtherFileSystem`], [`Error::Denied`], [`Error::Io`].
    pub fn open_file(
        &self,
        path: &RelPath,
        expected: Option<&FileState>,
    ) -> Result<LocalFile, Error> {
        let (folder, name) = path.split().ok_or(Error::NotAFile)?;
        let dir = self.folder(&folder)?;
        match expected {
            Some(expected) => self.expect_file(&dir, &name, expected)?,
            // Looked at before it is opened: opening a device or a FIFO can do something.
            None => match self.item_at(&dir, &name)? {
                None => return Err(Error::NotFound),
                Some(item) if item.as_file().is_none() => return Err(Error::NotAFile),
                Some(_) => {}
            },
        }
        step("open a file")?;
        let file = open_regular(&dir, &name)?;
        let mut stat = Stat::of(&file).during("read a file")?;
        if stat.volume != self.tree.volume() {
            return Err(Error::OtherFileSystem);
        }
        if !stat.is_file() {
            return Err(Error::NotAFile);
        }
        let mut attempt = 0;
        let state = loop {
            let state = stat.file(self.fs_id());
            // From here on every change gets a time later than the state's.
            wait_past(state.ctime);
            step("write a file's changes to the disk")?;
            rustix::fs::fsync(&file).during("write a file to the disk")?;
            step("look at a file again")?;
            stat = Stat::of(&file).during("read a file")?;
            // The same before and after: no page got its first write in between, so none can now be
            // written to without the times moving.
            if stat.file(self.fs_id()).is_untouched(&state) {
                break state;
            }
            attempt += 1;
            if attempt == ATTEMPTS {
                return Err(Error::Changed(Unexpected::Edited));
            }
        };
        if let Some(expected) = expected
            && !state.is_untouched(expected)
        {
            return Err(Error::Changed(if state.identity == expected.identity {
                Unexpected::Edited
            } else {
                Unexpected::Other
            }));
        }
        Ok(LocalFile {
            file: file.into(),
            state,
            folder,
            name,
            read: Mutex::default(),
        })
    }

    /// Reads the whole file `path` into `hasher` and gives its state, when it stayed the same from
    /// beginning to end: the hash is then of exactly that state.
    ///
    /// # Errors
    ///
    /// [`Error::Changed`] when it changed while it was read; what [`open_file`](Self::open_file)
    /// gives; [`Error::Io`] with the error of `hasher`, which can stop it that way.
    pub fn hash_file(
        &self,
        path: &RelPath,
        expected: Option<&FileState>,
        hasher: &mut impl Write,
    ) -> Result<Synced, Error> {
        let file = self.open_file(path, expected)?;
        let read = copy(&file.file, file.state.size, hasher)?;
        if read != file.state.size {
            return Err(Error::Changed(Unexpected::Edited));
        }
        file.note(0, read);
        file.unchanged(self)
    }

    /// Keeps writers out of the file `name` in `dir`, which must be `identity`.
    pub(crate) fn lease(
        &self,
        dir: impl AsFd,
        name: &Name,
        identity: &Identity,
    ) -> Result<Asked, Error> {
        let file = match open_regular(dir, name) {
            Err(Error::Denied { .. }) => return Ok(Asked::Impossible),
            Err(Error::NotFound) => return Err(Error::Changed(Unexpected::Gone)),
            Err(Error::NotAFolder) => return Err(Error::Changed(Unexpected::Other)),
            file => file?,
        };
        let found = Stat::of(&file).during("read a file")?;
        if found.identity(self.fs_id()) != *identity {
            return Err(Error::Changed(Unexpected::Other));
        }
        Ok(Lease::ask(file))
    }
}

impl LocalFile {
    /// Its state when it was opened.
    #[must_use]
    pub fn state(&self) -> &FileState {
        &self.state
    }

    /// Reads at `offset`, as many bytes as there are up to the buffer's length: fewer only at the
    /// end of the file.
    ///
    /// # Errors
    ///
    /// [`Error::Io`].
    pub fn read_at(&self, buffer: &mut [u8], offset: u64) -> Result<usize, Error> {
        let read = read_full(&self.file, buffer, offset)?;
        self.note(offset, read as u64);
        Ok(read)
    }

    /// Notes that `length` bytes at `offset` were read.
    fn note(&self, offset: u64, length: u64) {
        if length == 0 {
            return;
        }
        let (mut from, mut to) = (offset, offset.saturating_add(length));
        let mut parts = self.read.lock().unwrap_or_else(PoisonError::into_inner);
        // Every part it touches becomes one with it, from the last one back.
        while let Some((&start, &end)) = parts.range(..=to).next_back()
            && end >= from
        {
            parts.remove(&start);
            from = from.min(start);
            to = to.max(end);
        }
        parts.insert(from, to);
    }

    fn was_read(&self) -> bool {
        let size = self.state.size;
        let parts = self.read.lock().unwrap_or_else(PoisonError::into_inner);
        size == 0
            || parts
                .first_key_value()
                .is_some_and(|(from, to)| *from == 0 && *to >= size)
    }

    /// Checks that nothing changed since it was opened and that its name still leads to it. What
    /// was read is then the content of the state this gives; an upload asks it before the provider
    /// is told to keep what was sent, and puts the state into the base once the provider has
    /// confirmed it.
    ///
    /// # Errors
    ///
    /// [`Error::NotRead`] when not all of it was read with this `LocalFile`: nobody knows then
    /// whether the rest is what was sent earlier. An upload that goes on where another run stopped
    /// reads the beginning again too, to compare its hash. [`Error::Changed`], [`Error::Io`].
    pub fn unchanged(&self, root: &SyncRoot) -> Result<Synced, Error> {
        if !self.was_read() {
            return Err(Error::NotRead);
        }
        step("check a file that was read")?;
        let now = Stat::of(&self.file).during("read a file")?;
        if !now.file(root.fs_id()).is_untouched(&self.state) {
            return Err(Error::Changed(Unexpected::Edited));
        }
        let dir = match root.folder(&self.folder) {
            Err(Error::NotFound | Error::NotAFolder) => {
                return Err(Error::Changed(Unexpected::Gone));
            }
            dir => dir?,
        };
        root.expect_file(dir, &self.name, &self.state)?;
        Ok(Synced::new(self.state))
    }
}

/// Opens the regular file `name`: never through a link, never waiting on a FIFO that took its
/// place.
pub(crate) fn open_regular(dir: impl AsFd, name: &Name) -> Result<OwnedFd, Error> {
    rustix::fs::openat(
        dir,
        name.as_os_str(),
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|errno| match errno {
        // Another program holds a lease against readers.
        Errno::AGAIN => Error::InUse,
        errno => Error::os("open a file", errno),
    })
}

fn read_full(file: &File, buffer: &mut [u8], offset: u64) -> Result<usize, Error> {
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read_at(&mut buffer[filled..], offset + filled as u64) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(Error::io("read a file", error)),
        }
    }
    Ok(filled)
}

/// Reads `file` into `sink`, stopping once it is longer than `size`: a file that grows as fast as
/// it is read would never end.
pub(crate) fn copy(file: &File, size: u64, sink: &mut impl Write) -> Result<u64, Error> {
    let mut buffer = vec![0; CHUNK];
    let mut offset = 0;
    while offset <= size {
        step("read a piece of a file")?;
        let read = read_full(file, &mut buffer, offset)?;
        if read == 0 {
            break;
        }
        sink.write_all(&buffer[..read])
            .map_err(|source| Error::Io {
                what: "hash a file",
                source,
            })?;
        offset += read as u64;
    }
    Ok(offset)
}
