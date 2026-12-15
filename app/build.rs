//! Builds the window's QML module with cxx-qt: the Rust bridges, the QML files (compiled ahead
//! of time by `qmlcachegen`) and the bundled fonts and icons, all linked into the binary as Qt
//! resources. Qt is found through `qmake6`, or the `QMAKE` variable when several are installed.

use cxx_qt_build::{CxxQtBuilder, QmlFile, QmlModule};

/// The QML module's URI; the window loads `App` from it.
const URI: &str = "io.github.dogusp.MyDrive";

/// Every QML file of the module. A file whose name starts with a capital letter is a type of
/// the module, named after the file.
const QML: &[&str] = &[
    "qml/App.qml",
    "qml/Main.qml",
    "qml/Controls/Button.qml",
    "qml/Controls/Card.qml",
    "qml/Controls/FocusRing.qml",
    "qml/Controls/Icon.qml",
    "qml/Controls/Label.qml",
    "qml/Controls/Spinner.qml",
    "qml/Controls/StatusCircle.qml",
    "qml/Pages/ConnectingPage.qml",
    "qml/Pages/NoBusPage.qml",
    "qml/Pages/NotAnsweringPage.qml",
    "qml/Pages/NotOurServicePage.qml",
    "qml/Pages/RunningPage.qml",
    "qml/Pages/StatusPage.qml",
    "qml/Pages/StoppedPage.qml",
];

/// Singletons of the module.
const QML_SINGLETONS: &[&str] = &["qml/Theme.qml"];

/// Files bundled as resources under the module's prefix (`qrc:/qt/qml/io/github/dogusp/MyDrive/`).
const RESOURCES: &[&str] = &[
    "resources/fonts/Inter-Regular.ttf",
    "resources/fonts/Inter-SemiBold.ttf",
    "resources/fonts/Inter-Bold.ttf",
];

/// The Rust files that hold cxx-qt or cxx bridges.
const BRIDGES: &[&str] = &[
    "src/bridge/appearance.rs",
    "src/bridge/daemon_status.rs",
    "src/bridge/disk_caches.rs",
    "src/bridge/icon_set.rs",
    "src/bridge/network_guard.rs",
    "src/bridge/qt_messages.rs",
    "src/bridge/test_objects.rs",
];

/// Hand-written C++: the network guard (ARCHITECTURE §10), Qt's messages in the log
/// (ARCHITECTURE §12), Qt's disk caches turned off, and the unit tests' maker of `QObject`s.
const CPP: &[&str] = &[
    "cpp/disk_caches.cpp",
    "cpp/network_guard.cpp",
    "cpp/qt_messages.cpp",
    "cpp/test_objects.cpp",
];

fn main() {
    println!("cargo::rerun-if-changed=cpp/disk_caches.h");
    println!("cargo::rerun-if-changed=cpp/network_guard.h");
    println!("cargo::rerun-if-changed=cpp/qt_messages.h");
    println!("cargo::rerun-if-changed=cpp/test_objects.h");
    let module = QmlModule::new(URI)
        .version(1, 0)
        .qml_files(QML.iter().copied())
        .qml_files(
            QML_SINGLETONS
                .iter()
                .map(|file| QmlFile::from(*file).singleton(true)),
        );

    CxxQtBuilder::new_qml_module(module)
        .qt_module("Gui")
        .qt_module("Quick")
        .qt_module("Network")
        .cpp_files(CPP.iter().copied())
        .qrc_resources(RESOURCES.iter().copied())
        .files(BRIDGES.iter().copied())
        .build();
}
