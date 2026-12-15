//! Qt's disk caches, turned off (`app/cpp/disk_caches.*`): defence in depth, so the window
//! runs nothing it read back from its cache folder.

#[cxx::bridge(namespace = "my_drive")]
mod ffi {
    unsafe extern "C++" {
        include!("my-drive/cpp/disk_caches.h");

        /// See `disk_caches.h`.
        fn disable_qt_disk_caches();
    }
}

/// The environment variables [`disable`] sets to `1`.
pub const VARIABLES: [&str; 2] = ["QT_DISABLE_SHADER_DISK_CACHE", "QML_DISABLE_DISK_CACHE"];

/// Turns Qt's disk caches off for this process. Call it first in `main`, before any thread
/// starts and before the Qt application is created.
pub fn disable() {
    ffi::disable_qt_disk_caches();
}
