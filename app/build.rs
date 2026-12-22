//! Builds the window's QML module with cxx-qt: the Rust bridges, the QML files (compiled ahead
//! of time by `qmlcachegen`) and the bundled fonts and icons, all linked into the binary as Qt
//! resources. Qt is found through `qmake6`, or the `QMAKE` variable when several are installed.
//!
//! The window-system code (`cpp/window_system.cpp`, DESIGN §4.1, §16) also needs:
//! - Qt Gui's QPA header `qpa/qplatformnativeinterface.h` (Fedora `qt6-qtbase-private-devel`,
//!   Debian `qt6-base-private-dev`), for the window's Wayland surface and the xcb plugin's
//!   startup-id functions. QPA is Qt's semi-private API: it may change in any minor release, and
//!   the code calls its virtual functions, whose layout is part of it. So the program is built
//!   against, and runs only with, the Qt minor version it was built with; the packages pin it
//!   (ARCHITECTURE §9). A Qt Gui built without Wayland or X11 support is refused at compile time;
//! - the xdg-activation-v1 Wayland protocol, generated here by `wayland-scanner` from the copy in
//!   `cpp/protocols/` (wayland-protocols 1.45, MIT), checked against its recorded SHA-256 before
//!   anything is generated from it, and libwayland-client;
//! - libxcb, for the startup-notification message of an already open window on X11.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use cxx_qt_build::{CxxQtBuilder, QmlFile, QmlModule};

/// The QML module's URI; the window loads `App` from it.
const URI: &str = "io.github.dogusp.MyDrive";

/// Every QML file of the module. A file whose name starts with a capital letter is a type of
/// the module, named after the file.
const QML: &[&str] = &[
    "qml/App.qml",
    "qml/Main.qml",
    "qml/Controls/ActionButton.qml",
    "qml/Controls/Avatar.qml",
    "qml/Controls/Button.qml",
    "qml/Controls/Card.qml",
    "qml/Controls/DetailsBox.qml",
    "qml/Controls/Dialog.qml",
    "qml/Controls/Expander.qml",
    "qml/Controls/FocusRing.qml",
    "qml/Controls/Icon.qml",
    "qml/Controls/IconButton.qml",
    "qml/Controls/Label.qml",
    "qml/Controls/LinkButton.qml",
    "qml/Controls/ProgressBar.qml",
    "qml/Controls/ScrollArea.qml",
    "qml/Controls/ScrollBar.qml",
    "qml/Controls/Shadow.qml",
    "qml/Controls/SidebarAction.qml",
    "qml/Controls/SidebarRow.qml",
    "qml/Controls/Spinner.qml",
    "qml/Controls/StatusCircle.qml",
    "qml/Controls/TabBar.qml",
    "qml/Controls/TextField.qml",
    "qml/Controls/Toast.qml",
    "qml/Controls/ToolTip.qml",
    "qml/Pages/AboutTab.qml",
    "qml/Pages/AccountCard.qml",
    "qml/Pages/AccountCards.qml",
    "qml/Pages/AccountDialog.qml",
    "qml/Pages/AccountPage.qml",
    "qml/Pages/AccountsUnavailablePage.qml",
    "qml/Pages/ConnectingPage.qml",
    "qml/Pages/DetailsSection.qml",
    "qml/Pages/EntraSettings.qml",
    "qml/Pages/NoBusPage.qml",
    "qml/Pages/NotAnsweringPage.qml",
    "qml/Pages/NotOurServicePage.qml",
    "qml/Pages/SettingsPage.qml",
    "qml/Pages/ShortcutList.qml",
    "qml/Pages/Sidebar.qml",
    "qml/Pages/SignInContent.qml",
    "qml/Pages/SignInPage.qml",
    "qml/Pages/StatusPage.qml",
    "qml/Pages/StoppedPage.qml",
    "qml/Pages/StorageContent.qml",
    "qml/Pages/WelcomePage.qml",
    "qml/Pages/Workspace.qml",
];

/// Singletons of the module.
const QML_SINGLETONS: &[&str] = &["qml/Theme.qml"];

/// Files bundled as resources under the module's prefix (`qrc:/qt/qml/io/github/dogusp/MyDrive/`).
const RESOURCES: &[&str] = &[
    "resources/fonts/Inter-Regular.ttf",
    "resources/fonts/Inter-SemiBold.ttf",
    "resources/fonts/Inter-Bold.ttf",
    "resources/images/app-icon.png",
];

/// The Rust files that hold cxx-qt or cxx bridges.
const BRIDGES: &[&str] = &[
    "src/bridge/accounts.rs",
    "src/bridge/appearance.rs",
    "src/bridge/daemon_status.rs",
    "src/bridge/desktop.rs",
    "src/bridge/disk_caches.rs",
    "src/bridge/icon_set.rs",
    "src/bridge/network_guard.rs",
    "src/bridge/qt_messages.rs",
    "src/bridge/test_objects.rs",
    "src/bridge/window_memory.rs",
    "src/bridge/window_system.rs",
];

/// Hand-written C++: the network guard (ARCHITECTURE §10), Qt's messages in the log
/// (ARCHITECTURE §12), Qt's disk caches turned off, the clipboard and the clock, the window
/// system's part of single instance and of the remembered size (DESIGN §4.1), and the unit tests'
/// maker of `QObject`s.
const CPP: &[&str] = &[
    "cpp/desktop.cpp",
    "cpp/disk_caches.cpp",
    "cpp/network_guard.cpp",
    "cpp/qt_messages.cpp",
    "cpp/test_objects.cpp",
    "cpp/window_system.cpp",
];

/// The Wayland protocols the window binds itself, in `cpp/protocols/`, each with the SHA-256 of
/// its file as recorded in `cpp/protocols/README.md`.
const PROTOCOLS: &[(&str, &str)] = &[(
    "xdg-activation-v1",
    "d8418be2d5738d50aff788bef1c7574f33f26659aa045447ff2ef9b78c58fe01",
)];

/// The SHA-256 of `bytes` in lower-case hex.
fn sha256(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    use std::fmt::Write as _;
    sha2::Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// The `qmake` that cxx-qt uses: `QMAKE`, else `qmake6`, else `qmake`.
fn qmake() -> String {
    println!("cargo::rerun-if-env-changed=QMAKE");
    std::env::var("QMAKE").unwrap_or_else(|_| {
        let works = |name: &str| {
            Command::new(name)
                .arg("-query")
                .arg("QT_VERSION")
                .output()
                .is_ok_and(|output| output.status.success())
        };
        if works("qmake6") { "qmake6" } else { "qmake" }.to_owned()
    })
}

/// A value `qmake -query` gives.
fn qt_query(qmake: &str, name: &str) -> String {
    let output = Command::new(qmake)
        .args(["-query", name])
        .output()
        .unwrap_or_else(|error| panic!("cannot run {qmake}: {error}"));
    assert!(output.status.success(), "{qmake} -query {name} failed");
    String::from_utf8(output.stdout)
        .unwrap_or_else(|_| panic!("{qmake} -query {name} is not UTF-8"))
        .trim()
        .to_owned()
}

/// The folder of Qt Gui's QPA headers (`<headers>/QtGui/<version>/QtGui`, holding `qpa/`).
fn qpa_headers() -> PathBuf {
    let qmake = qmake();
    let folder = Path::new(&qt_query(&qmake, "QT_INSTALL_HEADERS"))
        .join("QtGui")
        .join(qt_query(&qmake, "QT_VERSION"))
        .join("QtGui");
    assert!(
        folder.join("qpa/qplatformnativeinterface.h").is_file(),
        "Qt Gui's QPA headers are missing ({}): install Qt's private development package \
         (Fedora qt6-qtbase-private-devel, Debian qt6-base-private-dev)",
        folder.display()
    );
    folder
}

/// Generates each Wayland protocol's client header and code into `out` with `wayland-scanner`
/// and compiles the code.
fn wayland_protocols(out: &Path) {
    let mut code = cc::Build::new();
    for (protocol, recorded) in PROTOCOLS {
        let xml = format!("cpp/protocols/{protocol}.xml");
        println!("cargo::rerun-if-changed={xml}");
        let text = std::fs::read(&xml).unwrap_or_else(|error| panic!("cannot read {xml}: {error}"));
        let actual = sha256(&text);
        assert!(
            actual == *recorded,
            "{xml} is not the file recorded in cpp/protocols/README.md: SHA-256 {actual}, \
             recorded {recorded}"
        );
        // For the test that the README records the same hash.
        let variable = protocol.to_uppercase().replace('-', "_");
        println!("cargo::rustc-env=MY_DRIVE_PROTOCOL_SHA256_{variable}={recorded}");
        for (kind, file) in [
            ("client-header", format!("{protocol}-client-protocol.h")),
            ("private-code", format!("{protocol}-protocol.c")),
        ] {
            let status = Command::new("wayland-scanner")
                .arg(kind)
                .arg(&xml)
                .arg(out.join(&file))
                .status()
                .unwrap_or_else(|error| {
                    panic!(
                        "cannot run wayland-scanner ({error}): install it (Fedora wayland-devel, \
                         Debian libwayland-bin)"
                    )
                });
            assert!(status.success(), "wayland-scanner {kind} {xml} failed");
        }
        code.file(out.join(format!("{protocol}-protocol.c")));
    }
    code.warnings(true).compile("my-drive-wayland-protocols");
    println!("cargo::rustc-link-lib=wayland-client");
}

fn main() {
    println!("cargo::rerun-if-changed=cpp/desktop.h");
    println!("cargo::rerun-if-changed=cpp/disk_caches.h");
    println!("cargo::rerun-if-changed=cpp/network_guard.h");
    println!("cargo::rerun-if-changed=cpp/qt_messages.h");
    println!("cargo::rerun-if-changed=cpp/test_objects.h");
    println!("cargo::rerun-if-changed=cpp/window_system.h");
    let out = PathBuf::from(
        std::env::var_os("OUT_DIR")
            .unwrap_or_else(|| panic!("cargo sets OUT_DIR for build scripts")),
    );
    wayland_protocols(&out);
    println!("cargo::rustc-link-lib=xcb");
    let qpa = qpa_headers();
    let module = QmlModule::new(URI)
        .version(1, 0)
        .qml_files(QML.iter().copied())
        .qml_files(
            QML_SINGLETONS
                .iter()
                .map(|file| QmlFile::from(*file).singleton(true)),
        );

    let builder = CxxQtBuilder::new_qml_module(module)
        .qt_module("Gui")
        .qt_module("Quick")
        .qt_module("Network")
        .cpp_files(CPP.iter().copied())
        .qrc_resources(RESOURCES.iter().copied())
        .files(BRIDGES.iter().copied());
    #[allow(
        unsafe_code,
        reason = "`cc_builder` is `unsafe` only because the closure reaches cxx-qt's own compiler \
                  settings; it adds two include folders and nothing else"
    )]
    // SAFETY: the closure only adds include folders, which cxx-qt's build does not depend on.
    let builder = unsafe {
        builder.cc_builder(|cc| {
            cc.include(&qpa).include(&out);
        })
    };
    builder.build();
}
