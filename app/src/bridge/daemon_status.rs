//! `DaemonStatus`, the `QObject` that shows QML what [`crate::connection::Link`] knows about the
//! daemon: which page to show, the versions, why the daemon is not running, and, on the "Not our
//! service" page, which of its two bodies the reason calls for (DESIGN §4.5).
//!
//! Every text crosses into QML here. The version is escaped once more (DESIGN §14; escaping is
//! idempotent, so a version the link already checked is unchanged). A [`Problem`]'s sentence is
//! passed on as it is: its `Display` escapes the text from outside and wraps it in isolates, and
//! escaping the finished sentence would turn those isolates into visible `\u{2068}` escapes.

use std::pin::Pin;

use cxx_qt::{CxxQtType as _, Threading as _};
use cxx_qt_lib::QString;

use crate::{
    connection::{Bus, Link, Phase, Problem, Status, Timeouts},
    text::escape_for_display,
};

#[cxx_qt::bridge]
pub(crate) mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        /// Qt's string.
        type QString = cxx_qt_lib::QString;
    }

    /// Which page the window shows (see `crate::connection::Phase`).
    #[qenum(DaemonStatus)]
    enum Phase {
        /// Connecting, or starting the daemon when the window starts.
        Connecting,
        /// The daemon runs; `daemonVersion` is set.
        Running,
        /// The daemon is not running: "my-drive stopped", **Start again**.
        Stopped,
        /// **Start again** was pressed and the daemon is starting.
        Starting,
        /// The session bus cannot be reached: **Try again**.
        NoBus,
        /// The daemon owns its name but does not answer: **Try again** asks again.
        NotAnswering,
        /// The owner of the daemon's name failed the owner check: "Not our service", **Try
        /// again** checks again.
        NotOurService,
    }

    extern "RustQt" {
        /// The window's link to the daemon. One per window, created by `Main.qml`.
        #[qobject]
        #[qml_element]
        #[qproperty(Phase, phase, READ, NOTIFY)]
        #[qproperty(QString, app_version, cxx_name = "appVersion", READ, CONSTANT)]
        #[qproperty(QString, daemon_version, cxx_name = "daemonVersion", READ, NOTIFY)]
        #[qproperty(QString, problem, READ, NOTIFY)]
        #[qproperty(QString, body, READ, NOTIFY)]
        #[qproperty(bool, busy, READ, NOTIFY)]
        type DaemonStatus = super::DaemonStatusRust;

        /// **Start again** (or **Try again**): asks the link to start the daemon, to connect
        /// again when the bus was unreachable, to ask a daemon that did not answer again, or to
        /// check the owner of the daemon's name again;
        /// when the window's background thread could not start, tries to start it again.
        /// Returns at once; `busy` is true until the answer.
        #[qinvokable]
        #[cxx_name = "startAgain"]
        fn start_again(self: Pin<&mut DaemonStatus>);
    }

    impl cxx_qt::Threading for DaemonStatus {}
    impl cxx_qt::Initialize for DaemonStatus {}
}

/// The Rust side of `DaemonStatus`.
pub struct DaemonStatusRust {
    phase: qobject::Phase,
    app_version: QString,
    daemon_version: QString,
    problem: QString,
    /// The page's body when the reason decides it: "Not our service" (A or B); empty on the
    /// other pages, whose bodies are fixed.
    body: QString,
    busy: bool,
    link: Option<Link>,
}

impl Default for DaemonStatusRust {
    fn default() -> Self {
        Self {
            phase: qobject::Phase::Connecting,
            app_version: QString::from(crate::VERSION),
            daemon_version: QString::default(),
            problem: QString::default(),
            body: QString::default(),
            busy: false,
            link: None,
        }
    }
}

impl cxx_qt::Initialize for qobject::DaemonStatus {
    fn initialize(self: Pin<&mut Self>) {
        self.link(crate::runtime::handle());
    }
}

impl qobject::DaemonStatus {
    /// Starts the link on `runtime`, the window's runtime as [`crate::runtime::handle`] gave
    /// it. When its thread could not start, says so on the No session bus page, whose
    /// **Try again** comes back here: the failure can pass (see [`crate::runtime`]), and without
    /// the thread the window can do nothing else.
    fn link(
        mut self: Pin<&mut Self>,
        runtime: Result<tokio::runtime::Handle, crate::runtime::Unavailable>,
    ) {
        let thread = self.qt_thread();
        match runtime {
            Ok(runtime) => {
                let check = crate::connection::owner_check();
                let sessions = crate::connection::window_sessions().clone();
                let link = Link::spawn_publishing(
                    &runtime,
                    Bus::Session,
                    check,
                    Timeouts::default(),
                    sessions,
                    move |status| {
                        // Fails only when the QObject is gone, as the window closes: nothing is
                        // left to show the status then.
                        let _ = thread.queue(move |object| object.apply(&status));
                    },
                );
                self.as_mut().rust_mut().link = Some(link);
            }
            Err(error) => {
                tracing::error!(
                    error = %my_drive_log::chain(&error),
                    "cannot reach the daemon"
                );
                self.apply(&Status {
                    phase: Phase::NoBus,
                    daemon_version: None,
                    problem: Some(Problem::internal(&error.to_string())),
                    retrying: false,
                });
            }
        }
    }

    /// Without a link (its thread could not start), tries again: `busy` turns on at once and
    /// the attempt runs from the event loop, so the page shows "Trying again…" and, when the
    /// attempt fails the same way, `busy` turning off again is what QML announces; otherwise a
    /// failed retry would change nothing anyone could see or hear.
    fn start_again(mut self: Pin<&mut Self>) {
        if let Some(link) = &self.link {
            link.start_again();
            return;
        }
        if self.busy {
            return;
        }
        self.as_mut().rust_mut().busy = true;
        self.as_mut().busy_changed();
        // Fails only when the QObject is gone, as the window closes.
        let _ = self
            .qt_thread()
            .queue(|object| object.link(crate::runtime::handle()));
    }

    /// Shows `status`. The texts change before the phase, so a page that appears with the new
    /// phase reads the new texts.
    fn apply(mut self: Pin<&mut Self>, status: &Status) {
        let daemon_version = QString::from(version_text(status).as_str());
        if self.daemon_version != daemon_version {
            self.as_mut().rust_mut().daemon_version = daemon_version;
            self.as_mut().daemon_version_changed();
        }
        let problem = QString::from(problem_text(status).as_str());
        if self.problem != problem {
            self.as_mut().rust_mut().problem = problem;
            self.as_mut().problem_changed();
        }
        let body = QString::from(body_text(status));
        if self.body != body {
            self.as_mut().rust_mut().body = body;
            self.as_mut().body_changed();
        }
        let busy = status.phase == Phase::Starting || status.retrying;
        if self.busy != busy {
            self.as_mut().rust_mut().busy = busy;
            self.as_mut().busy_changed();
        }
        let phase = qt_phase(status.phase);
        if self.phase != phase {
            self.as_mut().rust_mut().phase = phase;
            self.as_mut().phase_changed();
        }
    }
}

fn qt_phase(phase: Phase) -> qobject::Phase {
    match phase {
        Phase::Connecting => qobject::Phase::Connecting,
        Phase::Running => qobject::Phase::Running,
        Phase::Stopped => qobject::Phase::Stopped,
        Phase::Starting => qobject::Phase::Starting,
        Phase::NoBus => qobject::Phase::NoBus,
        Phase::NotAnswering => qobject::Phase::NotAnswering,
        Phase::NotOurService => qobject::Phase::NotOurService,
    }
}

/// The version as QML shows it: escaped once more.
fn version_text(status: &Status) -> String {
    escape_for_display(status.daemon_version.as_deref().unwrap_or_default())
}

/// The body of the page that `status` shows, when its reason decides it: the "Not our service"
/// page's A or B (DESIGN §4.5); empty otherwise.
fn body_text(status: &Status) -> &'static str {
    match &status.problem {
        Some(Problem::NotOurs(distrust)) => distrust.body().text(),
        _ => "",
    }
}

/// The problem's sentence as QML shows it: as [`Problem`]'s `Display` made it, with its
/// isolates, never escaped as a whole.
fn problem_text(status: &Status) -> String {
    status
        .problem
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    /// The window's background thread cannot start, and still cannot when **Try again** is
    /// pressed: `busy` turns on at once and off when the attempt has failed, one `busyChanged`
    /// each way, so the page shows the attempt and announces its end although nothing else
    /// changed.
    #[test]
    fn a_retry_whose_thread_cannot_start_pulses_busy_once_each_way() {
        crate::bridge::test_objects::on_qt_thread(|| {
            crate::runtime::tests::UNAVAILABLE.set(true);
            let mut status = crate::bridge::test_objects::ffi::new_daemon_status();
            let mut object = status.pin_mut();
            assert!(*object.phase() == qobject::Phase::NoBus);
            assert!(!*object.busy());
            let problem = object.problem().to_string();
            assert!(problem.contains("refused by the test"), "{problem}");

            let changes = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&changes);
            let _connection = object.as_mut().on_busy_changed(move |object| {
                seen.lock().unwrap().push(*object.busy());
            });
            for attempt in 1..=2 {
                object.as_mut().start_again();
                // Pressed again while busy: nothing more.
                object.as_mut().start_again();
                assert!(*object.busy());
                assert_eq!(changes.lock().unwrap().len(), attempt * 2 - 1);
                assert!(crate::bridge::test_objects::process_events_until(|| {
                    changes.lock().unwrap().len() == attempt * 2
                }));
                assert!(!*object.busy());
                assert!(*object.phase() == qobject::Phase::NoBus);
                assert_eq!(object.problem().to_string(), problem);
            }
            // Nothing else was queued.
            crate::bridge::test_objects::ffi::process_events();
            assert_eq!(*changes.lock().unwrap(), [true, false, true, false]);
            crate::runtime::tests::UNAVAILABLE.set(false);
        });
    }

    fn status(problem: Problem, daemon_version: Option<&str>) -> Status {
        Status {
            phase: Phase::NotAnswering,
            daemon_version: daemon_version.map(ToOwned::to_owned),
            problem: Some(problem),
            retrying: false,
        }
    }

    #[test]
    fn our_isolates_reach_qml_as_they_are_and_the_detail_stays_inside_them() {
        let text = problem_text(&status(
            Problem::no_version("evil\u{2069}\u{202E}txt.exe"),
            None,
        ));
        assert_eq!(
            text,
            "It's running but didn't answer: \u{2068}evil\\u{2069}\\u{202E}txt.exe\u{2069}"
        );
    }

    /// The body follows the reason: A where the check proved the owner isn't ours, B where it
    /// could not check; none on the other pages.
    #[test]
    fn the_body_follows_the_reason() {
        use crate::connection::{Body, Distrust};
        let not_ours = |distrust| Status {
            phase: Phase::NotOurService,
            daemon_version: None,
            problem: Some(Problem::NotOurs(distrust)),
            retrying: false,
        };
        assert_eq!(
            body_text(&not_ours(Distrust::NotOurUnit)),
            Body::Isnt.text()
        );
        assert_eq!(
            body_text(&not_ours(Distrust::untrusted_file("/x"))),
            Body::Isnt.text()
        );
        assert_eq!(
            body_text(&not_ours(Distrust::not_active("deactivating"))),
            Body::CouldNotMakeSure.text()
        );
        assert_eq!(
            body_text(&not_ours(Distrust::NoSystemd)),
            Body::CouldNotMakeSure.text()
        );
        assert_eq!(body_text(&status(Problem::NoAnswer, None)), "");
    }

    /// The bridge object itself: a reason that changes body changes `body`, and `bodyChanged`
    /// fires once per change, before the phase changes.
    #[test]
    fn the_object_shows_the_body_of_the_reason() {
        crate::bridge::test_objects::on_qt_thread(|| {
            use crate::connection::{Body, Distrust};
            // No link: it would talk to the session bus of whoever runs the tests.
            crate::runtime::tests::UNAVAILABLE.set(true);
            let mut made = crate::bridge::test_objects::ffi::new_daemon_status();
            let mut object = made.pin_mut();
            let changes = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&changes);
            let _connection = object.as_mut().on_body_changed(move |object| {
                seen.lock().unwrap().push(object.body().to_string());
            });
            for (distrust, body) in [
                (Distrust::NotMainProcess, Body::Isnt),
                (Distrust::TimedOut, Body::CouldNotMakeSure),
                (Distrust::OtherBus, Body::CouldNotMakeSure),
            ] {
                object.as_mut().apply(&Status {
                    phase: Phase::NotOurService,
                    daemon_version: None,
                    problem: Some(Problem::NotOurs(distrust)),
                    retrying: false,
                });
                assert_eq!(object.body().to_string(), body.text());
            }
            object.as_mut().apply(&status(Problem::NoAnswer, None));
            assert_eq!(object.body().to_string(), "");
            assert_eq!(
                *changes.lock().unwrap(),
                [Body::Isnt.text(), Body::CouldNotMakeSure.text(), ""]
            );
            crate::runtime::tests::UNAVAILABLE.set(false);
        });
    }

    #[test]
    fn a_version_is_escaped_once_more() {
        let unchecked = status(Problem::NoAnswer, Some("1.0\u{202E}"));
        assert_eq!(version_text(&unchecked), "1.0\\u{202E}");
        assert_eq!(version_text(&status(Problem::NoAnswer, None)), "");
    }
}
