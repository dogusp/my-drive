//! `TestSupport`, a QML singleton for the QML tests (module `io.github.dogusp.MyDrive.Testing`):
//! it changes the fake Settings portal's values, as a user changing a setting would, runs the
//! fake daemon with made-up accounts and tells it what to do, and gives
//! the address of the runner's counting TCP listener and of the files the window's URL guard
//! must refuse or allow.

#![allow(
    unsafe_code,
    unreachable_pub,
    clippy::unnecessary_box_returns,
    reason = "cxx-qt's generated FFI glue; no hand-written unsafe code"
)]

use cxx_qt_lib::QString;

#[cxx_qt::bridge]
pub mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        /// Qt's string.
        type QString = cxx_qt_lib::QString;
    }

    extern "RustQt" {
        /// What the QML tests need from outside QML.
        #[qobject]
        #[qml_element]
        #[qml_singleton]
        #[qproperty(QString, listener, cxx_name = "listenerUrl", READ, CONSTANT)]
        #[qproperty(QString, guard_folder, cxx_name = "guardFolderUrl", READ, CONSTANT)]
        #[qproperty(
            QString,
            next_to_program,
            cxx_name = "nextToProgramUrl",
            READ,
            CONSTANT
        )]
        #[qproperty(QString, users_file, cxx_name = "usersFileUrl", READ, CONSTANT)]
        type TestSupport = super::TestSupportRust;

        /// Changes a setting of the fake portal (`group` is its namespace) and sends
        /// `SettingChanged`. Returns at once.
        #[qinvokable]
        #[cxx_name = "changeSetting"]
        fn change_setting(self: &TestSupport, group: &QString, key: &QString, value: u32);

        /// Starts the fake daemon with no accounts, or stops it; what went wrong, if anything.
        #[qinvokable]
        #[cxx_name = "runDaemon"]
        fn run_daemon(self: &TestSupport, on: bool) -> QString;

        /// Tells the fake daemon a line (`FakeAccounts::command`); what is wrong with it, if
        /// anything.
        #[qinvokable]
        fn tell(self: &TestSupport, line: &QString) -> QString;

        /// The calls the fake daemon got so far, one a line, without `ReportView`.
        #[qinvokable]
        fn calls(self: &TestSupport) -> QString;
    }
}

/// The Rust side of `TestSupport`.
pub struct TestSupportRust {
    /// Address of the runner's counting TCP listener.
    listener: QString,
    /// `file:` URL of the runner's folder for the URL guard, ending with `/`.
    guard_folder: QString,
    /// `file:` URL of the component next to the runner's program.
    next_to_program: QString,
    /// `file:` URL of the user's component inside a folder of the import path that is root's.
    users_file: QString,
}

impl Default for TestSupportRust {
    fn default() -> Self {
        let variable = |name| std::env::var(name).unwrap_or_default();
        Self {
            listener: QString::from(variable(crate::LISTENER).as_str()),
            guard_folder: QString::from(
                format!("file://{}/", variable(crate::GUARD_FOLDER)).as_str(),
            ),
            next_to_program: QString::from(
                format!("file://{}", variable(crate::NEXT_TO_PROGRAM)).as_str(),
            ),
            users_file: QString::from(format!("file://{}", variable(crate::USERS_FILE)).as_str()),
        }
    }
}

impl qobject::TestSupport {
    #[allow(
        clippy::unused_self,
        reason = "an invokable is a method of the QObject; the fake portal is process-wide"
    )]
    fn change_setting(&self, group: &QString, key: &QString, value: u32) {
        crate::change_setting(group.to_string(), key.to_string(), value);
    }

    #[allow(
        clippy::unused_self,
        reason = "an invokable is a method of the QObject; the fake daemon is process-wide"
    )]
    fn run_daemon(&self, on: bool) -> QString {
        QString::from(crate::run_daemon(on).as_str())
    }

    #[allow(clippy::unused_self, reason = "as run_daemon")]
    fn tell(&self, line: &QString) -> QString {
        let line = line.to_string();
        let told = crate::with_daemon(Err("no fake daemon runs".to_owned()), |daemon| {
            daemon.command(&line)
        });
        QString::from(told.err().unwrap_or_default().as_str())
    }

    #[allow(clippy::unused_self, reason = "as run_daemon")]
    fn calls(&self) -> QString {
        let calls = crate::with_daemon(Vec::new(), crate::fake_accounts::FakeAccounts::calls);
        QString::from(calls.join("\n").as_str())
    }
}
