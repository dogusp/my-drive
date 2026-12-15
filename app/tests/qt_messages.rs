//! Qt's own messages reach the window's log as its other lines do: a warning of Qt's quoting a
//! line break and a bidirectional override is one escaped line with the journal's priority;
//! QML's `console`, which quotes what the views hold, is never written, nor are Qt's debug
//! messages, whatever `MY_DRIVE_LOG` asks; an error in QML code (a `TypeError` quoting a value)
//! is written as its file and line only, its text reaching debug and nothing above.
//!
//! Logging is set up once per process, and Qt's application once per process too, so the test
//! runs a child process (this program again) and reads its standard error.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

use std::process::Command;

use cxx_qt_lib::{QByteArray, QGuiApplication, QQmlApplicationEngine, QUrl};

/// Set in the child process: `log` logs as the window does, `every-level` records every event
/// of every level (no cap) to see what goes to debug.
const CHILD: &str = "MY_DRIVE_TEST_QT_MESSAGES_CHILD";

/// The value a `TypeError` quotes: a name from outside, as a view would hold.
const QUOTED: &str = "Secret Report.docx";

/// The component's URL, as the engine names it in a message's context.
const COMPONENT: &str = "qrc:/qt_messages_test.qml";

/// A component that logs at every level of QML's console as soon as it is created, then makes
/// a `TypeError` that quotes [`QUOTED`] (line 12). The warning, and the string Qt's own
/// `QString::arg` warns about, hold a line break, a forged journal priority, a right-to-left
/// override and a terminal escape.
const QML: &str = r#"
import QtQml

QtObject {
    Component.onCompleted: {
        console.log("debug-from-qml")
        console.info("info-from-qml")
        console.warn("warning-from-qml\n<3>FORGED \u202Etxt.exe \u001b[2J")
        console.error("error-from-qml")
        "evil\n<3>FORGED \u202Etxt.exe \u001b[2J".arg("x")
        const name = "Secret Report.docx"
        name.open()
    }
}
"#;

/// Runs the child in `mode` and returns its standard error.
fn run_child(test: &str, mode: &str) -> String {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(CHILD, mode)
        .env("QT_QPA_PLATFORM", "offscreen")
        // Debug for every target: Qt's must still be capped at info.
        .env("MY_DRIVE_LOG", "debug")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn qt_messages_are_logged_as_escaped_capped_lines() {
    if std::env::var_os(CHILD).is_some() {
        child();
        return;
    }
    let log = run_child("qt_messages_are_logged_as_escaped_capped_lines", "log");
    let lines: Vec<&str> = log.lines().collect();

    // The TypeError: where, at warning, never what it quotes.
    assert!(!log.contains(QUOTED), "{lines:#?}");
    let errors: Vec<&&str> = lines
        .iter()
        .filter(|line| line.contains("QML reported a problem") && line.contains(COMPONENT))
        .collect();
    assert_eq!(errors.len(), 1, "{lines:#?}");
    assert!(errors[0].starts_with("<4> WARN qt: "), "{}", errors[0]);
    assert!(
        errors[0].contains(&format!(r#"file="{COMPONENT}" line="12""#)),
        "{}",
        errors[0]
    );

    // QML's console quotes what the views hold: never written, not even its errors.
    for quoted in [
        "debug-from-qml",
        "info-from-qml",
        "warning-from-qml",
        "error-from-qml",
    ] {
        assert!(!log.contains(quoted), "{quoted} was logged: {lines:#?}");
    }

    // The import error names a hostile folder, from QML code: file and line only.
    let broken = lines
        .iter()
        .find(|line| line.contains("qrc:/qt_messages_broken.qml"))
        .unwrap();
    assert!(
        broken.starts_with("<4> WARN qt: QML reported a problem"),
        "{broken}"
    );
    assert!(!broken.contains("evil"), "{broken}");

    // Qt's own warning from its C++ (`QString::arg`, no QML file), quoting a hostile string:
    // one escaped line, the journal's warning priority, the line break and the controls
    // escaped.
    let warnings: Vec<&&str> = lines
        .iter()
        .filter(|line| line.contains("FORGED"))
        .collect();
    assert_eq!(warnings.len(), 1, "{lines:#?}");
    let warning = warnings[0];
    assert!(warning.starts_with("<4> WARN qt: Qt says "), "{warning}");
    assert!(warning.contains(r#"category="default""#), "{warning}");
    assert!(warning.contains(r"evil\n<3>FORGED"), "{warning}");
    assert!(
        !warning.contains('\u{202E}') && !warning.contains('\u{1b}'),
        "{warning}"
    );

    for line in &lines {
        assert!(line.len() < my_drive_log::LINE_CAP, "{}", line.len());
        assert!(!line.starts_with("<3>FORGED"), "{line}");
    }
}

/// The same messages with every level recorded: the `TypeError`'s text is at debug, and only
/// there.
#[test]
fn a_quoted_value_reaches_debug_only() {
    if std::env::var_os(CHILD).is_some() {
        child();
        return;
    }
    let log = run_child("a_quoted_value_reaches_debug_only", "every-level");
    let lines: Vec<&str> = log.lines().collect();
    let quoting: Vec<&&str> = lines.iter().filter(|line| line.contains(QUOTED)).collect();
    assert_eq!(quoting.len(), 1, "{lines:#?}");
    assert!(quoting[0].contains("DEBUG qt:"), "{}", quoting[0]);
    assert!(quoting[0].contains("TypeError"), "{}", quoting[0]);
    // QML's console, at debug too, whatever level it was written at.
    for quoted in ["info-from-qml", "warning-from-qml", "error-from-qml"] {
        let line = lines.iter().find(|line| line.contains(quoted)).unwrap();
        assert!(line.contains("DEBUG qt:"), "{line}");
    }
}

/// Logs as the window does (or, `every-level`, records every event), creates `QML`, then a
/// component whose import names a hostile folder that does not exist.
fn child() {
    if std::env::var(CHILD).as_deref() == Ok("every-level") {
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(std::io::stderr)
            .with_ansi(false)
            .init();
    } else {
        my_drive_log::init(my_drive_log::Options {
            directives: None,
            format: Some(my_drive_log::Format::Journal),
        })
        .unwrap();
    }
    my_drive::qt_messages::install();
    let mut app = QGuiApplication::new();
    assert!(app.as_mut().is_some());
    let mut engine = QQmlApplicationEngine::new();
    let mut engine = engine.as_mut().unwrap();
    engine
        .as_mut()
        .load_data(&QByteArray::from(QML.as_bytes()), &QUrl::from(COMPONENT));
    let broken =
        "import \"evil\\n<3>FORGED \u{202E}txt.exe\u{1b}[2J\"\nimport QtQml\nQtObject {}\n";
    engine.load_data(
        &QByteArray::from(broken.as_bytes()),
        &QUrl::from("qrc:/qt_messages_broken.qml"),
    );
}
