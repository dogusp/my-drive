//! Delta-shaped input applied to a state database in memory: entries present and deleted with
//! colliding ids, loops, names Linux cannot hold, page and sequence ends, stale cursors,
//! restarts, resyncs and exclusions. Nothing may panic, a refused page may change nothing, and
//! after every step the tree's readers keep their rules (`my_drive_state::fuzzing`).

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|bytes: &[u8]| {
    my_drive_state::fuzzing::delta_sequence(bytes);
});
