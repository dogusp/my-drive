//! The loopback listener's request parser, fed any bytes: it must never panic, and it may
//! accept only a request carrying the expected `state`.

#![no_main]

use libfuzzer_sys::fuzz_target;
use my_drive_onedrive::fuzzing::{STATE, redirect_request};

fuzz_target!(|head: &[u8]| {
    if redirect_request(head) {
        let text = String::from_utf8_lossy(head);
        assert!(text.contains(STATE) || text.contains('%') || text.contains('+'));
    }
});
