//! Random courses of events on both sides ([`my_drive_sync::simulation`]): nothing is lost and
//! both sides come to rest, and the same courses find every fault planted on purpose.

#![allow(clippy::panic, reason = "a panic is how a test fails")]

use my_drive_sync::simulation::{Bug, Seen, run};
use proptest::prelude::*;

proptest! {
    #[test]
    fn nothing_is_lost_and_both_sides_agree(
        bytes in proptest::collection::vec(any::<u8>(), 0..1000),
    ) {
        if let Err(error) = run(&bytes, Bug::None) {
            return Err(TestCaseError::fail(error));
        }
    }
}

/// The same bytes on every machine: a planted fault has to be found, not found by luck.
fn course(seed: u64) -> Vec<u8> {
    course_of(seed, 600)
}

fn course_of(seed: u64, length: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    (0..length)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_be_bytes()[0]
        })
        .collect()
}

#[test]
fn the_courses_reach_everything() {
    let mut all = Seen::default();
    for seed in 1..=400 {
        let seen = run(&course(seed), Bug::None).unwrap_or_else(|error| panic!("{seed}: {error}"));
        all.plans += seen.plans;
        all.steps += seen.steps;
        all.refused += seen.refused;
        all.crashes += seen.crashes;
        all.stops += seen.stops;
        all.asked += seen.asked;
        all.conflicts += seen.conflicts;
        all.trashed += seen.trashed;
        all.recycled += seen.recycled;
        all.interim += seen.interim;
    }
    println!("{all:?}");
    for (what, count) in [
        ("refused", all.refused),
        ("crashes", all.crashes),
        ("stops", all.stops),
        ("asked", all.asked),
        ("conflicts", all.conflicts),
        ("trashed", all.trashed),
        ("recycled", all.recycled),
        ("interim", all.interim),
    ] {
        assert!(count > 20, "{what}: {count}");
    }
}

/// Far more happens in these, and an earlier engine did not come to an end in the first two.
#[test]
fn long_courses_end_too() {
    for seed in [1_031_471, 2_399_485].into_iter().chain(1..=100) {
        for length in [1200, 3000] {
            if let Err(error) = run(&course_of(seed, length), Bug::None) {
                panic!("{seed}: {error}");
            }
        }
    }
}

#[test]
fn every_planted_fault_is_found() {
    // Each with the course that finds it now; when the engine changes, another one may have to.
    for (bug, known) in [
        (Bug::NoChecks, 10),
        (Bug::TrustOmissions, 17),
        (Bug::TrustPartialScans, 67),
        (Bug::FoldersUnseen, 32),
        (Bug::OverwriteConflicts, 2),
        (Bug::MissingHashIsEqual, 2),
        (Bug::ForgetsLate, 968),
        (Bug::DeletesUnmarked, 12021),
        (Bug::NoStops, 3),
        (Bug::DeletionsForgotten, 54),
    ] {
        // Only a course that is fine without the fault shows anything.
        let found = std::iter::once(known).chain(1..=40_000).find(|seed| {
            let bytes = course(*seed);
            run(&bytes, bug).is_err() && run(&bytes, Bug::None).is_ok()
        });
        println!("{bug:?}: found by course {found:?}");
        assert!(found.is_some(), "{bug:?} was not found");
    }
}
