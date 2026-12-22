//! For the library's unit tests only (`app/cpp/test_objects.*`): makes the bridge's `QObject`s
//! from Rust, as QML would, and runs the events queued for the current thread; and
//! [`on_qt_thread`], the one thread such tests run on.
//!
//! A `QCoreApplication` is one per process and belongs to the thread that made it, while the
//! test runner runs every test on a thread of its own, in parallel. Two tests that each made
//! their own application (as they once did) raced: one's application could be destroyed while
//! the other queued and processed events, so a queued call was sometimes lost. Every test that
//! needs Qt now runs on one thread, which makes the one application and keeps it.

use std::{
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    sync::{Mutex, OnceLock, PoisonError, mpsc},
    time::{Duration, Instant},
};

#[cxx::bridge(namespace = "my_drive")]
pub(crate) mod ffi {
    unsafe extern "C++" {
        include!("my-drive/cpp/test_objects.h");

        /// The bridge's `DaemonStatus`.
        #[namespace = ""]
        type DaemonStatus = crate::bridge::daemon_status::qobject::DaemonStatus;

        /// A new `DaemonStatus`, with no parent.
        fn new_daemon_status() -> UniquePtr<DaemonStatus>;

        /// The bridge's `Accounts`.
        #[namespace = ""]
        type Accounts = crate::bridge::accounts::qobject::Accounts;

        /// A new `Accounts`, with no parent.
        fn new_accounts() -> UniquePtr<Accounts>;

        /// Delivers the events posted to the current thread.
        fn process_events();
    }
    // They come from other bridges: owning one from Rust needs these.
    impl UniquePtr<DaemonStatus> {}
    impl UniquePtr<Accounts> {}
}

/// A job for the Qt thread, which sends back its result or its panic.
type Job = Box<dyn FnOnce() + Send>;

/// Runs `job` on the one thread that owns the tests' `QCoreApplication`, one job at a time, and
/// returns its result; a panic in `job` is resumed here, and the thread lives on.
pub(crate) fn on_qt_thread<R: Send + 'static>(job: impl FnOnce() -> R + Send + 'static) -> R {
    static JOBS: OnceLock<Mutex<mpsc::Sender<Job>>> = OnceLock::new();
    let jobs = JOBS.get_or_init(|| {
        let (sender, receiver) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("qt-tests".to_owned())
            .spawn(move || {
                let _application = cxx_qt_lib::QCoreApplication::new();
                for job in receiver {
                    job();
                }
            })
            .unwrap_or_else(|error| panic!("cannot start the Qt test thread: {error}"));
        Mutex::new(sender)
    });
    let (sender, result) = mpsc::channel();
    let wrapped: Job = Box::new(move || {
        let _ = sender.send(catch_unwind(AssertUnwindSafe(job)));
    });
    jobs.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .send(wrapped)
        .unwrap_or_else(|_| panic!("the Qt test thread is gone"));
    match result.recv() {
        Ok(Ok(value)) => value,
        Ok(Err(panic)) => resume_unwind(panic),
        Err(mpsc::RecvError) => panic!("the Qt test thread is gone"),
    }
}

/// Delivers the events posted to this thread until `done` holds; false when it still does not
/// after five seconds. `QCoreApplication::processEvents` delivers *some* pending events, so a
/// test waits for the effect it expects rather than calling it once.
pub(crate) fn process_events_until(mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        ffi::process_events();
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}
