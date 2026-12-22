//! Courses of events on a small disk and a small drive, planned and carried out with crashes,
//! refusals and stale observations. Nothing may panic, no content may be lost, and both sides must
//! agree once nothing changes any more (`my_drive_sync::simulation`).

#![no_main]

use libfuzzer_sys::fuzz_target;
use my_drive_sync::simulation::{Bug, run};

fuzz_target!(|bytes: &[u8]| {
    if let Err(error) = run(bytes, Bug::None) {
        panic!("{error}");
    }
});
