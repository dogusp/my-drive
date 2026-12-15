//! The account file's parser (`$XDG_STATE_HOME/my-drive/accounts.json`), fed any bytes: it may
//! not panic, and whatever it reads must read back as itself once written again.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|bytes: &[u8]| {
    let _ = my_drive_core::fuzzing::account_file(bytes);
});
