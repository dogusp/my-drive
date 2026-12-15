//! The one Tokio runtime the window's D-Bus work runs on.
//!
//! Qt's main thread draws and owns every `QObject`; everything that waits on the bus runs here,
//! on one worker thread, and hands its results to the Qt thread through each `QObject`'s
//! `qt_thread().queue` (ARCHITECTURE §4). QML creates the objects that need the runtime, so it
//! cannot be passed to them: it is created the first time one asks for it and lives as long as
//! the process.
//!
//! Creating it fails only when the system refuses a new thread (a process or memory limit),
//! which can pass; so a failure is not remembered, and the next request tries again. That is
//! what **Try again** does on the page that shows the failure.

use std::{
    io,
    sync::{Mutex, OnceLock, PoisonError},
};

use tokio::runtime::{Builder, Handle, Runtime};

/// The name the runtime's thread carries in `top` and in crash reports.
const THREAD_NAME: &str = "my-drive-bus";

/// The window's runtime.
static RUNTIME: Lazy = Lazy::new();

/// Why the runtime is not available.
#[derive(Debug, Clone, thiserror::Error)]
#[error("cannot start the window's background thread: {0}")]
pub struct Unavailable(String);

/// A handle to the runtime, starting it if it is not running yet.
///
/// # Errors
///
/// [`Unavailable`] when the runtime's thread could not be started (the system refused a new
/// thread). The failure is not kept: the next call tries again.
pub fn handle() -> Result<Handle, Unavailable> {
    #[cfg(test)]
    if tests::UNAVAILABLE.get() {
        return Err(Unavailable("refused by the test".to_owned()));
    }
    RUNTIME.handle(|| {
        Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name(THREAD_NAME)
            .enable_all()
            .build()
    })
}

/// A runtime made on first success, retried after every failure.
struct Lazy {
    runtime: OnceLock<Runtime>,
    /// Held while one is being made, so two callers never make two.
    making: Mutex<()>,
}

impl Lazy {
    const fn new() -> Self {
        Self {
            runtime: OnceLock::new(),
            making: Mutex::new(()),
        }
    }

    fn handle(&self, build: impl FnOnce() -> io::Result<Runtime>) -> Result<Handle, Unavailable> {
        if let Some(runtime) = self.runtime.get() {
            return Ok(runtime.handle().clone());
        }
        let _making = self.making.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(runtime) = self.runtime.get() {
            return Ok(runtime.handle().clone());
        }
        let runtime = build().map_err(|error| Unavailable(error.to_string()))?;
        Ok(self.runtime.get_or_init(|| runtime).handle().clone())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::Cell;

    use super::*;

    thread_local! {
        /// Set by a unit test: [`handle`] fails on this thread, as when the system refuses the
        /// runtime's thread.
        pub(crate) static UNAVAILABLE: Cell<bool> = const { Cell::new(false) };
    }

    fn runtime() -> io::Result<Runtime> {
        Builder::new_current_thread().enable_all().build()
    }

    #[test]
    fn the_runtime_starts_once_and_runs_tasks() {
        let first = handle().unwrap();
        let second = handle().unwrap();
        assert_eq!(first.id(), second.id());
        let (sender, receiver) = std::sync::mpsc::channel();
        first.spawn(async move { sender.send(21 * 2).unwrap() });
        assert_eq!(
            receiver
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
            42
        );
    }

    #[test]
    fn a_failure_is_not_kept_and_the_next_call_tries_again() {
        let lazy = Lazy::new();
        let refused = lazy
            .handle(|| Err(io::Error::other("Resource temporarily unavailable")))
            .unwrap_err();
        assert_eq!(
            refused.to_string(),
            "cannot start the window's background thread: Resource temporarily unavailable"
        );
        let made = lazy.handle(runtime).unwrap();
        // Made once: a later call neither builds again nor fails.
        let again = lazy
            .handle(|| panic!("the runtime was built a second time"))
            .unwrap();
        assert_eq!(made.id(), again.id());
    }
}
