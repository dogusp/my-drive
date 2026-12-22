//! A home folder of a test's own with a sync root and a trash in it.
//!
//! It is made in cargo's folder for tests, or in `MY_DRIVE_LOCAL_TEST_DIR`: that is how
//! `tools/local-tests/run.sh` runs the same tests on one file system after another.

#![allow(
    dead_code,
    unreachable_pub,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "shared by several test programs, where a panic is how a test fails"
)]

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    io::Write as _,
    ops::ControlFlow,
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
};

use my_drive_local::*;
use tempfile::TempDir;

pub struct World {
    pub dir: TempDir,
    pub root: SyncRoot,
    pub trash: Trash,
}

/// Where the tests make their folders.
pub fn base() -> PathBuf {
    std::env::var_os("MY_DRIVE_LOCAL_TEST_DIR")
        .map_or_else(|| env!("CARGO_TARGET_TMPDIR").into(), PathBuf::from)
}

pub fn folder_here() -> TempDir {
    let dir = TempDir::with_prefix_in("local-", base()).unwrap();
    fs::DirBuilder::new()
        .mode(0o700)
        .create(dir.path().join("home"))
        .unwrap();
    dir
}

/// The places of a user whose home is in `dir`; the test's own folder may be in `/tmp`.
pub fn places(dir: &Path) -> Places {
    let mut places = Places::new(&dir.join("home"), |_| None, OsStr::new(""));
    places.temporary = vec![dir.join("temporary")];
    places.refuse_memory = false;
    places
}

pub fn bind_at(dir: &Path, path: &Path) -> SyncRoot {
    let places = places(dir);
    let checked = check(path, &places, &[]).unwrap();
    bind(&checked.token, &checked.found, &places, &[]).unwrap()
}

impl World {
    pub fn new() -> Self {
        let dir = folder_here();
        let root = bind_at(dir.path(), &dir.path().join("home/OneDrive"));
        let trash = Trash::new(&dir.path().join("home/.local/share"));
        Self { dir, root, trash }
    }

    /// With or without `openat2`.
    pub fn with(openat2: bool) -> Self {
        let mut world = Self::new();
        if !openat2 {
            world.root = world.root.without_openat2();
        }
        world
    }

    pub fn path(&self, path: &str) -> PathBuf {
        self.root.path().join(path)
    }

    pub fn write(&self, path: &str, content: impl AsRef<[u8]>) -> FileState {
        fs::write(self.path(path), content).unwrap();
        self.state(path)
    }

    pub fn state(&self, path: &str) -> FileState {
        *self
            .root
            .look(&rel(path))
            .unwrap()
            .unwrap()
            .as_file()
            .unwrap()
    }

    pub fn read(&self, path: &str) -> String {
        String::from_utf8(fs::read(self.path(path)).unwrap()).unwrap()
    }

    /// A finished download of `content` in `folder`.
    pub fn ready(&self, folder: &str, content: &str) -> ReadyFile {
        self.try_ready(folder, content).unwrap()
    }

    pub fn try_ready(&self, folder: &str, content: &str) -> Result<ReadyFile, Error> {
        let temp =
            self.root
                .create_temp(&rel(folder), TempName::new()?, Some(content.len() as u64))?;
        temp.write_at(content.as_bytes(), 0)?;
        temp.finish(content.len() as u64, Same::new(content), Some(TIME))
    }

    /// Every file's content below the whole test folder, trash included.
    pub fn all_contents(&self) -> Vec<String> {
        contents_below(self.dir.path())
    }

    pub fn trashed(&self) -> Vec<String> {
        let files = self.dir.path().join("home/.local/share/Trash/files");
        if files.exists() {
            contents_below(&files)
        } else {
            Vec::new()
        }
    }

    /// Every name in the sync root but the marker, with the temporary ones shown as `<temporary>`.
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = walk(self.root.path())
            .into_iter()
            .map(|path| {
                path.strip_prefix(self.root.path())
                    .unwrap()
                    .display()
                    .to_string()
            })
            .filter(|name| name != ".my-drive-root")
            .map(|name| {
                if name.contains(".my-drive-tmp-") {
                    "<temporary>".to_owned()
                } else {
                    name
                }
            })
            .collect();
        names.sort();
        names
    }

    pub fn scan(&self, start: &str, options: ScanOptions) -> (Seen, ScanSummary) {
        let (seen, scanned) = self.scan_with(start, options);
        (seen, scanned.summary())
    }

    pub fn scanned(&self, start: &str) -> (Seen, Scanned) {
        self.scan_with(start, ScanOptions::default())
    }

    pub fn scan_with(&self, start: &str, options: ScanOptions) -> (Seen, Scanned) {
        let mut seen = Seen::default();
        let scanned = self
            .root
            .scan(&rel(start), options, &mut |event| {
                seen.take(event);
                ControlFlow::Continue(())
            })
            .unwrap();
        (seen, scanned)
    }

    /// Goes on with a scan that told `seen`.
    pub fn scan_again(&self, seen: &mut Seen, scanned: Scanned) -> Scanned {
        self.root
            .scan_again(scanned, ScanOptions::default(), &mut |event| {
                seen.take(event);
                ControlFlow::Continue(())
            })
            .unwrap()
    }
}

/// Something of the base without other links.
pub fn missing(path: &str, identity: Identity) -> Missing {
    Missing {
        path: rel(path),
        identity,
        links_left: 0,
    }
}

/// An identity nothing has.
pub const NOBODY: Identity = Identity {
    fs_id: 0,
    inode: 0,
    birth: None,
};

/// No names, no contents.
pub const NOTHING: [&str; 0] = [];

pub const TIME: Timestamp = match Timestamp::new(1_600_000_000, 123_000_000) {
    Some(time) => time,
    None => panic!(),
};

/// Content that must be exactly this.
pub struct Same {
    expected: Vec<u8>,
    got: Vec<u8>,
}

impl Same {
    pub fn new(expected: &str) -> Self {
        Self {
            expected: expected.into(),
            got: Vec::new(),
        }
    }
}

impl ContentCheck for Same {
    fn update(&mut self, piece: &[u8]) {
        self.got.extend_from_slice(piece);
    }

    fn matches(self) -> bool {
        self.expected == self.got
    }
}

/// What a scan told, by path.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Seen {
    pub files: BTreeMap<String, FileState>,
    pub folders: BTreeMap<String, FolderState>,
    pub skipped: BTreeMap<String, SkipReason>,
    pub unreadable: BTreeMap<String, Unreadable>,
    pub ends: BTreeMap<String, Reading>,
}

impl Seen {
    pub fn take(&mut self, event: ScanEvent<'_>) {
        let text = |path: &RelPath| path.as_path().to_string_lossy().into_owned();
        // Nothing is ever told twice.
        let new = match event {
            ScanEvent::Folder { path, state } => self.folders.insert(text(path), state).is_none(),
            ScanEvent::File {
                folder,
                name,
                state,
            } => self.files.insert(text(&folder.join(name)), state).is_none(),
            ScanEvent::Skipped {
                folder,
                name,
                reason,
            } => self
                .skipped
                .insert(text(&folder.join(name)), reason)
                .is_none(),
            ScanEvent::Unreadable {
                folder,
                name,
                reason,
            } => self
                .unreadable
                .insert(text(&folder.join(name)), reason)
                .is_none(),
            ScanEvent::FolderEnd { path, reading } => {
                self.ends.insert(text(path), reading).is_none()
            }
            ScanEvent::Again { path } => {
                let path = text(path);
                let folder = |item: &str| {
                    item.rsplit_once('/')
                        .map_or("", |(folder, _)| folder)
                        .to_owned()
                };
                self.files.retain(|item, _| folder(item) != path);
                self.skipped.retain(|item, _| folder(item) != path);
                self.unreadable.retain(|item, _| folder(item) != path);
                self.ends.remove(&path);
                self.folders.remove(&path).is_some()
            }
            ScanEvent::NoLonger { path } => {
                let path = text(path);
                let stays = |item: &String| {
                    item.strip_prefix(&path)
                        .is_none_or(|rest| !rest.is_empty() && !rest.starts_with('/'))
                };
                self.files.retain(|item, _| stays(item));
                self.skipped.retain(|item, _| stays(item));
                self.unreadable.retain(|item, _| stays(item));
                self.ends.retain(|item, _| stays(item));
                let told = self.folders.len();
                self.folders.retain(|item, _| stays(item));
                self.folders.len() < told
            }
            _ => panic!("an event this test does not know"),
        };
        assert!(new, "told twice: {event:?}");
    }
}

/// Lets the kernel's clock for file times move on: before Linux 6.13, and on some file systems
/// since, two changes within a hundredth of a second can have the same time.
pub fn tick() {
    std::thread::sleep(std::time::Duration::from_millis(25));
}

pub fn name(name: &str) -> Name {
    Name::from_disk(name).unwrap()
}

pub fn rel(path: &str) -> RelPath {
    path.split('/')
        .filter(|part| !part.is_empty())
        .fold(RelPath::root(), |path, part| path.join(&name(part)))
}

/// Every path below `folder`, following no link.
pub fn walk(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders = vec![folder.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                folders.push(entry.path());
            }
            found.push(entry.path());
        }
    }
    found
}

pub fn contents_below(folder: &Path) -> Vec<String> {
    walk(folder)
        .into_iter()
        .filter(|path| path.symlink_metadata().unwrap().is_file())
        .map(|path| String::from_utf8_lossy(&fs::read(path).unwrap()).into_owned())
        .collect()
}

/// What an editor does that saves by renaming.
pub fn save_by_rename(path: &Path, content: &str) {
    let temporary = path.with_extension("editor-swap");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&temporary)
        .unwrap();
    file.write_all(content.as_bytes()).unwrap();
    fs::rename(temporary, path).unwrap();
}

/// Runs `work` with `hook` called before each step, and forgets the hook after it. A panic of the
/// hook with [`Crash`] ends `work` as a killed process would, with `None`.
pub fn at_steps<T>(
    hook: impl FnMut(&'static str) -> std::io::Result<()> + 'static,
    work: impl FnOnce() -> T,
) -> Option<T> {
    on_step(hook);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
    no_hook();
    for program in PROGRAMS.take() {
        program.join().unwrap();
    }
    match result {
        Ok(result) => Some(result),
        Err(panic) if panic.is::<Crash>() => None,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

thread_local! {
    static PROGRAMS: std::cell::RefCell<Vec<std::thread::JoinHandle<()>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Does `action` as another program would, from a hook: when it has to wait for what my-drive is
/// doing (a lease), my-drive goes on, and [`at_steps`] waits for its end.
pub fn another_program(action: impl FnOnce() + Send + 'static) {
    let program = std::thread::spawn(action);
    for _ in 0..50 {
        if program.is_finished() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    PROGRAMS.with_borrow_mut(|programs| programs.push(program));
}

/// A flag a hook can set.
pub fn flag() -> (
    std::rc::Rc<std::cell::Cell<bool>>,
    std::rc::Rc<std::cell::Cell<bool>>,
) {
    let flag = std::rc::Rc::new(std::cell::Cell::new(false));
    (std::rc::Rc::clone(&flag), flag)
}

/// What a program can do to the file `x` at any moment.
pub const EDITS: [&str; 6] = ["write", "append", "save", "delete", "folder", "link"];

pub fn edit(path: &Path, how: &str) {
    match how {
        "write" => fs::write(path, "edit").unwrap(),
        "append" => {
            use std::io::Write as _;
            // Not created: that would be another file.
            if let Ok(mut file) = fs::OpenOptions::new().append(true).open(path) {
                file.write_all(b" edit").unwrap();
            }
        }
        "save" => save_by_rename(path, "edit"),
        "delete" => fs::remove_file(path).unwrap(),
        "folder" => {
            fs::remove_file(path).unwrap();
            fs::create_dir(path).unwrap();
            fs::write(path.join("inside"), "edit").unwrap();
        }
        "link" => {
            fs::remove_file(path).unwrap();
            std::os::unix::fs::symlink("elsewhere", path).unwrap();
        }
        _ => unreachable!(),
    }
}

pub fn set_attribute(path: &Path, name: &str, value: &[u8]) {
    let flags = rustix::fs::XattrFlags::empty();
    rustix::fs::setxattr(path, name, value, flags).unwrap();
}

/// An access list: `rw-` for the user, `group` for the group, `rw-` for user 65533, a mask of
/// `rw-`, nothing for others.
pub fn access_list(group: u16) -> Vec<u8> {
    let mut list = 2_u32.to_le_bytes().to_vec();
    for (tag, permissions, id) in [
        (0x01_u16, 6, u32::MAX),
        (0x02, 6, 65_533),
        (0x04, group, u32::MAX),
        (0x10, 6, u32::MAX),
        (0x20, 0, u32::MAX),
    ] {
        list.extend(tag.to_le_bytes());
        list.extend(permissions.to_le_bytes());
        list.extend(id.to_le_bytes());
    }
    list
}

/// The payload of a simulated crash; no message is printed for it.
pub struct Crash;

pub fn crash() -> ! {
    std::panic::resume_unwind(Box::new(Crash))
}

/// A hook that does `action` once, at the step number `at` (from 0).
pub fn once_at(
    at: usize,
    mut action: impl FnMut() -> std::io::Result<()> + 'static,
) -> impl FnMut(&'static str) -> std::io::Result<()> + 'static {
    let mut step = 0;
    move |_| {
        step += 1;
        if step - 1 == at { action() } else { Ok(()) }
    }
}

/// How many steps `work` takes.
pub fn count_steps(work: impl FnOnce()) -> usize {
    let count = std::rc::Rc::new(std::cell::Cell::new(0));
    let counter = std::rc::Rc::clone(&count);
    at_steps(
        move |_| {
            counter.set(counter.get() + 1);
            Ok(())
        },
        work,
    );
    count.get()
}

/// Lines of a version's content.
const LINES: usize = 4000;

pub fn versioned(version: u64) -> String {
    format!("version {version}\n").repeat(LINES)
}

/// The version of a whole content.
pub fn version(text: &str) -> Option<u64> {
    let version = text
        .lines()
        .next()?
        .strip_prefix("version ")?
        .parse()
        .ok()?;
    (text == versioned(version)).then_some(version)
}

/// Replaces the file `x` of the root in `dir` by its next version again and again, and tells
/// `placed` each version once it and the way of the old one to the trash are on the disk.
pub fn write_forever(dir: &Path, mut placed: impl FnMut(u64)) {
    let root = bind_at(dir, &dir.join("home/OneDrive"));
    let trash = Trash::new(&dir.join("home/.local/share"));
    loop {
        let old = root.look(&rel("x")).unwrap().unwrap();
        let old = old.as_file().unwrap();
        let now = version(&fs::read_to_string(root.path().join("x")).unwrap()).unwrap();
        let text = versioned(now + 1);
        let temp = root
            .create_temp(&rel(""), TempName::new().unwrap(), Some(text.len() as u64))
            .unwrap();
        for (number, piece) in text.as_bytes().chunks(10_000).enumerate() {
            temp.write_at(piece, number as u64 * 10_000).unwrap();
        }
        let ready = temp
            .finish(text.len() as u64, Same::new(&text), Some(TIME))
            .unwrap();
        let done = root.replace(&ready, &name("x"), old).unwrap();
        root.trash_displaced(&trash, &done.previous, &name("x"))
            .unwrap();
        placed(now + 1);
    }
}

/// Checks that `x` of the root at `root` holds one whole version, and that every version before it
/// is still somewhere below `dir`; the version.
pub fn check_versions(dir: &Path, root: &Path) -> u64 {
    let shown = fs::read(root.join("x")).unwrap();
    let shown = version(&String::from_utf8_lossy(&shown)).expect("a whole version");
    let mut versions: Vec<u64> = contents_below(dir)
        .iter()
        .filter_map(|text| version(text))
        .collect();
    versions.sort_unstable();
    versions.dedup();
    // The next one may be written, but not yet placed.
    versions.retain(|version| *version <= shown);
    assert_eq!(versions, (0..=shown).collect::<Vec<_>>());
    shown
}
