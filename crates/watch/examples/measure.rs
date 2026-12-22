//! Measures the watcher on a large tree: time until everything is watched, memory, a burst, a
//! move of the whole tree, and the time to stop.
//!
//! ```sh
//! cargo run --release -p my-drive-watch --example measure -- <empty folder> <folders> <files>
//! ```
//!
//! It creates the tree in the given folder and leaves it there to be deleted by hand.

#![allow(
    clippy::print_stdout,
    clippy::unwrap_used,
    reason = "a tool for the person running it"
)]

use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    time::Instant,
};

use my_drive_watch::{Mode, Options, Scan, Update, Updates, Watcher};

fn memory(field: &str) -> u64 {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|line| line.strip_prefix(field));
    line.unwrap()
        .trim_start_matches(':')
        .trim()
        .trim_end_matches(" kB")
        .parse()
        .unwrap()
}

/// The next report, and how many places it names (none: everything).
fn report(updates: &mut Updates) -> Option<usize> {
    loop {
        match updates.blocking_next().unwrap() {
            Update::Look(report) => {
                return match report.scan {
                    Scan::Everything => None,
                    Scan::Places(places) => Some(places.len()),
                };
            }
            Update::Mode(mode) => {
                if let Mode::Timed(limit) = mode {
                    println!("limit reached: {limit:?}");
                }
            }
            Update::Stopped(stopped) => panic!("{stopped}"),
        }
    }
}

fn main() {
    let mut arguments = std::env::args().skip(1);
    let base = PathBuf::from(arguments.next().unwrap());
    let folders: usize = arguments.next().unwrap().parse().unwrap();
    let files: usize = arguments.next().unwrap().parse().unwrap();
    let sync = base.join("sync");
    let folder = |n: usize| {
        // 100 folders in each of 100 in each of as many as it takes.
        let path = format!("top/{}/{}/{}", n / 10_000, n / 100 % 100, n % 100);
        sync.join(path)
    };
    for n in 0..folders {
        fs::create_dir_all(folder(n)).unwrap();
    }
    for n in 0..files {
        File::create(folder(n % folders).join(format!("file {n}"))).unwrap();
    }

    let before = memory("VmRSS");
    let start = Instant::now();
    let (watcher, mut updates) =
        Watcher::start(Options::new(sync.clone()), File::open(&sync).unwrap()).unwrap();
    assert_eq!(report(&mut updates), None);
    // The settle time is a second of it at most.
    println!("everything watched after {:?}", start.elapsed());
    println!(
        "memory: {} MiB more, {} MiB at most",
        (memory("VmRSS") - before) / 1024,
        memory("VmHWM") / 1024
    );

    let start = Instant::now();
    fs::rename(sync.join("top"), sync.join("moved")).unwrap();
    println!(
        "move of the whole tree: {:?} place(s) after {:?}",
        report(&mut updates),
        start.elapsed()
    );
    burst(&sync, &mut updates);
    println!("memory at most: {} MiB", memory("VmHWM") / 1024);

    let start = Instant::now();
    watcher.stop();
    println!("stopped after {:?}", start.elapsed());
}

/// What unpacking a large archive looks like.
fn burst(sync: &Path, updates: &mut Updates) {
    let start = Instant::now();
    for n in 0..1_000 {
        let folder = sync.join(format!("unpacked/{n}"));
        fs::create_dir_all(&folder).unwrap();
        for file in 0..50 {
            fs::write(folder.join(file.to_string()), "content").unwrap();
        }
    }
    let written = start.elapsed();
    let places = report(updates);
    println!(
        "1,000 folders with 50,000 files written in {written:?}, reported after {:?} as {places:?} place(s)",
        start.elapsed()
    );
}
