//! Writing a download so that the name always shows a whole file, the old or the new one, and an
//! edit made at the last moment is never lost.
//!
//! The steps, each to be recorded by the engine before it runs:
//!
//! 1. A [`TempName`] is made and recorded; [`SyncRoot::create_temp`] makes the file, and its
//!    [`TempRecord`] is recorded before anything is written to it.
//! 2. The content is written, then [`TempFile::finish`] reads it back, compares its hash and seals
//!    it: the record now holds its final size and time ([`TempRecord::sealed`]) and is recorded
//!    again, before the next step. Without them nobody could tell after a crash whether the user
//!    has edited the file since it got its name.
//! 3. [`SyncRoot::place`] gives it a name nothing has, or [`SyncRoot::replace`] exchanges it with
//!    the file that has the name.
//! 4. After a replacement the old file is under the temporary name ([`Displaced`]): to the trash
//!    with it ([`SyncRoot::trash_displaced`](crate::SyncRoot::trash_displaced)), or beside the new
//!    one as a conflict copy ([`SyncRoot::keep_displaced`]): when it is not as expected, and when
//!    the trash does not take it. The exchange is never undone: a file that was ever under one of
//!    the user's names may hold an edit, and is never deleted.
//!
//! After a crash, or an error from steps 3 and 4, [`SyncRoot::recover`] says where it stopped.

use std::{
    fs::File,
    io::{self, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::fs::FileExt as _,
    },
};

use rustix::{
    fs::{AtFlags, Gid, Mode, OFlags, Timespec, Timestamps, XattrFlags},
    io::Errno,
};

use crate::{
    change::Moved,
    error::{During as _, Error, Unexpected},
    item::{Expected, FileState, Identity, Item, Stat, Synced, Timestamp, proc_path},
    name::{Name, RelPath, TempName},
    read::copy,
    root::{SyncRoot, exchange, rename_new},
    steps::step,
    sys::Asked,
};

/// Free space left to other programs: a hundredth of the disk, at most this much.
const RESERVE: u64 = 1 << 30;

/// The size and modification time a checked file was given, the last before it can get a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sealed {
    /// Its size in bytes.
    pub size: u64,
    /// Its modification time, as the file system kept it.
    pub mtime: Timestamp,
}

/// A temporary file as the state database keeps it: what tells ours from a user's file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TempRecord {
    /// The folder it is in: the one its content is for.
    pub folder: RelPath,
    /// Who that folder is: the user may rename it meanwhile
    /// ([`SyncRoot::found_temp`](crate::SyncRoot::found_temp)).
    pub folder_identity: Identity,
    /// Its name.
    pub name: TempName,
    /// Who it is.
    pub identity: Identity,
    /// Its final size and time, once its content was checked.
    pub sealed: Option<Sealed>,
}

/// A temporary file being written. Dropping it leaves the file: it is resumed or discarded by its
/// record.
#[derive(Debug)]
pub struct TempFile {
    file: File,
    /// Never sealed.
    record: TempRecord,
}

/// A temporary file whose content was checked and written to the disk. It is held open for reading
/// only: under its final name it must not look as if a program were writing to it
/// ([`Error::InUse`]), not even for as long as this is kept.
#[derive(Debug)]
pub struct ReadyFile {
    file: File,
    record: TempRecord,
    sealed: Sealed,
}

/// The content that was announced, compared with what was written.
pub trait ContentCheck {
    /// The next piece of the content.
    fn update(&mut self, piece: &[u8]);
    /// Whether all the pieces together are what was announced.
    fn matches(self) -> bool;
}

/// For content the provider gives no hash of: only its size is compared.
#[derive(Debug, Clone, Copy, Default)]
pub struct SizeOnly;

impl ContentCheck for SizeOnly {
    fn update(&mut self, _piece: &[u8]) {}

    fn matches(self) -> bool {
        true
    }
}

/// Whether what a replacement displaced is the file the caller expected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AsExpected {
    /// It is, unchanged, and nobody was about to write to it: it can go to the trash.
    Yes,
    /// The user saved something at the last moment, or a program is about to: it has to be kept
    /// beside the new file.
    No,
    /// Nobody said what was expected ([`SyncRoot::recover`]): keep it beside the new file too.
    Unknown,
}

/// What had the name before a replacement, now under the temporary name. It is the user's: it goes
/// to the trash or becomes a conflict copy, and is never deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Displaced {
    /// The folder it is in.
    pub folder: RelPath,
    /// Who that folder is.
    pub folder_identity: Identity,
    /// The temporary name it has now.
    pub name: TempName,
    /// What it is now.
    pub item: Item,
    /// Whether it is what the caller expected.
    pub as_expected: AsExpected,
}

/// A download that has its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Placed {
    /// The file as my-drive wrote it: for the base, also when it was touched since. Compared with
    /// it, the next scan finds the user's edit.
    pub synced: Synced,
    /// The user has already edited, replaced, moved or removed it: the folder has to be scanned
    /// again.
    pub touched: bool,
}

/// A replacement that was done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replaced {
    /// The new file.
    pub new: Placed,
    /// What had the name.
    pub previous: Displaced,
    /// Tags and other extended attributes, or the group, could not be copied to the new file (the
    /// old one still has them).
    pub attributes_lost: bool,
}

/// Where a download that was interrupted stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recovered {
    /// The temporary file is there, not yet under the name: resume or discard it.
    NotPlaced(FileState),
    /// The new file is under the name as it was written, and nothing is left to do.
    Placed(Synced),
    /// The new file is under the name, and the user has edited it since. With what was written,
    /// for the base; `None` when the record was not sealed, and so says nothing about the content:
    /// both sides count as changed.
    PlacedThenEdited(Option<Synced>),
    /// The exchange happened: what had the name waits under the temporary name. Never for a record
    /// that was not sealed: nothing is exchanged before the seal is recorded, so what has the
    /// temporary name then is not from here.
    Exchanged {
        /// The new file, when the name still leads to it.
        new: Option<Placed>,
        /// What had the name.
        previous: Displaced,
    },
    /// Neither name leads to our file. That proves nothing: the user may have renamed the folder,
    /// and what had the name may wait there under the temporary name. Keep the record until a
    /// scan of the whole root says it can go ([`Scanned::closes`](crate::Scanned::closes)); when
    /// the scan meets the temporary name, ask [`SyncRoot::found_temp`].
    NotFound,
}

impl TempRecord {
    fn displaced(&self, item: Item, as_expected: AsExpected) -> Displaced {
        Displaced {
            folder: self.folder.clone(),
            folder_identity: self.folder_identity,
            name: self.name.clone(),
            item,
            as_expected,
        }
    }

    /// The new file, when `now`, which has its name, may be it.
    fn placed(sealed: Sealed, identity: Identity, now: Option<Item>) -> Placed {
        match now {
            Some(Item::File(state))
                if state.identity == identity
                    && (state.size, state.mtime) == (sealed.size, sealed.mtime) =>
            {
                Placed {
                    synced: Synced::new(state),
                    touched: false,
                }
            }
            now => Placed {
                synced: Synced::new(FileState {
                    identity,
                    size: sealed.size,
                    mtime: sealed.mtime,
                    // No file has it, so this state never passes for what is there.
                    ctime: Timestamp::default(),
                    mode: now
                        .and_then(|item| item.as_file().map(|state| state.mode))
                        .unwrap_or(0o600),
                    links: 1,
                }),
                touched: true,
            },
        }
    }
}

impl SyncRoot {
    /// Creates the empty temporary file `name`, which the caller has recorded, in `folder`: the
    /// folder its content is for, so that the final rename stays in one folder. Only the user can
    /// read it until it is placed. `size` is how large it will be, to say at once when the disk
    /// has no room for it.
    ///
    /// Record the [`TempFile::record`] before writing: a file that holds something and has no
    /// record is never removed.
    ///
    /// # Errors
    ///
    /// [`Error::NoSpace`], [`Error::NotFound`] when the folder is gone, [`Error::NotAFolder`],
    /// [`Error::OtherFileSystem`], [`Error::Denied`], [`Error::ReadOnly`], [`Error::Io`].
    pub fn create_temp(
        &self,
        folder: &RelPath,
        name: TempName,
        size: Option<u64>,
    ) -> Result<TempFile, Error> {
        let dir = self.folder(folder)?;
        expect_room(&dir, size.unwrap_or(0))?;
        let folder_identity = self.identity_of(&dir)?;
        step("create a temporary file")?;
        let file = rustix::fs::openat(
            &dir,
            name.as_name().as_os_str(),
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .during("create a temporary file")?;
        let identity = self.identity_of(&file)?;
        Ok(TempFile {
            file: file.into(),
            record: TempRecord {
                folder: folder.clone(),
                folder_identity,
                name,
                identity,
                sealed: None,
            },
        })
    }

    fn identity_of(&self, fd: impl AsFd) -> Result<Identity, Error> {
        Ok(Stat::of(fd)
            .during("read an open item")?
            .identity(self.fs_id()))
    }

    /// The folder `path`, when it is still the folder `identity`. A folder the user has moved is
    /// [`Unexpected::Gone`] from there.
    pub(crate) fn same_folder(
        &self,
        path: &RelPath,
        identity: &Identity,
    ) -> Result<OwnedFd, Error> {
        let dir = match self.folder(path) {
            Err(Error::NotFound) => return Err(Error::Changed(Unexpected::Gone)),
            dir => dir?,
        };
        if self.identity_of(&dir)? == *identity {
            Ok(dir)
        } else {
            Err(Error::Changed(Unexpected::Gone))
        }
    }

    fn folder_of(&self, record: &TempRecord) -> Result<OwnedFd, Error> {
        self.same_folder(&record.folder, &record.folder_identity)
    }

    /// The record of a temporary file, once a scan has met its name in `folder`: the user has
    /// moved it, or a folder it is in. With the new record everything goes on as before.
    ///
    /// # Errors
    ///
    /// [`Error::Changed`] when the name is not there; [`Error::NotFound`], [`Error::NotAFolder`],
    /// [`Error::Denied`], [`Error::Io`].
    pub fn found_temp(&self, record: &TempRecord, folder: &RelPath) -> Result<TempRecord, Error> {
        let dir = self.folder(folder)?;
        if self.item_at(&dir, record.name.as_name())?.is_none() {
            return Err(Error::Changed(Unexpected::Gone));
        }
        Ok(TempRecord {
            folder: folder.clone(),
            folder_identity: self.identity_of(&dir)?,
            ..record.clone()
        })
    }

    /// Opens a recorded temporary file again, to go on writing it. Its record is then no longer
    /// sealed: record it again.
    ///
    /// # Errors
    ///
    /// [`Error::Changed`] when it is gone or its name leads to something else.
    pub fn resume_temp(&self, record: &TempRecord) -> Result<TempFile, Error> {
        let dir = match self.folder_of(record) {
            Err(Error::NotAFolder) => return Err(Error::Changed(Unexpected::Gone)),
            dir => dir?,
        };
        self.expect_temp(&dir, record)?;
        let file = rustix::fs::openat(
            &dir,
            record.name.as_name().as_os_str(),
            OFlags::RDWR | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .during("open a temporary file")?;
        if self.identity_of(&file)? != record.identity {
            return Err(Error::Changed(Unexpected::Other));
        }
        Ok(TempFile {
            file: file.into(),
            record: TempRecord {
                sealed: None,
                ..record.clone()
            },
        })
    }

    /// The temporary file, when it is as `record` says: once sealed, nobody has written to it.
    fn expect_temp(&self, dir: impl AsFd, record: &TempRecord) -> Result<FileState, Error> {
        match self.item_at(dir, record.name.as_name())? {
            None => Err(Error::Changed(Unexpected::Gone)),
            Some(Item::File(state)) if state.identity == record.identity => {
                let as_sealed = record
                    .sealed
                    .is_none_or(|sealed| (state.size, state.mtime) == (sealed.size, sealed.mtime));
                if as_sealed {
                    Ok(state)
                } else {
                    Err(Error::Changed(Unexpected::Edited))
                }
            }
            Some(_) => Err(Error::Changed(Unexpected::Other)),
        }
    }

    /// Removes a recorded temporary file; whether there was one. After an exchange its name leads
    /// to the user's file, whose identity is not the record's: that one is never removed.
    ///
    /// # Errors
    ///
    /// [`Error::Changed`] when the name leads to something else than the recorded file, somebody
    /// has written to it since it was sealed, or its folder is not there any more (keep the record:
    /// a scan may meet it elsewhere); [`Error::Denied`], [`Error::Io`].
    pub fn discard_temp(&self, record: &TempRecord) -> Result<bool, Error> {
        let dir = self.folder_of(record)?;
        match self.expect_temp(&dir, record) {
            Err(Error::Changed(Unexpected::Gone)) => Ok(false),
            Err(error) => Err(error),
            Ok(_) => remove(&dir, &record.name).map(|()| true),
        }
    }

    /// Removes a temporary file of which only the name was recorded, when the program stopped
    /// before its identity was: it is then still empty. One that holds something is left alone.
    ///
    /// # Errors
    ///
    /// As for [`discard_temp`](Self::discard_temp).
    pub fn discard_empty_temp(&self, folder: &RelPath, name: &TempName) -> Result<bool, Error> {
        let dir = match self.folder(folder) {
            Err(Error::NotFound) => return Err(Error::Changed(Unexpected::Gone)),
            dir => dir?,
        };
        match self.item_at(&dir, name.as_name())? {
            None => Ok(false),
            Some(Item::File(state)) if state.size == 0 && state.links == 1 => {
                remove(&dir, name).map(|()| true)
            }
            Some(_) => Err(Error::Changed(Unexpected::Other)),
        }
    }

    /// Gives a downloaded file the name `name`, which nothing has. It gets the permissions any new
    /// file of the user's gets there, and is never executable. Its sealed
    /// [`record`](ReadyFile::record) has to be in the database first.
    ///
    /// # Errors
    ///
    /// [`Error::Occupied`] when something has the name, [`Error::Changed`] when the temporary file
    /// is not as it was checked or its folder was moved, [`Error::Name`], [`Error::NotFound`],
    /// [`Error::NoSpace`], [`Error::Denied`]: then nothing got the name. After [`Error::Io`], ask
    /// [`recover`](Self::recover); when the file was not placed, discard it and download it again,
    /// since the disk may have failed to take its content.
    pub fn place(&self, ready: &ReadyFile, name: &Name) -> Result<Placed, Error> {
        refuse_ours(name)?;
        let dir = self.folder_of(&ready.record)?;
        if self.item_at(&dir, name)?.is_some() {
            return Err(Error::Occupied);
        }
        step("give a new file its permissions")?;
        access_of_a_new_file(&dir, &ready.file)?;
        self.prepare(&dir, ready)?;
        step("place a new file")?;
        rename_new(&dir, ready.record.name.as_name(), &dir, name.as_os_str())
            .map_err(|errno| rename_error("place a new file", errno))?;
        let placed = self.look_at_placed(&dir, name, ready)?;
        self.sync_folder(&dir)?;
        Ok(placed)
    }

    /// The new file right after it got its name. Its content is what was sealed before: what is
    /// there now may be the user's edit of it, or another file.
    fn look_at_placed(
        &self,
        dir: &OwnedFd,
        name: &Name,
        ready: &ReadyFile,
    ) -> Result<Placed, Error> {
        let now = step("look at the placed file")
            .and_then(|()| self.item_at(dir, name))
            .map_err(Error::late)?;
        Ok(TempRecord::placed(ready.sealed, ready.record.identity, now))
    }

    /// Puts a downloaded file in the place of `name`, when that is still the file `expected` and no
    /// program has it open for writing. Its sealed [`record`](ReadyFile::record) has to be in the
    /// database first.
    ///
    /// The file is looked at right before, and exchanged, not overwritten: whatever had the name at
    /// that very moment, even an edit made after the look, is under the temporary name afterwards
    /// ([`Replaced::previous`]). A lease keeps writers out meanwhile, so that no program goes on
    /// saving into the old file; where the system gives none (the file is another user's, or cannot
    /// be read), a program that has it open already is not noticed, and saves into the version in
    /// the trash. The new file keeps the old one's permissions (never setuid, setgid or sticky),
    /// group, access list and the user's own extended attributes. Other hard links of the old file
    /// keep its content.
    ///
    /// # Errors
    ///
    /// [`Error::Changed`] when the name does not lead to `expected`, untouched, or the temporary
    /// file is not as it was checked or its folder was moved; [`Error::InUse`]; [`Error::Denied`],
    /// [`Error::NoSpace`], [`Error::NotFound`]: then nothing changed. After [`Error::Io`], ask
    /// [`recover`](Self::recover).
    pub fn replace(
        &self,
        ready: &ReadyFile,
        name: &Name,
        expected: &FileState,
    ) -> Result<Replaced, Error> {
        refuse_ours(name)?;
        let dir = self.folder_of(&ready.record)?;
        self.expect_file(&dir, name, expected)?;
        step("copy the permissions")?;
        let attributes_lost = access_of(&dir, name, &ready.file)?;
        self.prepare(&dir, ready)?;
        step("keep writers out")?;
        let lease = match self.lease(&dir, name, &expected.identity)? {
            Asked::Held(lease) => Some(lease),
            Asked::InUse => return Err(Error::InUse),
            Asked::Impossible => None,
        };
        step("check the file to replace")?;
        self.expect_file(&dir, name, expected)?;
        step("exchange the files")?;
        exchange(&dir, ready.record.name.as_name(), name).map_err(|errno| match errno {
            Errno::NOENT => Error::Changed(Unexpected::Gone),
            errno => rename_error("exchange the files", errno),
        })?;
        let item = step("look at the replaced file")
            .and_then(|()| self.item_at(&dir, ready.record.name.as_name()))
            .and_then(|item| item.ok_or(Error::Changed(Unexpected::Gone)))
            .map_err(Error::late)?;
        // A program that began to open the old file meanwhile waits for the lease, and writes to it
        // as soon as it is let go.
        let nobody_waits = lease.as_ref().is_none_or(crate::sys::Lease::is_whole);
        let as_expected = if nobody_waits && Expected::File(*expected).after(&item) {
            AsExpected::Yes
        } else {
            AsExpected::No
        };
        if let Some(lease) = lease {
            lease.release();
        }
        let new = self.look_at_placed(&dir, name, ready)?;
        self.sync_folder(&dir)?;
        Ok(Replaced {
            new,
            previous: ready.record.displaced(item, as_expected),
            attributes_lost,
        })
    }

    /// The last things before a checked file gets its name: it is as it was sealed, and on the disk
    /// with the permissions it was just given.
    fn prepare(&self, dir: &OwnedFd, ready: &ReadyFile) -> Result<(), Error> {
        step("write a file to the disk")?;
        rustix::fs::fsync(&ready.file).during("write a file to the disk")?;
        self.expect_temp(dir, &ready.record).map(drop)
    }

    /// Where the download recorded as `record`, for the name `name`, stands. `expected` is the file
    /// it was to replace, as it was given to [`replace`](Self::replace).
    ///
    /// # Errors
    ///
    /// [`Error::Denied`], [`Error::OtherFileSystem`], [`Error::Io`].
    pub fn recover(
        &self,
        record: &TempRecord,
        name: &Name,
        expected: Option<&FileState>,
    ) -> Result<Recovered, Error> {
        let dir = match self.folder_of(record) {
            Err(Error::NotAFolder | Error::Changed(_)) => return Ok(Recovered::NotFound),
            dir => dir?,
        };
        let temp = self
            .item_at(&dir, record.name.as_name())?
            .filter(|item| record.sealed.is_some() || item.identity() == record.identity);
        let now = self.item_at(&dir, name)?;
        let ours = now.is_some_and(|item| item.identity() == record.identity);
        let placed = record
            .sealed
            .filter(|_| ours)
            .map(|sealed| TempRecord::placed(sealed, record.identity, now));
        // What a rename did may not be on the disk yet.
        self.sync_folder(&dir)?;
        Ok(match temp {
            Some(Item::File(state)) if state.identity == record.identity => {
                Recovered::NotPlaced(state)
            }
            Some(item) => {
                let as_expected = match expected {
                    None => AsExpected::Unknown,
                    Some(expected) if Expected::File(*expected).after(&item) => AsExpected::Yes,
                    Some(_) => AsExpected::No,
                };
                Recovered::Exchanged {
                    new: placed,
                    previous: record.displaced(item, as_expected),
                }
            }
            None if !ours => Recovered::NotFound,
            None => match placed {
                Some(placed) if !placed.touched => Recovered::Placed(placed.synced),
                placed => Recovered::PlacedThenEdited(placed.map(|placed| placed.synced)),
            },
        })
    }

    /// Gives what a replacement displaced a name of its own in its folder: a conflict copy, or the
    /// old version when the trash does not take it. An edit made since is kept with it, and told
    /// ([`Moved::as_expected`]).
    ///
    /// # Errors
    ///
    /// [`Error::Occupied`] when something has the name (choose another),
    /// [`Error::Changed`] when the temporary name leads to something else or its folder was moved,
    /// [`Error::Name`], [`Error::Denied`]: then nothing changed. After [`Error::Io`], ask
    /// [`recover`](Self::recover).
    pub fn keep_displaced(&self, displaced: &Displaced, name: &Name) -> Result<Moved, Error> {
        refuse_ours(name)?;
        let dir = self.same_folder(&displaced.folder, &displaced.folder_identity)?;
        let identity = displaced.item.identity();
        match self.item_at(&dir, displaced.name.as_name())? {
            None => return Err(Error::Changed(Unexpected::Gone)),
            Some(item) if item.identity() == identity => {}
            Some(_) => return Err(Error::Changed(Unexpected::Other)),
        }
        step("keep a replaced file")?;
        rename_new(&dir, displaced.name.as_name(), &dir, name.as_os_str())
            .map_err(|errno| rename_error("keep a replaced file", errno))?;
        let item = step("look at the kept file")
            .and_then(|()| self.item_at(&dir, name))
            .and_then(|item| item.ok_or(Error::Changed(Unexpected::Gone)))
            .map_err(Error::late)?;
        self.sync_folder(&dir)?;
        let as_expected = match &displaced.item {
            Item::File(state) => Expected::File(*state).after(&item),
            _ => item.identity() == identity,
        };
        Ok(Moved { item, as_expected })
    }
}

fn remove(dir: &OwnedFd, name: &TempName) -> Result<(), Error> {
    step("remove a temporary file")?;
    rustix::fs::unlinkat(dir, name.as_name().as_os_str(), AtFlags::empty())
        .during("remove a temporary file")
}

/// Whether the disk of `at` takes `size` more bytes and keeps its reserve.
fn expect_room(at: impl AsFd, size: u64) -> Result<(), Error> {
    let room = rustix::fs::fstatvfs(at).during("read the free space")?;
    let bytes = |blocks: u64| blocks.saturating_mul(room.f_frsize);
    let reserve = (bytes(room.f_blocks) / 100).min(RESERVE);
    if bytes(room.f_bavail) < size.saturating_add(reserve) {
        Err(Error::NoSpace)
    } else {
        Ok(())
    }
}

impl TempFile {
    /// What to keep to know it again.
    #[must_use]
    pub fn record(&self) -> &TempRecord {
        &self.record
    }

    /// How much of the content it holds.
    ///
    /// # Errors
    ///
    /// [`Error::Io`].
    pub fn size(&self) -> Result<u64, Error> {
        Ok(Stat::of(&self.file).during("read a temporary file")?.size)
    }

    /// Writes `piece` at `offset`.
    ///
    /// # Errors
    ///
    /// [`Error::NoSpace`], [`Error::TooLarge`], [`Error::Io`]. What was written before stays.
    pub fn write_at(&self, piece: &[u8], offset: u64) -> Result<(), Error> {
        step("write a temporary file")?;
        expect_room(&self.file, piece.len() as u64)?;
        self.file
            .write_all_at(piece, offset)
            .during("write a temporary file")
    }

    /// Cuts it to `size`: before a download starts again from there.
    ///
    /// # Errors
    ///
    /// [`Error::Io`].
    pub fn cut(&self, size: u64) -> Result<(), Error> {
        rustix::fs::ftruncate(&self.file, size).during("cut a temporary file")
    }

    /// Writes what it holds to the disk, so that a download interrupted by a power cut can go on
    /// from there.
    ///
    /// # Errors
    ///
    /// [`Error::NoSpace`], [`Error::Io`].
    pub fn sync(&self) -> Result<(), Error> {
        rustix::fs::fdatasync(&self.file).during("write a file to the disk")
    }

    /// Reads the whole file back and compares it with what was announced: `size` bytes that
    /// `check` accepts. Then gives it `modified` as its time, writes it to the disk and seals it:
    /// record [`ReadyFile::record`] before it is placed.
    ///
    /// # Errors
    ///
    /// [`Error::WrongContent`]: discard it and download again. [`Error::Changed`] when somebody
    /// else wrote to it meanwhile. [`Error::NoSpace`], [`Error::Io`].
    pub fn finish(
        self,
        size: u64,
        check: impl ContentCheck,
        modified: Option<Timestamp>,
    ) -> Result<ReadyFile, Error> {
        let look = || Stat::of(&self.file).during("read a temporary file");
        let before = look()?;
        if before.size != size {
            return Err(Error::WrongContent);
        }
        let mut hashing = Hashing(check);
        if copy(&self.file, size, &mut hashing)? != size || !hashing.0.matches() {
            return Err(Error::WrongContent);
        }
        if look()?.mtime != before.mtime {
            return Err(Error::Changed(Unexpected::Edited));
        }
        if let Some(modified) = modified {
            step("set the time")?;
            set_modified(&self.file, modified)?;
        }
        step("write a finished file to the disk")?;
        rustix::fs::fsync(&self.file).during("write a file to the disk")?;
        // Read back: some file systems keep less than nanoseconds.
        let sealed = Sealed {
            size,
            mtime: look()?.mtime,
        };
        step("open a finished file for reading")?;
        let file = rustix::fs::open(
            proc_path(&self.file),
            OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .during("open a temporary file")?;
        Ok(ReadyFile {
            file: file.into(),
            record: TempRecord {
                sealed: Some(sealed),
                ..self.record
            },
            sealed,
        })
    }
}

impl ReadyFile {
    /// What to keep to know it again: sealed, unlike the one its [`TempFile`] had.
    #[must_use]
    pub fn record(&self) -> &TempRecord {
        &self.record
    }
}

struct Hashing<C>(C);

impl<C: ContentCheck> Write for Hashing<C> {
    fn write(&mut self, piece: &[u8]) -> io::Result<usize> {
        self.0.update(piece);
        Ok(piece.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Nothing of the user's may get one of our names: a scan would skip it.
pub(crate) fn refuse_ours(name: &Name) -> Result<(), Error> {
    if name.is_ours() {
        Err(Error::Name)
    } else {
        Ok(())
    }
}

pub(crate) fn rename_error(what: &'static str, errno: Errno) -> Error {
    match errno {
        Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP => Error::Unsupported,
        errno => Error::os(what, errno),
    }
}

fn set_modified(file: &File, modified: Timestamp) -> Result<(), Error> {
    let times = Timestamps {
        last_access: Timespec {
            tv_sec: 0,
            tv_nsec: rustix::fs::UTIME_OMIT,
        },
        last_modification: Timespec {
            tv_sec: modified.sec(),
            tv_nsec: modified.nsec().into(),
        },
    };
    rustix::fs::futimens(file, &times).during("set a file's time")
}

const ACCESS_LIST: &str = "system.posix_acl_access";
/// The longest extended attribute Linux keeps.
const ATTRIBUTE_MAX: usize = 64 * 1024;

/// The access list of an open file, `None` when it has none; an error when that is not known.
pub(crate) fn access_list(path: &str) -> Result<Option<Vec<u8>>, Errno> {
    match attribute(path, ACCESS_LIST) {
        Ok(list) => Ok(Some(list)),
        Err(Errno::NODATA | Errno::OPNOTSUPP) => Ok(None),
        Err(errno) => Err(errno),
    }
}

fn attribute(path: &str, name: impl rustix::path::Arg) -> Result<Vec<u8>, Errno> {
    let mut value = Vec::with_capacity(ATTRIBUTE_MAX);
    rustix::fs::getxattr(path, name, rustix::buffer::spare_capacity(&mut value))?;
    Ok(value)
}

/// Gives `file` the permissions a file the user creates in `dir` gets: from the umask, or from the
/// folder's default access list. A nameless file is created there to ask the system itself.
fn access_of_a_new_file(dir: &OwnedFd, file: &File) -> Result<(), Error> {
    let everybody = Mode::from_raw_mode(0o666);
    let sample = rustix::fs::openat(
        dir,
        c".",
        OFlags::TMPFILE | OFlags::WRONLY | OFlags::CLOEXEC,
        everybody,
    );
    match sample {
        Ok(sample) => {
            let from = Stat::of(&sample).during("read a new file's permissions")?;
            copy_access(&from, &proc_path(&sample), file).map(drop)
        }
        // Without nameless files (or a way to make one) the file stays readable only by the user.
        Err(Errno::OPNOTSUPP | Errno::ISDIR | Errno::INVAL) => Ok(()),
        Err(errno) => Err(Error::os("create a file", errno)),
    }
}

/// Gives `file` the permissions, the group, the access list and the user's own attributes of the
/// file `name` in `dir`; whether some of it could not be copied.
fn access_of(dir: &OwnedFd, name: &Name, file: &File) -> Result<bool, Error> {
    let old = rustix::fs::openat(
        dir,
        name.as_os_str(),
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|errno| match errno {
        Errno::NOENT => Error::Changed(Unexpected::Gone),
        errno => Error::os("open the file to replace", errno),
    })?;
    let from = Stat::of(&old).during("read the file to replace")?;
    let path = proc_path(&old);
    let whole_access = copy_access(&from, &path, file)?;
    Ok(!whole_access | !copy_attributes(&path, file))
}

/// Whether the group and the access list were copied. When one cannot be, only the user keeps
/// permissions: whom the group or the list kept out would otherwise count as "others", who may be
/// allowed more.
fn copy_access(from: &Stat, path: &str, file: &File) -> Result<bool, Error> {
    let set = |mode| {
        rustix::fs::fchmod(file, Mode::from_raw_mode(mode)).during("set a file's permissions")
    };
    // Nobody else gets in while they are changed.
    set(0o600)?;
    let to = Stat::of(file).during("read a temporary file")?;
    let group =
        from.gid == to.gid || rustix::fs::fchown(file, None, Some(Gid::from_raw(from.gid))).is_ok();
    let list = access_list(path);
    let mut mode = from.mode & 0o777;
    let known = matches!(list, Ok(None)) || (group && matches!(list, Ok(Some(_))));
    if !group || !known {
        mode &= 0o700;
    }
    // A list the folder gave it goes first: with one, the group's permissions mean something else.
    match rustix::fs::fremovexattr(file, ACCESS_LIST) {
        Ok(()) | Err(Errno::NODATA | Errno::OPNOTSUPP) => {}
        Err(errno) => return Err(Error::os("set a file's permissions", errno)),
    }
    let mut whole = group && known;
    match list {
        Ok(Some(list)) if whole => {
            // The list holds the permissions too.
            if rustix::fs::fsetxattr(file, ACCESS_LIST, &list, XattrFlags::empty()).is_err() {
                whole = false;
            }
        }
        _ => set(mode)?,
    }
    Ok(whole)
}

/// Copies the `user.` attributes (tags, comments, where a file came from); whether all of them.
fn copy_attributes(path: &str, file: &File) -> bool {
    let mut names = Vec::with_capacity(ATTRIBUTE_MAX);
    match rustix::fs::listxattr(path, rustix::buffer::spare_capacity(&mut names)) {
        Ok(_) => {}
        Err(Errno::OPNOTSUPP) => return true,
        Err(_) => return false,
    }
    names
        .split(|byte| *byte == 0)
        .filter(|name| name.starts_with(b"user."))
        .fold(true, |all, name| {
            let copied = attribute(path, name)
                .and_then(|value| rustix::fs::fsetxattr(file, name, &value, XattrFlags::empty()));
            all & copied.is_ok()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_that_cannot_be_kept_leaves_the_file_to_its_user() {
        let old = tempfile::NamedTempFile::new().unwrap();
        let path = proc_path(old.as_file());
        let mut from = Stat::of(old.as_file()).unwrap();
        // Everybody may read it, but not the group.
        from.mode = 0o4704;
        let copy = |from: &Stat| {
            let new = tempfile::tempfile().unwrap();
            let whole = copy_access(from, &path, &new).unwrap();
            (whole, Stat::of(&new).unwrap().mode)
        };
        assert_eq!(copy(&from), (true, 0o704));
        // A group the user is not in (the tests do not run as root).
        from.gid = 65_533;
        assert_eq!(copy(&from), (false, 0o700));
    }
}
