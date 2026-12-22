//! The whole engine as the daemon runs it, on its own thread, with the real provider crate against
//! the fake Graph and content host of `crates/onedrive/tests`, a real folder and a real database.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    reason = "test helpers: a panic is how a test fails, and test files are small"
)]

#[path = "../../onedrive/tests/common/mod.rs"]
mod common;
#[allow(dead_code, reason = "these tests use part of it")]
#[path = "../../onedrive/tests/content_host/mod.rs"]
mod content_host;

use std::{
    ffi::OsStr,
    fs,
    os::unix::fs::DirBuilderExt as _,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use content_host::{Act, Setup, canned};
use my_drive_engine::{
    Database, Done, Engine, Group, OneDrive, Settings, State, Trash, View, Waiting,
};
use my_drive_local::Places;
use my_drive_onedrive::{FileHash, FileVersion};
use my_drive_state::{
    AccountKey, DeltaItem, DeltaLink, DeltaPage, DriveId, DriveKey, HashKind, ItemId, ItemKind,
    PageLink, RemoteEntry, RootKey, Store, Tombstone,
};
use tempfile::TempDir;

const DRIVE: &str = "0a1b2c3d4e5f6a7b";
const ITEM: &str = "A1B2C3D4E5F6A7B!101";
/// What the host's item has as its parent.
const ROOT: &str = "p";

struct Machine {
    dir: TempDir,
    root_path: PathBuf,
    database: Arc<Database>,
    drive: DriveKey,
    root: RootKey,
    pages: u32,
}

impl Machine {
    fn new() -> Self {
        let dir = TempDir::with_prefix("engine-").unwrap();
        fs::DirBuilder::new()
            .mode(0o700)
            .create(dir.path().join("home"))
            .unwrap();
        let mut places = Places::new(&dir.path().join("home"), |_| None, OsStr::new(""));
        places.temporary = vec![dir.path().join("temporary")];
        places.refuse_memory = false;
        let path = dir.path().join("home/OneDrive");
        let checked = my_drive_local::check(&path, &places, &[]).unwrap();
        let bound = my_drive_local::bind(&checked.token, &checked.found, &places, &[]).unwrap();
        let account = AccountKey::new("0123456789abcdef0123456789abcdef").unwrap();
        let mut store = Store::open(&dir.path().join("state"), &account, None)
            .unwrap()
            .store;
        let drive = store
            .add_drive(&DriveId::new(DRIVE).unwrap(), HashKind::QuickXor)
            .unwrap();
        let record = bound.record();
        let root = store
            .add_sync_root(
                drive,
                &ItemId::new(ROOT).unwrap(),
                bound.path(),
                my_drive_engine::kept_identity(record.identity),
                &my_drive_engine::kept_mark(&record),
            )
            .unwrap();
        Self {
            root_path: bound.path().to_owned(),
            dir,
            database: Arc::new(Database::new(store)),
            drive,
            root,
            pages: 0,
        }
    }

    /// Applies a page of the change feed.
    fn feed(&mut self, mut items: Vec<DeltaItem>) {
        if self.pages == 0 {
            items.insert(0, DeltaItem::Present(entry(ROOT, "root", None)));
        }
        self.pages += 1;
        let link = DeltaLink::new(&format!("https://drive.example/{}", self.pages)).unwrap();
        let mut store = self.database.store();
        let cursor = store.cursor(self.drive).unwrap();
        let page = DeltaPage {
            items,
            link: PageLink::Final(link),
        };
        store.apply_delta_page(self.drive, &cursor, &page).unwrap();
    }

    fn settings(&self) -> Settings {
        let mut settings = Settings::new(
            self.dir.path().join("journal.db"),
            Trash::new(&self.dir.path().join("home/.local/share")),
            "laptop".to_owned(),
        );
        settings.open_quiet = Duration::ZERO;
        settings
    }

    fn start(&self, setup: &Setup, settings: Settings) -> Engine {
        let drive = OneDrive::new(setup.graph.clone(), content_host::drive());
        Engine::start(
            Arc::clone(&self.database),
            drive,
            (self.drive, self.root),
            settings,
            tokio::runtime::Handle::current(),
        )
        .unwrap()
    }

    fn file(&self) -> PathBuf {
        self.root_path.join("x.bin")
    }
}

fn entry(id: &str, name: &str, version: Option<&FileVersion>) -> RemoteEntry {
    RemoteEntry {
        id: ItemId::new(id).unwrap(),
        parent: version.map(|_| ItemId::new(ROOT).unwrap()),
        name: name.to_owned(),
        kind: if version.is_some() {
            ItemKind::File
        } else {
            ItemKind::Root
        },
        size: version.and_then(|version| version.size),
        hash: version.and_then(|version| match version.hash {
            FileHash::Known(hash) => Some(hash.to_string()),
            _ => None,
        }),
        etag: version.and_then(|version| version.etag.clone()),
        ctag: version.and_then(|version| version.ctag.clone()),
        modified_ms: version.map(|_| 981_173_106_000),
    }
}

fn listed(setup: &Setup) -> DeltaItem {
    DeltaItem::Present(entry(ITEM, "x.bin", Some(&setup.version())))
}

/// Waits until `right` is shown.
async fn until(engine: &Engine, right: impl Fn(&View) -> bool) -> Arc<View> {
    let mut view = engine.view();
    let shown = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let now = view.borrow_and_update().clone();
            if right(&now) {
                return now;
            }
            view.changed().await.unwrap();
        }
    });
    let Ok(shown) = shown.await else {
        panic!("not shown: {:#?}", engine.view().borrow());
    };
    shown
}

fn is_up_to_date(view: &View) -> bool {
    view.state == State::UpToDate
}

async fn stop(engine: Engine) {
    tokio::task::spawn_blocking(move || engine.stop())
        .await
        .unwrap();
}

fn bytes(length: usize) -> Vec<u8> {
    (0..length).map(|n| (n * 7 + n / 251) as u8).collect()
}

fn left_behind(folder: &Path) -> usize {
    fs::read_dir(folder)
        .unwrap()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".my-drive-tmp")
        })
        .count()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_arrives_and_goes_as_the_drive_says() {
    let setup = Setup::new(&bytes(300_000)).await;
    let mut machine = Machine::new();
    let engine = machine.start(&setup, machine.settings());
    // Before the first listing there is nothing to go by.
    let view = until(&engine, |view| {
        matches!(
            view.state,
            State::GettingReady(my_drive_engine::Phase::Listing)
        )
    })
    .await;
    assert!(view.last_sync.is_none());

    machine.feed(vec![listed(&setup)]);
    engine.tree_changed();
    let view = until(&engine, is_up_to_date).await;
    assert_eq!(fs::read(machine.file()).unwrap(), bytes(300_000));
    assert_eq!(view.activity[0].what, Done::Downloaded);
    assert!(view.last_sync.is_some() && view.transfers.is_empty());

    // A new version.
    {
        let mut world = setup.world();
        world.content = bytes(200_000);
        world.version = 2;
    }
    machine.feed(vec![listed(&setup)]);
    engine.tree_changed();
    until(&engine, |view| {
        is_up_to_date(view)
            && view
                .activity
                .last()
                .is_some_and(|last| last.what == Done::Updated)
    })
    .await;
    assert_eq!(fs::read(machine.file()).unwrap(), bytes(200_000));

    // The feed says it is gone; the drive is asked, and says so too.
    setup.world().item = Some(canned(404, &common::fixture("graph-error-404-item.json")));
    let gone = Tombstone {
        id: ItemId::new(ITEM).unwrap(),
        parent: None,
        name: None,
        kind: None,
    };
    machine.feed(vec![DeltaItem::Deleted(gone)]);
    engine.tree_changed();
    let view = until(&engine, |view| {
        view.stop.is_some() || !machine.file().exists()
    })
    .await;
    // It was the only file: that looks like an emptied drive, and nothing is deleted.
    assert!(view.stop.is_some());
    assert!(machine.file().exists());
    stop(engine).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_goes_on_after_a_restart_in_the_middle_of_it() {
    let setup = Setup::new(&bytes(400_000)).await;
    setup.world().direct = true;
    setup.acts([Act::Stall(150_000)]);
    let mut machine = Machine::new();
    machine.feed(vec![listed(&setup)]);
    let engine = machine.start(&setup, machine.settings());
    let view = until(&engine, |view| {
        view.transfers
            .first()
            .is_some_and(|transfer| transfer.received > 0)
    })
    .await;
    assert_eq!(view.state, State::Syncing);
    assert_eq!(view.transfers[0].total, Some(400_000));
    let began = Instant::now();
    let shown = engine.view();
    stop(engine).await;
    assert!(
        began.elapsed() < Duration::from_secs(10),
        "it stops at once"
    );
    assert_eq!(shown.borrow().state, State::Stopped);
    assert!(!machine.file().exists());
    assert_eq!(left_behind(&machine.root_path), 1);

    let engine = machine.start(&setup, machine.settings());
    until(&engine, is_up_to_date).await;
    assert_eq!(fs::read(machine.file()).unwrap(), bytes(400_000));
    let heads = setup.world().seen.clone();
    // The provider first asks without a range, since Graph may only redirect.
    let last = heads.last().unwrap();
    assert!(last.contains("\r\nrange: bytes=150000-\r\n"), "{heads:#?}");
    assert_eq!(left_behind(&machine.root_path), 0);
    stop(engine).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_busy_drive_is_waited_for_as_long_as_it_asks() {
    let setup = Setup::new(&bytes(10)).await;
    for _ in 0..8 {
        let busy = canned(429, &common::fixture("graph-error-429.json"));
        let busy = content_host::Canned(busy.0, "retry-after: 3\r\n".to_owned(), busy.2);
        setup.world().answers.push_back(busy);
    }
    let mut machine = Machine::new();
    machine.feed(vec![listed(&setup)]);
    let engine = machine.start(&setup, machine.settings());
    let view = until(&engine, |view| matches!(view.state, State::Waiting { .. })).await;
    let State::Waiting { reason, .. } = &view.state else {
        unreachable!()
    };
    assert_eq!(*reason, Waiting::Throttled);
    assert!(view.issues.is_empty());
    setup.world().answers.clear();
    engine.look();
    until(&engine, is_up_to_date).await;
    assert!(machine.file().exists());
    stop(engine).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_in_the_folder_is_seen_without_being_told() {
    let setup = Setup::new(&bytes(10)).await;
    let mut machine = Machine::new();
    std::os::unix::fs::symlink("/nowhere", machine.file()).unwrap();
    machine.feed(vec![listed(&setup)]);
    let engine = machine.start(&setup, machine.settings());
    let view = until(&engine, is_up_to_date).await;
    assert_eq!(view.issues[0].group, Group::NameTakenHere);
    fs::remove_file(machine.file()).unwrap();
    let view = until(&engine, |view| {
        is_up_to_date(view) && view.issues.is_empty()
    })
    .await;
    assert_eq!(view.activity.len(), 1);
    assert_eq!(fs::read(machine.file()).unwrap(), bytes(10));
    stop(engine).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_goes_away_and_comes_back_loses_nothing() {
    let setup = Setup::new(&bytes(10)).await;
    let mut machine = Machine::new();
    machine.feed(vec![listed(&setup)]);
    let engine = machine.start(&setup, machine.settings());
    until(&engine, is_up_to_date).await;
    let away = machine.dir.path().join("home/away");
    fs::rename(&machine.root_path, &away).unwrap();
    until(&engine, |view| {
        view.state == State::Folder(my_drive_engine::FolderProblem::Missing)
    })
    .await;
    fs::rename(&away, &machine.root_path).unwrap();
    engine.look();
    let view = until(&engine, is_up_to_date).await;
    assert_eq!(view.activity.len(), 1, "nothing was done");
    assert!(machine.file().exists());
    stop(engine).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_engine_that_is_dropped_ends() {
    let setup = Setup::new(&bytes(10)).await;
    let machine = Machine::new();
    let engine = machine.start(&setup, machine.settings());
    let mut view = engine.view();
    drop(engine);
    // The sender goes with the thread.
    let ended = tokio::time::timeout(Duration::from_secs(20), async {
        while view.changed().await.is_ok() {}
    });
    ended.await.unwrap();
    assert_eq!(view.borrow().state, State::Stopped);
}
