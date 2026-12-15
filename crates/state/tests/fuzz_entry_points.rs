//! The fuzz target's entry point (`fuzz/`, `delta_sequence`) under `proptest`, so `cargo test`
//! runs it too: any bytes, read as delta-shaped calls, never break a rule of the tree's
//! readers, and a refused page changes nothing.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

mod common;

use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(common::cases(128)))]

    #[test]
    fn any_delta_shaped_input_keeps_the_tree_consistent(
        bytes in prop::collection::vec(any::<u8>(), 0..600),
    ) {
        my_drive_state::fuzzing::delta_sequence(&bytes);
    }
}

/// Inputs the fuzzer found worth keeping, replayed on every run.
#[test]
fn known_inputs() {
    // Nothing; a root and a page; a loop; a second root; a resync in the middle of a sequence.
    let inputs: [&[u8]; 5] = [
        &[],
        &[0, 0, 0, 0, 0, 1, 12, 0, 0, 0, 1, 0],
        &[
            0, 0, 0, 0, 0, 1, 1, 1, 2, 0, 1, 0, 1, 2, 1, 0, 1, 0, 12, 0, 0, 0, 1, 0,
        ],
        &[0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 1, 12, 0, 0, 0, 1, 0],
        &[
            0, 0, 0, 0, 0, 1, 10, 0, 0, 0, 1, 0, 14, 0, 0, 0, 0, 0, 1, 3, 0, 1, 1, 1, 12, 0, 0, 0,
            1, 0,
        ],
    ];
    for input in inputs {
        my_drive_state::fuzzing::delta_sequence(input);
    }
}
