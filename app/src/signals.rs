//! `SIGTERM` and `SIGINT` close the window the normal way (DESIGN §4.1): the event loop ends,
//! the application id is given up and the window's size is remembered, as when the user closes
//! it. Without this, the default action of either signal would end the process at once and the
//! size would be lost (a logout, `systemctl --user stop`, Ctrl+C in a terminal).
//!
//! The signals are caught from the moment [`quit_on_signals`] returns; before then their default
//! action applies, which is right: nothing is open yet that needs closing. Once the window has
//! closed, `quit` answers false and the task ends; a signal that arrives later, while the size is
//! being written, is caught and ignored, and the process ends a moment later on its own.

use std::io;

use tokio::{
    runtime::Handle,
    signal::unix::{SignalKind, signal},
};
use tracing::info;

/// Catches `SIGTERM` and `SIGINT` on `runtime` and calls `quit` for each, from the runtime's
/// thread, until it answers false (the window is gone).
///
/// # Errors
///
/// When a handler cannot be installed; the signals then keep their default action.
pub fn quit_on_signals<F>(runtime: &Handle, quit: F) -> io::Result<()>
where
    F: Fn() -> bool + Send + 'static,
{
    let _entered = runtime.enter();
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    runtime.spawn(async move {
        loop {
            let name = tokio::select! {
                Some(()) = terminate.recv() => "SIGTERM",
                Some(()) = interrupt.recv() => "SIGINT",
                else => return,
            };
            info!(signal = name, "asked to quit: closing the window");
            if !quit() {
                return;
            }
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    };

    use super::*;

    /// A signal reaches `quit`; once it answers false, later ones do not. Runs in a child
    /// process of its own (`--exact`), so the test runner's other tests never see the signal.
    #[test]
    fn each_signal_asks_to_quit_until_the_window_is_gone() {
        const CHILD: &str = "MY_DRIVE_SIGNALS_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "signals::tests::each_signal_asks_to_quit_until_the_window_is_gone",
                    "--test-threads=1",
                ])
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        quit_on_signals(runtime.handle(), move || {
            // The first two are answered "still open", the third "gone".
            counted.fetch_add(1, Ordering::SeqCst) < 2
        })
        .unwrap();
        let wait_for = |count: usize| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while calls.load(Ordering::SeqCst) < count {
                assert!(Instant::now() < deadline, "no call {count}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let me = rustix::process::getpid();
        for (signal, count) in [
            (rustix::process::Signal::TERM, 1),
            (rustix::process::Signal::INT, 2),
            (rustix::process::Signal::TERM, 3),
        ] {
            rustix::process::kill_process(me, signal).unwrap();
            wait_for(count);
        }
        // The task has ended: a fourth signal is caught (the process lives on) and not counted.
        rustix::process::kill_process(me, rustix::process::Signal::INT).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }
}
