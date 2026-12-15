//! QuickXorHash: the fast hasher given the input in one piece and in pieces the input itself
//! chooses, against the port of Microsoft's C# and the naive implementation; and the hash's
//! text read back. Any disagreement panics.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &[u8]| {
    my_drive_onedrive::fuzzing::quickxor(input);
});
