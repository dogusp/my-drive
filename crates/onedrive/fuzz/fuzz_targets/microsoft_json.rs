//! Every parser of Microsoft's answers (tokens, OAuth and Graph errors, device codes, ID
//! tokens, `/me`, `/me/drive`, `/organization`), fed any bytes: none may panic.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|body: &[u8]| {
    my_drive_onedrive::fuzzing::microsoft_json(body);
});
