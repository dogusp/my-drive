//! What the desktop's launcher handed this start of the window so that the window may take the
//! focus: an xdg-activation token on Wayland (`XDG_ACTIVATION_TOKEN`) and a startup-notification
//! id on X11 (`DESKTOP_STARTUP_ID`) (DESIGN §4.1).
//!
//! Both arrive in the environment. [`take`] reads them and removes them from it while the
//! process still has one thread, before anything else runs: Qt would otherwise read them later and
//! remove them itself (its Wayland plugin when the window first shows, by then with the window's
//! D-Bus threads running), and changing the environment while another thread may read it is
//! undefined behaviour. Removed, they are not passed on to programs the window starts either,
//! where they would mean nothing. The window then hands them to Qt and the compositor without the
//! environment (`bridge::window_system`, DESIGN §4.1).
//!
//! A value is used only when it is 1 to [`LIMIT`] bytes of printable ASCII (`0x20`–`0x7E`); any
//! other is dropped, never passed on, and the log says which variable (or `platform_data` key)
//! and how long it was, not what it held ([`Dropped`]). What this start dropped from its own
//! environment is logged here; what other starts sent is logged by the window that received it,
//! which spaces those lines out (`single_instance`).

use std::{collections::HashMap, ffi::OsStr, os::unix::ffi::OsStrExt as _};

use tracing::{debug, warn};
use zbus::{OwnedVariant, Variant};

/// The environment variable that carries the Wayland activation token.
pub const ACTIVATION_TOKEN_VARIABLE: &str = "XDG_ACTIVATION_TOKEN";

/// The environment variable that carries the X11 startup-notification id.
pub const STARTUP_ID_VARIABLE: &str = "DESKTOP_STARTUP_ID";

/// The `platform_data` key of `org.freedesktop.Application` for the activation token.
pub const ACTIVATION_TOKEN_KEY: &str = "activation-token";

/// The `platform_data` key of `org.freedesktop.Application` for the startup id.
pub const STARTUP_ID_KEY: &str = "desktop-startup-id";

/// The most bytes a token or id may have. Real ones are far shorter (GNOME's and `KWin`'s tokens
/// are under 100 bytes); the bound keeps a hostile caller from handing the compositor or the log
/// anything large.
pub const LIMIT: usize = 512;

/// A start's activation token and startup id, each present only when it is usable.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchIds {
    /// The Wayland xdg-activation token.
    pub activation_token: Option<String>,
    /// The X11 startup-notification id.
    pub startup_id: Option<String>,
}

/// A launch id that was not usable: where it came from and its length, never what it held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dropped {
    /// The environment variable or the `platform_data` key.
    pub name: &'static str,
    /// Its length in bytes; 0 for a `platform_data` value that is not a string.
    pub bytes: usize,
}

impl Dropped {
    const TEXT: &str = "dropped a launch id that is not 1 to 512 bytes of printable ASCII";

    /// Logs it as a warning.
    pub fn warn(&self) {
        warn!(name = self.name, bytes = self.bytes, "{}", Self::TEXT);
    }

    /// Logs it at debug, when a warning about another start was written a moment ago.
    pub fn debug(&self) {
        debug!(name = self.name, bytes = self.bytes, "{}", Self::TEXT);
    }
}

impl LaunchIds {
    /// The usable values among `activation_token` and `startup_id`, as raw bytes from this
    /// process's environment; unusable ones are dropped and logged by the variable's name and
    /// their length.
    #[must_use]
    pub fn from_environment(activation_token: Option<&[u8]>, startup_id: Option<&[u8]>) -> Self {
        let (ids, dropped) = Self::checked(
            (ACTIVATION_TOKEN_VARIABLE, activation_token),
            (STARTUP_ID_VARIABLE, startup_id),
        );
        dropped.iter().for_each(Dropped::warn);
        ids
    }

    /// The usable values, and what was dropped.
    fn checked(
        token: (&'static str, Option<&[u8]>),
        startup_id: (&'static str, Option<&[u8]>),
    ) -> (Self, Vec<Dropped>) {
        let mut dropped = Vec::new();
        let mut check = |(name, value): (&'static str, Option<&[u8]>)| {
            let value = value?;
            let text = usable(value);
            if text.is_none() {
                dropped.push(Dropped {
                    name,
                    bytes: value.len(),
                });
            }
            text
        };
        let ids = Self {
            activation_token: check(token),
            startup_id: check(startup_id),
        };
        (ids, dropped)
    }

    /// The values `org.freedesktop.Application.Activate` received in `platform_data`, and those
    /// it dropped, for the caller to log: any program may send any number of them. A key whose
    /// value is not a string is dropped like an unusable value; other keys are ignored.
    #[must_use]
    pub fn from_platform_data(
        platform_data: &HashMap<String, OwnedVariant>,
    ) -> (Self, Vec<Dropped>) {
        let text = |key: &str| {
            platform_data.get(key).map(|value| {
                // Not a string: unusable, and dropped as such (an empty value never passes).
                <&str>::try_from(value).map_or_else(|_| Vec::new(), |text| text.as_bytes().to_vec())
            })
        };
        Self::checked(
            (ACTIVATION_TOKEN_KEY, text(ACTIVATION_TOKEN_KEY).as_deref()),
            (STARTUP_ID_KEY, text(STARTUP_ID_KEY).as_deref()),
        )
    }

    /// The `platform_data` for `org.freedesktop.Application.Activate`: each value under its
    /// key, only when present.
    #[must_use]
    pub fn platform_data(&self) -> HashMap<&'static str, Variant<'_>> {
        let mut data = HashMap::new();
        if let Some(token) = &self.activation_token {
            data.insert(ACTIVATION_TOKEN_KEY, Variant::from(token.as_str()));
        }
        if let Some(id) = &self.startup_id {
            data.insert(STARTUP_ID_KEY, Variant::from(id.as_str()));
        }
        data
    }

    /// The X11 user time the startup id carries: the number after its last `_TIME`, as the
    /// startup-notification specification puts it there (`…_TIME12345`). `None` when there is
    /// none, it is not a decimal number that fits 32 bits, or it is 0 (X11's "current time",
    /// which says nothing).
    #[must_use]
    pub fn startup_time(&self) -> Option<u32> {
        let id = self.startup_id.as_deref()?;
        let (_, digits) = id.rsplit_once("_TIME")?;
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        digits.parse::<u32>().ok().filter(|time| *time != 0)
    }

    /// The startup-notification message that ends the launcher's sequence for the startup id
    /// ("remove", with the id quoted and `"` and `\` escaped as the specification asks), or
    /// `None` without an id.
    #[must_use]
    pub fn startup_remove_message(&self) -> Option<String> {
        let id = self.startup_id.as_deref()?;
        let mut message = String::with_capacity(id.len() + 16);
        message.push_str("remove: ID=\"");
        for character in id.chars() {
            if matches!(character, '"' | '\\') {
                message.push('\\');
            }
            message.push(character);
        }
        message.push('"');
        Some(message)
    }
}

/// `value` as text when it is 1 to [`LIMIT`] bytes of printable ASCII.
fn usable(value: &[u8]) -> Option<String> {
    let printable = value.iter().all(|byte| (0x20..=0x7E).contains(byte));
    if value.is_empty() || value.len() > LIMIT || !printable {
        return None;
    }
    // Printable ASCII is UTF-8.
    String::from_utf8(value.to_vec()).ok()
}

/// The number of threads of this process, from `/proc/self/task`; `None` when it cannot be read.
#[must_use]
pub fn thread_count() -> Option<usize> {
    std::fs::read_dir("/proc/self/task")
        .ok()
        .map(|entries| entries.flatten().count())
}

/// Reads the activation token and the startup id from the environment and removes both from it
/// (see the module's documentation).
///
/// It removes them only after checking that the process has exactly one thread
/// (`/proc/self/task`); otherwise, or when that cannot be read, the environment is left as it is
/// and the log says so: the ids are still returned, and Qt may then read them itself.
///
/// # Safety
///
/// Call it first in `main`, before anything that may start a thread. The thread check makes a
/// mistake visible instead of undefined, but a thread started by other code between the check and
/// the removal would still race: only the caller can rule that out.
#[allow(
    unsafe_code,
    reason = "removing an environment variable is only sound while the process has one thread"
)]
#[must_use]
pub unsafe fn take() -> LaunchIds {
    let read = |name: &str| std::env::var_os(name);
    let token = read(ACTIVATION_TOKEN_VARIABLE);
    let startup_id = read(STARTUP_ID_VARIABLE);
    let ids = LaunchIds::from_environment(
        token.as_deref().map(OsStr::as_bytes),
        startup_id.as_deref().map(OsStr::as_bytes),
    );
    if token.is_none() && startup_id.is_none() {
        return ids;
    }
    forget_if_alone(thread_count(), || {
        // SAFETY: `forget_if_alone` calls this only with one thread, checked just now; the
        // caller guarantees nothing starts one before `take` returns.
        unsafe { crate::bridge::window_system::forget_launch_environment() }
    });
    ids
}

/// Calls `forget` when `threads` is exactly one; otherwise logs that the environment is kept.
/// Whether it called it.
fn forget_if_alone(threads: Option<usize>, forget: impl FnOnce()) -> bool {
    if threads == Some(1) {
        forget();
        return true;
    }
    warn!(
        threads,
        "the launch ids stay in the environment: the process does not have exactly one thread"
    );
    false
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn usable_values_are_kept_and_others_dropped() {
        let ids = LaunchIds::from_environment(
            Some(b"gnome-shell/my-drive/1234-5-host_TIME77"),
            Some(b"x"),
        );
        assert_eq!(
            ids.activation_token.as_deref(),
            Some("gnome-shell/my-drive/1234-5-host_TIME77")
        );
        assert_eq!(ids.startup_id.as_deref(), Some("x"));

        let longest = vec![b'a'; LIMIT];
        let too_long = vec![b'a'; LIMIT + 1];
        assert_eq!(
            LaunchIds::from_environment(Some(&longest), None)
                .activation_token
                .map(|token| token.len()),
            Some(LIMIT)
        );
        for unusable in [
            &too_long[..],
            b"",
            b"tab\there",
            b"new\nline",
            b"nul\0",
            b"del\x7f",
            "caf\u{e9}".as_bytes(),
            b"\xff\xfe",
        ] {
            let ids = LaunchIds::from_environment(Some(unusable), Some(unusable));
            assert_eq!(ids, LaunchIds::default(), "{unusable:?}");
        }
        // A space and every other printable character are kept.
        let all: Vec<u8> = (0x20..=0x7E).collect();
        assert_eq!(
            LaunchIds::from_environment(None, Some(&all))
                .startup_id
                .map(String::into_bytes),
            Some(all)
        );
    }

    /// From a second thread (and in any test, which libtest runs on threads of its own), the
    /// environment is never changed.
    #[test]
    fn a_process_with_another_thread_keeps_its_environment() {
        let threads = std::thread::spawn(thread_count).join().unwrap();
        assert!(threads.is_some_and(|count| count >= 2), "{threads:?}");
        let refused = std::thread::spawn(|| {
            forget_if_alone(thread_count(), || panic!("the environment must not change"))
        })
        .join()
        .unwrap();
        assert!(!refused);
        assert!(!forget_if_alone(None, || panic!("unknown means no")));
        assert!(!forget_if_alone(Some(0), || panic!(
            "no threads is nonsense"
        )));
        let mut called = false;
        assert!(forget_if_alone(Some(1), || called = true));
        assert!(called);
    }

    #[test]
    fn environment_values_are_logged_by_their_variable() {
        let ids = LaunchIds::from_environment(Some(b"ok"), Some(b"bad\n"));
        assert_eq!(ids.activation_token.as_deref(), Some("ok"));
        assert_eq!(ids.startup_id, None);
    }

    #[test]
    fn platform_data_carries_only_what_is_present() {
        assert!(LaunchIds::default().platform_data().is_empty());
        let ids = LaunchIds {
            activation_token: Some("token".to_owned()),
            startup_id: None,
        };
        let data = ids.platform_data();
        assert_eq!(data.len(), 1);
        assert_eq!(data[ACTIVATION_TOKEN_KEY], Variant::from("token"));
    }

    fn owned(value: &Variant<'_>) -> OwnedVariant {
        value.try_to_owned().unwrap()
    }

    #[test]
    fn platform_data_received_is_checked_like_the_environment() {
        let mut data = HashMap::new();
        data.insert(
            ACTIVATION_TOKEN_KEY.to_owned(),
            owned(&Variant::from("abc")),
        );
        data.insert(
            STARTUP_ID_KEY.to_owned(),
            owned(&Variant::from("x".repeat(LIMIT + 1).as_str())),
        );
        data.insert("other".to_owned(), owned(&Variant::from(7_u32)));
        assert_eq!(
            LaunchIds::from_platform_data(&data),
            (
                LaunchIds {
                    activation_token: Some("abc".to_owned()),
                    startup_id: None,
                },
                vec![Dropped {
                    name: STARTUP_ID_KEY,
                    bytes: LIMIT + 1,
                }]
            )
        );
        // A value of another type is dropped.
        let mut data = HashMap::new();
        data.insert(
            ACTIVATION_TOKEN_KEY.to_owned(),
            owned(&Variant::from(5_u32)),
        );
        data.insert(STARTUP_ID_KEY.to_owned(), owned(&Variant::from("ok_TIME5")));
        let (ids, dropped) = LaunchIds::from_platform_data(&data);
        assert_eq!(
            dropped,
            [Dropped {
                name: ACTIVATION_TOKEN_KEY,
                bytes: 0,
            }]
        );
        assert_eq!(ids.activation_token, None);
        assert_eq!(ids.startup_time(), Some(5));
    }

    #[test]
    fn the_startup_time_is_the_number_after_the_last_time_marker() {
        let time = |id: &str| {
            LaunchIds {
                startup_id: Some(id.to_owned()),
                ..LaunchIds::default()
            }
            .startup_time()
        };
        assert_eq!(time("kwin-1_TIME12345"), Some(12_345));
        assert_eq!(time("a_TIME1_TIME42"), Some(42));
        assert_eq!(time("a_TIME4294967295"), Some(u32::MAX));
        for none in [
            "no-time",
            "a_TIME",
            "a_TIME0",
            "a_TIME4294967296",
            "a_TIME12x",
            "a_TIME-1",
            "a_TIME+1",
        ] {
            assert_eq!(time(none), None, "{none}");
        }
        assert_eq!(LaunchIds::default().startup_time(), None);
    }

    #[test]
    fn the_remove_message_quotes_the_id() {
        let ids = LaunchIds {
            startup_id: Some(r#"a b"c\d_TIME1"#.to_owned()),
            ..LaunchIds::default()
        };
        assert_eq!(
            ids.startup_remove_message().as_deref(),
            Some(r#"remove: ID="a b\"c\\d_TIME1""#)
        );
        assert_eq!(LaunchIds::default().startup_remove_message(), None);
    }

    proptest! {
        /// Whatever bytes arrive, what is kept is exactly what is 1 to 512 bytes of printable
        /// ASCII, unchanged.
        #[test]
        fn only_printable_bounded_values_pass(value in proptest::collection::vec(any::<u8>(), 0..600)) {
            let kept = LaunchIds::from_environment(Some(&value), None).activation_token;
            let usable = !value.is_empty()
                && value.len() <= LIMIT
                && value.iter().all(|byte| (0x20..=0x7E).contains(byte));
            prop_assert_eq!(kept.is_some(), usable);
            if let Some(kept) = kept {
                prop_assert_eq!(kept.into_bytes(), value);
            }
        }

        /// The remove message always parses back to the id: one quoted value with only `\"`
        /// and `\\` escaped.
        #[test]
        fn the_remove_message_round_trips(id in "[ -~]{1,512}") {
            let ids = LaunchIds { startup_id: Some(id.clone()), ..LaunchIds::default() };
            let message = ids.startup_remove_message().unwrap();
            let quoted = message.strip_prefix("remove: ID=\"").unwrap().strip_suffix('"').unwrap();
            let mut parsed = String::new();
            let mut characters = quoted.chars();
            while let Some(character) = characters.next() {
                if character == '\\' {
                    let escaped = characters.next().unwrap();
                    prop_assert!(matches!(escaped, '"' | '\\'));
                    parsed.push(escaped);
                } else {
                    prop_assert!(character != '"');
                    parsed.push(character);
                }
            }
            prop_assert_eq!(parsed, id);
        }
    }
}
