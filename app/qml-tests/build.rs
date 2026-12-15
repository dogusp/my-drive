//! Builds the bridge to Qt Quick Test's runner (`src/lib.rs`, `quick_test.h`, `setup.h`) and
//! the test-only QML module `io.github.dogusp.MyDrive.Testing` (`src/test_support.rs`).

use cxx_qt_build::{CxxQtBuilder, QmlModule};

fn main() {
    CxxQtBuilder::new_qml_module(QmlModule::new("io.github.dogusp.MyDrive.Testing").version(1, 0))
        .qt_module("Gui")
        .qt_module("Qml")
        .qt_module("Network")
        .qt_module("QuickTest")
        .file("src/lib.rs")
        .file("src/test_support.rs")
        .cpp_file("setup.h")
        .build();
    println!("cargo::rerun-if-changed=quick_test.h");
}
