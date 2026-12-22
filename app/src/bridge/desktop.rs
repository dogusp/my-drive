//! What the account screens need of the desktop through Qt (`app/cpp/desktop.*`): the clipboard,
//! and the clock the texts about times are written with.

use crate::accounts::format::{Clock, LocalTime};

#[cxx::bridge(namespace = "my_drive")]
mod ffi {
    /// A moment on the local wall clock.
    struct LocalParts {
        year: i32,
        month: i32,
        day: i32,
        hour: i32,
        minute: i32,
    }

    unsafe extern "C++" {
        include!("my-drive/cpp/desktop.h");

        /// See `desktop.h`.
        fn copy_text(text: &str, secret: bool);
        /// See `desktop.h`.
        fn local_parts(seconds: i64) -> LocalParts;
        /// See `desktop.h`.
        fn twelve_hour_clock() -> bool;
    }
}

/// Puts `text` on the clipboard; `secret` asks clipboard managers not to keep it. On the Qt
/// thread only.
pub(super) fn copy(text: &str, secret: bool) {
    ffi::copy_text(text, secret);
}

/// The system's clock, time zone and 12 or 24 hour format.
#[derive(Debug, Clone, Copy)]
pub(super) struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|since| i64::try_from(since.as_secs()).ok())
            .unwrap_or_default()
    }

    fn local(&self, seconds: i64) -> LocalTime {
        let parts = ffi::local_parts(seconds);
        LocalTime {
            year: parts.year,
            month: parts.month,
            day: parts.day,
            hour: parts.hour,
            minute: parts.minute,
        }
    }

    fn twelve_hour(&self) -> bool {
        ffi::twelve_hour_clock()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Qt's local time is the C library's: the same zone, summer time included.
    #[test]
    fn local_times_are_the_system_s() {
        for seconds in [0, 1_797_935_070, 1_782_000_000] {
            let output = std::process::Command::new("date")
                .args([&format!("-d@{seconds}"), "+%Y %-m %-d %-H %-M"])
                .output()
                .unwrap();
            let expected: Vec<i32> = String::from_utf8(output.stdout)
                .unwrap()
                .split_whitespace()
                .map(|part| part.parse().unwrap())
                .collect();
            let local = SystemClock.local(seconds);
            assert_eq!(
                expected,
                [local.year, local.month, local.day, local.hour, local.minute]
            );
        }
        assert!(SystemClock.now() > 1_797_000_000);
    }
}
