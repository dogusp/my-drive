//! The window's network guard (ARCHITECTURE §10), written in C++ (`app/cpp/network_guard.*`)
//! because it subclasses Qt's network classes: once installed, every request the QML engine
//! would send fails with "content access denied" before any connection is made.

use std::pin::Pin;

use cxx_qt_lib::QQmlEngine;

#[cxx::bridge(namespace = "my_drive")]
mod ffi {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qqmlengine.h");
        include!("my-drive/cpp/network_guard.h");

        /// Qt's QML engine.
        #[namespace = ""]
        type QQmlEngine = cxx_qt_lib::QQmlEngine;

        /// Installs the guard on `engine`, before it loads anything.
        fn install_network_guard(engine: Pin<&mut QQmlEngine>);
    }
}

/// Makes every network request of `engine` fail. Call it before the engine loads anything.
pub fn install(engine: Pin<&mut QQmlEngine>) {
    ffi::install_network_guard(engine);
}
