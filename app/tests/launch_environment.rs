//! The launch ids leave the environment (DESIGN §4.1), in a real process with one thread.
//!
//! `launch::take` changes the environment only while its process has one thread, and Rust's test
//! harness always has more, so this test is a program of its own (`harness = false` in
//! `Cargo.toml`): it starts itself with both variables set, and that child takes the ids. A
//! failed assertion is a panic, which fails the test as usual.

use std::{
    env,
    process::{Command, ExitStatus},
};

use my_drive::launch::{self, ACTIVATION_TOKEN_VARIABLE, STARTUP_ID_VARIABLE};

/// Set for the child that takes the ids.
const CHILD: &str = "MY_DRIVE_LAUNCH_TEST_CHILD";

#[allow(
    unsafe_code,
    reason = "`take` needs a process with one thread, as this one"
)]
fn main() {
    if env::var_os(CHILD).is_none() {
        let status = env::current_exe().and_then(|program| {
            Command::new(program)
                .env(CHILD, "1")
                .env(ACTIVATION_TOKEN_VARIABLE, "token")
                .env(STARTUP_ID_VARIABLE, "id_TIME7")
                .status()
        });
        assert!(status.as_ref().is_ok_and(ExitStatus::success), "{status:?}");
        return;
    }
    assert_eq!(launch::thread_count(), Some(1));
    // SAFETY: this process has one thread, checked on the line above, and starts none.
    let ids = unsafe { launch::take() };
    assert_eq!(ids.activation_token.as_deref(), Some("token"));
    assert_eq!(ids.startup_id.as_deref(), Some("id_TIME7"));
    assert_eq!(env::var_os(ACTIVATION_TOKEN_VARIABLE), None);
    assert_eq!(env::var_os(STARTUP_ID_VARIABLE), None);
}
