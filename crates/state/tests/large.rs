//! A drive of tens of thousands of items: what the window and the engine ask of the tree, and
//! what the end of a sequence does, must cost what they touch, not the drive for every folder.
//! A walk that read the whole drive once per folder would take hours here, not the seconds allowed.
//!
//! `MY_DRIVE_STATE_LARGE=500000 cargo test --release -p my-drive-state --test large -- --nocapture`
//! prints the times for a drive of that size (ARCHITECTURE §6 has them).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stderr,
    reason = "integration tests: a panic is how a test fails"
)]

mod common;

use std::time::{Duration, Instant};

use common::*;
use my_drive_state::{Answer, DeltaItem, Fate, Lookup, ResyncKind, fuzzing::resync};

/// Files in each folder; ten subfolders in each until the drive is full.
const FILES: usize = 9;

fn drive_of(items: usize) -> Vec<DeltaItem> {
    let folders = items / (FILES + 1);
    let mut all = vec![root()];
    for index in 0..folders {
        let parent = match index {
            0..10 => "root".to_owned(),
            _ => format!("d{}", index / 10 - 1),
        };
        all.push(folder(
            &format!("d{index}"),
            &parent,
            &format!("Folder {index}"),
        ));
        for number in 0..FILES {
            all.push(file(
                &format!("f{index}-{number}"),
                &format!("d{index}"),
                &format!("A file with a name of usual length {number}.txt"),
                1,
            ));
        }
    }
    all
}

#[test]
fn a_large_drive_is_read_by_what_is_asked_not_by_its_size() {
    let size = std::env::var("MY_DRIVE_STATE_LARGE")
        .ok()
        .and_then(|size| size.parse().ok())
        .unwrap_or(30_000_usize);
    let items = drive_of(size);
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    let mut total = Duration::ZERO;
    let mut timed = |what: &str, work: &mut dyn FnMut()| {
        let start = Instant::now();
        work();
        let took = start.elapsed();
        eprintln!("{what}: {took:?}");
        total += took;
        took
    };

    timed("first enumeration, in pages of 200", &mut || {
        let pages = items.chunks(200).count();
        for (index, page) in items.chunks(200).enumerate() {
            let token = format!("p{index}");
            let page = if index + 1 == pages {
                last(page.to_vec(), &token)
            } else {
                next(page.to_vec(), &token)
            };
            apply(&mut store, drive, &page);
        }
    });
    let folders = (size / (FILES + 1)) as u64;
    timed("outline", &mut || {
        let outline = store.tree(drive).outline().unwrap();
        assert_eq!(outline.summary().folders, folders);
        assert_eq!(outline.summary().files, folders * FILES as u64);
        assert_eq!(outline.held_back(), []);
    });
    let deepest = id(&format!("f{}-0", folders - 1));
    let level = timed("folder(root) and folder(d0)", &mut || {
        let tree = store.tree(drive);
        assert_eq!(tree.folder(&id("root")).unwrap().subfolders.len(), 10);
        assert_eq!(tree.folder(&id("d0")).unwrap().files, FILES as u64);
    });
    // Within one call of the window, on any machine that runs the tests.
    assert!(level < Duration::from_secs(1), "{level:?}");
    timed("path and lookup of the deepest file", &mut || {
        let tree = store.tree(drive);
        let path = tree.path_of(&deepest).unwrap().unwrap();
        for found in [tree.lookup(&path), tree.lookup_any_case(&path)] {
            assert!(matches!(found.unwrap(), Lookup::Found(item) if item.id == deepest));
        }
    });
    timed("a sequence with one change", &mut || {
        apply(
            &mut store,
            drive,
            &last(vec![file("new", "d0", "new.txt", 1)], "c1"),
        );
    });
    timed("an empty sequence", &mut || {
        apply(&mut store, drive, &last(vec![], "c2"));
    });
    timed("a tenth of the drive goes with its folder", &mut || {
        let applied = apply(&mut store, drive, &last(vec![deleted("d1")], "c3"));
        assert!(applied.went_with_folder > size / 100, "{applied:?}");
    });
    timed("and the drive answers for each of them", &mut || {
        let answered = answer(&mut store, drive, |_| Answer::NotFound);
        assert!(answered.deleted > size / 100, "{answered:?}");
        store
            .tree(drive)
            .settled(|tree| {
                assert!(matches!(tree.fate(&id("d1"))?, Fate::Gone(_)));
                Ok(())
            })
            .unwrap();
    });
    timed("a full enumeration that lists only the root", &mut || {
        resync(&mut store, drive, ResyncKind::UploadDifferences).unwrap();
        let applied = apply(&mut store, drive, &last(vec![root()], "c5"));
        assert!(applied.missing > size / 2);
    });
    timed("reading every item in pages of 1000", &mut || {
        let tree = store.tree(drive);
        let mut after = None;
        let mut number = 0;
        loop {
            let page = tree.items(after.as_ref(), 1000).unwrap();
            number += page.len();
            match page.last() {
                Some(item) => after = Some(item.id.clone()),
                None => break,
            }
        }
        assert_eq!(number, items.len() + 1);
    });
    if size <= 30_000 {
        assert!(total < Duration::from_secs(120), "{total:?}");
    }
}
