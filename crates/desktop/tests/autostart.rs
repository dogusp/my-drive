//! `Autostart` against a fake systemd manager and a fake Background portal on a private bus.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

mod support;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use my_drive_desktop::{
    PortalFailure, Surroundings, Unavailable,
    autostart::{Autostart, AutostartError, StartAtLogin, UNIT},
};
use my_drive_test_bus::TestBus;
use support::{
    Answer, Fake, Options, flag, member, refuse, reply, request_path, respond, response, returned,
    text, until,
};
use zbus::Variant;

const SYSTEMD: &str = "org.freedesktop.systemd1";
const PORTAL: &str = "org.freedesktop.portal.Desktop";
const TIMEOUT: Duration = Duration::from_secs(1);

/// A manager whose unit is in `state`; `stuck` when enabling and disabling do nothing.
async fn systemd(bus: &TestBus, state: &str, stuck: bool) -> Fake {
    let state = Arc::new(Mutex::new(state.to_owned()));
    Fake::start(bus, SYSTEMD, move |call| {
        let changes: Vec<(String, String, String)> = Vec::new();
        let mut state = state.lock().unwrap();
        match member(call).as_str() {
            "GetUnitFileState" => {
                assert_eq!(call.body().deserialize::<String>().unwrap(), UNIT);
                match state.as_str() {
                    "missing" => refuse(call, "org.freedesktop.DBus.Error.FileNotFound"),
                    // An error systemd answers with, by its name.
                    error if error.starts_with("org.") => refuse(call, error),
                    state => reply(call, &state),
                }
            }
            "EnableUnitFiles" => {
                let arguments: (Vec<String>, bool, bool) = call.body().deserialize().unwrap();
                assert_eq!(arguments, (vec![UNIT.to_owned()], false, false));
                if !stuck {
                    "enabled".clone_into(&mut state);
                }
                reply(call, &(true, changes))
            }
            "DisableUnitFiles" => {
                let (units, runtime): (Vec<String>, bool) = call.body().deserialize().unwrap();
                assert_eq!(units, [UNIT]);
                // Each kind is undone by itself.
                if runtime == (*state == "enabled-runtime") && !stuck {
                    "disabled".clone_into(&mut state);
                }
                reply(call, &changes)
            }
            // What follows must not depend on it.
            _ => refuse(call, "org.freedesktop.DBus.Error.AccessDenied"),
        }
    })
    .await
}

async fn autostart(bus: &TestBus, surroundings: Surroundings) -> Autostart {
    Autostart::new(bus.connect().await.unwrap(), surroundings).with_timeouts(TIMEOUT, TIMEOUT)
}

#[tokio::test]
async fn the_unit_is_enabled_and_disabled() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus, "disabled", false).await;
    let autostart = autostart(&bus, Surroundings::Native).await;
    assert_eq!(autostart.state().await.unwrap(), StartAtLogin::Off);
    autostart.set(true).await.unwrap();
    assert_eq!(autostart.state().await.unwrap(), StartAtLogin::On);
    // It is on already: nothing is asked.
    autostart.set(true).await.unwrap();
    assert_eq!(systemd.calls("EnableUnitFiles").len(), 1);
    autostart.set(false).await.unwrap();
    assert_eq!(autostart.state().await.unwrap(), StartAtLogin::Off);
    assert_eq!(systemd.calls("Reload").len(), 2);
    // The running daemon is left alone.
    assert!(systemd.calls("StopUnit").is_empty());
}

#[tokio::test]
async fn a_unit_that_cannot_be_changed_says_why() {
    let bus = TestBus::builder().start_or_fail();
    let missing = systemd(&bus, "missing", false).await;
    let autostart = autostart(&bus, Surroundings::Native).await;
    let result = autostart.set(true).await;
    assert!(
        matches!(result, Err(AutostartError::NotInstalled)),
        "{result:?}"
    );
    missing.stop().await;
    let masked = systemd(&bus, "masked", false).await;
    let result = autostart.set(true).await;
    assert!(matches!(result, Err(AutostartError::Masked)), "{result:?}");
    assert!(masked.calls("EnableUnitFiles").is_empty());
    masked.stop().await;
    let global = systemd(&bus, "enabled", true).await;
    let result = autostart.set(false).await;
    assert!(
        matches!(result, Err(AutostartError::OnForEveryone)),
        "{result:?}"
    );
    global.stop().await;
    let stuck = systemd(&bus, "disabled", true).await;
    let result = autostart.set(true).await;
    assert!(
        matches!(result, Err(AutostartError::NoEffect)),
        "{result:?}"
    );
    stuck.stop().await;
    // No systemd, and one that does not answer.
    let result = autostart.set(true).await;
    assert!(
        matches!(
            result,
            Err(AutostartError::Systemd(Unavailable::Missing { .. }))
        ),
        "{result:?}"
    );
    let _silent = Fake::start(&bus, SYSTEMD, |_| Answer::Silence).await;
    let result = autostart.state().await;
    assert!(
        matches!(
            result,
            Err(AutostartError::Systemd(Unavailable::NotAnswering { .. }))
        ),
        "{result:?}"
    );
}

/// A portal that responds with `code` and `granted`.
async fn portal(bus: &TestBus, code: u32, granted: Option<Variant<'static>>) -> Fake {
    Fake::start(bus, PORTAL, move |call| {
        let (_, options): (String, Options) = call.body().deserialize().unwrap();
        let mut results = HashMap::from([("background", Variant::from(true))]);
        if let Some(granted) = &granted {
            results.insert("autostart", granted.try_clone().unwrap());
        }
        respond(call, &options, code, results)
    })
    .await
}

#[tokio::test]
async fn the_portal_is_asked_in_the_flatpak() {
    let bus = TestBus::builder().start_or_fail();
    let asked = portal(&bus, 0, Some(true.into())).await;
    let autostart = autostart(&bus, Surroundings::Flatpak).await;
    assert_eq!(autostart.state().await.unwrap(), StartAtLogin::Untold);
    autostart.set(true).await.unwrap();
    let calls = asked.calls("RequestBackground");
    let (parent, options): (String, Options) = calls[0].body().deserialize().unwrap();
    assert_eq!(parent, "");
    assert!(flag(&options, "autostart"));
    assert!(!flag(&options, "dbus-activatable"));
    assert!(text(&options, "reason").ends_with('.'));
    let command: Vec<String> = options["commandline"]
        .try_clone()
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(command, ["my-drived"]);
    // It says that it stays on although it was to go off.
    let result = autostart.set(false).await;
    assert!(
        matches!(result, Err(AutostartError::NoEffect)),
        "{result:?}"
    );
}

#[tokio::test]
async fn a_desktop_that_refuses_is_told_from_one_that_cannot() {
    for (code, granted) in [
        (1, None),
        (0, Some(false.into())),
        (0, None),
        (0, Some("yes".into())),
    ] {
        let bus = TestBus::builder().start_or_fail();
        let _portal = portal(&bus, code, granted).await;
        let autostart = autostart(&bus, Surroundings::Flatpak).await;
        let result = autostart.set(true).await;
        assert!(matches!(result, Err(AutostartError::Denied)), "{result:?}");
    }
    let bus = TestBus::builder().start_or_fail();
    let autostart = autostart(&bus, Surroundings::Flatpak).await;
    let result = autostart.set(true).await;
    assert!(
        matches!(
            result,
            Err(AutostartError::Portal(PortalFailure::Absent(_)))
        ),
        "{result:?}"
    );
}

#[tokio::test]
async fn a_unit_enabled_until_the_next_start_is_not_on() {
    let bus = TestBus::builder().start_or_fail();
    let systemd = systemd(&bus, "enabled-runtime", false).await;
    let autostart = autostart(&bus, Surroundings::Native).await;
    assert_eq!(autostart.state().await.unwrap(), StartAtLogin::Off);
    autostart.set(false).await.unwrap();
    assert_eq!(systemd.calls("DisableUnitFiles").len(), 1);
    systemd.stop().await;
    let _systemd = self::systemd(&bus, "enabled-runtime", false).await;
    autostart.set(true).await.unwrap();
    assert_eq!(autostart.state().await.unwrap(), StartAtLogin::On);
}

#[tokio::test]
async fn systemds_own_errors_are_answers() {
    for (error, masked) in [
        ("org.freedesktop.systemd1.UnitMasked", true),
        ("org.freedesktop.systemd1.NoSuchUnit", false),
    ] {
        let bus = TestBus::builder().start_or_fail();
        let _systemd = systemd(&bus, error, false).await;
        let autostart = autostart(&bus, Surroundings::Native).await;
        let result = autostart.set(true).await;
        let right = match &result {
            Err(AutostartError::Masked) => masked,
            Err(AutostartError::NotInstalled) => !masked,
            _ => false,
        };
        assert!(right, "{error}: {result:?}");
    }
}

#[tokio::test]
async fn a_portal_that_may_not_change_it_leaves_what_was() {
    let bus = TestBus::builder().start_or_fail();
    let allows = portal(&bus, 0, Some(true.into())).await;
    let autostart = autostart(&bus, Surroundings::Flatpak).await;
    autostart.set(true).await.unwrap();
    assert_eq!(autostart.state().await.unwrap(), StartAtLogin::On);
    allows.stop().await;
    // The background permission was taken away: the entry stays, whatever the results say.
    let _refuses = portal(&bus, 1, Some(false.into())).await;
    let result = autostart.set(false).await;
    assert!(
        matches!(result, Err(AutostartError::NotTurnedOff)),
        "{result:?}"
    );
    assert_eq!(autostart.state().await.unwrap(), StartAtLogin::On);
    let result = autostart.set(true).await;
    assert!(matches!(result, Err(AutostartError::Denied)), "{result:?}");
    assert_eq!(autostart.state().await.unwrap(), StartAtLogin::On);
}

/// The user's answer to the `index`th request, long after it was asked.
async fn answer_late(portal: &Fake, index: usize, on: bool) {
    let calls = portal.called("RequestBackground", index + 1).await;
    let (_, options): (String, Options) = calls[index].body().deserialize().unwrap();
    let path = request_path(&calls[index], &options);
    let results = HashMap::from([("autostart", Variant::from(on))]);
    let answer = response(&calls[index], &path, 0, results);
    portal.connection.send(&answer).await.unwrap();
}

#[tokio::test]
async fn the_users_late_answer_counts() {
    let bus = TestBus::builder().start_or_fail();
    let portal = Fake::start(&bus, PORTAL, |call| {
        let (_, options): (String, Options) = call.body().deserialize().unwrap();
        let path = request_path(call, &options);
        reply(call, &zbus::OwnedObjectPath::try_from(path).unwrap())
    })
    .await;
    let autostart = autostart(&bus, Surroundings::Flatpak).await;
    let mut granted = autostart.granted();
    let result = autostart.set(true).await;
    assert!(
        matches!(result, Err(AutostartError::Unanswered)),
        "{result:?}"
    );
    assert_eq!(autostart.state().await.unwrap(), StartAtLogin::Untold);
    answer_late(&portal, 0, true).await;
    until(&mut granted, |now| *now == StartAtLogin::On).await;
    assert_eq!(autostart.state().await.unwrap(), StartAtLogin::On);
    // Whoever asked may be gone, too.
    let asked = tokio::time::timeout(Duration::from_millis(300), autostart.set(false)).await;
    assert!(asked.is_err());
    answer_late(&portal, 1, false).await;
    until(&mut granted, |now| *now == StartAtLogin::Off).await;
}

#[tokio::test]
async fn an_answer_counts_even_when_the_call_got_no_reply() {
    // Never answered, and given up on by the bus.
    for silent in [true, false] {
        let bus = TestBus::builder().start_or_fail();
        let portal = Fake::start(&bus, PORTAL, move |call| {
            if silent {
                Answer::Silence
            } else {
                refuse(call, "org.freedesktop.DBus.Error.NoReply")
            }
        })
        .await;
        let autostart = autostart(&bus, Surroundings::Flatpak).await;
        let result = autostart.set(true).await;
        if silent {
            let not_answered = PortalFailure::NotAnswered;
            assert!(
                matches!(&result, Err(AutostartError::Portal(failure))
                    if failure.to_string() == not_answered.to_string()),
                "{result:?}"
            );
            // The portal gets to it now.
            let calls = portal.calls("RequestBackground");
            let (_, options): (String, Options) = calls[0].body().deserialize().unwrap();
            let path = request_path(&calls[0], &options);
            let handle = zbus::OwnedObjectPath::try_from(path).unwrap();
            let reply = returned(&calls[0], &handle);
            portal.connection.send(&reply).await.unwrap();
        } else {
            assert!(
                matches!(result, Err(AutostartError::Unanswered)),
                "{result:?}"
            );
        }
        answer_late(&portal, 0, true).await;
        until(&mut autostart.granted(), |now| *now == StartAtLogin::On).await;
    }
}

#[tokio::test]
async fn a_portal_that_quits_ends_its_questions() {
    let bus = TestBus::builder().start_or_fail();
    let portal = Fake::start(&bus, PORTAL, |call| {
        let (_, options): (String, Options) = call.body().deserialize().unwrap();
        let path = request_path(call, &options);
        reply(call, &zbus::OwnedObjectPath::try_from(path).unwrap())
    })
    .await;
    let connection = bus.connect().await.unwrap();
    let autostart = Autostart::new(connection, Surroundings::Flatpak)
        .with_timeouts(TIMEOUT, Duration::from_secs(60));
    let quit = async {
        portal.called("RequestBackground", 1).await;
        portal.stop().await;
    };
    let asked = async { tokio::join!(autostart.set(true), quit).0 };
    let result = tokio::time::timeout(Duration::from_secs(10), asked)
        .await
        .expect("still waiting for a portal that is gone");
    assert!(
        matches!(result, Err(AutostartError::Unanswered)),
        "{result:?}"
    );
}
