//! For the library's unit tests only (`app/cpp/test_objects.*`): makes the bridge's `QObject`s
//! from Rust, as QML would, and runs the events queued for the current thread.

#[cxx::bridge(namespace = "my_drive")]
pub(crate) mod ffi {
    unsafe extern "C++" {
        include!("my-drive/cpp/test_objects.h");

        /// The bridge's `DaemonStatus`.
        #[namespace = ""]
        type DaemonStatus = crate::bridge::daemon_status::qobject::DaemonStatus;

        /// A new `DaemonStatus`, with no parent.
        fn new_daemon_status() -> UniquePtr<DaemonStatus>;

        /// Delivers the events posted to the current thread.
        fn process_events();
    }
    // `DaemonStatus` comes from another bridge: owning one from Rust needs this.
    impl UniquePtr<DaemonStatus> {}
}
