//! The engine against a real folder and a real database, with a drive in memory that people use and
//! that fails, a user at the disk between any two steps, and a crash or a full disk at any of
//! them.
//!
//! What must hold after every cycle, whatever happened: no content the user has not given up
//! themselves is gone from the disk (the trash counts for versions that came from the drive, never
//! for what was only here), and the drive is as people left it. And when everybody rests, so does the engine,
//! with everything of the drive here that was not changed or deleted here.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_lines,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "a test's helpers"
)]

use std::{
    any::Any,
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    io::{Read as _, Write as _},
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex, MutexGuard, mpsc},
    time::Duration,
};

use my_drive_local::{Places, Trash};
use my_drive_onedrive::{Partial, QuickXorHash};
use my_drive_state::{
    AccountKey, Answer, DeltaItem, DeltaLink, DeltaPage, DriveId, DriveKey, HashKind, ItemId,
    ItemKind, PageLink, RemoteEntry, RootKey, Store, Tombstone,
    fuzzing::{Crashed, Stop as StateStop, never_stopped, stop_after},
};
use my_drive_sync::Limits;
use proptest::prelude::*;
use tempfile::TempDir;
use tokio::{
    io::{AsyncWrite, AsyncWriteExt as _},
    runtime::Runtime,
    sync::watch,
};

use crate::{
    Database, Settings, Verdict, convert,
    drive::{Drive, DriveError, FetchError, Fetched, Wanted},
    engine::Shared,
    issues::Group,
    journal::Journal,
    view::Answered,
    worker::{Halt, Next, Parts, Worker},
};

const EIO: i32 = 5;
/// No such file, not allowed, busy, there already, no space, read only.
const REFUSALS: [i32; 6] = [2, 13, 16, 17, 28, 30];

const ROOT: &str = "root";
const ACCOUNT: &str = "0123456789abcdef0123456789abcdef";

/// Numbers from a seed.
#[derive(Debug, Clone)]
struct Script(u64);

impl Script {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^ (mixed >> 31)
    }

    fn below(&mut self, end: usize) -> usize {
        (self.next() % end.max(1) as u64) as usize
    }

    fn one_in(&mut self, chance: usize) -> bool {
        self.below(chance) == 0
    }
}

/// A content: its number first, so that a file says which one it is.
fn content(number: usize) -> Vec<u8> {
    // Some are longer than one write.
    let length = if number.is_multiple_of(7) {
        9000
    } else {
        number % 5
    };
    format!("<{number}>{}", "x".repeat(length)).into_bytes()
}

fn number_of(bytes: &[u8]) -> Option<usize> {
    let end = bytes.iter().position(|byte| *byte == b'>')?;
    let number = std::str::from_utf8(bytes.get(1..end)?).ok()?.parse().ok()?;
    (content(number) == bytes).then_some(number)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Node {
    parent: String,
    name: String,
    /// `None` for a folder.
    content: Option<usize>,
    /// Every content it ever had.
    history: Vec<usize>,
    /// What is sent is not what is described.
    altered: bool,
    /// Whether the drive gives a hash.
    hashed: bool,
    changed: u64,
}

/// What the drive does instead of its work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mood {
    Fine,
    Offline,
    Throttled,
    Fails,
    /// Breaks off after half of the content.
    Breaks,
    Differs,
    Later,
    StartAgain,
    Panics,
    /// Fine, but not at once.
    Slow,
}

/// What was deleted there, as the feed tells it.
#[derive(Debug)]
struct Gone {
    id: String,
    node: Node,
    when: u64,
}

#[derive(Debug)]
struct Cloud {
    nodes: BTreeMap<String, Node>,
    gone: Vec<Gone>,
    clock: u64,
    next: usize,
    /// Of the requests that come; then it is fine.
    moods: Vec<Mood>,
    fetches: usize,
    /// How many bytes each fetch began with.
    began_at: Vec<u64>,
}

impl Cloud {
    fn touch(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    fn add(&mut self, parent: &str, name: &str, content: Option<usize>) -> String {
        let id = format!("i{}", self.next);
        self.next += 1;
        let changed = self.touch();
        self.nodes.insert(
            id.clone(),
            Node {
                parent: parent.to_owned(),
                name: name.to_owned(),
                content,
                history: content.into_iter().collect(),
                altered: false,
                hashed: true,
                changed,
            },
        );
        id
    }

    fn edit(&mut self, id: &str, content: usize) {
        let changed = self.touch();
        let node = self.nodes.get_mut(id).unwrap();
        node.content = Some(content);
        node.history.push(content);
        node.changed = changed;
    }

    fn relocate(&mut self, id: &str, parent: &str, name: &str) {
        let changed = self.touch();
        let node = self.nodes.get_mut(id).unwrap();
        (node.parent, node.name, node.changed) = (parent.to_owned(), name.to_owned(), changed);
    }

    fn inside(&self, id: &str, folder: &str) -> bool {
        let mut at = id;
        loop {
            if at == folder {
                return true;
            }
            match self.nodes.get(at) {
                Some(node) => at = &node.parent,
                None => return false,
            }
        }
    }

    fn remove(&mut self, id: &str) {
        let when = self.touch();
        let all: Vec<String> = self
            .nodes
            .keys()
            .filter(|one| self.inside(one, id))
            .cloned()
            .collect();
        for one in all {
            let node = self.nodes.remove(&one).unwrap();
            // As a personal drive: only the folder is reported.
            if one == id {
                self.gone.push(Gone {
                    id: one,
                    node,
                    when,
                });
            }
        }
    }

    fn taken(&self, parent: &str, name: &str) -> bool {
        self.nodes
            .values()
            .any(|node| node.parent == parent && node.name.eq_ignore_ascii_case(name))
    }

    fn describe(&self, id: &str) -> RemoteEntry {
        let node = &self.nodes[id];
        let bytes = node.content.map(content);
        let described = |bytes: &Vec<u8>| {
            if node.altered {
                [bytes.as_slice(), b"!"].concat()
            } else {
                bytes.clone()
            }
        };
        let bytes = bytes.as_ref().map(described);
        RemoteEntry {
            id: item_id(id),
            parent: Some(item_id(&node.parent)),
            name: node.name.clone(),
            kind: if bytes.is_some() {
                ItemKind::File
            } else {
                ItemKind::Folder
            },
            size: bytes.as_ref().map(|bytes| bytes.len() as u64),
            hash: bytes
                .as_ref()
                .filter(|_| node.hashed)
                .map(|bytes| QuickXorHash::of(bytes).to_string()),
            etag: Some(format!("e{}", node.changed)),
            ctag: node.content.map(|content| format!("c{content}")),
            modified_ms: Some(1_600_000_000_123 + node.changed as i64 * 1000),
        }
    }

    fn path(&self, id: &str) -> PathBuf {
        let mut names = Vec::new();
        let mut at = id;
        while let Some(node) = self.nodes.get(at) {
            names.push(node.name.as_str());
            at = &node.parent;
        }
        names.iter().rev().collect()
    }
}

fn item_id(id: &str) -> ItemId {
    ItemId::new(id).unwrap()
}

/// The drive as the engine reaches it.
#[derive(Debug, Clone)]
struct Fake(Arc<Mutex<Cloud>>);

impl Fake {
    fn cloud(&self) -> MutexGuard<'_, Cloud> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn mood(&self) -> Mood {
        self.cloud().moods.pop().unwrap_or(Mood::Fine)
    }
}

impl Drive for Fake {
    async fn ask(&self, item: &ItemId) -> Result<Answer, DriveError> {
        match self.mood() {
            Mood::Offline => return Err(DriveError::Offline),
            Mood::Throttled => return Err(DriveError::Throttled(None)),
            Mood::Fails => return Err(DriveError::Failed("a fault".to_owned())),
            Mood::Slow => tokio::time::sleep(Duration::from_millis(300)).await,
            _ => {}
        }
        let cloud = self.cloud();
        Ok(if cloud.nodes.contains_key(item.as_str()) {
            Answer::Item(DeltaItem::Present(cloud.describe(item.as_str())))
        } else {
            Answer::NotFound
        })
    }

    async fn fetch<W>(
        &self,
        file: &Wanted,
        partial: &mut Partial,
        writer: &mut W,
        mut progress: impl FnMut(u64) + Send,
        _: impl Future<Output = ()> + Send,
    ) -> Result<Fetched, FetchError>
    where
        W: AsyncWrite + Unpin + Send,
    {
        let mood = self.mood();
        match mood {
            Mood::Offline => return Err(DriveError::Offline.into()),
            Mood::Throttled => return Err(DriveError::Throttled(None).into()),
            Mood::Fails => return Err(DriveError::Failed("a fault".to_owned()).into()),
            Mood::Differs => return Err(FetchError::Differs { try_later: false }),
            Mood::Later => return Err(FetchError::Differs { try_later: true }),
            Mood::StartAgain => return Err(FetchError::StartAgain),
            Mood::Panics => panic!("a fault in the program"),
            Mood::Fine | Mood::Breaks | Mood::Slow => {}
        }
        let bytes = {
            let mut cloud = self.cloud();
            cloud.fetches += 1;
            cloud.began_at.push(partial.received());
            let version = |cloud: &Cloud| {
                let entry = cloud.describe(file.item.as_str());
                (entry.size, entry.ctag)
            };
            if !cloud.nodes.contains_key(file.item.as_str())
                || version(&cloud) != (file.version.size, file.version.ctag.clone())
            {
                return Err(FetchError::Changed);
            }
            content(cloud.nodes[file.item.as_str()].content.unwrap())
        };
        let from = partial.received() as usize;
        if from > bytes.len() {
            return Err(FetchError::StartAgain);
        }
        let rest = &bytes[from..];
        let sent = if mood == Mood::Breaks {
            &rest[..rest.len() / 2]
        } else {
            rest
        };
        for piece in sent.chunks(4000) {
            writer
                .write_all(piece)
                .await
                .map_err(|_| FetchError::Write)?;
            progress(from as u64 + piece.len() as u64);
        }
        if mood == Mood::Breaks {
            return Err(FetchError::Interrupted);
        }
        Ok(Fetched {
            size: bytes.len() as u64,
            hash: QuickXorHash::of(&bytes),
        })
    }
}

/// The user at the disk, and what they gave up.
#[derive(Debug)]
struct User {
    script: Script,
    root: PathBuf,
    /// The next content's number, on both sides.
    contents: usize,
    /// Contents written here and nowhere else.
    own: BTreeSet<usize>,
    /// Contents the user overwrote or deleted here.
    let_go: BTreeSet<usize>,
    /// Contents the user moved or renamed.
    moved: BTreeSet<usize>,
    /// Where the user moved something to.
    moved_to: BTreeSet<PathBuf>,
    /// Which content each of the user's edits was made from.
    made_from: BTreeMap<usize, usize>,
    log: Vec<String>,
}

fn below(folder: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        found.push(path.clone());
        if path.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            below(&path, found);
        }
    }
}

fn is_ours(path: &Path) -> bool {
    path.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.starts_with(".my-drive"))
}

/// Without waiting for the engine, which may hold a lease on it.
fn read(path: &Path) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(0x800)
        .open(path)
        .ok()?;
    file.read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

impl User {
    fn all(&self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        below(&self.root, &mut found);
        found.retain(|path| !is_ours(path));
        found
    }

    fn edited(&mut self, before: Option<usize>, number: usize) {
        if let Some(before) = before {
            self.let_go.insert(before);
            self.made_from.insert(number, before);
        }
    }

    /// Whether the user moved a file that ever had one of `contents`, also after editing it.
    fn has_moved(&self, contents: &[usize]) -> bool {
        self.moved.iter().any(|moved| {
            let mut at = Some(moved);
            while let Some(number) = at {
                if contents.contains(number) {
                    return true;
                }
                at = self.made_from.get(number);
            }
            false
        })
    }

    fn new_content(&mut self) -> usize {
        self.contents += 1;
        self.contents
    }

    /// Everything readable below `path`; `None` when the engine holds a part of it.
    fn numbers(path: &Path) -> Option<Vec<usize>> {
        let mut paths = vec![path.to_owned()];
        below(path, &mut paths);
        let mut numbers = Vec::new();
        for path in paths {
            let is_file = path.symlink_metadata().ok()?.is_file();
            if is_file && !is_ours(&path) {
                numbers.extend(number_of(&read(&path)?));
            } else if is_file {
                // The user never touches a folder a download is in half-way.
                return None;
            }
        }
        Some(numbers)
    }

    fn act(&mut self) {
        let all = self.all();
        let mut folders = vec![self.root.clone()];
        folders.extend(all.iter().filter(|path| path.is_dir()).cloned());
        let folder = folders[self.script.below(folders.len())].clone();
        let name = ["a", "b", "c", "d.txt", "E"][self.script.below(5)];
        let to = folder.join(name);
        let picked = (!all.is_empty()).then(|| all[self.script.below(all.len())].clone());
        let is_free = !to.exists();
        match (self.script.below(8), picked) {
            (0, _) if is_free => {
                let number = self.new_content();
                if fs::write(&to, content(number)).is_ok() {
                    self.own.insert(number);
                    self.log
                        .push(format!("user: new {} = {number}", to.display()));
                }
            }
            (1, _) if is_free => {
                let _ = fs::create_dir(&to);
                self.log.push(format!("user: folder {}", to.display()));
            }
            (2, Some(path)) if path.is_file() => {
                let Some(before) = read(&path) else { return };
                let file = fs::OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .custom_flags(0x800)
                    .open(&path);
                let Ok(mut file) = file else { return };
                let number = self.new_content();
                file.write_all(&content(number)).unwrap();
                self.own.insert(number);
                self.edited(number_of(&before), number);
                self.log
                    .push(format!("user: edit {} = {number}", path.display()));
            }
            (3, Some(path)) if path.is_file() => {
                let Some(before) = read(&path) else { return };
                let number = self.new_content();
                let new = folder.join("saving");
                fs::write(&new, content(number)).unwrap();
                if fs::rename(&new, &path).is_ok() {
                    self.own.insert(number);
                    self.edited(number_of(&before), number);
                } else {
                    let _ = fs::remove_file(&new);
                }
                self.log
                    .push(format!("user: save {} = {number}", path.display()));
            }
            (4, Some(path)) => {
                let Some(numbers) = Self::numbers(&path) else {
                    return;
                };
                let done = if path.is_dir() {
                    fs::remove_dir_all(&path)
                } else {
                    fs::remove_file(&path)
                };
                if done.is_ok() {
                    self.let_go.extend(numbers);
                }
                self.log.push(format!("user: delete {}", path.display()));
            }
            (5 | 6, Some(path)) if is_free && !folder.starts_with(&path) => {
                let Some(numbers) = Self::numbers(&path) else {
                    return;
                };
                if fs::rename(&path, &to).is_ok() {
                    self.moved.extend(numbers);
                    self.moved_to.insert(to.clone());
                }
                self.log
                    .push(format!("user: move {} to {}", path.display(), to.display()));
            }
            (7, _) if is_free => {
                let _ = std::os::unix::fs::symlink("/nowhere", &to);
                self.log.push(format!("user: link {}", to.display()));
            }
            _ => {}
        }
    }
}

/// A page of the change feed with all that is new since `since`; up to where the database knows the
/// drive then.
fn feed(database: &Database, drive: DriveKey, fake: &Fake, since: Option<u64>) -> Option<u64> {
    let cloud = fake.cloud();
    let mut items: Vec<DeltaItem> = Vec::new();
    if since.is_none() {
        items.push(DeltaItem::Present(RemoteEntry {
            id: item_id(ROOT),
            parent: None,
            name: "root".to_owned(),
            kind: ItemKind::Root,
            size: None,
            hash: None,
            etag: None,
            ctag: None,
            modified_ms: None,
        }));
    }
    for Gone { id, node, when, .. } in &cloud.gone {
        if since.is_some_and(|since| *when > since) {
            items.push(DeltaItem::Deleted(Tombstone {
                id: item_id(id),
                parent: Some(item_id(&node.parent)),
                name: Some(node.name.clone()),
                kind: None,
            }));
        }
    }
    for (id, node) in &cloud.nodes {
        if since.is_none_or(|since| node.changed > since) {
            items.push(DeltaItem::Present(cloud.describe(id)));
        }
    }
    let link = DeltaLink::new(&format!("https://drive.example/{}", cloud.clock)).unwrap();
    let mut store = database.store();
    let cursor = store.cursor(drive).unwrap();
    store
        .apply_delta_page(
            drive,
            &cursor,
            &DeltaPage {
                items,
                link: PageLink::Final(link),
            },
        )
        .unwrap();
    // An answer may have asked for everything to be listed again.
    let again = store.cursor(drive).unwrap().link().is_none();
    (!again).then_some(cloud.clock)
}

struct World {
    dir: TempDir,
    runtime: Runtime,
    fake: Fake,
    user: Rc<RefCell<User>>,
    script: Script,
    database: Arc<Database>,
    shared: Arc<Shared>,
    decided: Vec<my_drive_sync::Decision>,
    drive: DriveKey,
    root: RootKey,
    now: Arc<Mutex<i64>>,
    limits: Limits,
    /// The clock of the drive up to which the database knows it.
    known: Option<u64>,
    halts: Vec<Halt>,
}

fn places(dir: &Path) -> Places {
    let mut places = Places::new(&dir.join("home"), |_| None, OsStr::new(""));
    places.temporary = vec![dir.join("temporary")];
    places.refuse_memory = false;
    places
}

impl World {
    fn new(seed: u64) -> Self {
        let dir = TempDir::with_prefix("engine-").unwrap();
        fs::DirBuilder::new()
            .mode(0o700)
            .create(dir.path().join("home"))
            .unwrap();
        let path = dir.path().join("home/OneDrive");
        let places = places(dir.path());
        let checked = my_drive_local::check(&path, &places, &[]).unwrap();
        let bound = my_drive_local::bind(&checked.token, &checked.found, &places, &[]).unwrap();
        let mut store = Store::open(&dir.path().join("state"), &account(), None)
            .unwrap()
            .store;
        let drive = store
            .add_drive(&DriveId::new("drive").unwrap(), HashKind::QuickXor)
            .unwrap();
        let record = bound.record();
        let root = store
            .add_sync_root(
                drive,
                &item_id(ROOT),
                bound.path(),
                convert::kept_identity(record.identity),
                &convert::kept_mark(&record),
            )
            .unwrap();
        let cloud = Cloud {
            nodes: BTreeMap::new(),
            gone: Vec::new(),
            clock: 0,
            next: 0,
            moods: Vec::new(),
            fetches: 0,
            began_at: Vec::new(),
        };
        let user = User {
            script: Script(seed ^ 0x55),
            root: bound.path().to_owned(),
            contents: 0,
            own: BTreeSet::new(),
            let_go: BTreeSet::new(),
            moved: BTreeSet::new(),
            moved_to: BTreeSet::new(),
            made_from: BTreeMap::new(),
            log: Vec::new(),
        };
        Self {
            dir,
            runtime: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap(),
            fake: Fake(Arc::new(Mutex::new(cloud))),
            user: Rc::new(RefCell::new(user)),
            script: Script(seed),
            database: Arc::new(Database::new(store)),
            shared: Arc::new(Shared::new().0),
            decided: Vec::new(),
            drive,
            root,
            now: Arc::new(Mutex::new(1_700_000_000)),
            limits: Limits::new(90, 10_000).unwrap(),
            known: None,
            halts: Vec::new(),
        }
    }

    fn settings(&self) -> Settings {
        let now = Arc::clone(&self.now);
        let mut settings = Settings::new(
            self.dir.path().join("journal.db"),
            Trash::new(&self.dir.path().join("home/.local/share")),
            "laptop".to_owned(),
        );
        settings.limits = self.limits;
        settings.open_quiet = Duration::ZERO;
        settings.clock = Arc::new(move || *now.lock().unwrap());
        settings
    }

    fn worker(&self) -> Worker<Fake> {
        let settings = self.settings();
        let (sender, receiver) = mpsc::channel();
        let (keep, stopping) = watch::channel(false);
        std::mem::forget(keep);
        let mut worker = Worker::new(Parts {
            database: Arc::clone(&self.database),
            drive: Arc::new(self.fake.clone()),
            runtime: self.runtime.handle().clone(),
            key: (self.drive, self.root),
            journal: Journal::open(&settings.journal).unwrap(),
            settings,
            shared: Arc::clone(&self.shared),
            sender,
            receiver,
            stopping,
        });
        worker.one_by_one = true;
        worker
    }

    fn path(&self, path: &str) -> PathBuf {
        self.user.borrow().root.join(path)
    }

    /// Brings what the database knows of the drive up to date.
    fn feed(&mut self) {
        self.known = feed(&self.database, self.drive, &self.fake, self.known);
    }

    /// The program was killed: only what is on the disk is left.
    fn restart(&mut self) {
        let empty = Shared::new().0;
        self.shared = Arc::new(empty);
        self.shared.desk().decisions.clone_from(&self.decided);
        let folder = self.dir.path().join("state");
        // The lock and the file go with the old store.
        let spare = Store::open(&self.dir.path().join("spare"), &account(), None)
            .unwrap()
            .store;
        *self.database.store() = spare;
        let store = Store::open(&folder, &account(), None).unwrap().store;
        self.database = Arc::new(Database::new(store));
    }

    /// Cycles until the engine rests.
    fn sync(&mut self) -> Worker<Fake> {
        let mut worker = self.worker();
        self.sync_with(&mut worker);
        worker
    }

    fn sync_with(&mut self, worker: &mut Worker<Fake>) {
        for _ in 0..60 {
            self.feed();
            match worker.cycle() {
                Ok(Next::Rest) if self.known.is_some() => return,
                Ok(_) => {}
                Err(halt) => self.halts.push(halt),
            }
        }
        panic!(
            "the engine does not rest: {:?} {:#?}",
            self.halts,
            worker.issues.list()
        );
    }

    fn read(&self, path: &str) -> Option<usize> {
        number_of(&fs::read(self.path(path)).ok()?)
    }

    /// Every name in the root but ours.
    fn names(&self) -> Vec<String> {
        let user = self.user.borrow();
        user.all()
            .iter()
            .map(|path| path.strip_prefix(&user.root).unwrap().display().to_string())
            .collect()
    }

    fn numbers_in(folder: &Path) -> BTreeSet<usize> {
        let mut paths = Vec::new();
        below(folder, &mut paths);
        paths
            .iter()
            .filter(|path| path.symlink_metadata().is_ok_and(|meta| meta.is_file()))
            .filter_map(|path| number_of(&fs::read(path).ok()?))
            .collect()
    }

    fn trashed(&self) -> BTreeSet<usize> {
        Self::numbers_in(&self.dir.path().join("home/.local/share/Trash/files"))
    }

    fn write(&self, path: &str) -> usize {
        let number = self.user.borrow_mut().new_content();
        fs::write(self.path(path), content(number)).unwrap();
        self.user.borrow_mut().own.insert(number);
        number
    }

    fn put(&self, parent: &str, name: &str) -> (String, usize) {
        let number = self.user.borrow_mut().new_content();
        let id = self.fake.cloud().add(parent, name, Some(number));
        (id, number)
    }

    fn edit_there(&self, id: &str) -> usize {
        let number = self.user.borrow_mut().new_content();
        self.fake.cloud().edit(id, number);
        number
    }

    /// Whether nothing the user has here is lost.
    fn check(&self) -> Result<(), String> {
        let user = self.user.borrow();
        let here = Self::numbers_in(&user.root);
        if let Some(lost) = user
            .own
            .iter()
            .find(|number| !user.let_go.contains(number) && !here.contains(number))
        {
            return Err(format!("content {lost}, which was only here, is lost"));
        }
        Ok(())
    }

    /// One change by somebody at the drive.
    fn use_drive(&mut self) {
        let mut cloud = self.fake.cloud();
        let mut folders: Vec<String> = cloud
            .nodes
            .iter()
            .filter(|(_, node)| node.content.is_none())
            .map(|(id, _)| id.clone())
            .collect();
        folders.push(ROOT.to_owned());
        let folder = folders[self.script.below(folders.len())].clone();
        let name = ["a", "b", "c", "d.txt", "E"][self.script.below(5)];
        let ids: Vec<String> = cloud.nodes.keys().cloned().collect();
        let picked = (!ids.is_empty()).then(|| ids[self.script.below(ids.len())].clone());
        let is_free = !cloud.taken(&folder, name);
        let line = match (self.script.below(9), picked) {
            (0..=2, _) if is_free => {
                let number = self.user.borrow_mut().new_content();
                let id = cloud.add(&folder, name, Some(number));
                let node = cloud.nodes.get_mut(&id).unwrap();
                node.altered = self.script.one_in(8);
                node.hashed = node.altered || !self.script.one_in(6);
                format!("drive: new {name} = {number} as {id} in {folder}")
            }
            (3, _) if is_free => {
                let id = cloud.add(&folder, name, None);
                format!("drive: folder {name} as {id} in {folder}")
            }
            (4 | 5, Some(id)) if cloud.nodes[&id].content.is_some() => {
                let number = self.user.borrow_mut().new_content();
                cloud.edit(&id, number);
                format!("drive: edit {id} = {number}")
            }
            (6, Some(id)) => {
                cloud.remove(&id);
                format!("drive: delete {id}")
            }
            (7 | 8, Some(id)) if is_free && !cloud.inside(&folder, &id) => {
                cloud.relocate(&id, &folder, name);
                format!("drive: move {id} to {}", cloud.path(&id).display())
            }
            _ => return,
        };
        drop(cloud);
        self.user.borrow_mut().log.push(line);
    }

    /// A course of random events, then quiet.
    fn course(&mut self) -> Result<(), String> {
        let rounds = 2 + self.script.below(6);
        let mut worker = Some(self.worker());
        for _ in 0..rounds {
            for _ in 0..self.script.below(4) {
                self.use_drive();
            }
            for _ in 0..self.script.below(3) {
                self.user.borrow_mut().act();
            }
            if self.script.one_in(3) {
                let mood = [
                    Mood::Offline,
                    Mood::Throttled,
                    Mood::Fails,
                    Mood::Breaks,
                    Mood::Differs,
                    Mood::Later,
                    Mood::StartAgain,
                ][self.script.below(7)];
                let at = self.script.below(4);
                let mut moods = vec![mood];
                moods.extend(std::iter::repeat_n(Mood::Fine, at));
                self.fake.cloud().moods = moods;
            }
            if !self.script.one_in(5) {
                self.feed();
            }
            let drive = self.fake.cloud().nodes.clone();
            let mut one = worker.take().unwrap_or_else(|| self.worker());
            let after = 1 + self.script.below(90);
            match self.script.below(6) {
                0 => stop_after(after as u32 / 4, StateStop::Crash),
                1 => stop_after(after as u32 / 4, StateStop::DiskFull),
                2 => self.hook(after, Event::Crash),
                3 => self.hook(after, Event::Fails),
                4 => {
                    let code = REFUSALS[self.script.below(REFUSALS.len())];
                    self.hook(after, Event::Refuses(code));
                }
                _ => self.hook(after, Event::User),
            }
            let result = catch_unwind(AssertUnwindSafe(|| one.cycle()));
            unhook();
            let line = match &result {
                Ok(end) => format!("cycle: {end:?}"),
                Err(crash) => format!("cycle: crash at {}", crash_name(&**crash)?),
            };
            self.user.borrow_mut().log.push(line);
            self.check()?;
            if self.fake.cloud().nodes != drive {
                return Err("the engine changed the drive".to_owned());
            }
            if result.is_ok() {
                self.answer(&one)?;
                worker = Some(one);
            } else {
                drop(one);
                self.restart();
            }
            *self.now.lock().unwrap() += 30;
        }
        self.rest(worker)
    }

    fn answer(&mut self, worker: &Worker<Fake>) -> Result<(), String> {
        let Some(stop) = &worker.view.stop else {
            return Ok(());
        };
        let verdict = if self.script.one_in(2) {
            Verdict::Delete
        } else {
            Verdict::KeepHere
        };
        let answered = self.shared.desk().answer(stop.id, verdict);
        self.decided.clone_from(&self.shared.desk().decisions);
        self.user
            .borrow_mut()
            .log
            .push(format!("user: {verdict:?}: {answered:?}"));
        if answered == Answered::Changed {
            return Err("a stop that is shown cannot be answered".to_owned());
        }
        Ok(())
    }

    /// Everybody rests: so must the engine, in the state it should be in.
    fn rest(&mut self, worker: Option<Worker<Fake>>) -> Result<(), String> {
        self.fake.cloud().moods.clear();
        let mut worker = worker.unwrap_or_else(|| self.worker());
        let mut quiet = 0;
        for _ in 0..60 {
            // Longer than any file waits.
            *self.now.lock().unwrap() += 25 * 3600;
            worker.issues.retry_now();
            self.feed();
            match worker.cycle() {
                Ok(Next::Rest) if self.known.is_some() => quiet += 1,
                Ok(_) => quiet = 0,
                Err(halt) => {
                    self.user.borrow_mut().log.push(format!("rest: {halt:?}"));
                    quiet = 0;
                }
            }
            self.answer(&worker)?;
            if worker.view.stop.is_some() && !self.fake.cloud().nodes.is_empty() {
                quiet = 0;
            }
            if quiet == 2 {
                break;
            }
        }
        if quiet < 2 {
            return Err(format!("the engine does not rest: {:#?}", worker.view));
        }
        self.check()?;
        self.compare(&worker)
    }

    fn compare(&self, worker: &Worker<Fake>) -> Result<(), String> {
        let user = self.user.borrow();
        if worker.view.stop.is_some() {
            // An empty drive: nothing is done, not even with what is left of a download.
            return Ok(());
        }
        if !worker
            .journal
            .temp_files(self.bound_id())
            .unwrap()
            .is_empty()
        {
            return Err("a temporary file is still written down".to_owned());
        }
        let mut paths = Vec::new();
        below(&user.root, &mut paths);
        if let Some(left) = paths.iter().find(|path| {
            path.file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name.starts_with(".my-drive-tmp"))
        }) {
            return Err(format!("{} was left behind", left.display()));
        }
        let here = Self::numbers_in(&user.root);
        let cloud = self.fake.cloud();
        for (id, node) in &cloud.nodes {
            let Some(content) = node.content else {
                continue;
            };
            let changed_here = node
                .history
                .iter()
                .any(|number| user.let_go.contains(number));
            let mut at = Some(id.as_str());
            let mut has_issue = false;
            while let Some(one) = at {
                has_issue |= worker.issues.has(one);
                at = cloud.nodes.get(one).map(|node| node.parent.as_str());
            }
            if !here.contains(&content) && !changed_here && !has_issue {
                return Err(format!(
                    "{id} = {content} ({}) is not here, and nobody was told",
                    cloud.path(id).display()
                ));
            }
        }
        // What was deleted there and never changed here is gone here too.
        for Gone { id, node, .. } in &cloud.gone {
            let Some(content) = node.content else {
                continue;
            };
            let was_moved = user.has_moved(&node.history);
            // Where the user put a file, it stays: also a version that came there later. Anywhere
            // else it must be gone.
            let is_left = paths.iter().any(|path| {
                !user.moved_to.iter().any(|to| path.starts_with(to))
                    && fs::read(path).is_ok_and(|bytes| number_of(&bytes) == Some(content))
            });
            if is_left && !was_moved && self.decided.is_empty() {
                let has_issue = worker.issues.any();
                // After a crash it may have come again, and one the trash did not take is kept.
                let was_hit = user.log.iter().any(|line| line.contains(" at "));
                if !has_issue && !was_hit {
                    return Err(format!("{id} = {content} was deleted there and is here"));
                }
            }
        }
        Ok(())
    }

    fn bound_id(&self) -> my_drive_local::RootId {
        let root = self.database.store().sync_roots(self.drive).unwrap();
        my_drive_local::RootId::from_bytes(root[0].mark.id)
    }

    /// At the step `after` from now, `event`.
    fn hook(&self, after: usize, event: Event) {
        let left = Rc::new(RefCell::new(after));
        let user = Rc::clone(&self.user);
        let hook = move |what: &'static str| -> Result<(), String> {
            let mut left = left.borrow_mut();
            if *left == 0 {
                return Ok(());
            }
            *left -= 1;
            if *left > 0 {
                return Ok(());
            }
            user.borrow_mut().log.push(format!("{event:?} at {what}"));
            match event {
                Event::Crash => resume_unwind(Box::new(Crashed(what))),
                Event::Fails | Event::Refuses(_) => Err(what.to_owned()),
                Event::User => {
                    user.borrow_mut().act();
                    Ok(())
                }
            }
        };
        let hook = Rc::new(hook);
        let ours = Rc::clone(&hook);
        crate::STEPS.set(Some(Box::new(move |what| ours(what))));
        my_drive_local::on_step(move |what| {
            hook(what).map_err(|what| {
                let code = match event {
                    Event::Refuses(code) => code,
                    _ => EIO,
                };
                tracing::debug!(what, code, "refused");
                std::io::Error::from_raw_os_error(code)
            })
        });
    }
}

#[derive(Debug, Clone, Copy)]
enum Event {
    Crash,
    /// The disk, or a database, fails.
    Fails,
    /// The system refuses, with this error: also after what the step wrote down before it acts.
    Refuses(i32),
    User,
}

fn unhook() {
    crate::STEPS.set(None);
    my_drive_local::no_hook();
    let _ = never_stopped();
}

/// Where a test's crash was; a real panic is an error.
fn crash_name(crash: &(dyn Any + Send)) -> Result<&'static str, String> {
    if let Some(Crashed(what)) = crash.downcast_ref::<Crashed>() {
        return Ok(what);
    }
    let text = crash
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| crash.downcast_ref::<&str>().map(|&text| text.to_owned()));
    Err(format!("a panic: {}", text.unwrap_or_default()))
}

fn account() -> AccountKey {
    AccountKey::new(ACCOUNT).unwrap()
}

fn quiet_crashes() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !info.payload().is::<Crashed>() {
                before(info);
            }
        }));
    });
}

proptest! {
    #![proptest_config(ProptestConfig {
        max_shrink_iters: 0,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn nothing_is_lost_and_both_sides_come_to_rest(seed in any::<u64>()) {
        if let Err(problem) = play(seed) {
            return Err(TestCaseError::fail(problem));
        }
    }
}

/// The course of `seed`; what went wrong, with all that happened.
fn play(seed: u64) -> Result<(), String> {
    quiet_crashes();
    let mut world = World::new(seed);
    let result = catch_unwind(AssertUnwindSafe(|| world.course()));
    unhook();
    let problem = match result {
        Ok(Ok(())) => return Ok(()),
        Ok(Err(problem)) => problem,
        Err(crash) => crash_name(&*crash).map_or_else(|text| text, str::to_owned),
    };
    let log = world.user.borrow().log.join("\n");
    let names = world.names();
    let shown = world.shared.shown();
    let (activity, issues) = (&shown.activity, &shown.issues);
    let log = format!("{log}\nhere: {names:?}\ndone: {activity:?}\nissues: {issues:?}");
    Err(format!("seed {seed}: {problem}\n{log}"))
}

/// `ENGINE_SEED=1234 cargo test -p my-drive-engine -- --ignored one_course --nocapture`.
#[test]
#[ignore = "plays the one course its environment names"]
fn one_course() {
    let seed = std::env::var("ENGINE_SEED").unwrap().parse().unwrap();
    play(seed).unwrap_or_else(|problem| panic!("{problem}"));
}

mod scenarios;
