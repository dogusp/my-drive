//! `NetworkMonitor` against a fake `NetworkManager` and a fake portal on a private bus.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

mod support;

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use my_drive_desktop::{
    Surroundings, Unavailable,
    network::{Connectivity, Metered, Network, NetworkMonitor, NetworkState},
};
use my_drive_test_bus::TestBus;
use support::{Answer, Fake, member, refuse, reply, settle, until};
use zbus::{Connection, Variant};

const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const TIMEOUT: Duration = Duration::from_secs(1);

/// Connectivity and Metered, as `NetworkManager` numbers them.
type Values = Arc<Mutex<(u32, u32)>>;

async fn network_manager(bus: &TestBus, values: &Values) -> Fake {
    let values = Arc::clone(values);
    Fake::start(bus, NM, move |call| {
        let (interface, name): (String, String) = call.body().deserialize().unwrap();
        assert_eq!((member(call).as_str(), interface.as_str()), ("Get", NM));
        let (connectivity, metered) = *values.lock().unwrap();
        let value = if name == "Metered" {
            metered
        } else {
            connectivity
        };
        reply(call, &Variant::from(value))
    })
    .await
}

async fn changed(from: &Connection, to: Option<&str>) {
    let changes = HashMap::from([("Metered", Variant::from("not even a number"))]);
    from.emit_signal(
        to,
        NM_PATH,
        "org.freedesktop.DBus.Properties",
        "PropertiesChanged",
        &(NM, changes, Vec::<String>::new()),
    )
    .await
    .unwrap();
}

async fn monitor(bus: &TestBus, surroundings: Surroundings) -> NetworkMonitor {
    NetworkMonitor::start_with(bus.connect().await.unwrap(), surroundings, TIMEOUT)
}

fn known(connectivity: Connectivity, metered: Metered) -> NetworkState {
    NetworkState::Known(Network {
        connectivity,
        metered,
    })
}

#[tokio::test]
async fn networkmanager_is_followed_over_a_restart() {
    let bus = TestBus::builder().start_or_fail();
    let monitor = monitor(&bus, Surroundings::Native).await;
    let mut state = monitor.state();
    let missing = NetworkState::Unavailable(Unavailable::Missing { service: NM });
    until(&mut state, |now| *now == missing).await;

    let values = Values::new(Mutex::new((4, 4)));
    let first = network_manager(&bus, &values).await;
    let full = known(Connectivity::Full, Metered::No);
    until(&mut state, |now| *now == full).await;
    *values.lock().unwrap() = (4, 3);
    changed(&first.connection, None).await;
    let metered = known(Connectivity::Full, Metered::Yes);
    until(&mut state, |now| *now == metered).await;
    first.stop().await;
    until(&mut state, |now| *now == missing).await;
    *values.lock().unwrap() = (1, 0);
    let _second = network_manager(&bus, &values).await;
    let none = known(Connectivity::None, Metered::Unknown);
    until(&mut state, |now| *now == none).await;
}

#[tokio::test]
async fn a_burst_costs_little_and_a_stranger_nothing() {
    let bus = TestBus::builder().start_or_fail();
    let values = Values::new(Mutex::new((4, 4)));
    let nm = network_manager(&bus, &values).await;
    let monitor = monitor(&bus, Surroundings::Native).await;
    let mut state = monitor.state();
    until(&mut state, |now| matches!(now, NetworkState::Known(_))).await;
    let ours = nm.calls("Get")[0].header().sender().unwrap().to_string();
    let before = nm.calls("Get").len();
    let stranger = bus.connect().await.unwrap();
    for _ in 0..100 {
        changed(&stranger, None).await;
        changed(&stranger, Some(&ours)).await;
    }
    settle().await;
    assert_eq!(nm.calls("Get").len(), before);
    for _ in 0..1000 {
        changed(&nm.connection, None).await;
    }
    settle().await;
    settle().await;
    let asked = nm.calls("Get").len() - before;
    assert!((2..=20).contains(&asked), "{asked}");
}

#[tokio::test]
async fn a_service_that_is_not_ready_yet_is_asked_again() {
    let bus = TestBus::builder().start_or_fail();
    let asked = AtomicU32::new(0);
    let _nm = Fake::start(&bus, NM, move |call| {
        match asked.fetch_add(1, Ordering::Relaxed) {
            0 => refuse(call, "org.freedesktop.DBus.Error.UnknownMethod"),
            _ => reply(call, &Variant::from(4_u32)),
        }
    })
    .await;
    let monitor = monitor(&bus, Surroundings::Native).await;
    let full = known(Connectivity::Full, Metered::No);
    until(&mut monitor.state(), |now| *now == full).await;
}

#[tokio::test]
async fn a_silent_service_is_a_reason() {
    let bus = TestBus::builder().start_or_fail();
    let _nm = Fake::start(&bus, NM, |_| Answer::Silence).await;
    let monitor = monitor(&bus, Surroundings::Native).await;
    let silent = NetworkState::Unavailable(Unavailable::NotAnswering { service: NM });
    until(&mut monitor.state(), |now| *now == silent).await;
}

#[tokio::test]
async fn the_portal_answers_in_the_flatpak() {
    let bus = TestBus::builder().start_or_fail();
    let monitor = monitor(&bus, Surroundings::Flatpak).await;
    let mut state = monitor.state();
    let missing = NetworkState::Unavailable(Unavailable::Missing { service: PORTAL });
    until(&mut state, |now| *now == missing).await;

    let metered = Arc::new(Mutex::new(Variant::from(false)));
    let answer = Arc::clone(&metered);
    let portal = Fake::start(&bus, PORTAL, move |call| {
        assert_eq!(member(call), "GetStatus");
        let status = HashMap::from([
            ("available", Variant::from(true)),
            ("metered", answer.lock().unwrap().try_clone().unwrap()),
            ("connectivity", Variant::from(4_u32)),
        ]);
        reply(call, &status)
    })
    .await;
    let full = known(Connectivity::Full, Metered::No);
    until(&mut state, |now| *now == full).await;
    let interface = "org.freedesktop.portal.NetworkMonitor";
    *metered.lock().unwrap() = Variant::from(true);
    let from = &portal.connection;
    from.emit_signal(None::<&str>, PORTAL_PATH, interface, "changed", &())
        .await
        .unwrap();
    let now_metered = known(Connectivity::Full, Metered::Yes);
    until(&mut state, |now| *now == now_metered).await;
    *metered.lock().unwrap() = Variant::from("yes");
    from.emit_signal(None::<&str>, PORTAL_PATH, interface, "changed", &())
        .await
        .unwrap();
    let nonsense = NetworkState::Unavailable(Unavailable::BadAnswer { service: PORTAL });
    until(&mut state, |now| *now == nonsense).await;
}

#[tokio::test]
async fn the_end_of_the_bus_and_of_the_monitor_end_it() {
    let bus = TestBus::builder().start_or_fail();
    let first = monitor(&bus, Surroundings::Native).await;
    let second = monitor(&bus, Surroundings::Native).await;
    let mut dropped = second.state();
    drop(second);
    let ended = async { while dropped.changed().await.is_ok() {} };
    tokio::time::timeout(Duration::from_secs(5), ended)
        .await
        .expect("the task goes on without its monitor");
    drop(bus);
    let closed = NetworkState::Unavailable(Unavailable::BusClosed);
    until(&mut first.state(), |now| *now == closed).await;
}
