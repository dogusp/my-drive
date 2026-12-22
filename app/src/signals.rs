//! `SIGTERM` and `SIGINT` close the window the normal way (DESIGN §4.1): the event loop ends,
//! the application id is given up and the window's size is remembered, as when the user closes
//! it. Without this, the default action of either signal would end the process at once and the
//! size would be lost (a logout, `systemctl --user stop`, Ctrl+C in a terminal).
//!
//! The signals are caught from the moment [`quit_on_signals`] returns; before then their default
//! action applies, which is right: nothing is open yet that needs closing. Once the window has
//! closed, `quit` answers false and is not called again; a signal that arrives while the size is
//! being written is caught and ignored, and the process ends a moment later on its own.
//!
//! Closing the normal way needs the Qt thread, which may hang. A process that is still there
//! [`PATIENCE`] after the first signal did not serve it: the next signal gets its default action
//! back and is raised again, so it ends the process as if it had never been caught. A second
//! signal before that (an impatient second Ctrl+C) still leaves the window its time to close.
//!
//! This must work while the rest of the window does not, so it runs on a thread of its own, not
//! on the runtime of the D-Bus work, and waits for the log only a moment: a Qt thread stuck
//! writing a line (to a terminal stopped with Ctrl+S, or a pipe nobody reads) holds the log,
//! and every other thread that logs waits for it.

use std::{
    io,
    time::{Duration, Instant},
};

use rustix::process::{Signal, getpid, kill_process};
use tokio::signal::unix::{SignalKind, signal};
use tracing::{error, info, warn};

/// How long the window has to close after the first signal; from then on, another signal ends
/// the process at once. Closing takes some tens of milliseconds, and at most about a second
/// when the bus does not answer the release of the application id.
pub const PATIENCE: Duration = Duration::from_secs(3);

/// The longest a signal waits for its line in the log before it is acted on without it.
const LOG_TIMEOUT: Duration = Duration::from_millis(200);

/// The name of the signals' thread in `top` and in crash reports.
const THREAD_NAME: &str = "my-drive-signal";

/// Catches `SIGTERM` and `SIGINT` and calls `quit` for each, from a thread of its own, until it
/// answers false (the window is gone). A signal that comes [`PATIENCE`] or more after the first
/// one ends the process with the signal's default action.
///
/// # Errors
///
/// When the thread cannot be started or a handler cannot be installed; a signal without a
/// handler keeps its default action.
pub fn quit_on_signals<F>(quit: F) -> io::Result<()>
where
    F: Fn() -> bool + Send + 'static,
{
    catch(PATIENCE, quit)
}

/// [`quit_on_signals`] with its patience given.
fn catch<F>(patience: Duration, quit: F) -> io::Result<()>
where
    F: Fn() -> bool + Send + 'static,
{
    let (installed, result) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name(THREAD_NAME.to_owned())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    let _ = installed.send(Err(error));
                    return;
                }
            };
            runtime.block_on(async {
                let signals = signal(SignalKind::terminate())
                    .and_then(|terminate| Ok((terminate, signal(SignalKind::interrupt())?)));
                match signals {
                    Ok((terminate, interrupt)) => {
                        let _ = installed.send(Ok(()));
                        serve(terminate, interrupt, patience, quit).await;
                    }
                    Err(error) => {
                        let _ = installed.send(Err(error));
                    }
                }
            });
        })?;
    result
        .recv()
        .unwrap_or_else(|_| Err(io::Error::other("the signals' thread ended")))
}

/// Acts on each signal as it comes; see [`quit_on_signals`].
async fn serve(
    mut terminate: tokio::signal::unix::Signal,
    mut interrupt: tokio::signal::unix::Signal,
    patience: Duration,
    quit: impl Fn() -> bool,
) {
    let mut first = None;
    let mut open = true;
    loop {
        let (signal, name) = tokio::select! {
            Some(()) = terminate.recv() => (Signal::TERM, "SIGTERM"),
            Some(()) = interrupt.recv() => (Signal::INT, "SIGINT"),
            else => return,
        };
        if first.get_or_insert_with(Instant::now).elapsed() >= patience {
            log(move || {
                warn!(
                    signal = name,
                    "asked to quit again, and the window has not closed: ending it at once"
                );
            })
            .await;
            end_with(signal).await;
            return;
        }
        if open {
            log(move || info!(signal = name, "asked to quit: closing the window")).await;
            open = quit();
        }
    }
}

/// Writes a line with `write` on another thread, and waits for it at most [`LOG_TIMEOUT`].
async fn log(write: impl FnOnce() + Send + 'static) {
    // Late or failed, the signal matters more than its line.
    let _ = tokio::time::timeout(LOG_TIMEOUT, tokio::task::spawn_blocking(write)).await;
}

/// Ends the process with the default action of `signal`, so whoever waits for it sees that the
/// signal ended it.
async fn end_with(signal: Signal) {
    let raised = restore_default(signal).and_then(|()| Ok(kill_process(getpid(), signal)?));
    if let Err(problem) = raised {
        // Neither can fail for these signals and this process; the user still asked twice.
        log(move || error!(error = %problem, "the signal's default action could not be restored"))
            .await;
        let _ = kill_process(getpid(), Signal::KILL);
    }
}

/// Gives `signal` its default action back.
#[allow(
    unsafe_code,
    reason = "the standard library, rustix and tokio offer no way to restore a signal's default action"
)]
fn restore_default(signal: Signal) -> io::Result<()> {
    // `SIG_DFL` and `SIG_ERR` of `<signal.h>`, the same on every Linux architecture. The
    // handler is a pointer in C; `usize` is how the `libc` crate declares it too.
    const DEFAULT: usize = 0;
    const FAILED: usize = usize::MAX;
    unsafe extern "C" {
        #[link_name = "signal"]
        fn set_action(signal: std::ffi::c_int, handler: usize) -> usize;
    }
    // SAFETY: the declaration is C's `signal`, which the standard library links; the default
    // action is a valid handler and runs no code of ours, and `signal` may be called from any
    // thread.
    if unsafe { set_action(signal.as_raw(), DEFAULT) } == FAILED {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        os::unix::process::ExitStatusExt as _,
        process::ExitStatus,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use super::*;

    /// Set for the child process a test runs its body in.
    const CHILD: &str = "MY_DRIVE_SIGNALS_TEST_CHILD";

    /// Runs `test` again in a child process of its own (`--exact`) with [`CHILD`] set to
    /// `part`, so the test runner's other tests never see its signals; how the child ended.
    fn in_a_child(test: &str, part: &str) -> ExitStatus {
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("signals::tests::{test}"),
                "--test-threads=1",
            ])
            .env(CHILD, part)
            .status()
            .unwrap()
    }

    /// A window that hangs, or one whose process hangs after it closed (`quit` answers false):
    /// signals within the patience do not end it, the next one after it does, as if it had
    /// never been caught. The same when the hung thread holds the log, as one stuck writing a
    /// line does.
    #[test]
    fn a_signal_after_an_unserved_one_ends_the_process() {
        const PATIENCE: Duration = Duration::from_secs(1);
        let Ok(part) = std::env::var(CHILD) else {
            for part in ["window hangs", "window gone", "log held"] {
                let status = in_a_child("a_signal_after_an_unserved_one_ends_the_process", part);
                assert_eq!(
                    status.signal(),
                    Some(Signal::INT.as_raw()),
                    "{part}: {status:?}"
                );
            }
            return;
        };
        let gone = part == "window gone";
        my_drive_log::init(my_drive_log::Options::default()).unwrap();
        let held = (part == "log held").then(|| std::io::stderr().lock());
        catch(PATIENCE, move || !gone).unwrap();
        let me = getpid();
        let started = Instant::now();
        kill_process(me, Signal::TERM).unwrap();
        kill_process(me, Signal::INT).unwrap();
        // Both are caught: this line is reached, and the process lives on past the patience.
        std::thread::sleep(PATIENCE + Duration::from_millis(500));
        assert!(started.elapsed() > PATIENCE);
        kill_process(me, Signal::INT).unwrap();
        std::thread::sleep(Duration::from_secs(20));
        drop(held);
        panic!("the process outlived its last signal");
    }

    /// A signal reaches `quit`; once it answers false, later ones do not.
    #[test]
    fn each_signal_asks_to_quit_until_the_window_is_gone() {
        if std::env::var_os(CHILD).is_none() {
            let status = in_a_child("each_signal_asks_to_quit_until_the_window_is_gone", "all");
            assert!(status.success());
            return;
        }
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        // Patience a slow machine does not outlast.
        catch(Duration::from_secs(600), move || {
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
        let me = getpid();
        for (signal, count) in [(Signal::TERM, 1), (Signal::INT, 2), (Signal::TERM, 3)] {
            kill_process(me, signal).unwrap();
            wait_for(count);
        }
        // The window is gone: a fourth signal is caught (the process lives on) and not counted.
        kill_process(me, Signal::INT).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }
}
