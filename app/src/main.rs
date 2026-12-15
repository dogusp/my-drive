//! `my-drive`: the window. Starts logging and Qt, guards the QML engine against network
//! requests, loads `App.qml` from the window's QML module and runs until the window is closed.
//! Closing the window never stops the daemon (DESIGN §2).

use std::{
    io::{self, Write as _},
    process::ExitCode,
};

use cxx_qt::casting::Upcast as _;
use cxx_qt_lib::{QGuiApplication, QQmlApplicationEngine, QQmlEngine, QString, QUrl};
use my_drive::{
    APP_ID, APP_QML, VERSION, cache, connection, disk_caches, network_guard, qt_messages,
};
use tracing::{error, info, warn};

/// The exit status when the window could not be shown.
const FAILURE: u8 = 1;

fn main() -> ExitCode {
    // First, while the process has one thread: Qt reads nothing back from its cache folder.
    disk_caches::disable();
    if let Err(problem) = my_drive_log::init(my_drive_log::Options::default()) {
        // Only possible if something set a logger before `main`; the window runs on without
        // its own, and says so where it still can.
        let _ = writeln!(io::stderr().lock(), "my-drive: {problem}");
    }
    // Qt's own messages go to the same log, escaped and capped like every other line.
    qt_messages::install();
    // How the daemon's owner is checked is read from the environment now, at start, and a
    // development build that skips the check says so in the log (ARCHITECTURE §4).
    let _ = connection::owner_check();
    // Before Qt writes there: the cache folder is the user's alone.
    if let Err(problem) = cache::prepare() {
        warn!(error = %my_drive_log::chain(&problem), "the cache folder is not private");
    }
    // Registers the QML module and the bridge's types, which live in the library.
    cxx_qt::init_crate!(my_drive);

    // The Wayland app id and the desktop file's name, so the desktop shows our icon and name.
    // Before the application: Qt registers it with the portal (host Registry) as it creates its
    // platform services, and the portal takes it only before the connection's first call.
    QGuiApplication::set_desktop_file_name(&QString::from(APP_ID));
    let mut app = QGuiApplication::new();
    let Some(mut app_ref) = app.as_mut() else {
        error!("cannot create the Qt application");
        return ExitCode::from(FAILURE);
    };
    app_ref
        .as_mut()
        .set_application_name(&QString::from("my-drive"));
    app_ref
        .as_mut()
        .set_application_version(&QString::from(VERSION));

    let mut engine = QQmlApplicationEngine::new();
    let Some(mut engine_ref) = engine.as_mut() else {
        error!("cannot create the QML engine");
        return ExitCode::from(FAILURE);
    };
    // Before anything loads: the engine makes its network managers through the guard.
    network_guard::install(engine_ref.as_mut().upcast_pin());
    engine_ref
        .as_mut()
        .on_object_creation_failed(|engine, url| {
            error!(url = %url.to_qstring(), "the window's QML could not be loaded");
            // Queued by Qt: the event loop ends with this status as soon as it starts.
            let engine: std::pin::Pin<&mut QQmlEngine> = engine.upcast_pin();
            engine.exit(i32::from(FAILURE));
        })
        .release();
    engine_ref.as_mut().load(&QUrl::from(APP_QML));

    info!(
        version = VERSION,
        app_id = %QGuiApplication::desktop_file_name(),
        "window started"
    );
    let status = app_ref.as_mut().exec();
    info!(status, "window closed");
    ExitCode::from(u8::try_from(status).unwrap_or(FAILURE))
}
