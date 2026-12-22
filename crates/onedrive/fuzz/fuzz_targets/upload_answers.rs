//! The parsers of an upload's answers (the session, its state, its address) and the check of
//! names, fed any bytes: none may panic, and what is accepted must keep its rule
//! (`my_drive_onedrive::fuzzing::upload_answers` checks it).

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|body: &[u8]| {
    my_drive_onedrive::fuzzing::upload_answers(body);
});
