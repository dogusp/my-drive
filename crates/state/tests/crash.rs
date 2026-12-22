//! A process applying delta pages is killed at random moments, most of them in the middle of a
//! page's transaction. Every time, the database opens without being set aside, passes the
//! integrity check, and holds exactly the tree of the pages its cursor says were applied: never
//! a page without its link, never a link without its page. The writer then resumes from that
//! cursor.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

mod common;

use std::{
    io::{BufRead as _, BufReader, Write as _},
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

use common::*;
use my_drive_state::{
    Cursor, DeltaItem, DeltaPage, OpenEvent, PageLink, Store,
    fuzzing::{all_items, check_tree, memory_store},
};

/// Set in this test binary's environment when it runs itself as the writer that is killed.
const WRITER: &str = "MY_DRIVE_STATE_TEST_WRITER";

/// What the writer says on its standard error after each page it applied.
const APPLIED: &str = "applied";

/// The first attempts, killed while the writer starts, opens the database and applies a page.
const WHILE_STARTING: u64 = 8;

/// Items the pages move between.
const IDS: u64 = 400;

/// Page `number` (from 1) of the endless sequence: page 1 is the start of a full enumeration;
/// every page changes many items (large pages, so a kill usually lands inside one), and every
/// seventh ends a sequence.
fn page(number: u64) -> DeltaPage {
    let mut items = Vec::new();
    if number == 1 {
        items.push(root());
        for folder_index in 0..20 {
            items.push(folder(
                &format!("d{folder_index}"),
                "root",
                &format!("Folder {folder_index}"),
            ));
        }
    }
    let count = if number.is_multiple_of(3) { 20 } else { 600 };
    for step in 0..count {
        let item = (number * 7919 + step * 104_729) % IDS;
        let item_id = format!("f{item}");
        let parent = format!("d{}", (number + step) % 20);
        let choice = (number + step * 31) % 10;
        items.push(if choice == 0 && number > 1 {
            deleted(&item_id)
        } else {
            file(
                &item_id,
                &parent,
                &format!("file {item} at page {number}"),
                number + step,
            )
        });
    }
    let token = format!("{number}");
    DeltaPage {
        items,
        link: if number.is_multiple_of(7) {
            PageLink::Final(link(&format!("final-{token}")))
        } else {
            PageLink::Next(link(&format!("next-{token}")))
        },
    }
}

/// How many pages a cursor says were applied.
fn applied_pages(cursor: &Cursor) -> u64 {
    match cursor.link() {
        None => 0,
        Some(link) => {
            let text = link.as_str();
            let number = text.rsplit('-').next().unwrap();
            number.parse().unwrap()
        }
    }
}

/// The writer: applies page after page, saying so each time, until it is killed.
fn write_forever(folder: &Path) -> ! {
    let (mut store, drive) = store_in(folder);
    // Not `eprintln!`, which the test harness keeps to itself.
    let mut told = std::io::stderr();
    loop {
        let cursor = store.cursor(drive).unwrap();
        let number = applied_pages(&cursor) + 1;
        store
            .apply_delta_page(drive, &cursor, &page(number))
            .unwrap();
        writeln!(told, "{APPLIED}").unwrap();
    }
}

/// The same pages applied in memory, as far as asked: what the database should hold.
struct Replay {
    store: Store,
    drive: my_drive_state::DriveKey,
    pages: u64,
}

impl Replay {
    fn new() -> Self {
        let (store, drive) = memory_store();
        Self {
            store,
            drive,
            pages: 0,
        }
    }

    /// The tree after the first `pages` pages (never fewer than already replayed: the writer
    /// only moves forward).
    fn after(&mut self, pages: u64) -> Vec<my_drive_state::RemoteItem> {
        assert!(
            pages >= self.pages,
            "the cursor went back from {} to {pages}",
            self.pages
        );
        while self.pages < pages {
            self.pages += 1;
            let cursor = self.store.cursor(self.drive).unwrap();
            self.store
                .apply_delta_page(self.drive, &cursor, &page(self.pages))
                .unwrap();
        }
        all_items(&self.store.tree(self.drive))
    }
}

#[test]
fn a_writer_killed_at_any_moment_leaves_a_page_and_its_link_together() {
    if let Some(folder) = std::env::var_os(WRITER) {
        write_forever(Path::new(&folder));
    }
    let dir = tempfile::tempdir().unwrap();
    let mut seen = std::collections::BTreeSet::new();
    let mut replay = Replay::new();
    for attempt in 0..24_u64 {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "a_writer_killed_at_any_moment_leaves_a_page_and_its_link_together",
                "--test-threads=1",
            ])
            .env(WRITER, dir.path())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Spread over start-up, the first enumeration and later pages. However slow the machine is,
        // the later attempts get past a page: they count from the first one, not from the start.
        let mut said = BufReader::new(child.stderr.take().unwrap());
        if attempt >= WHILE_STARTING {
            let mut line = String::new();
            said.read_line(&mut line).unwrap();
            assert_eq!(
                line.trim_end(),
                APPLIED,
                "attempt {attempt}: the writer failed"
            );
        }
        std::thread::sleep(Duration::from_millis(15 + (attempt * 37) % 250));
        child.kill().unwrap();
        child.wait().unwrap();

        let opened = Store::open(dir.path(), &account(), None).unwrap();
        assert!(
            matches!(opened.event, OpenEvent::Opened | OpenEvent::Created),
            "attempt {attempt}: {:?}",
            opened.event
        );
        let store = opened.store;
        store.check_integrity().unwrap();
        let Some(drive) = store.drive(&drive_id()).unwrap() else {
            // Killed before the drive was added.
            continue;
        };
        let cursor = store.cursor(drive).unwrap();
        let pages = applied_pages(&cursor);
        seen.insert(pages);
        assert_eq!(
            all_items(&store.tree(drive)),
            replay.after(pages),
            "attempt {attempt}: the tree is not the one of the {pages} pages its cursor names"
        );
        let status = store.tree(drive).status().unwrap();
        assert_eq!(status.revision, pages);
        assert_eq!(status.complete(), pages >= 7);
        assert_eq!(status.settled(), pages > 0 && pages.is_multiple_of(7));
        check_tree(&store.tree(drive));
        store.close().unwrap();
    }
    // The kills landed at different places, and the writer resumed each time.
    assert!(seen.len() as u64 >= 24 - WHILE_STARTING, "{seen:?}");
}

#[test]
fn pages_are_deterministic() {
    assert_eq!(page(5), page(5));
    assert!(matches!(page(7).link, PageLink::Final(_)));
    assert!(
        page(2)
            .items
            .iter()
            .any(|item| matches!(item, DeltaItem::Deleted(_)))
    );
}
