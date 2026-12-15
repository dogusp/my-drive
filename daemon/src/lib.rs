//! `my-drived`, the my-drive daemon: it runs the core in the background and serves it to the
//! window and the command-line tool over the D-Bus session bus (ARCHITECTURE §4).
//!
//! The binary (`src/main.rs`) only wires these modules together; they are a library so that
//! their logic is tested on its own and the integration tests share the daemon's constants.
//!
//! - [`cli`]: the command line.
//! - [`exit`]: the exit statuses, which the systemd unit and scripts rely on.
//! - [`hardening`]: process protections taken at start (ARCHITECTURE §12).
//! - [`service`]: serving the interface until a signal or the end of the session.
//!
//! Logging is `my-drive-log`'s, shared with the window and the command-line tool.

pub mod cli;
pub mod exit;
pub mod hardening;
pub mod service;

/// The daemon's version, as in its `Cargo.toml`; the `Version` property reports it.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
