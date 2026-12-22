//! Moving the user's items to the system's trash, by the freedesktop.org Trash specification 1.0.
//!
//! Only ever by one rename that replaces nothing: an item is where it was, or whole in the trash.
//! Nothing is copied, so nothing has to be deleted. Where no trash can take it, it stays.

use std::{
    ffi::{OsStr, OsString},
    fmt::Write as _,
    fs::File,
    io::{Read as _, Write as _},
    ops::ControlFlow,
    os::{
        fd::{AsFd, OwnedFd},
        unix::{ffi::OsStrExt as _, fs::DirBuilderExt as _},
    },
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use rustix::{
    fs::{AtFlags, Mode, OFlags},
    io::Errno,
};

use crate::{
    beneath::{Beneath, readable},
    error::{During as _, Error, TrashProblem, Unexpected},
    item::{Expected, FileState, Identity, Item, Stat, proc_path},
    name::{NAME_MAX, Name, RelPath, random_hex},
    people::Groups,
    read::open_regular,
    root::{SyncRoot, rename_new},
    scan::{Place, Reading, ScanEvent, ScanOptions, scan},
    steps::step,
    sys::{Asked, Lease},
    write::{AsExpected, Displaced},
};

const INFO_SUFFIX: &str = ".trashinfo";
/// How many numbered names are tried before a random one.
const NUMBERED: u32 = 100;

/// How old a record without an item must be to be one a crash left: another program that trashes
/// something writes the record first too, and moves the item at once.
const LEFT_OVER: Duration = Duration::from_secs(60);

/// The user's trash.
#[derive(Debug, Clone)]
pub struct Trash {
    data_home: PathBuf,
}

/// An item in the trash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trashed {
    /// The trash folder it is in.
    pub trash: PathBuf,
    /// Its name in that folder's `files`.
    pub name: OsString,
    /// What it is.
    pub item: Item,
    /// How many bytes its files hold. my-drive puts every replaced version in the trash and never
    /// empties it, so the sum of these is what the window shows as "in the trash by my-drive".
    pub bytes: u64,
    /// Whether it is as the caller expected. If not, it was changed at the last moment and could
    /// not be put back, because something else had its name by then.
    pub as_expected: bool,
}

/// An opened trash folder.
struct Can {
    files: OwnedFd,
    info: OwnedFd,
    path: PathBuf,
    /// What the recorded paths of its items are relative to; `None` for the home trash, where they
    /// are absolute.
    top: Option<PathBuf>,
}

impl Trash {
    /// The trash of the user whose `$XDG_DATA_HOME` is `data_home` (`~/.local/share`).
    #[must_use]
    pub fn new(data_home: &Path) -> Self {
        Self {
            data_home: data_home.to_owned(),
        }
    }

    /// The home trash, made if it is not there. It may be reached through a link of the user's.
    fn home(&self) -> Result<Can, Error> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.data_home)
            .during("open the trash")?;
        let path = self.data_home.join("Trash");
        match rustix::fs::mkdir(&path, Mode::RWXU) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(errno) => return Err(Error::os("create the trash", errno)),
        }
        let folder = rustix::fs::open(
            &path,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .during("open the trash")?;
        let stat = Stat::of(&folder).during("open the trash")?;
        if !is_only_mine(&folder, &stat)? {
            return Err(Error::Trash(TrashProblem::NoneHere));
        }
        Can::inside(&folder, path, None)
    }
}

impl Can {
    fn inside(folder: &OwnedFd, path: PathBuf, top: Option<PathBuf>) -> Result<Self, Error> {
        Ok(Self {
            files: own_folder(folder, OsStr::new("files"))?,
            info: own_folder(folder, OsStr::new("info"))?,
            path,
            top,
        })
    }

    /// Whether a rename from `root` can end here.
    fn is_with(&self, root: &SyncRoot) -> Result<bool, Error> {
        Ok(Stat::of(&self.files).during("read the trash")?.volume == root.tree.volume())
    }
}

/// Whether the opened folder is the user's own, and nobody else can write to it.
fn is_only_mine(folder: &OwnedFd, stat: &Stat) -> Result<bool, Error> {
    Ok(stat.uid == rustix::process::getuid().as_raw()
        && !Groups::read()
            .others_can_write(stat, &proc_path(folder))
            .during("open the trash")?)
}

/// The folder `name` in `parent`, the user's own and writable for nobody else, made if it is not
/// there.
fn own_folder(parent: &OwnedFd, name: &OsStr) -> Result<OwnedFd, Error> {
    match rustix::fs::mkdirat(parent, name, Mode::RWXU) {
        Ok(()) | Err(Errno::EXIST) => {}
        Err(errno) => return Err(Error::os("create the trash", errno)),
    }
    let folder = rustix::fs::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .during("open the trash")?;
    let stat = Stat::of(&folder).during("open the trash")?;
    if is_only_mine(&folder, &stat)? {
        Ok(folder)
    } else {
        Err(Error::Trash(TrashProblem::NoneHere))
    }
}

/// What an item must be right before and after it is moved.
enum Goal<'a> {
    /// This file, untouched.
    File(&'a FileState),
    /// This file with this content; its other times may have moved.
    Content(&'a FileState),
    /// This item, whatever is in it.
    Item(Identity),
}

impl Goal<'_> {
    fn before(&self, item: Option<Item>) -> Result<(), Error> {
        if let Self::File(state) = self {
            return Expected::File(**state).before(item);
        }
        let item = item.ok_or(Error::Changed(Unexpected::Gone))?;
        if item.identity() != self.identity() {
            Err(Error::Changed(Unexpected::Other))
        } else if self.after(&item) {
            Ok(())
        } else {
            Err(Error::Changed(Unexpected::Edited))
        }
    }

    fn after(&self, item: &Item) -> bool {
        match self {
            Self::File(state) | Self::Content(state) => Expected::File(**state).after(item),
            Self::Item(identity) => item.identity() == *identity,
        }
    }

    fn identity(&self) -> Identity {
        match self {
            Self::File(state) | Self::Content(state) => state.identity,
            Self::Item(identity) => *identity,
        }
    }
}

impl SyncRoot {
    /// Whether the trash can take items of this root. Asked when a root is bound and before a
    /// cycle that replaces or removes anything, so the user is told at once and not file by file.
    ///
    /// # Errors
    ///
    /// [`Error::Trash`], [`Error::Denied`], [`Error::ReadOnly`], [`Error::Io`].
    pub fn trash_usable(&self, trash: &Trash) -> Result<(), Error> {
        self.can(trash).map(drop)
    }

    /// Moves the file `path` to the trash, when it is still `expected`, untouched, and no program
    /// has it open for writing: what that one saves next would land in the trash unnoticed (where
    /// the system gives no lease on the file, this is not known). A change made in the last moment
    /// is noticed after the move, and the file is put back.
    ///
    /// # Errors
    ///
    /// [`Error::Changed`] when it is not `expected`, [`Error::InUse`], [`Error::Trash`], [`Error::Denied`],
    /// [`Error::ReadOnly`], [`Error::NoSpace`]: then the file is where it was. After
    /// [`Error::Io`], [`look`](Self::look): it is there or in the trash.
    pub fn trash_file(
        &self,
        trash: &Trash,
        path: &RelPath,
        expected: &FileState,
    ) -> Result<Trashed, Error> {
        let can = self.can(trash)?;
        let size = expected.size;
        self.discard_item(&can, path, path, &Goal::File(expected), &mut || Ok(size))
    }

    /// Moves the folder `path` with all in it to the trash as one item, which the user can restore
    /// as one, when `accept` accepts everything in it.
    ///
    /// The folder is read before the move and once more after it, so **`accept` runs twice over
    /// everything**: it must answer the same for the same item and count nothing up. It is told each item (but
    /// for the folder's own [`ScanEvent::Folder`]; paths are relative to the folder) and answers
    /// whether it may go: a file only when it is as it was at the last sync, for instance. When it
    /// refuses one, or something cannot be read or changes meanwhile, the folder stays or is put
    /// back.
    ///
    /// # Errors
    ///
    /// As for [`trash_file`](Self::trash_file), with [`Unexpected::Contents`] when something in it
    /// was not accepted, and [`Error::InUse`] when a program writes to a file in it.
    pub fn trash_folder(
        &self,
        trash: &Trash,
        path: &RelPath,
        identity: &Identity,
        accept: &mut dyn FnMut(ScanEvent<'_>) -> bool,
    ) -> Result<Trashed, Error> {
        let can = self.can(trash)?;
        let folder = match self.folder(path) {
            Err(Error::NotFound) => return Err(Error::Changed(Unexpected::Gone)),
            folder => folder?,
        };
        if path.is_root() {
            return Err(Error::Name);
        }
        if Stat::of(&folder)
            .during("read a folder")?
            .identity(self.fs_id())
            != *identity
        {
            return Err(Error::Changed(Unexpected::Other));
        }
        let folder =
            Beneath::new(readable(&folder).during("read a folder")?).during("read a folder")?;
        // The descriptor stays on the folder wherever it is moved.
        let mut accepted = || {
            let mut bytes = 0_u64;
            let mut refused = None;
            let mut judge = |event: ScanEvent<'_>| {
                let ok = match event {
                    ScanEvent::Folder { path, .. } if path.is_root() => true,
                    ScanEvent::Unreadable { .. } => false,
                    ScanEvent::FolderEnd { reading, .. } => reading == Reading::Complete,
                    event => accept(event),
                };
                if !ok {
                    return Err(Error::Changed(Unexpected::Contents));
                }
                if let ScanEvent::File {
                    folder: inside,
                    name,
                    state,
                } = event
                {
                    bytes = bytes.saturating_add(state.size);
                    let dir = folder.folder(inside).during("open a folder")?;
                    match self.lease(dir, name, &state.identity)? {
                        // One for each file would be too many to hold: from here on the second
                        // reading finds what a program does.
                        Asked::Held(lease) => lease.release(),
                        Asked::InUse => return Err(Error::InUse),
                        Asked::Impossible => {}
                    }
                }
                Ok(())
            };
            let result = scan(
                &Place {
                    tree: &folder,
                    fs_id: self.fs_id(),
                    outer_len: self.full_len(path) + 1,
                    is_root: false,
                },
                &RelPath::root(),
                ScanOptions::default(),
                &mut |event| match judge(event) {
                    Ok(()) => ControlFlow::Continue(()),
                    Err(error) => {
                        refused = Some(error);
                        ControlFlow::Break(())
                    }
                },
            );
            match (refused, result) {
                (Some(error), _) => Err(error),
                (None, Ok(scanned)) if scanned.is_settled() => Ok(bytes),
                (None, _) => Err(Error::Changed(Unexpected::Contents)),
            }
        };
        accepted()?;
        self.discard_item(&can, path, path, &Goal::Item(*identity), &mut accepted)
    }

    /// Moves what a replacement displaced to the trash, as an item deleted from `original`, the
    /// path it had: that is where the user can restore it to.
    ///
    /// # Errors
    ///
    /// As for [`trash_file`](Self::trash_file). [`Unexpected::Edited`] when it is not certain to be
    /// what was expected ([`Displaced::as_expected`] is not [`AsExpected::Yes`]) or a program has
    /// written to it since it was displaced, [`Error::InUse`] when one has it open for writing or is
    /// about to, and [`Error::Trash`] when the trash does not take it: it is still under its
    /// temporary name, and becomes a copy beside the new file
    /// ([`keep_displaced`](Self::keep_displaced)). That is also the answer to [`Error::InUse`]: a
    /// file under a hidden name must not wait there for a program that may run for days, and what
    /// it saves lands where the user sees it. [`Unexpected::Gone`] when its folder was moved:
    /// a scan finds it ([`found_temp`](Self::found_temp)).
    pub fn trash_displaced(
        &self,
        trash: &Trash,
        displaced: &Displaced,
        original: &Name,
    ) -> Result<Trashed, Error> {
        self.same_folder(&displaced.folder, &displaced.folder_identity)?;
        // An edit nobody has seen would lie in the trash without a word.
        if displaced.as_expected != AsExpected::Yes {
            return Err(Error::Changed(Unexpected::Edited));
        }
        let can = self.can(trash)?;
        let (goal, bytes) = match &displaced.item {
            Item::File(state) => (Goal::Content(state), state.size),
            item => (Goal::Item(item.identity()), 0),
        };
        self.discard_item(
            &can,
            &displaced.folder.join(displaced.name.as_name()),
            &displaced.folder.join(original),
            &goal,
            &mut || Ok(bytes),
        )
    }

    /// Moves the item `path` into `can`, recorded as deleted from `original`. `accept` says once
    /// more that it may go, and how many bytes it holds.
    fn discard_item(
        &self,
        can: &Can,
        path: &RelPath,
        original: &RelPath,
        goal: &Goal<'_>,
        accept: &mut dyn FnMut() -> Result<u64, Error>,
    ) -> Result<Trashed, Error> {
        let (folder, name) = path.split().ok_or(Error::Name)?;
        let (_, shown) = original.split().ok_or(Error::Name)?;
        let dir = match self.folder(&folder) {
            Err(Error::NotFound) => return Err(Error::Changed(Unexpected::Gone)),
            dir => dir?,
        };
        goal.before(self.item_at(&dir, &name)?)?;
        let lease = match goal {
            Goal::Item(_) => None,
            Goal::File(state) | Goal::Content(state) => {
                step("keep writers out")?;
                match self.lease(&dir, &name, &state.identity)? {
                    Asked::Held(lease) => Some(lease),
                    Asked::InUse => return Err(Error::InUse),
                    Asked::Impossible => None,
                }
            }
        };
        let info = trash_info(&self.path_in(can, original)?);
        for attempt in 0..NUMBERED * 2 {
            let target = trash_name(shown.as_os_str(), attempt)?;
            let mut info_name = target.clone();
            info_name.push(INFO_SUFFIX);
            // The record comes first: its name, created only if new, claims the item's.
            let written = match write_info(can, &info_name, &info) {
                Err(Error::Occupied) if is_left_over(can, &target, &info_name, &info) => {
                    remove_info(can, &info_name);
                    write_info(can, &info_name, &info)
                }
                written => written,
            };
            match written {
                Err(Error::Occupied) => continue,
                written => written?,
            }
            let moved = step("check the item to trash")
                .and_then(|()| goal.before(self.item_at(&dir, &name)?))
                .and_then(|()| step("move to the trash"))
                .and_then(|()| {
                    rename_new(&dir, &name, &can.files, &target).map_err(|errno| match errno {
                        Errno::NOENT => Error::Changed(Unexpected::Gone),
                        Errno::XDEV => Error::Trash(TrashProblem::NoneHere),
                        errno => Error::os("move to the trash", errno),
                    })
                });
            match moved {
                Ok(()) => {
                    let from = (&dir, &name);
                    return self.look_after(
                        can,
                        from,
                        target,
                        &info_name,
                        goal,
                        lease.as_ref(),
                        accept,
                    );
                }
                Err(error) => {
                    // Our own record, of an item that is not there.
                    remove_info(can, &info_name);
                    // An item left in the trash without its record: another name.
                    if !matches!(error, Error::Occupied) {
                        return Err(error);
                    }
                }
            }
        }
        Err(Error::Trash(TrashProblem::Full))
    }

    /// Looks whether what is in the trash now is what was to go there; if not, puts it back.
    #[allow(
        clippy::too_many_arguments,
        reason = "the second half of `discard_item`, called once"
    )]
    fn look_after(
        &self,
        can: &Can,
        (dir, name): (&OwnedFd, &Name),
        target: OsString,
        info_name: &OsStr,
        goal: &Goal<'_>,
        lease: Option<&Lease>,
        accept: &mut dyn FnMut() -> Result<u64, Error>,
    ) -> Result<Trashed, Error> {
        let item = step("look at the trashed item")
            .and_then(|()| Stat::at(&can.files, &target).during("look at a trashed item"))
            .map_err(Error::late)?
            .item(self.fs_id());
        let found = if item.identity() != goal.identity() {
            Err(Error::Changed(Unexpected::Other))
        } else if !goal.after(&item) {
            Err(Error::Changed(Unexpected::Edited))
        } else if lease.is_some_and(|lease| !lease.is_whole()) {
            // A program waits to write to it.
            Err(Error::InUse)
        } else {
            accept()
        };
        let (bytes, as_expected) = match found {
            Ok(bytes) => (bytes, true),
            Err(why) => {
                let back = Name::from_disk(&target).is_ok_and(|target| {
                    rename_new(&can.files, &target, dir, name.as_os_str()).is_ok()
                });
                if back {
                    self.sync_folder(dir)?;
                    self.sync_folder(&can.files)?;
                    remove_info(can, info_name);
                    return Err(why);
                }
                (item.as_file().map_or(0, |state| state.size), false)
            }
        };
        self.sync_folder(&can.files)?;
        self.sync_folder(dir)?;
        Ok(Trashed {
            trash: can.path.clone(),
            name: target,
            item,
            bytes,
            as_expected,
        })
    }

    /// The path a trashed item is recorded with in `can`.
    fn path_in(&self, can: &Can, path: &RelPath) -> Result<PathBuf, Error> {
        let full = self.path().join(path.as_path());
        match &can.top {
            None => Ok(full),
            Some(top) => full
                .strip_prefix(top)
                .map(Path::to_owned)
                .map_err(|_| Error::Trash(TrashProblem::NoneHere)),
        }
    }

    /// The trash that can take this root's items: the home trash when it is on the same mounted
    /// file system, or the one at the top of the root's.
    fn can(&self, trash: &Trash) -> Result<Can, Error> {
        // A home trash that cannot be used does not matter on another disk.
        let home = trash.home();
        if let Ok(can) = &home
            && can.is_with(self)?
        {
            return home;
        }
        self.can_at_top()
    }

    /// `$topdir/.Trash/$uid` or `$topdir/.Trash-$uid`.
    fn can_at_top(&self) -> Result<Can, Error> {
        let none = Error::Trash(TrashProblem::NoneHere);
        let (top, path) = self.top()?;
        let uid = rustix::process::getuid().as_raw();
        // One the administrator made for all: a real folder with the sticky bit, or not used.
        if let Ok(shared) = rustix::fs::openat(
            &top,
            c".Trash",
            OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) && Stat::of(&shared).is_ok_and(|stat| is_trusted(&stat, uid))
            && let Ok(own) = own_folder(&shared, OsStr::new(&uid.to_string()))
            && Stat::of(&own).is_ok_and(|stat| stat.mode & 0o777 == 0o700)
            && let Ok(can) = Can::inside(
                &own,
                path.join(".Trash").join(uid.to_string()),
                Some(path.clone()),
            )
            && can.is_with(self)?
        {
            return Ok(can);
        }
        let name = format!(".Trash-{uid}");
        let own = own_folder(&top, OsStr::new(&name)).map_err(|error| match error {
            Error::Denied { .. } | Error::ReadOnly | Error::NotAFolder => {
                Error::Trash(TrashProblem::NoneHere)
            }
            error => error,
        })?;
        if Stat::of(&own).during("read the trash")?.mode & 0o777 != 0o700 {
            return Err(none);
        }
        let can = Can::inside(&own, path.join(name), Some(path))?;
        if can.is_with(self)? {
            Ok(can)
        } else {
            Err(none)
        }
    }

    /// The top folder of the mounted file system the root is on.
    fn top(&self) -> Result<(OwnedFd, PathBuf), Error> {
        let mut path = self.path().to_owned();
        let volume = self.tree.volume();
        let mut folder = self.folder(&RelPath::root())?;
        loop {
            let here = Stat::of(&folder).during("read a folder")?;
            let parent = rustix::fs::openat(
                &folder,
                c"..",
                OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .during("open a folder")?;
            let above = Stat::of(&parent).during("read a folder")?;
            if above.volume.mount == volume.mount && above.volume.device != volume.device {
                return Err(Error::Trash(TrashProblem::Subvolume));
            }
            // `/` is its own parent.
            if above.volume != volume || above.inode == here.inode {
                return Ok((folder, path));
            }
            folder = parent;
            path.pop();
        }
    }
}

/// Whether a trash shared by all, `$topdir/.Trash`, can be used by the user `uid`. The owner of a
/// sticky folder may rename what others have in it, so it has to be `root` or the user. In a sandbox
/// that maps only the user every other owner shows as the same one, who may be anybody: there only
/// the user's own is used.
fn is_trusted(shared: &Stat, uid: u32) -> bool {
    shared.mode & 0o1000 != 0 && (shared.uid == uid || shared.uid == 0)
}

/// The name an item called `name` gets in the trash at the given attempt: its own, then with a
/// number before the extension, then with a random one; short enough for the record's name too.
fn trash_name(name: &OsStr, attempt: u32) -> Result<OsString, Error> {
    let bytes = name.as_bytes();
    // The extension stays at the end, so the trash shows the right kind of file.
    let dot = bytes
        .iter()
        .rposition(|byte| *byte == b'.')
        .filter(|dot| *dot > 0 && bytes.len() - dot <= 16)
        .unwrap_or(bytes.len());
    let (stem, extension) = bytes.split_at(dot);
    let number = match attempt {
        0 => String::new(),
        1..NUMBERED => format!(".{}", attempt + 1),
        _ => format!(".{}", random_hex()?),
    };
    let room = NAME_MAX - INFO_SUFFIX.len() - number.len() - extension.len();
    let mut cut = stem.len().min(room);
    // Not in the middle of a character, when the name is text.
    if let Some(text) = name.to_str() {
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
    }
    let mut result = OsString::from(OsStr::from_bytes(&stem[..cut]));
    result.push(number);
    result.push(OsStr::from_bytes(extension));
    Ok(result)
}

/// The content of an item's record: where it was, percent-encoded, and when it was deleted, in
/// local time.
fn trash_info(path: &Path) -> String {
    let mut encoded = String::new();
    for &byte in path.as_os_str().as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte.into());
            }
            byte => {
                // Writing to a string cannot fail.
                let _ = write!(encoded, "%{byte:02X}");
            }
        }
    }
    let now = jiff::ZonedDateTime::now().strftime("%Y-%m-%dT%H:%M:%S");
    format!("[Trash Info]\nPath={encoded}\nDeletionDate={now}\n")
}

/// Creates the record `name`, on the disk before the item moves; [`Error::Occupied`] when the name
/// is taken.
fn write_info(can: &Can, name: &OsStr, content: &str) -> Result<(), Error> {
    step("create the trash record")?;
    let file = rustix::fs::openat(
        &can.info,
        name,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .during("create the trash record")?;
    let mut file = File::from(file);
    let written = step("write the trash record")
        .and_then(|()| {
            file.write_all(content.as_bytes())
                .and_then(|()| file.sync_all())
                .during("write the trash record")
        })
        .and_then(|()| rustix::fs::fsync(can.info.as_fd()).during("write the trash record"));
    if written.is_err() {
        remove_info(can, name);
    }
    written
}

/// Whether the record `name` is one a crash left when this very item was to be trashed: it says the
/// same place, its item is not there, and it was not written just now.
fn is_left_over(can: &Can, target: &OsStr, name: &OsStr, info: &str) -> bool {
    let place = |info: &str| info.lines().nth(1).map(str::to_owned);
    let is_old = |stat: &Stat| {
        u64::try_from(stat.mtime.sec()).is_ok_and(|sec| {
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .is_ok_and(|now| now > Duration::from_secs(sec) + LEFT_OVER)
        })
    };
    matches!(Stat::at(&can.files, target), Err(Errno::NOENT))
        && Name::from_disk(name)
            .ok()
            .and_then(|name| open_regular(&can.info, &name).ok())
            .filter(|file| Stat::of(file).is_ok_and(|stat| stat.is_file() && is_old(&stat)))
            .is_some_and(|file| {
                let mut found = String::new();
                let read = File::from(file)
                    .take(info.len() as u64 + 1)
                    .read_to_string(&mut found);
                read.is_ok() && place(&found) == place(info)
            })
}

/// Removes a record of ours whose item did not go to the trash. One that cannot be removed does
/// nothing: trash windows leave out records without an item.
fn remove_info(can: &Can, name: &OsStr) {
    let _ = rustix::fs::unlinkat(&can.info, name, AtFlags::empty());
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn a_record_is_as_the_specification_says() {
        let info = trash_info(Path::new(OsStr::from_bytes(
            b"/home/u/a b/100%\xff\n\xc3\xa9.txt",
        )));
        let mut lines = info.lines();
        assert_eq!(lines.next(), Some("[Trash Info]"));
        assert_eq!(
            lines.next(),
            Some("Path=/home/u/a%20b/100%25%FF%0A%C3%A9.txt")
        );
        let date = lines.next().unwrap().strip_prefix("DeletionDate=").unwrap();
        date.parse::<jiff::civil::DateTime>().unwrap();
        assert_eq!(date.len(), 19);
        assert_eq!(lines.next(), None);
    }

    #[test]
    fn a_shared_trash_of_somebody_unknown_is_not_used() {
        let mut stat = Stat::at(rustix::fs::CWD, "/").unwrap();
        let mut trusted = |uid, mode| {
            stat.uid = uid;
            stat.mode = mode;
            is_trusted(&stat, 1000)
        };
        assert!(trusted(0, 0o1777));
        assert!(trusted(1000, 0o1777));
        assert!(!trusted(0, 0o777));
        assert!(!trusted(1001, 0o1777));
        // How `root` and everybody else show in a sandbox.
        assert!(!trusted(65_534, 0o1777));
    }

    #[test]
    fn names_in_the_trash_keep_their_extension() {
        let name = |name: &str, attempt| trash_name(OsStr::new(name), attempt).unwrap();
        assert_eq!(name("a.txt", 0), "a.txt");
        assert_eq!(name("a.txt", 1), "a.2.txt");
        assert_eq!(name(".hidden", 1), ".hidden.2");
        assert_eq!(name("folder", 2), "folder.3");
        assert_ne!(name("a", NUMBERED), name("a", NUMBERED));
    }

    proptest! {
        #[test]
        fn names_in_the_trash_leave_room_for_the_record(
            mut name in "[^/\0]{1,255}", attempt in 0..NUMBERED + 2,
        ) {
            // The longest a name can be, in whole characters.
            while name.len() > NAME_MAX {
                name.pop();
            }
            prop_assume!(name != "." && name != "..");
            let trashed = trash_name(OsStr::new(&name), attempt).unwrap();
            prop_assert!(!trashed.is_empty());
            prop_assert!(trashed.len() + INFO_SUFFIX.len() <= NAME_MAX);
            prop_assert!(trashed.to_str().is_some());
        }
    }
}
