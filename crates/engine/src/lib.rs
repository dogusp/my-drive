//! my-drive's sync engine (ARCHITECTURE §6, "The engine"): keeps one local folder in step with one
//! drive. For now it only downloads.
//!
//! [`Engine::start`] runs it on a thread of its own. It reads the drive's tree and the base from
//! the state database (`my-drive-state`), the folder through `my-drive-local`, lets
//! `my-drive-sync` plan, and runs the plan step by step, so that a crash at any point leaves each
//! file in its old or its new state.
//!
//! # For the daemon
//!
//! - One [`Database`] for each account, shared by the change feed and the engine. The feed takes
//!   [`Database::feed_turn`] before it asks for a page, until that page is applied, and calls
//!   [`Engine::tree_changed`] afterwards. It reads the feed at once when [`View::feed_wanted`]
//!   goes up.
//! - A folder that was bound goes into the database with [`kept_identity`] and [`kept_mark`].
//! - One [`Engine`] for each root that was bound and whose setup is finished. It is stopped
//!   ([`Engine::stop`]) before the root is bound again, marked again or removed, and before the
//!   program ends.
//! - [`Engine::view`] is everything there is to show, and says when it changed.
//! - [`Engine::look`] when the network is back, the account signed in again, or the user asks.

mod convert;
mod database;
mod drive;
mod engine;
mod execute;
mod fetch;
mod issues;
mod journal;
mod recover;
mod scan;
mod there;
mod view;
mod worker;

#[cfg(test)]
mod simulation;

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub use convert::{kept_identity, kept_mark};
pub use database::{Database, FeedTurn};
pub use drive::{Drive, DriveError, FetchError, Fetched, OneDrive, Wanted};
pub use engine::{Engine, StartError};
pub use issues::{Group, Issue};
pub use journal::JournalError;
pub use my_drive_local::Trash;
pub use my_drive_sync::Limits;
pub use view::{
    Activity, Answered, Done, FolderProblem, Phase, State, Stop, StopFile, StopReason, Transfer,
    TrashTrouble, Verdict, View, Waiting,
};

/// How a root is synced.
#[derive(Clone)]
#[non_exhaustive]
pub struct Settings {
    /// Where the engine's journal is: a file of this root alone, beside the account's state
    /// database. It is deleted with that.
    pub journal: PathBuf,
    /// The user's trash.
    pub trash: Trash,
    /// This computer's name in the names of conflict copies.
    pub device: String,
    /// More deletions than this need the user's word.
    pub limits: Limits,
    /// Whether the drive is a work or school one, whose top is a `SharePoint` library's.
    pub is_library: bool,
    /// Whether the folder is watched; without that it is only looked at now and then.
    pub watch: bool,
    /// How long a file has to be left alone before it counts as closed, where nobody can tell.
    pub open_quiet: Duration,
    /// Seconds since 1970, now.
    pub clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Settings")
            .field("limits", &self.limits)
            .field("is_library", &self.is_library)
            .field("watch", &self.watch)
            .finish_non_exhaustive()
    }
}

impl Settings {
    /// The usual settings.
    #[must_use]
    pub fn new(journal: PathBuf, trash: Trash, device: String) -> Self {
        Self {
            journal,
            trash,
            device,
            limits: Limits::default(),
            is_library: false,
            watch: true,
            open_quiet: Duration::from_secs(10),
            clock: Arc::new(|| since_1970(Duration::as_secs)),
        }
    }
}

fn since_1970<T: TryInto<R>, R: Default>(unit: impl Fn(&Duration) -> T) -> R {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| unit(&since).try_into().ok())
        .unwrap_or_default()
}

/// A number no earlier run had.
fn now_nanos() -> u64 {
    since_1970(Duration::as_nanos)
}

/// The day `now` is in, here: `YYYY-MM-DD`.
fn local_date(now: i64) -> String {
    jiff::Timestamp::from_second(now)
        .unwrap_or_default()
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime("%Y-%m-%d")
        .to_string()
}

#[cfg(test)]
type StepHook = Box<dyn FnMut(&'static str) -> Result<(), String>>;

#[cfg(test)]
thread_local! {
    static STEPS: std::cell::RefCell<Option<StepHook>> =
        const { std::cell::RefCell::new(None) };
}

/// About to do `what`: where a test stops the engine, or lets the write fail.
#[cfg(test)]
fn step(what: &'static str) -> Result<(), String> {
    let Some(mut hook) = STEPS.take() else {
        return Ok(());
    };
    let result = hook(what);
    STEPS.set(Some(hook));
    result
}

#[cfg(not(test))]
#[inline]
#[allow(
    clippy::unnecessary_wraps,
    reason = "the same shape as the one tests use"
)]
fn step(_: &'static str) -> Result<(), String> {
    Ok(())
}
