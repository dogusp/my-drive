//! The parsers of a download's answers (`Content-Range`, `ETag`, the address Graph redirects to)
//! and of Graph's answer for one item, fed any bytes: none may panic, and what is accepted must
//! keep its rule (`my_drive_onedrive::fuzzing::download_answers` checks it).

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|body: &[u8]| {
    my_drive_onedrive::fuzzing::download_answers(body);
});
