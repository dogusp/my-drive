//! How long a plan takes and how much memory it needs with very many items. Run on purpose:
//! `MY_DRIVE_SYNC_LARGE=500000 cargo test --release -p my-drive-sync --test large -- --nocapture`

#![allow(clippy::unwrap_used, reason = "a panic is how a test fails")]

use std::time::Instant;

use my_drive_sync::{
    Base, BaseItem, Binding, Existence, Hash, Identity, Kind, Limits, LocalFacts, LocalHash,
    LocalItem, LocalKind, LocalRef, LocalTree, Mode, NameRules, Options, RemoteId, RemoteItem,
    RemoteKind, RemoteTree, Timestamp, plan,
};

struct Rules;

impl NameRules for Rules {
    fn fits_there(&self, name: &[u8], _folder: bool, _at_top: bool) -> bool {
        std::str::from_utf8(name).is_ok()
    }

    fn fits_here(&self, name: &str, _at_top: bool) -> bool {
        name.len() <= 255
    }

    fn clash_key(&self, name: &str) -> String {
        name.to_uppercase()
    }
}

/// One folder for every ten items, ten folders deep at most.
const PER_FOLDER: usize = 10;

fn folder_of(item: usize) -> usize {
    item / PER_FOLDER
}

fn is_folder(item: usize, count: usize) -> bool {
    item * PER_FOLDER < count
}

fn id(item: usize) -> RemoteId {
    // As long as OneDrive's.
    RemoteId::new(&format!("01ABCDEFGHIJKLMNOPQRSTUV{item:010}"))
}

fn name(item: usize) -> String {
    format!("A file or folder name {item}")
}

fn facts(item: usize) -> LocalFacts {
    let time = Timestamp { sec: 1, nsec: 0 };
    LocalFacts {
        identity: Identity {
            fs_id: 1,
            inode: item as u64 + 1,
            birth: Some(time),
        },
        size: 1000,
        mtime: time,
    }
}

fn hash(item: usize) -> Hash {
    Hash::new(&format!("{item:028}"))
}

fn remote(count: usize) -> RemoteTree {
    let items = (1..count)
        .map(|item| {
            let file = !is_folder(item, count);
            RemoteItem {
                id: id(item),
                parent: Some(id(folder_of(item))),
                name: name(item),
                kind: if file {
                    RemoteKind::File
                } else {
                    RemoteKind::Folder
                },
                size: Some(1000),
                hash: file.then(|| hash(item)),
                etag: Some(format!("etag {item:040}").into()),
                ctag: file.then(|| format!("ctag {item:040}").into()),
                existence: Existence::Present,
                excluded: false,
                skipped: false,
            }
        })
        .collect();
    RemoteTree::new(&id(0), items, &Rules).unwrap()
}

fn local(count: usize) -> LocalTree {
    let mut scan = LocalTree::scan(facts(0).identity);
    let mut places = vec![LocalRef::ROOT];
    for item in 1..count {
        let file = !is_folder(item, count);
        let added = scan
            .add(
                places[folder_of(item)],
                LocalItem {
                    name: name(item).into_bytes().into(),
                    kind: if file {
                        LocalKind::File
                    } else {
                        LocalKind::Folder
                    },
                    facts: facts(item),
                    hash: if file {
                        LocalHash::Known(hash(item))
                    } else {
                        LocalHash::Unknown
                    },
                    skipped: false,
                },
            )
            .unwrap();
        places.push(added);
    }
    scan.finish().unwrap()
}

fn base(count: usize) -> Base {
    let binding = Binding {
        remote_root: id(0),
        local_root: facts(0).identity,
    };
    let items = (1..count)
        .map(|item| {
            let file = !is_folder(item, count);
            BaseItem {
                id: id(item),
                parent: id(folder_of(item)),
                name: name(item),
                kind: if file { Kind::File } else { Kind::Folder },
                size: Some(1000),
                hash: file.then(|| hash(item)),
                etag: Some(format!("etag {item:040}").into()),
                ctag: file.then(|| format!("ctag {item:040}").into()),
                local: facts(item),
                local_hash: file.then(|| hash(item)),
                interim: None,
                removing: None,
            }
        })
        .collect();
    Base::new(binding, items).unwrap()
}

/// The process's memory now and at its highest, in MiB. The highest is reset.
fn memory() -> (u64, u64) {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let field = |name: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name)?.trim().strip_suffix(" kB"))
            .map_or(0, |value| value.trim().parse::<u64>().unwrap() / 1024)
    };
    let found = (field("VmRSS:"), field("VmHWM:"));
    std::fs::write("/proc/self/clear_refs", "5").unwrap();
    found
}

#[test]
fn plans_with_very_many_items() {
    let Ok(count) = std::env::var("MY_DRIVE_SYNC_LARGE") else {
        return;
    };
    let count: usize = count.parse().unwrap();
    let options = Options {
        mode: Mode::TwoWay,
        limits: Limits::default(),
        device: "laptop".to_owned(),
        date: "2026-12-22".to_owned(),
        resync: None,
        decisions: Vec::new(),
        path_limit: 4000,
    };
    let (before, _) = memory();
    for (what, based, there, here) in [
        ("in step", count, count, count),
        ("first download", 1, count, 1),
        ("first upload", 1, 1, count),
        ("first sync of two full sides", 1, count, count),
    ] {
        let start = Instant::now();
        let (base, there, here) = (base(based), remote(there), local(here));
        let built = start.elapsed();
        let (trees, _) = memory();
        let start = Instant::now();
        let found = plan(&base, &there, &here, &options, &Rules);
        let planned = start.elapsed();
        let (_, highest) = memory();
        println!(
            "{count} items, {what}: trees {} MiB in {built:.1?}, plan of {} steps in {planned:.1?}, \
             {} MiB more at its highest",
            trees.saturating_sub(before),
            found.steps.len(),
            highest.saturating_sub(trees),
        );
        assert!(found.stops.is_empty() && found.questions.is_empty());
        assert_eq!(
            found.steps.len(),
            if what == "in step" { 0 } else { count - 1 }
        );
    }
}
