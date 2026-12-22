//! Fakes for the window's integration tests, served on a private bus (`my-drive-test-bus`).

#![allow(
    dead_code,
    unreachable_pub,
    reason = "each test file uses only some of the fakes, and the QML test runner includes \
              `fake_portal` too, where it must be `pub`"
)]

pub mod fake_accounts;
pub mod fake_daemon;
pub mod fake_portal;
pub mod systemd;
