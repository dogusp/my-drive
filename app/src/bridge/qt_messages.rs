//! Qt's own messages in the window's log (`app/cpp/qt_messages.*`): Qt's warnings, QML's
//! `console` and its errors are logged through `tracing` with the target `qt`, Qt's text in the
//! field `text` (text from outside never goes in a line's own message), so
//! `my_drive_log` escapes them, cuts them to its line length and gives them the journal's
//! priority, as every other line of the window. `qt` is not one of this project's targets, so
//! the log's cap on other crates applies: nothing below `info` is written, whatever
//! `MY_DRIVE_LOG` asks.
//!
//! Messages from QML code quote what the views hold (a file name in a `TypeError`, a value in
//! `console.warn`), and names and texts from outside are logged only at debug
//! (ARCHITECTURE §11). So:
//!
//! - the categories `qml` and `js` (QML's `console`) are logged at debug whatever their level,
//!   and so never written;
//! - any other message that names the QML file it comes from (Qt 6.12 reports binding and type
//!   errors in the category `default`, at warning, with the file) keeps its level but says only
//!   where, `file` and `line`; its text goes to a second line at debug.
//!
//! Qt's own messages (no QML file) keep their level and their text.

use tracing::{debug, error, info, warn};

#[cxx::bridge(namespace = "my_drive")]
mod ffi {
    /// How serious a message is, as Qt says (`QtMsgType`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum QtLevel {
        /// `QtDebugMsg`: `qDebug`, QML's `console.log` and `console.debug`.
        Debug,
        /// `QtInfoMsg`: `qInfo`, QML's `console.info`.
        Info,
        /// `QtWarningMsg`: `qWarning`, QML's `console.warn` and its binding and load errors.
        Warning,
        /// `QtCriticalMsg`: `qCritical`, QML's `console.error`.
        Critical,
        /// `QtFatalMsg`: `qFatal`; Qt aborts the process after logging it.
        Fatal,
    }

    extern "Rust" {
        /// Logs one message from Qt. `category` is Qt's logging category (`default`, `qml`,
        /// `js`, `qt.qpa.wayland`…); `file` and `line` say where in QML code it comes from
        /// (empty and 0 for Qt's own messages); all are UTF-8 as Qt made them.
        fn forward_qt_message(
            level: QtLevel,
            category: &[u8],
            file: &[u8],
            line: i32,
            message: &[u8],
        );
    }

    unsafe extern "C++" {
        include!("my-drive/cpp/qt_messages.h");

        /// See `qt_messages.h`.
        fn install_qt_message_handler();
    }
}

pub use ffi::QtLevel;

/// Qt's logging categories whose messages quote what the views hold.
const QUOTES_CONTENT: [&str; 2] = ["qml", "js"];

/// Sends Qt's messages to the window's log from now on. Call it once, after logging is set up
/// and before the Qt application is created.
pub fn install() {
    ffi::install_qt_message_handler();
}

/// Whether `file` is the URL of QML code, as the engine names it in a message's context.
fn is_qml_file(file: &str) -> bool {
    file.starts_with("qrc:") || file.starts_with("file:")
}

/// Logs one message from Qt with the target `qt` (see the module's documentation). Public for
/// the tests, which feed it messages without Qt.
pub fn forward_qt_message(level: QtLevel, category: &[u8], file: &[u8], line: i32, message: &[u8]) {
    let category = String::from_utf8_lossy(category);
    let file = String::from_utf8_lossy(file);
    let message = String::from_utf8_lossy(message);
    if QUOTES_CONTENT.contains(&category.as_ref()) {
        debug!(target: "qt", %category, %file, line, text = %message, "Qt says");
        return;
    }
    if is_qml_file(&file) {
        match level {
            QtLevel::Debug => {}
            QtLevel::Info => info!(target: "qt", %category, %file, line, "QML reported a problem"),
            QtLevel::Critical | QtLevel::Fatal => {
                error!(target: "qt", %category, %file, line, "QML reported a problem");
            }
            _ => warn!(target: "qt", %category, %file, line, "QML reported a problem"),
        }
        debug!(target: "qt", %category, %file, line, text = %message, "Qt says");
        return;
    }
    match level {
        QtLevel::Debug => debug!(target: "qt", %category, text = %message, "Qt says"),
        QtLevel::Info => info!(target: "qt", %category, text = %message, "Qt says"),
        QtLevel::Critical | QtLevel::Fatal => {
            error!(target: "qt", %category, text = %message, "Qt says");
        }
        // `Warning`, and anything a later Qt adds.
        _ => warn!(target: "qt", %category, text = %message, "Qt says"),
    }
}
