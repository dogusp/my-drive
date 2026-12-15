//! The D-Bus interface between the my-drive daemon (`my-drived`) and its clients, the window
//! (`my-drive`) and the command-line tool (`my-drive-cli`).
//!
//! This crate owns the names on the bus ([`BUS_NAME`], [`OBJECT_PATH`], [`INTERFACE`]), the
//! client side ([`DaemonClient`], [`connect`], [`connect_with`], [`watch_owner`],
//! [`DaemonProxy`]) and the server side ([`DaemonInterface`],
//! [`serve`]) of the interface, so both ends are always built from one definition
//! (ARCHITECTURE §4).
//!
//! # The interface, `io.github.dogusp.MyDrive.Daemon1`
//!
//! | Member | Kind | Type | Meaning |
//! | --- | --- | --- | --- |
//! | `Version` | read-only property, never changes | `s` | the daemon's version, as in its `Cargo.toml` |
//!
//! The interface carries file names, states and progress, never tokens, pre-authenticated URLs or
//! file contents. Every argument a method receives is untrusted input.
//!
//! # Error names
//!
//! The daemon's own errors are named under [`ERROR_PREFIX`] (`io.github.dogusp.MyDrive.Error.*`),
//! never `org.freedesktop.DBus.Error.*`: zbus keeps only the name of an
//! `org.freedesktop.DBus.Error.*` reply, not who sent it, so the client tells the bus's answers
//! from the daemon's by name alone ([`Error`] lists how). The only
//! `org.freedesktop.DBus.Error.*` answers the daemon gives are those its object server gives to a
//! call it does not understand (`UnknownMethod`, `UnknownProperty`, `InvalidArgs`…), which the
//! client counts as the daemon's. The server's tests check every way the interface can fail.
//!
//! # Owning the name is the lock
//!
//! One daemon runs per user session: [`serve`] asks the bus for [`BUS_NAME`] without queueing and
//! without allowing replacement, so a second daemon gets [`Error::AlreadyRunning`] and no other
//! program can take the name away while the daemon holds it.

mod client;
mod error;
mod server;

pub use client::{
    Activation, DaemonClient, DaemonProxy, OwnerStream, connect, connect_with, watch_owner,
};
pub use error::Error;
pub use server::{DaemonInterface, Registration, serve};

/// The prefix of the names of the daemon's own D-Bus errors; see "Error names" above.
pub const ERROR_PREFIX: &str = "io.github.dogusp.MyDrive.Error.";

/// The well-known bus name the daemon owns on the session bus.
///
/// The window's application id, `io.github.dogusp.MyDrive`, is a different name: it belongs to
/// the window, which uses it to stay single-instance.
pub const BUS_NAME: &str = "io.github.dogusp.MyDrive.Daemon";

/// The object path at which the daemon serves [`INTERFACE`].
pub const OBJECT_PATH: &str = "/io/github/dogusp/MyDrive/Daemon";

/// The name of the daemon's D-Bus interface. The trailing `1` is its major version: a change
/// that breaks existing clients gets a new interface name, `Daemon2`, served alongside.
pub const INTERFACE: &str = "io.github.dogusp.MyDrive.Daemon1";
