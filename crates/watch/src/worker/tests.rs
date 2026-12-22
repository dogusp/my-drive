//! The worker on a real folder with real events and a clock of the test's own.

use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, Permissions},
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
};

use proptest::prelude::*;
use tempfile::TempDir;

use super::*;
use crate::{
    Watcher,
    kernel::{Inotify, subfolders},
    own::{Expected, Stamp},
};

/// What the kernel is made to do wrong.
#[derive(Debug, Default)]
struct Faults {
    /// How many watches there are to have.
    watches: Option<usize>,
    /// No instance to be had.
    no_instance: bool,
    /// The next events are lost, and the overflow is told.
    overflow: bool,
    /// These inodes may not be watched: no permission.
    denied: HashSet<u64>,
    /// Out of descriptors.
    busy: bool,
    /// Listing this inode fails at the end, and leaves out this name.
    broken: Option<(u64, String)>,
    /// What is moved, and where to, when this inode is listed; only for the first one listed.
    moves: Vec<(u64, PathBuf, PathBuf)>,
}

struct FaultyKernel {
    inner: Inotify,
    held: HashSet<i32>,
    faults: Arc<Mutex<Faults>>,
}

impl Kernel for FaultyKernel {
    fn add(&mut self, folder: BorrowedFd<'_>) -> Result<i32, Errno> {
        let faults = self.faults.lock().unwrap();
        if faults.busy {
            return Err(Errno::MFILE);
        }
        if faults.denied.contains(&root::stat(folder)?.stx_ino) {
            return Err(Errno::ACCESS);
        }
        let watch = self.inner.add(folder)?;
        self.held.insert(watch);
        if faults.watches.is_some_and(|most| self.held.len() > most) {
            self.inner.remove(watch);
            return Err(Errno::NOSPC);
        }
        Ok(watch)
    }

    fn remove(&mut self, watch: i32) {
        self.held.remove(&watch);
        self.inner.remove(watch);
    }

    fn read(&mut self, events: &mut Vec<Event>) -> Result<(), Errno> {
        self.inner.read(events)?;
        for event in &*events {
            if event.flags.contains(ReadFlags::IGNORED) {
                self.held.remove(&event.watch);
            }
        }
        if std::mem::take(&mut self.faults.lock().unwrap().overflow) {
            while !events.is_empty() {
                events.clear();
                self.inner.read(events)?;
            }
            events.push(Event {
                watch: -1,
                flags: ReadFlags::QUEUE_OVERFLOW,
                cookie: 0,
                name: None,
            });
        }
        Ok(())
    }

    fn folders_in(
        &mut self,
        folder: BorrowedFd<'_>,
        found: &mut dyn FnMut(&OsStr),
    ) -> Result<(), Errno> {
        let inode = root::stat(folder)?.stx_ino;
        let mut faults = self.faults.lock().unwrap();
        let broken = faults.broken.clone();
        if faults.moves.iter().any(|(listed, ..)| *listed == inode) {
            for (listed, from, to) in std::mem::take(&mut faults.moves) {
                if listed == inode {
                    fs::rename(from, to).unwrap();
                }
            }
        }
        drop(faults);
        match broken {
            Some((at, lost)) if at == inode => {
                subfolders(folder, &mut |name| {
                    if name != &*lost {
                        found(name);
                    }
                })?;
                Err(Errno::IO)
            }
            _ => subfolders(folder, found),
        }
    }

    fn fd(&self) -> BorrowedFd<'_> {
        self.inner.fd()
    }
}

/// A sync folder, a folder beside it, and the worker.
struct Rig {
    base: TempDir,
    worker: Worker,
    now: Instant,
    faults: Arc<Mutex<Faults>>,
    own: Arc<Mutex<Own>>,
    mirror: Mirror,
    /// What was announced and is in no report yet: the marks must follow from it.
    announced: BTreeMap<PathBuf, Expected>,
    held: Vec<Held>,
    /// The inodes moved out by the engine or the user, the last first to come back.
    trashed: Vec<PathBuf>,
}

/// A file some program has open.
struct Held {
    file: File,
    /// The last write, unless it cannot be known any more: another program closed the file.
    written: Option<Instant>,
    /// It has, or had, several names: a write is told only under the one it was opened by, and
    /// not at all once that one is deleted.
    linked: bool,
}

impl Rig {
    fn new(prepare: impl FnOnce(&Path)) -> Self {
        Self::with(prepare, |_, _| {})
    }

    fn with(prepare: impl FnOnce(&Path), adjust: impl FnOnce(&mut Options, &mut Faults)) -> Self {
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("sync");
        fs::create_dir(&path).unwrap();
        fs::create_dir(base.path().join("out")).unwrap();
        prepare(&path);
        let mut options = Options::new(path.clone());
        let mut faults = Faults::default();
        adjust(&mut options, &mut faults);
        let faults = Arc::new(Mutex::new(faults));
        let own = Arc::<Mutex<Own>>::default();
        let opener: Opener = Box::new({
            let faults = Arc::clone(&faults);
            move || {
                if faults.lock().unwrap().no_instance {
                    return Err(Errno::MFILE);
                }
                Ok(Box::new(FaultyKernel {
                    inner: Inotify::open()?,
                    held: HashSet::new(),
                    faults: Arc::clone(&faults),
                }) as Box<dyn Kernel>)
            }
        });
        let folder = File::open(&path).unwrap();
        let worker = Worker::new(
            options,
            folder.as_fd(),
            opener,
            Arc::clone(&own),
            Arc::default(),
        )
        .unwrap();
        Self {
            base,
            worker,
            now: Instant::now(),
            faults,
            own,
            mirror: Mirror::default(),
            announced: BTreeMap::new(),
            held: Vec::new(),
            trashed: Vec::new(),
        }
    }

    /// Started, and the first scan done.
    fn ready(prepare: impl FnOnce(&Path)) -> Self {
        let mut rig = Self::new(prepare);
        let updates = rig.settle();
        assert!(
            matches!(&updates[..], [Update::Mode(Mode::Watching { .. }), Update::Look(report)]
                if report.scan == Scan::Everything),
            "{updates:?}"
        );
        rig
    }

    fn path(&self, below: &str) -> PathBuf {
        let sync = self.base.path().join("sync");
        // No slash at the end, which would mean something else to a link.
        if below.is_empty() {
            sync
        } else {
            sync.join(below)
        }
    }

    fn write(&self, below: &str, content: &str) {
        fs::write(self.path(below), content).unwrap();
    }

    /// One turn, and the messages due by now.
    fn turn(&mut self) -> Result<(usize, Vec<Update>), Stopped> {
        let events = self.worker.turn(self.now)?;
        let mut updates = Vec::new();
        while let Some(update) = self.worker.update(self.now)? {
            if let Update::Look(report) = &update {
                self.check_marks(report);
                self.check_open(report);
                self.mirror.apply(report, &self.base.path().join("sync"));
            }
            updates.push(update);
        }
        Ok((events, updates))
    }

    /// A place is marked as ours exactly when it was announced since the last report about it,
    /// and is as announced.
    fn check_marks(&mut self, report: &Report) {
        let root = File::open(self.path("")).unwrap();
        let Scan::Places(places) = &report.scan else {
            self.announced.clear();
            return;
        };
        for place in places {
            let ours = place.depth == Depth::Entry
                && self
                    .announced
                    .get(&place.path)
                    .is_some_and(|expected| expected.is_at(root.as_fd(), &place.path));
            assert_eq!(place.own, ours, "{place:?}");
            self.announced.retain(|path, _| {
                !if place.depth == Depth::Folder {
                    path.parent() == Some(&place.path)
                } else {
                    path.starts_with(&place.path)
                }
            });
        }
    }

    /// Every file a program wrote to lately and still has open is named, or said to be possible.
    fn check_open(&self, report: &Report) {
        let quiet = self.worker.options.timing.open_quiet;
        for open in &report.open {
            assert_eq!(open.settled, open.quiet_for >= quiet, "{open:?}");
        }
        let names: BTreeMap<u64, PathBuf> = snapshot(&self.path(""))
            .into_iter()
            .map(|(path, item)| (item.inode, path))
            .collect();
        for held in &self.held {
            let meta = held.file.metadata().unwrap();
            let Some(path) = names.get(&meta.ino()).filter(|_| !held.linked) else {
                continue;
            };
            let lately = held.written.is_some_and(|at| self.now < at + quiet);
            assert!(
                !lately
                    || report.more_open
                    || report
                        .open
                        .iter()
                        .any(|open| open.path == *path && !open.settled),
                "{} is being written: {report:?}",
                path.display()
            );
        }
    }

    fn announce(&mut self, path: &str, expected: Expected) {
        self.announced.insert(path.into(), expected);
        self.own
            .lock()
            .unwrap()
            .announce(path.into(), expected, self.now);
    }

    fn withdraw(&mut self, path: &str) {
        self.announced.remove(Path::new(path));
        self.own.lock().unwrap().withdraw(Path::new(path));
    }

    /// Replaces a file the way the engine does.
    fn download(&mut self, path: &str) {
        let temporary = self.base.path().join("out/tmp");
        fs::write(&temporary, "remote").unwrap();
        let stamp = Stamp::of(File::open(&temporary).unwrap()).unwrap();
        self.announce(path, Expected::This(stamp));
        if fs::rename(&temporary, self.path(path)).is_err() {
            self.withdraw(path);
        }
    }

    /// Moves something to the trash, like the engine or like the user.
    fn trash(&mut self, path: &str, ours: bool) {
        let to = self
            .base
            .path()
            .join(format!("out/trash {}", self.trashed.len()));
        if ours {
            self.announce(path, Expected::Nothing);
        }
        if fs::rename(self.path(path), &to).is_ok() {
            self.trashed.push(to);
        } else if ours {
            self.withdraw(path);
        }
    }

    /// A program opens a file, writes to it and keeps it open.
    fn hold(&mut self, path: &str) {
        self.closed_by_another(path);
        let opened = File::options()
            .create(true)
            .append(true)
            .open(self.path(path));
        if let Ok(mut file) = opened {
            file.write_all(b"part").unwrap();
            let linked = file.metadata().unwrap().nlink() > 1;
            self.held.push(Held {
                file,
                written: Some(self.now),
                linked,
            });
        }
    }

    /// Sets the times and nothing else: the file is not opened for it.
    fn set_times(&self, path: &str, seconds: i64) {
        let time = rustix::fs::Timespec {
            tv_sec: seconds,
            tv_nsec: 0,
        };
        let times = rustix::fs::Timestamps {
            last_access: time,
            last_modification: time,
        };
        let _ = rustix::fs::utimensat(
            rustix::fs::CWD,
            self.path(path),
            &times,
            rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
        );
    }

    /// Another program opens and closes this file: inotify says only that it was closed.
    fn closed_by_another(&mut self, path: &str) {
        if let Ok(meta) = fs::metadata(self.path(path)) {
            for held in &mut self.held {
                if held.file.metadata().unwrap().ino() == meta.ino() {
                    held.written = None;
                }
            }
        }
    }

    fn last_report(&mut self) -> Report {
        match self.settle().pop() {
            Some(Update::Look(report)) => report,
            other => panic!("{other:?}"),
        }
    }

    /// Lets this much time pass, and gives the messages with the time of each.
    fn run(&mut self, time: Duration) -> Vec<(Instant, Update)> {
        let end = self.now + time;
        let mut all = Vec::new();
        loop {
            let (events, updates) = self.turn().unwrap();
            all.extend(updates.into_iter().map(|update| (self.now, update)));
            match self.worker.deadline(true) {
                Some(deadline) if deadline <= end => self.now = self.now.max(deadline),
                _ if events > 0 => {}
                _ => break,
            }
        }
        self.now = end;
        all
    }

    /// Lets time pass until nothing is left to do.
    fn try_settle(&mut self) -> Result<Vec<Update>, Stopped> {
        let mut all = Vec::new();
        for _ in 0..100_000 {
            let (events, updates) = self.turn()?;
            all.extend(updates);
            match self.worker.deadline(true) {
                Some(deadline) => self.now = self.now.max(deadline),
                None if events == 0 => return Ok(all),
                None => {}
            }
        }
        panic!("never quiet");
    }

    fn settle(&mut self) -> Vec<Update> {
        self.try_settle().unwrap()
    }

    /// The places of all reports until it is quiet, in the form "Entry a/b".
    fn places(&mut self) -> Vec<String> {
        let updates = self.settle();
        let mut places = Vec::new();
        for update in updates {
            match update {
                Update::Look(Report {
                    scan: Scan::Places(found),
                    ..
                }) => places.extend(found.iter().map(|place| {
                    let own = if place.own { " own" } else { "" };
                    format!("{:?} {}{own}", place.depth, place.path.display())
                })),
                Update::Look(_) => places.push("Everything".into()),
                other => panic!("{other:?}"),
            }
        }
        places
    }

    /// The engine's picture is the disk's, and exactly the folders on the disk are watched.
    fn check(&mut self) {
        let real = snapshot(&self.path(""));
        assert_eq!(
            self.mirror.0, real,
            "the reports did not cover every change"
        );
        let folders: HashSet<PathBuf> = real
            .iter()
            .filter(|(_, item)| item.folder)
            .map(|(path, _)| path.clone())
            .chain([PathBuf::new()])
            .collect();
        let watched: HashSet<PathBuf> = self
            .worker
            .folders
            .not_in_round(0)
            .into_iter()
            .map(|folder| self.worker.folders.path(folder).unwrap())
            .collect();
        assert_eq!(watched, folders);
        assert_eq!(self.worker.folders.len(), folders.len());
    }

    fn faults(&self) -> std::sync::MutexGuard<'_, Faults> {
        self.faults.lock().unwrap()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Item {
    inode: u64,
    folder: bool,
    /// Size, time and mode of anything but a folder; of a folder only the mode.
    content: (u64, i64, i64, u32),
}

fn item(path: &Path) -> Option<Item> {
    let meta = path.symlink_metadata().ok()?;
    let folder = meta.is_dir();
    Some(Item {
        inode: meta.ino(),
        folder,
        content: if folder {
            (0, 0, 0, meta.mode())
        } else {
            (meta.size(), meta.mtime(), meta.mtime_nsec(), meta.mode())
        },
    })
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Item> {
    let mut found = BTreeMap::new();
    let mut waiting = vec![PathBuf::new()];
    while let Some(at) = waiting.pop() {
        let Ok(entries) = fs::read_dir(root.join(&at)) else {
            continue;
        };
        for entry in entries {
            let path = at.join(entry.unwrap().file_name());
            if let Some(item) = item(&root.join(&path)) {
                if item.folder {
                    waiting.push(path.clone());
                }
                found.insert(path, item);
            }
        }
    }
    found
}

/// An engine that knows only what the reports let it look at.
#[derive(Default)]
struct Mirror(BTreeMap<PathBuf, Item>);

impl Mirror {
    fn apply(&mut self, report: &Report, root: &Path) {
        let Scan::Places(places) = &report.scan else {
            self.0 = snapshot(root);
            return;
        };
        for place in places {
            match place.depth {
                Depth::Entry => self.entry(&place.path, root),
                Depth::Folder => {
                    let mut names: Vec<PathBuf> = self
                        .0
                        .keys()
                        .filter(|path| path.parent() == Some(&place.path))
                        .cloned()
                        .collect();
                    if let Ok(entries) = fs::read_dir(root.join(&place.path)) {
                        names.extend(
                            entries.map(|entry| place.path.join(entry.unwrap().file_name())),
                        );
                    }
                    for name in names {
                        self.entry(&name, root);
                    }
                }
                Depth::Tree => {
                    let before = self.files_in(&place.path);
                    self.0.retain(|path, _| !path.starts_with(&place.path));
                    if let Some(item) = item(&root.join(&place.path)) {
                        self.0.insert(place.path.clone(), item);
                    }
                    self.0.extend(
                        snapshot(&root.join(&place.path))
                            .into_iter()
                            .map(|(path, item)| (place.path.join(path), item)),
                    );
                    self.other_names(&(&before | &self.files_in(&place.path)), root);
                }
            }
        }
    }

    fn files_in(&self, place: &Path) -> BTreeSet<u64> {
        let known = self.0.iter().filter(|(path, _)| path.starts_with(place));
        let files = known.filter(|(_, item)| !item.folder);
        files.map(|(_, item)| item.inode).collect()
    }

    /// A write through one name of a file is told for that name only: the engine looks at the
    /// others it knows of every file that is, or was, at a reported place or below it.
    fn other_names(&mut self, inodes: &BTreeSet<u64>, root: &Path) {
        for (name, known) in &mut self.0 {
            if inodes.contains(&known.inode)
                && let Some(now) = item(&root.join(name))
            {
                *known = now;
            }
        }
    }

    /// This name only: another folder in its place is another folder, still unknown inside.
    fn entry(&mut self, path: &Path, root: &Path) {
        let now = item(&root.join(path));
        let before = self.files_in(path);
        let same_folder = matches!((self.0.get(path), &now), (Some(old), Some(new))
            if old.folder && new.folder && old.inode == new.inode);
        if !same_folder {
            self.0.retain(|known, _| !known.starts_with(path));
        }
        if let Some(item) = &now {
            self.0.insert(path.to_owned(), item.clone());
        }
        self.other_names(&(&before | &self.files_in(path)), root);
    }
}

// What is reported, and when

#[test]
fn a_change_is_reported_once_quiet() {
    let mut rig = Rig::ready(|root| fs::create_dir(root.join("a")).unwrap());
    rig.write("a/new", "x");
    assert_eq!(rig.places(), ["Entry a/new"]);
    fs::remove_file(rig.path("a/new")).unwrap();
    assert_eq!(rig.places(), ["Entry a/new"]);
    assert_eq!(rig.places(), [""; 0], "nothing twice");
    assert_eq!(rig.worker.deadline(true), None, "no wake-up when idle");
    rig.check();
}

#[test]
fn an_editor_saving_by_rename_is_one_report() {
    let mut rig = Rig::ready(|root| fs::write(root.join("doc"), "old").unwrap());
    rig.write(".doc.swp", "new");
    fs::rename(rig.path("doc"), rig.path("doc~")).unwrap();
    fs::rename(rig.path(".doc.swp"), rig.path("doc")).unwrap();
    fs::remove_file(rig.path("doc~")).unwrap();
    let updates = rig.settle();
    assert_eq!(updates.len(), 1, "{updates:?}");
    rig.check();
}

#[test]
fn a_file_being_written_is_named_as_open_until_it_is_closed() {
    let mut rig = Rig::ready(|_| {});
    let mut file = File::create(rig.path("big")).unwrap();
    file.write_all(b"part").unwrap();
    rig.write("other", "x");
    rig.turn().unwrap();
    rig.now += rig.worker.options.timing.settle;
    let (_, updates) = rig.turn().unwrap();
    let [Update::Look(report)] = &updates[..] else {
        panic!("{updates:?}");
    };
    assert_eq!(
        report.scan,
        Scan::Places(vec![Place {
            path: "other".into(),
            depth: Depth::Entry,
            own: false
        }])
    );
    assert_eq!(report.open.len(), 1);
    assert_eq!(report.open[0].path, Path::new("big"));

    file.write_all(b"rest").unwrap();
    drop(file);
    let updates = rig.settle();
    let [Update::Look(report)] = &updates[..] else {
        panic!("{updates:?}");
    };
    assert_eq!(report.open, []);
    rig.check();
}

#[test]
fn a_file_never_closed_is_reported_in_the_end_and_stays_marked() {
    let mut rig = Rig::ready(|_| {});
    let start = rig.now;
    let mut file = File::create(rig.path("log")).unwrap();
    let mut reports = Vec::new();
    // Written to every second for two minutes and a half.
    for _ in 0..150 {
        file.write_all(b"line\n").unwrap();
        reports.extend(rig.turn().unwrap().1);
        rig.now += Duration::from_secs(1);
    }
    assert_eq!(reports.len(), 2, "one a minute: {reports:?}");
    assert!(rig.now.duration_since(start) < Duration::from_secs(180));
    reports.extend(rig.settle());
    let Some(Update::Look(last)) = reports.last() else {
        panic!("{reports:?}");
    };
    assert_eq!(last.open[0].path, Path::new("log"));
    assert!(last.open[0].settled);
    assert_eq!(rig.worker.deadline(true), None, "no wake-up for it");
    // Still open an hour later, and still said to be, until it is closed.
    rig.now += Duration::from_secs(3_600);
    rig.write("other", "x");
    assert_eq!(rig.last_report().open.len(), 1);
    drop(file);
    assert_eq!(rig.last_report().open, []);
    rig.check();
}

#[test]
fn links_and_pipes_are_not_waited_for_like_open_files() {
    let mut rig = Rig::ready(|root| fs::write(root.join("file"), "x").unwrap());
    symlink("file", rig.path("soft")).unwrap();
    fs::hard_link(rig.path("file"), rig.path("hard")).unwrap();
    let before = rig.now;
    let updates = rig.settle();
    let Some(Update::Look(report)) = updates.last() else {
        panic!("{updates:?}");
    };
    assert_eq!(report.open, []);
    assert!(rig.now - before <= rig.worker.options.timing.settle * 2);
    rig.check();
}

#[test]
fn a_write_to_a_file_with_two_names_names_one_of_them() {
    let mut rig = Rig::ready(|root| {
        fs::create_dir(root.join("a")).unwrap();
        fs::write(root.join("a/one"), "x").unwrap();
        fs::hard_link(root.join("a/one"), root.join("two")).unwrap();
    });
    rig.write("two", "changed");
    assert_eq!(rig.places(), ["Entry two"]);
    // Which is why the engine looks at the other names it knows.
    rig.check();
}

#[test]
fn an_open_file_stays_open_under_its_new_name() {
    let mut rig = Rig::ready(|_| {});
    let mut file = File::create(rig.path("part")).unwrap();
    file.write_all(b"x").unwrap();
    fs::rename(rig.path("part"), rig.path("done")).unwrap();
    rig.turn().unwrap();
    rig.now += rig.worker.options.timing.settle;
    let (_, updates) = rig.turn().unwrap();
    let [Update::Look(report)] = &updates[..] else {
        panic!("{updates:?}");
    };
    // Both ends of the move at once, so the engine sees a move and no deletion.
    assert!(matches!(&report.scan, Scan::Places(places) if places.len() == 2));
    assert_eq!(report.open[0].path, Path::new("done"));
    drop(file);
    rig.settle();
    rig.check();
}

#[test]
fn open_files_exchanged_are_both_still_open() {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    let mut rig = Rig::ready(|root| fs::write(root.join("closed"), "x").unwrap());
    let mut files = ["one", "two"].map(|name| File::create(rig.path(name)).unwrap());
    for file in &mut files {
        file.write_all(b"x").unwrap();
    }
    let exchange = |rig: &Rig, one: &str, other: &str| {
        renameat_with(
            CWD,
            rig.path(one),
            CWD,
            rig.path(other),
            RenameFlags::EXCHANGE,
        )
        .unwrap();
    };
    exchange(&rig, "one", "two");
    exchange(&rig, "closed", "one");
    rig.turn().unwrap();
    rig.now += rig.worker.options.timing.settle;
    let (_, updates) = rig.turn().unwrap();
    let [Update::Look(report)] = &updates[..] else {
        panic!("{updates:?}");
    };
    // "closed" and "two" hold the open files now.
    for name in ["closed", "two"] {
        assert!(
            report.open.iter().any(|open| open.path == Path::new(name)),
            "{name}: {report:?}"
        );
    }
}

#[test]
fn a_busy_folder_puts_a_report_off_only_so_long() {
    let mut rig = Rig::ready(|_| {});
    let start = rig.now;
    let mut first = None;
    for n in 0..60 {
        rig.write(&format!("file{n}"), "x");
        if !rig.turn().unwrap().1.is_empty() && first.is_none() {
            first = Some(rig.now - start);
        }
        rig.now += Duration::from_millis(500);
    }
    assert!(first.unwrap() <= rig.worker.options.timing.longest + Duration::from_millis(500));
    rig.settle();
    rig.check();
}

#[test]
fn many_changes_become_wider_places() {
    let mut rig = Rig::ready(|root| fs::create_dir(root.join("a")).unwrap());
    for n in 0..1_500 {
        rig.write(&format!("a/{n}"), "");
    }
    assert_eq!(rig.places(), ["Folder a"]);
    rig.check();
}

#[test]
fn skipped_names_are_neither_reported_nor_watched() {
    let mut rig = Rig::with(
        |root| fs::create_dir_all(root.join("skip/below")).unwrap(),
        |options, _| options.skip = Arc::new(|name, _| name == "skip"),
    );
    rig.settle();
    assert_eq!(rig.worker.folders.len(), 1);
    rig.write("skip/below/file", "x");
    fs::create_dir(rig.path("a")).unwrap();
    rig.write("a/skip", "x");
    assert_eq!(rig.places(), ["Tree a"]);
    // A known folder that takes a skipped name leaves, and comes back with its content.
    fs::create_dir(rig.path("a/in")).unwrap();
    rig.settle();
    fs::remove_file(rig.path("a/skip")).unwrap();
    fs::rename(rig.path("a/in"), rig.path("a/skip")).unwrap();
    assert_eq!(rig.places(), ["Entry a/in"]);
    assert_eq!(rig.worker.folders.len(), 2);
    fs::rename(rig.path("a/skip"), rig.path("a/in")).unwrap();
    assert_eq!(rig.places(), ["Tree a/in"]);
}

#[test]
fn our_own_changes_are_marked_and_the_users_are_not() {
    let mut rig = Rig::ready(|root| fs::write(root.join("old"), "x").unwrap());
    rig.download("ours");
    rig.download("edited");
    rig.write("edited", "by the user");
    rig.write("theirs", "x");
    rig.trash("old", true);
    assert_eq!(
        rig.places(),
        [
            "Entry edited",
            "Entry old own",
            "Entry ours own",
            "Entry theirs"
        ]
    );
}

#[test]
fn a_mark_never_speaks_for_the_user() {
    let mut rig = Rig::ready(|_| {});
    rig.download("doc");
    assert_eq!(rig.places(), ["Entry doc own"]);
    // Trashed and taken back: the very same file, but in between it was gone.
    rig.trash("doc", false);
    assert_eq!(rig.places(), ["Entry doc"]);
    fs::rename(rig.trashed.pop().unwrap(), rig.path("doc")).unwrap();
    assert_eq!(rig.places(), ["Entry doc"]);

    // Our own removal failed; the user's did not.
    rig.announce("doc", Expected::Nothing);
    rig.withdraw("doc");
    fs::remove_file(rig.path("doc")).unwrap();
    assert_eq!(rig.places(), ["Entry doc"]);

    // Reports that name it only as a part of more spend an announcement too.
    fs::create_dir(rig.path("a")).unwrap();
    rig.settle();
    rig.download("a/doc");
    fs::rename(rig.path("a"), rig.path("b")).unwrap();
    fs::rename(rig.path("b"), rig.path("a")).unwrap();
    rig.settle();
    assert_eq!(rig.own.lock().unwrap().len(), 0);
    rig.download("a/doc");
    rig.faults().overflow = true;
    rig.settle();
    rig.trash("a/doc", false);
    fs::rename(rig.trashed.pop().unwrap(), rig.path("a/doc")).unwrap();
    assert_eq!(rig.places(), ["Entry a/doc"]);
}

#[test]
fn moves_out_without_a_pause_hold_nothing_up() {
    let mut rig = Rig::ready(|_| {});
    let longest = rig.worker.options.timing.longest + HALF_MOVE * 2;
    let mut last = rig.now;
    let mut reports = 0;
    for n in 0..1_200 {
        let name = format!("file{n}");
        rig.write(&name, "x");
        rig.trash(&name, false);
        if !rig.turn().unwrap().1.is_empty() {
            assert!(rig.now - last <= longest);
            last = rig.now;
            reports += 1;
        }
        rig.now += Duration::from_millis(50);
    }
    assert!(reports >= 5, "{reports}");
    rig.settle();
    rig.check();
}

#[test]
fn half_a_move_is_left_for_the_next_report() {
    let mut rig = Rig::ready(|root| fs::write(root.join("a"), "x").unwrap());
    let start = rig.now;
    rig.write("other", "x");
    rig.turn().unwrap();
    let longest = rig.worker.options.timing.longest;
    while rig.now < start + longest {
        rig.write("other", "x");
        rig.turn().unwrap();
        rig.now += Duration::from_millis(500);
    }
    // Between the two halves, with one before it still waited for.
    let folder = rig.worker.folders.root();
    rig.worker.pending.entry(folder, OsStr::new("other"), start);
    rig.now += HALF_MOVE;
    rig.worker
        .file_changed(folder, OsStr::new("a"), ReadFlags::MOVED_FROM, 7, rig.now);
    let update = rig.worker.update(rig.now).unwrap();
    assert!(
        matches!(&update, Some(Update::Look(Report { scan: Scan::Places(places), .. }))
            if places.len() == 1 && places[0].path == Path::new("other")),
        "{update:?}"
    );
    rig.worker
        .file_changed(folder, OsStr::new("b"), ReadFlags::MOVED_TO, 7, rig.now);
    assert_eq!(rig.places(), ["Entry a", "Entry b"]);
}

#[test]
fn a_move_to_a_skipped_name_is_complete() {
    let mut rig = Rig::with(
        |root| fs::write(root.join("a"), "x").unwrap(),
        |options, _| options.skip = Arc::new(|name, _| name == "skip"),
    );
    rig.settle();
    fs::rename(rig.path("a"), rig.path("skip")).unwrap();
    rig.turn().unwrap();
    assert!(rig.worker.half_move.is_none());
    assert_eq!(rig.places(), ["Entry a"]);
}

#[test]
fn a_file_renamed_from_a_skipped_name_may_still_be_written() {
    let mut rig = Rig::with(
        |_| {},
        |options, _| options.skip = Arc::new(|name, _| name == "x.part"),
    );
    rig.settle();
    let quiet = rig.worker.options.timing.open_quiet;
    rig.run(quiet);
    rig.hold("x.part");
    rig.turn().unwrap();
    fs::rename(rig.path("x.part"), rig.path("x")).unwrap();
    // `Rig::check_open` asks for the same.
    assert!(rig.last_report().more_open);
}

#[test]
fn new_times_of_a_quiet_open_file_are_reported() {
    let mut rig = Rig::ready(|_| {});
    rig.hold("a");
    rig.turn().unwrap();
    // While it is written to, its next report covers them.
    rig.set_times("a", 1);
    let updates = rig.run(Duration::from_secs(5));
    assert!(updates.is_empty(), "{updates:?}");
    assert_eq!(rig.places(), ["Entry a"]);
    assert_eq!(rig.worker.pending.open.len(), 1, "quiet, and still open");
    rig.set_times("a", 2);
    assert_eq!(rig.places(), ["Entry a"]);
    rig.check();
}

#[test]
fn files_opened_unseen_are_possible_for_as_long_as_they_may_be_written() {
    let mut rig = Rig::ready(|_| {});
    let quiet = rig.worker.options.timing.open_quiet;
    rig.run(quiet);
    rig.write("before", "x");
    assert!(!rig.last_report().more_open);
    fs::create_dir(rig.path("a")).unwrap();
    let start = rig.now;
    assert!(rig.last_report().more_open);
    // One report does not end it.
    rig.write("again", "x");
    assert!(rig.last_report().more_open);
    rig.now = start + quiet + Duration::from_secs(1);
    rig.write("later", "x");
    assert!(!rig.last_report().more_open);
    // A file moved in may be one as well.
    rig.trash("later", false);
    rig.settle();
    fs::rename(rig.trashed.pop().unwrap(), rig.path("later")).unwrap();
    assert!(rig.last_report().more_open);
}

// Folders that come, go and move

#[test]
fn new_folders_are_watched_all_the_way_down() {
    let mut rig = Rig::ready(|_| {});
    fs::create_dir_all(rig.path("a/b/c")).unwrap();
    rig.write("a/b/c/early", "x");
    assert_eq!(rig.places(), ["Tree a"]);
    rig.write("a/b/c/late", "x");
    assert_eq!(rig.places(), ["Entry a/b/c/late"]);
    rig.check();
}

#[test]
fn a_moved_folder_keeps_its_watches_and_changes_its_paths() {
    let mut rig = Rig::ready(|root| {
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::create_dir(root.join("z")).unwrap();
    });
    rig.write("a/b/before", "x");
    fs::rename(rig.path("a"), rig.path("z/moved")).unwrap();
    rig.write("z/moved/b/after", "x");
    assert_eq!(rig.places(), ["Entry a", "Tree z/moved"]);
    rig.write("z/moved/b/later", "x");
    assert_eq!(rig.places(), ["Entry z/moved/b/later"]);
    rig.check();
}

#[test]
fn a_chain_of_moves_is_followed_to_its_end() {
    let mut rig = Rig::ready(|root| {
        for folder in ["a/x", "b/y", "c"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
    });
    // Everything in one go: a's events are read when a is long somewhere else.
    fs::create_dir(rig.path("a/new")).unwrap();
    fs::rename(rig.path("a"), rig.path("t")).unwrap();
    fs::rename(rig.path("b"), rig.path("a")).unwrap();
    fs::create_dir(rig.path("a/new")).unwrap();
    fs::rename(rig.path("t"), rig.path("a/new/deep")).unwrap();
    fs::rename(rig.path("a"), rig.path("c/a")).unwrap();
    rig.settle();
    rig.check();
    rig.write("c/a/new/deep/new/file", "x");
    assert_eq!(rig.places(), ["Entry c/a/new/deep/new/file"]);
}

#[test]
fn a_folder_moved_out_is_no_longer_watched() {
    let mut rig = Rig::ready(|root| fs::create_dir_all(root.join("a/b")).unwrap());
    let out = rig.base.path().join("out/a");
    fs::rename(rig.path("a"), &out).unwrap();
    assert_eq!(rig.places(), ["Entry a"]);
    assert_eq!(rig.worker.folders.len(), 1);
    fs::write(out.join("b/file"), "x").unwrap();
    assert_eq!(rig.places(), [""; 0]);
    fs::rename(&out, rig.path("back")).unwrap();
    assert_eq!(rig.places(), ["Tree back"]);
    rig.check();
}

#[test]
fn a_large_tree_deleted_is_one_place() {
    let mut rig = Rig::ready(|root| {
        for n in 0..5_000 {
            fs::create_dir_all(root.join(format!("a/{}/{n}", n / 100))).unwrap();
        }
    });
    fs::remove_dir_all(rig.path("a")).unwrap();
    assert_eq!(rig.places(), ["Entry a"]);
    rig.check();
}

#[test]
fn a_deleted_folder_that_is_still_open_does_not_hold_anything_up() {
    let mut rig = Rig::ready(|root| fs::create_dir(root.join("a")).unwrap());
    let held = File::open(rig.path("a")).unwrap();
    fs::create_dir(rig.path("a/b")).unwrap();
    fs::remove_dir_all(rig.path("a")).unwrap();
    let before = rig.now;
    rig.settle();
    assert!(rig.now - before < Duration::from_secs(5));
    rig.check();
    drop(held);
    rig.settle();
    rig.check();
}

#[test]
fn links_to_folders_are_not_followed() {
    let mut rig = Rig::ready(|root| symlink("../out", root.join("link")).unwrap());
    symlink(".", rig.path("loop")).unwrap();
    assert_eq!(rig.places(), ["Entry loop"]);
    assert_eq!(rig.worker.folders.len(), 1);
    // A folder swapped for a link to outside between its creation and our look.
    fs::create_dir(rig.path("a")).unwrap();
    fs::remove_dir(rig.path("a")).unwrap();
    symlink("../out", rig.path("a")).unwrap();
    rig.settle();
    assert_eq!(rig.worker.folders.len(), 1);
    rig.check();
}

#[test]
fn a_tree_deeper_than_the_longest_path_is_watched_to_the_bottom() {
    let mut rig = Rig::ready(|_| {});
    let name = "n".repeat(200);
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let mut at: OwnedFd = File::open(rig.path("")).unwrap().into();
    for _ in 0..30 {
        rustix::fs::mkdirat(&at, &*name, 0o755.into()).unwrap();
        at = rustix::fs::openat(&at, &*name, flags, rustix::fs::Mode::empty()).unwrap();
    }
    rig.settle();
    assert_eq!(rig.worker.folders.len(), 31);
    rustix::fs::mkdirat(&at, "last", 0o755.into()).unwrap();
    let updates = rig.settle();
    assert!(
        matches!(&updates[..], [Update::Look(Report { scan: Scan::Places(places), .. })]
            if places.len() == 1 && places[0].path.as_os_str().len() > 6_000),
        "{updates:?}"
    );
}

#[test]
fn a_folder_without_permission_is_named_and_watched_once_it_can_be() {
    let mut rig = Rig::with(
        |root| fs::create_dir_all(root.join("a/shut/below")).unwrap(),
        |_, _| {},
    );
    let shut = rig.path("a/shut");
    rig.faults()
        .denied
        .insert(fs::metadata(&shut).unwrap().ino());
    let updates = rig.settle();
    assert!(
        matches!(&updates[0], Update::Mode(Mode::Watching { folders: 2, unreadable })
            if unreadable[..] == [PathBuf::from("a/shut")]),
        "{updates:?}"
    );
    // One that comes later is named too, and no longer once it is gone.
    let late = rig.base.path().join("out/late");
    fs::create_dir(&late).unwrap();
    rig.faults()
        .denied
        .insert(fs::metadata(&late).unwrap().ino());
    for (from, to, count) in [
        (&late, rig.path("late"), 2),
        (&rig.path("late"), late.clone(), 1),
    ] {
        fs::rename(from, to).unwrap();
        let updates = rig.settle();
        assert!(
            updates.iter().any(|update| matches!(update,
                Update::Mode(Mode::Watching { unreadable, .. }) if unreadable.len() == count)),
            "{updates:?}"
        );
    }

    rig.faults().denied.clear();
    fs::set_permissions(&shut, Permissions::from_mode(0o700)).unwrap();
    let updates = rig.settle();
    assert!(
        matches!(&updates[..], [Update::Mode(Mode::Watching { unreadable, .. }), Update::Look(_)]
            if unreadable.is_empty()),
        "{updates:?}"
    );
    rig.check();
}

#[test]
fn a_folder_made_readable_again_is_looked_at_whole() {
    let mut rig = Rig::ready(|root| fs::create_dir_all(root.join("a/b")).unwrap());
    fs::set_permissions(rig.path("a"), Permissions::from_mode(0o000)).unwrap();
    rig.settle();
    fs::set_permissions(rig.path("a"), Permissions::from_mode(0o755)).unwrap();
    // The user is told that it could not be read, and that it can again (unless this is root).
    let mut updates = rig.settle();
    updates.retain(|update| matches!(update, Update::Look(_)));
    assert!(
        matches!(&updates[..], [Update::Look(Report { scan: Scan::Places(places), .. })]
            if places.len() == 1
                && places[0].path == Path::new("a")
                && places[0].depth == Depth::Tree),
        "{updates:?}"
    );
    rig.check();
}

#[test]
fn a_folder_that_left_one_without_permission_is_let_go_in_the_end() {
    let mut rig = Rig::ready(|root| fs::create_dir_all(root.join("a/b/c")).unwrap());
    fs::rename(rig.path("a/b"), rig.base.path().join("out/b")).unwrap();
    fs::set_permissions(rig.path("a"), Permissions::from_mode(0o000)).unwrap();
    rig.settle();
    fs::set_permissions(rig.path("a"), Permissions::from_mode(0o755)).unwrap();
    rig.settle();
    rig.check();
}

#[test]
fn a_shut_folder_exchanged_with_another_is_not_forgotten() {
    let mut rig = Rig::ready(|_| {});
    fs::create_dir(rig.path("b")).unwrap();
    fs::set_permissions(rig.path("b"), Permissions::from_mode(0o000)).unwrap();
    fs::create_dir(rig.path("c")).unwrap();
    rig.perform(&Op::Swap("b".into(), "c".into()));
    rig.settle();
    fs::set_permissions(rig.path("c"), Permissions::from_mode(0o755)).unwrap();
    rig.settle();
    rig.check();
}

#[test]
fn running_out_of_descriptors_is_only_a_delay() {
    let mut rig = Rig::ready(|root| fs::create_dir(root.join("a")).unwrap());
    rig.faults().busy = true;
    fs::create_dir_all(rig.path("a/b/c")).unwrap();
    for _ in 0..20 {
        rig.turn().unwrap();
        rig.now += Duration::from_secs(1);
    }
    rig.faults().busy = false;
    rig.settle();
    rig.check();
}

#[test]
fn a_folder_the_disk_does_not_list_to_the_end_is_told_and_tried_again() {
    let mut rig = Rig::with(
        |root| {
            fs::create_dir_all(root.join("a/seen")).unwrap();
            fs::create_dir_all(root.join("a/lost/below")).unwrap();
        },
        |_, _| {},
    );
    let inode = fs::metadata(rig.path("a")).unwrap().ino();
    rig.faults().broken = Some((inode, "lost".into()));
    let updates = rig.run(Duration::from_secs(60));
    assert!(
        matches!(&updates[0].1, Update::Mode(Mode::Watching { folders: 3, unreadable })
            if unreadable[..] == [PathBuf::from("a")]),
        "{updates:?}"
    );
    rig.write("a/seen/file", "x");
    assert_eq!(
        rig.run(Duration::from_secs(5)).len(),
        1,
        "what was found is watched"
    );

    rig.faults().broken = None;
    let updates = rig.settle();
    assert!(
        updates.iter().any(|update| matches!(update,
            Update::Mode(Mode::Watching { unreadable, .. }) if unreadable.is_empty())),
        "{updates:?}"
    );
    rig.check();
}

#[test]
fn very_many_unreadable_folders_do_not_make_a_walk_for_every_change() {
    let shut = MOST_NAMED + 50;
    let mut rig = Rig::with(
        |root| {
            for n in 0..shut {
                fs::create_dir(root.join(n.to_string())).unwrap();
            }
        },
        |_, _| {},
    );
    for n in 0..shut {
        let inode = fs::metadata(rig.path(&n.to_string())).unwrap().ino();
        rig.faults().denied.insert(inode);
    }
    rig.run(Duration::from_secs(20));
    assert!(rig.worker.more_unreadable);
    let walks = rig.worker.round;
    for n in 0..60 {
        let path = rig.path(&n.to_string());
        rig.faults()
            .denied
            .remove(&fs::metadata(&path).unwrap().ino());
        fs::set_permissions(&path, Permissions::from_mode(0o700)).unwrap();
        rig.run(Duration::from_secs(2));
    }
    assert_eq!(rig.worker.round, walks);
    assert_eq!(rig.worker.folders.len(), 61, "each was watched at once");
    // A change further up may have opened any of them, also those that are not remembered.
    rig.faults().denied.clear();
    for mode in [0o700, 0o755, 0o700, 0o755] {
        fs::set_permissions(rig.path(""), Permissions::from_mode(mode)).unwrap();
        rig.run(Duration::from_secs(2));
    }
    assert_eq!(rig.worker.round, walks);
    rig.settle();
    assert_eq!(rig.worker.round, walks + 1, "one walk for all, later");
    rig.check();
}

#[test]
fn a_shortage_is_waited_out_and_loses_nothing() {
    let mut rig = Rig::ready(|root| fs::create_dir(root.join("a")).unwrap());
    for error in [Errno::MFILE, Errno::NFILE, Errno::NOMEM] {
        rig.worker.root.shortage = Some(error);
        rig.write("a/file", "x");
        let updates = rig.run(Duration::from_secs(30));
        assert!(updates.is_empty(), "{updates:?}");
        assert!(rig.worker.deadline(true) > rig.now.checked_sub(Duration::from_secs(2)));
        assert!(
            rig.worker.events_fd().is_none(),
            "events left unread must not wake it"
        );
        rig.worker.root.shortage = None;
        rig.settle();
        rig.check();
        assert!(rig.worker.events_fd().is_some());
    }

    // The same while a limit keeps the folder from being watched.
    let mut rig = Rig::with(|_| {}, |_, faults| faults.no_instance = true);
    rig.turn().unwrap();
    rig.worker.root.shortage = Some(Errno::MFILE);
    let interval = rig.worker.options.timing.timed_scan;
    assert!(rig.run(interval * 2).is_empty());
    rig.worker.root.shortage = None;
    assert!(matches!(
        &rig.run(Duration::from_secs(5))[..],
        [(_, Update::Look(_))]
    ));
}

#[test]
fn a_sync_folder_that_refuses_to_be_used_is_an_end_with_its_reason() {
    let mut rig = Rig::ready(|_| {});
    let inode = fs::metadata(rig.path("")).unwrap().ino();
    rig.faults().denied.insert(inode);
    fs::create_dir(rig.path("a")).unwrap();
    assert!(matches!(
        rig.try_settle(),
        Err(Stopped::Root(RootLost::Unreachable(
            std::io::ErrorKind::PermissionDenied
        )))
    ));
}

#[test]
fn the_first_report_is_of_everything_whatever_else_is_due() {
    let mut rig = Rig::new(|_| {});
    rig.worker.turn(rig.now).unwrap();
    let mut file = File::create(rig.path("big")).unwrap();
    file.write_all(b"x").unwrap();
    rig.worker.turn(rig.now).unwrap();
    rig.worker.sweeping = true;
    rig.worker.try_again(Later::List(-1, -1), rig.now);
    let open = rig.worker.options.timing.open_quiet;
    rig.now += open;
    let updates = rig.settle();
    let first = updates.iter().find_map(|update| match update {
        Update::Look(report) => Some(&report.scan),
        _ => None,
    });
    assert_eq!(first, Some(&Scan::Everything));
}

// What the kernel loses or refuses

#[test]
fn an_overflow_walks_everything_again() {
    let mut rig = Rig::ready(|root| {
        fs::create_dir_all(root.join("gone/below")).unwrap();
        fs::create_dir_all(root.join("moves/below")).unwrap();
    });
    rig.faults().overflow = true;
    fs::remove_dir_all(rig.path("gone")).unwrap();
    fs::create_dir_all(rig.path("new/below")).unwrap();
    fs::rename(rig.path("moves"), rig.path("new/moved")).unwrap();
    fs::rename(rig.path("new/moved/below"), rig.base.path().join("out/b")).unwrap();
    assert_eq!(rig.places(), ["Everything"]);
    rig.check();
    rig.write("new/moved/file", "x");
    assert_eq!(rig.places(), ["Entry new/moved/file"]);
}

#[test]
fn a_file_whose_closing_was_lost_is_not_thought_open_for_ever() {
    let mut rig = Rig::ready(|_| {});
    let mut file = File::create(rig.path("a")).unwrap();
    file.write_all(b"x").unwrap();
    rig.turn().unwrap();
    rig.settle();
    rig.faults().overflow = true;
    drop(file);
    rig.settle();
    rig.write("other", "x");
    assert_eq!(rig.last_report().open, []);
}

#[test]
fn a_quiet_open_file_that_is_replaced_is_let_go() {
    let mut rig = Rig::ready(|_| {});
    rig.hold("a");
    rig.settle();
    assert_eq!(rig.worker.pending.open.len(), 1, "quiet, and still open");
    rig.download("a");
    rig.settle();
    assert!(rig.worker.pending.open.is_empty());
}

#[test]
fn a_deleted_folder_does_not_speak_for_the_next_one_of_its_name() {
    let mut rig = Rig::ready(|root| fs::create_dir(root.join("a")).unwrap());
    rig.hold("a/file");
    rig.settle();
    // The program keeps its file open, so the kernel keeps the folder.
    fs::remove_dir_all(rig.path("a")).unwrap();
    rig.settle();
    rig.check();
    fs::create_dir(rig.path("a")).unwrap();
    rig.write("a/file", "another");
    rig.settle();
    rig.check();
    rig.held[0].file.write_all(b"more").unwrap();
    rig.write("other", "x");
    assert_eq!(rig.last_report().open, []);
}

#[test]
fn a_folder_that_left_is_let_go_once_the_next_one_of_its_name_can_be_read() {
    let mut rig = Rig::ready(|root| fs::create_dir(root.join("a")).unwrap());
    fs::rename(rig.path("a"), rig.base.path().join("out/a")).unwrap();
    fs::create_dir(rig.path("a")).unwrap();
    fs::set_permissions(rig.path("a"), Permissions::from_mode(0o0)).unwrap();
    rig.settle();
    fs::set_permissions(rig.path("a"), Permissions::from_mode(0o755)).unwrap();
    rig.settle();
    rig.check();
}

#[test]
fn a_folder_replaced_before_it_was_listed_is_not_taken_for_the_other() {
    let mut rig = Rig::new(|root| {
        for name in ["a", "b", "../out/other"] {
            fs::create_dir_all(root.join(name).join("inside").join(name)).unwrap();
        }
    });
    // Whichever is listed first, the other one is moved then, and another folder put there.
    let inode = |path: PathBuf| fs::metadata(path).unwrap().ino();
    let other = rig.base.path().join("out/other");
    let (a, b, c) = (rig.path("a"), rig.path("b"), rig.path("c"));
    let moves = vec![
        (inode(a.clone()), b.clone(), c.clone()),
        (inode(a.clone()), other.clone(), b.clone()),
        (inode(b.clone()), a.clone(), c),
        (inode(b), other, a),
    ];
    rig.faults().moves = moves;
    rig.settle();
    assert!(rig.path("c").exists());
    rig.check();
}

#[test]
fn exchanging_an_open_file_does_not_leave_the_other_one_open() {
    let mut rig = Rig::ready(|root| fs::write(root.join("a"), "x").unwrap());
    rig.hold("b");
    rig.turn().unwrap();
    rig.perform(&Op::Swap("b".into(), "a".into()));
    // Until it is quiet, the open one is named (`Rig::check_open`).
    rig.write("other", "x");
    rig.settle();
    rig.held.clear();
    rig.settle();
    assert!(rig.worker.pending.open.is_empty());
}

#[test]
fn after_an_overflow_any_file_may_be_open_until_the_walk() {
    let mut rig = Rig::ready(|_| {});
    rig.hold("a");
    rig.turn().unwrap();
    rig.run(Duration::from_millis(9_500));
    // That this one is opened is lost, and before the walk the other one is due.
    rig.faults().overflow = true;
    rig.hold("b");
    let updates = rig.run(Duration::from_millis(700));
    assert!(
        matches!(&updates[..], [(_, Update::Look(report))]
            if report.more_open && report.scan != Scan::Everything),
        "{updates:?}"
    );
}

#[test]
fn a_refusal_at_an_old_path_does_not_leave_a_folder_unwatched() {
    let mut rig = Rig::ready(|root| {
        for name in ["a", "b"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        fs::set_permissions(root.join("b"), Permissions::from_mode(0o0)).unwrap();
    });
    // When the watcher hears of the new folder, the unreadable one is at its path.
    fs::create_dir(rig.path("a/new")).unwrap();
    rig.perform(&Op::Swap("a".into(), "b".into()));
    rig.settle();
    rig.write("b/new/file", "x");
    assert_eq!(rig.places(), ["Entry b/new/file"]);
}

#[test]
fn a_file_with_two_names_is_open_under_the_one_it_is_written_by() {
    let mut rig = Rig::ready(|root| {
        fs::write(root.join("a"), "x").unwrap();
        fs::hard_link(root.join("a"), root.join("b")).unwrap();
    });
    rig.hold("b");
    rig.turn().unwrap();
    rig.write("other", "x");
    let report = rig.last_report();
    assert_eq!(report.open.len(), 1, "{report:?}");
    assert_eq!(report.open[0].path, Path::new("b"));
}

#[test]
fn a_reached_watch_limit_scans_at_an_interval_until_there_is_room() {
    let mut rig = Rig::with(
        |root| {
            for n in 0..20 {
                fs::create_dir(root.join(n.to_string())).unwrap();
            }
        },
        |_, faults| faults.watches = Some(10),
    );
    let (_, updates) = rig.turn().unwrap();
    let [Update::Mode(Mode::Timed(limit)), Update::Look(report)] = &updates[..] else {
        panic!("{updates:?}");
    };
    assert_eq!(limit.kind, LimitKind::Watches);
    assert_eq!(limit.folders, 21);
    assert_eq!(limit.current, LimitKind::Watches.current());
    assert!(limit.suggested.is_power_of_two() && limit.suggested > 21);
    assert_eq!(report.scan, Scan::Everything);
    assert!(report.more_open, "nobody watches what is being written");
    assert!(rig.worker.kernel.is_none(), "every watch was given back");

    let interval = rig.worker.options.timing.timed_scan;
    assert_eq!(rig.worker.deadline(true), Some(rig.now + interval));
    rig.now += interval;
    let (_, updates) = rig.turn().unwrap();
    assert!(matches!(&updates[..], [Update::Look(_)]), "{updates:?}");

    // Still no room an hour later, then there is.
    rig.now += rig.worker.options.timing.retry;
    rig.turn().unwrap();
    rig.turn().unwrap();
    assert!(rig.worker.kernel.is_none());
    rig.faults().watches = None;
    let updates = rig.settle();
    assert!(
        updates
            .iter()
            .any(|update| matches!(update, Update::Mode(Mode::Watching { folders: 21, .. }))),
        "{updates:?}"
    );
    rig.check();
}

#[test]
fn a_limit_reached_later_does_the_same() {
    let mut rig = Rig::with(|_| {}, |_, faults| faults.watches = Some(3));
    rig.settle();
    fs::create_dir_all(rig.path("a/b/c/d")).unwrap();
    let mut updates = Vec::new();
    for _ in 0..3 {
        updates.extend(rig.turn().unwrap().1);
    }
    assert!(
        matches!(&updates[..], [Update::Mode(Mode::Timed(limit)), Update::Look(_)]
            if limit.folders == 5),
        "{updates:?}"
    );
    rig.check_mirror();
}

impl Rig {
    fn check_mirror(&self) {
        assert_eq!(self.mirror.0, snapshot(&self.path("")));
    }
}

#[test]
fn no_instance_left_is_a_limit_too() {
    let mut rig = Rig::with(|_| {}, |_, faults| faults.no_instance = true);
    let (_, updates) = rig.turn().unwrap();
    assert!(
        matches!(&updates[..], [Update::Mode(Mode::Timed(limit)), Update::Look(_)]
            if limit.kind == LimitKind::Instances),
        "{updates:?}"
    );
}

// The sync folder itself

#[test]
fn a_sync_folder_that_goes_away_stops_everything() {
    let lost = |change: &dyn Fn(&Path)| {
        let mut rig = Rig::ready(|root| fs::write(root.join("file"), "x").unwrap());
        change(&rig.path(""));
        match rig.try_settle() {
            Err(Stopped::Root(lost)) => lost,
            other => panic!("{other:?}"),
        }
    };
    let away = |root: &Path| fs::rename(root, root.with_file_name("elsewhere")).unwrap();
    assert_eq!(lost(&away), RootLost::Missing);
    assert_eq!(
        lost(&|root| fs::remove_dir_all(root).unwrap()),
        RootLost::Deleted
    );
    assert_eq!(
        lost(&|root| {
            away(root);
            fs::create_dir(root).unwrap();
        }),
        RootLost::Replaced
    );
    assert_eq!(
        lost(&|root| {
            away(root);
            symlink("elsewhere", root).unwrap();
        }),
        RootLost::Replaced
    );
}

#[test]
fn a_folder_above_moved_away_is_noticed_before_anything_is_reported() {
    let mut rig = Rig::ready(|_| {});
    let sync = rig.path("");
    let open = File::open(&sync).unwrap();
    fs::create_dir(rig.base.path().join("above")).unwrap();
    // The path now leads elsewhere, and no event says so.
    rig.worker.root = Root::new(rig.base.path().join("above/sync"), open.as_fd()).unwrap();
    rig.write("file", "x");
    assert!(matches!(
        rig.try_settle(),
        Err(Stopped::Root(RootLost::Missing))
    ));
}

#[test]
fn a_mount_that_comes_or_goes_is_looked_at() {
    let mut rig = Rig::ready(|root| fs::create_dir_all(root.join("a/disk/below")).unwrap());
    let mounted = BTreeSet::from([PathBuf::from("a/disk")]);
    for now in [mounted, BTreeSet::new()] {
        assert!(rig.worker.mounted_now(now, rig.now).is_ok());
        assert_eq!(rig.places(), ["Tree a/disk"]);
    }
    rig.check();
}

#[test]
fn the_kernels_own_queue_overflows_and_nothing_is_missed() {
    let limit = fs::read_to_string("/proc/sys/fs/inotify/max_queued_events").unwrap();
    let limit: usize = limit.trim().parse().unwrap();
    let mut rig = Rig::ready(|root| fs::create_dir(root.join("a")).unwrap());
    // Nobody reads meanwhile: at least two events for each file.
    for n in 0..=limit / 2 {
        rig.write(&format!("a/{n}"), "x");
    }
    fs::create_dir_all(rig.path("lost/below")).unwrap();
    let updates = rig.settle();
    let Update::Look(first) = &updates[0] else {
        panic!("{updates:?}");
    };
    assert_eq!(first.scan, Scan::Everything);
    assert!(first.more_open, "whose opening was lost is not known");
    rig.check();
}

// The thread, with the disk changing under it

#[test]
fn a_folder_changed_without_a_pause_is_covered_in_the_end() {
    let base = tempfile::tempdir().unwrap();
    let sync = base.path().join("sync");
    fs::create_dir(&sync).unwrap();
    let mut options = Options::new(sync.clone());
    options.timing.settle = Duration::from_millis(50);
    options.timing.longest = Duration::from_millis(200);
    let (watcher, mut updates) = Watcher::start(options, File::open(&sync).unwrap()).unwrap();

    let writers: Vec<_> = (0..4_u32)
        .map(|writer| {
            let sync = sync.clone();
            std::thread::spawn(move || {
                // Each its own numbers (xorshift), all in the same few folders.
                let mut state = 0x9e37_79b9 ^ (writer + 1);
                let mut random = |below: u32| {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    state % below
                };
                let path = |random: &mut dyn FnMut(u32) -> u32| {
                    let depth = 1 + random(4);
                    (0..depth).fold(sync.clone(), |path, _| {
                        path.join(["a", "b", "c"][random(3) as usize])
                    })
                };
                for _ in 0..5_000 {
                    let one = path(&mut random);
                    let other = path(&mut random);
                    // Most of these fail; what counts is what the disk looks like after.
                    let _ = match random(5) {
                        0 | 1 => fs::create_dir_all(one),
                        2 => fs::write(one, "x"),
                        3 => fs::rename(one, other),
                        _ if random(4) == 0 => fs::remove_dir_all(one),
                        _ => fs::remove_file(one),
                    };
                }
            })
        })
        .collect();
    let done = std::thread::spawn(move || {
        for writer in writers {
            writer.join().unwrap();
        }
    });

    let mut mirror = Mirror::default();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    // Quiet for longer than any report is put off then.
    let quiet = Duration::from_secs(2);
    loop {
        let next = runtime.block_on(async { tokio::time::timeout(quiet, updates.next()).await });
        match next {
            Ok(Some(Update::Look(report))) => mirror.apply(&report, &sync),
            Ok(Some(Update::Mode(_))) => {}
            Ok(other) => panic!("{other:?}"),
            Err(_) if done.is_finished() => break,
            Err(_) => {}
        }
    }
    done.join().unwrap();
    assert_eq!(mirror.0, snapshot(&sync));
    watcher.stop();
}

// Random operations

#[derive(Clone, Debug)]
enum Op {
    Folder(String),
    Write(String, u8),
    Append(String),
    Times(String, u16),
    Move(String, String),
    Swap(String, String),
    Remove(String),
    Out(String),
    In(String),
    Soft(String),
    Hard(String, String),
    Shut(String),
    Open(String),
    Download(String),
    Trash(String, bool),
    /// What went to the trash last comes back.
    Undo(String),
    Hold(String),
    /// A program writes to a file it has open, or closes it.
    Scribble(prop::sample::Index),
    Release(prop::sample::Index),
    /// Events are read now, but no time passes.
    Turn,
    /// Time passes.
    Wait(u16),
}

fn place() -> impl Strategy<Value = String> {
    proptest::collection::vec("[abc]", 1..=4).prop_map(|names| names.join("/"))
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => place().prop_map(Op::Folder),
        4 => (place(), any::<u8>()).prop_map(|(path, size)| Op::Write(path, size)),
        1 => place().prop_map(Op::Append),
        3 => (place(), any::<u16>()).prop_map(|(path, time)| Op::Times(path, time)),
        6 => (place(), place()).prop_map(|(from, to)| Op::Move(from, to)),
        2 => (place(), place()).prop_map(|(one, other)| Op::Swap(one, other)),
        2 => place().prop_map(Op::Remove),
        1 => place().prop_map(Op::Out),
        1 => place().prop_map(Op::In),
        1 => place().prop_map(Op::Soft),
        1 => (place(), place()).prop_map(|(from, to)| Op::Hard(from, to)),
        1 => place().prop_map(Op::Shut),
        1 => place().prop_map(Op::Open),
        3 => place().prop_map(Op::Download),
        2 => (place(), any::<bool>()).prop_map(|(path, ours)| Op::Trash(path, ours)),
        2 => place().prop_map(Op::Undo),
        3 => place().prop_map(Op::Hold),
        2 => any::<prop::sample::Index>().prop_map(Op::Scribble),
        1 => any::<prop::sample::Index>().prop_map(Op::Release),
        3 => Just(Op::Turn),
        2 => (0..5_000_u16).prop_map(Op::Wait),
    ]
}

impl Rig {
    /// Does it if it can be done; what fails changes nothing.
    fn perform(&mut self, op: &Op) {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        if let Op::Write(path, _) | Op::Append(path) | Op::Times(path, _) | Op::Hold(path) = op
            && fs::metadata(self.path(path)).is_ok_and(|meta| meta.is_file() && meta.nlink() > 1)
        {
            // The one thing no report can cover (the crate's documentation): a name made,
            // written through and deleted before the engine ever saw it. So it sees it first.
            self.settle();
        }
        if let Op::Write(path, _) | Op::Append(path) = op {
            self.closed_by_another(path);
        }
        let out = self.base.path().join("out/moved");
        match op {
            Op::Folder(path) => drop(fs::create_dir_all(self.path(path))),
            Op::Write(path, size) => {
                let _ = fs::write(self.path(path), vec![0; (*size).into()]);
            }
            Op::Append(path) => {
                if let Ok(mut file) = File::options().append(true).open(self.path(path)) {
                    file.write_all(b"more").unwrap();
                }
            }
            Op::Times(path, time) => self.set_times(path, (*time).into()),
            Op::Move(from, to) => drop(fs::rename(self.path(from), self.path(to))),
            Op::Swap(one, other) => drop(renameat_with(
                CWD,
                self.path(one),
                CWD,
                self.path(other),
                RenameFlags::EXCHANGE,
            )),
            Op::Remove(path) => {
                let path = self.path(path);
                let _ = fs::remove_file(&path);
                let _ = fs::remove_dir_all(&path);
            }
            Op::Out(path) => drop(fs::rename(self.path(path), out)),
            Op::In(path) => drop(fs::rename(out, self.path(path))),
            Op::Soft(path) => drop(symlink(".", self.path(path))),
            Op::Hard(from, to) => {
                let _ = fs::hard_link(self.path(from), self.path(to));
                for held in &mut self.held {
                    held.linked |= held.file.metadata().unwrap().nlink() > 1;
                }
            }
            Op::Download(path) => self.download(path),
            Op::Trash(path, ours) => self.trash(path, *ours),
            Op::Undo(path) => {
                if let Some(from) = self.trashed.last()
                    && fs::rename(from, self.path(path)).is_ok()
                {
                    self.trashed.pop();
                }
            }
            Op::Hold(path) => self.hold(path),
            Op::Scribble(at) if !self.held.is_empty() => {
                let at = at.index(self.held.len());
                let held = &mut self.held[at];
                if !held.linked {
                    held.file.write_all(b"more").unwrap();
                    held.written = Some(self.now);
                }
            }
            Op::Release(at) if !self.held.is_empty() => {
                let released = self.held.swap_remove(at.index(self.held.len()));
                let inode = released.file.metadata().unwrap().ino();
                for held in &mut self.held {
                    if held.file.metadata().unwrap().ino() == inode {
                        held.written = None;
                    }
                }
            }
            Op::Scribble(_) | Op::Release(_) => {}
            Op::Shut(path) | Op::Open(path) => {
                let path = self.path(path);
                let mode = if matches!(op, Op::Shut(_)) { 0 } else { 0o755 };
                if path.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
                    fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
                }
            }
            Op::Turn => drop(self.turn().unwrap()),
            Op::Wait(millis) => {
                self.now += Duration::from_millis((*millis).into());
                self.turn().unwrap();
            }
        }
    }

    /// Makes every folder readable, so all can be compared (and deleted).
    fn open_all(&self) {
        fn open(path: &Path) {
            // Only those that need it: a change of permissions has the folder looked at again,
            // which would cover other mistakes.
            if fs::metadata(path).unwrap().mode().trailing_zeros() >= 9 {
                fs::set_permissions(path, Permissions::from_mode(0o755)).unwrap();
            }
            for entry in fs::read_dir(path).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    open(&entry.path());
                }
            }
        }
        open(self.base.path());
    }
}

proptest! {
    /// Whatever is done, and whenever the watcher looks: once it is quiet, everything that
    /// changed was in a report, and exactly the folders on the disk are watched. Every report
    /// on the way marks what was announced and nothing else, and names the files being written
    /// (`Rig::turn` checks each).
    #[test]
    fn every_change_is_covered(
        before in proptest::collection::vec(op(), 0..20),
        ops in proptest::collection::vec(op(), 1..60),
        // An overflow makes everything be looked at, which would cover other mistakes.
        overflow in proptest::option::weighted(0.2, any::<prop::sample::Index>()),
    ) {
        let mut rig = Rig::new(|_| {});
        for op in &before {
            rig.perform(op);
        }
        rig.settle();
        let overflow = overflow.map(|at| at.index(ops.len()));
        for (at, op) in ops.iter().enumerate() {
            if overflow == Some(at) {
                rig.faults().overflow = true;
            }
            rig.perform(op);
        }
        rig.open_all();
        rig.settle();
        rig.check();
        // And it still sees what happens next.
        rig.write("last", "x");
        rig.settle();
        rig.check();
        // Once every program closed its files, none is thought to be open. (Of a file with a
        // second name, the first already deleted, nobody can say.)
        rig.held.clear();
        rig.settle();
        rig.check();
        if !before.iter().chain(&ops).any(|op| matches!(op, Op::Hard(..))) {
            prop_assert!(rig.worker.pending.open.is_empty(), "{:?}", rig.worker.pending.open);
        }
    }
}
