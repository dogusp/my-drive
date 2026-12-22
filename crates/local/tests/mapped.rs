//! A program that writes through a memory map. The first write to a page moves the file's times, and
//! every later one, until the system has written the page to the disk, moves nothing at all.

#![allow(
    unsafe_code,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails; a memory map has no safe interface"
)]

mod common;

use std::{fs::File, path::Path};

use common::*;
use my_drive_local::*;
use rustix::mm::{MapFlags, ProtFlags};

const LEN: usize = 8192;

/// A shared map of a file of [`LEN`] bytes, which is closed.
#[derive(Clone, Copy)]
struct Map(*mut u8);

// SAFETY: only one thread at a time writes through it, and it is never unmapped.
unsafe impl Send for Map {}

impl Map {
    fn of(path: &Path) -> Self {
        let file = File::options().read(true).write(true).open(path).unwrap();
        // SAFETY: a new map at an address the system chooses, of a file that keeps its length.
        let map = unsafe {
            rustix::mm::mmap(
                std::ptr::null_mut(),
                LEN,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED,
                &file,
                0,
            )
        };
        Self(map.unwrap().cast())
    }

    fn write(self, at: usize, byte: u8) {
        assert!(at < LEN);
        // SAFETY: inside the map, which is never unmapped; nothing in this process holds a
        // reference to it.
        unsafe { self.0.add(at).write_volatile(byte) }
    }
}

/// A file system in memory writes nothing to a disk, so there nothing can be done about this; no
/// sync root is ever on one.
fn in_memory(world: &World) -> bool {
    rustix::fs::statfs(world.root.path()).unwrap().f_type == 0x0102_1994
}

fn hash(world: &World, content: &mut Vec<u8>) -> Result<Synced, Error> {
    content.clear();
    world.root.hash_file(&rel("x"), None, content)
}

#[test]
fn a_write_through_a_memory_map_is_seen_after_the_file_was_read() {
    let world = World::new();
    if in_memory(&world) {
        return;
    }
    world.write("x", vec![b'.'; LEN]);
    let map = Map::of(&world.path("x"));
    map.write(0, b'1');
    tick();
    let mut content = Vec::new();
    let synced = hash(&world, &mut content).unwrap();
    assert_eq!(content[0], b'1');
    assert_eq!(*synced.state(), world.state("x"));
    // The page was written to before, and is still mapped.
    for (at, byte) in [(1, b'2'), (4096, b'3')] {
        let before = hash(&world, &mut content).unwrap();
        tick();
        map.write(at, byte);
        assert!(
            !world.state("x").same_content(before.state()),
            "a write at {at} shows"
        );
    }
}

#[test]
fn a_write_through_a_memory_map_at_any_moment_of_reading_is_read_or_noticed() {
    let mut noticed = 0;
    for at in 0.. {
        let world = World::new();
        if in_memory(&world) {
            return;
        }
        world.write("x", vec![b'.'; LEN]);
        let map = Map::of(&world.path("x"));
        // The page waits to be written: without more ado no write to it would show.
        map.write(0, b'1');
        tick();
        let (reached, reach) = flag();
        let hook = once_at(at, move || {
            reach.set(true);
            map.write(1, b'2');
            Ok(())
        });
        let mut content = Vec::new();
        let result = at_steps(hook, || hash(&world, &mut content)).unwrap();
        if !reached.get() {
            break;
        }
        let now = std::fs::read(world.path("x")).unwrap();
        match result {
            Ok(synced) => {
                let same = world.state("x").same_content(synced.state());
                assert!(content == now || !same, "step {at}");
            }
            Err(Error::Changed(_)) => noticed += 1,
            Err(error) => panic!("step {at}: {error:?}"),
        }
    }
    assert!(noticed > 0);
}

#[test]
fn a_file_that_is_mapped_for_writing_is_in_use() {
    let world = World::new();
    let old = world.write("x", vec![b'.'; LEN]);
    let _map = Map::of(&world.path("x"));
    let ready = world.ready("", "new");
    let result = world.root.replace(&ready, &name("x"), &old);
    assert!(matches!(result, Err(Error::InUse)), "{result:?}");
}
