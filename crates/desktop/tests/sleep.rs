//! `SleepMonitor` against a fake logind on a private bus. The inhibitor is a real pipe, so a test
//! sees when it is let go.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

mod support;

use std::{
    io::{PipeReader, Read as _},
    os::fd::OwnedFd,
    sync::{Arc, Mutex},
    time::Duration,
};

use my_drive_desktop::{
    Availability, Unavailable,
    sleep::{SleepEvent, SleepMonitor},
};
use my_drive_test_bus::TestBus;
use support::{Answer, Fake, next, refuse, reply, settle, until};
use tokio::sync::mpsc::Receiver;
use zbus::Connection;

const LOGIND: &str = "org.freedesktop.login1";
const LOGIND_PATH: &str = "/org/freedesktop/login1";
const TIMEOUT: Duration = Duration::from_secs(1);
const LONG: Duration = Duration::from_secs(60);

struct Logind {
    fake: Fake,
    /// The other ends of the inhibitors handed out.
    locks: Arc<Mutex<Vec<PipeReader>>>,
}

impl Logind {
    async fn start(bus: &TestBus) -> Self {
        Self::start_as(bus, LOGIND).await
    }

    async fn start_as(bus: &TestBus, name: &str) -> Self {
        let locks = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&locks);
        let fake = Fake::start(bus, name, move |call| {
            let (ours, theirs) = std::io::pipe().unwrap();
            kept.lock().unwrap().push(ours);
            reply(call, &zbus::Fd::from(OwnedFd::from(theirs)))
        })
        .await;
        Self { fake, locks }
    }

    async fn prepare(&self, going: bool) {
        prepare(&self.fake.connection, going).await;
    }

    /// Waits until the `index`th inhibitor was let go.
    async fn released(&self, index: usize) {
        let mut lock = self.locks.lock().unwrap()[index].try_clone().unwrap();
        let read = tokio::task::spawn_blocking(move || lock.read(&mut [0]).unwrap());
        let read = tokio::time::timeout(Duration::from_secs(10), read).await;
        assert_eq!(read.expect("the inhibitor is still held").unwrap(), 0);
    }
}

async fn prepare(from: &Connection, going: bool) {
    let interface = "org.freedesktop.login1.Manager";
    from.emit_signal(
        None::<&str>,
        LOGIND_PATH,
        interface,
        "PrepareForSleep",
        &(going,),
    )
    .await
    .unwrap();
}

async fn monitor(bus: &TestBus, delay: Duration) -> (SleepMonitor, Receiver<SleepEvent>) {
    let connection = bus.connect().await.unwrap();
    let (monitor, events) = SleepMonitor::start_with(connection, TIMEOUT, delay);
    until(&mut monitor.availability(), |now| {
        *now != Availability::Starting
    })
    .await;
    (monitor, events)
}

#[tokio::test]
async fn sleep_waits_only_while_something_is_held() {
    let bus = TestBus::builder().start_or_fail();
    let logind = Logind::start(&bus).await;
    let (monitor, mut events) = monitor(&bus, LONG).await;
    settle().await;
    assert!(logind.fake.calls("Inhibit").is_empty());

    // Two holds, one inhibitor, of the kind that only delays.
    let (one, two) = (monitor.hold(), monitor.hold());
    let calls = logind.fake.called("Inhibit", 1).await;
    let (what, who, _why, mode): (String, String, String, String) =
        calls[0].body().deserialize().unwrap();
    assert_eq!(
        (what.as_str(), who.as_str(), mode.as_str()),
        ("sleep", "my-drive", "delay")
    );
    drop(one);
    settle().await;
    assert_eq!(logind.fake.calls("Inhibit").len(), 1);
    drop(two);
    logind.released(0).await;

    // Without a hold sleep and waking are still told.
    logind.prepare(true).await;
    assert!(matches!(
        next(&mut events).await,
        SleepEvent::GoingToSleep(_)
    ));
    logind.prepare(false).await;
    assert!(matches!(next(&mut events).await, SleepEvent::Woke));
    assert_eq!(logind.fake.calls("Inhibit").len(), 1);
}

#[tokio::test]
async fn the_computer_sleeps_when_the_daemon_is_ready_and_is_held_again_after() {
    let bus = TestBus::builder().start_or_fail();
    let logind = Logind::start(&bus).await;
    let (monitor, mut events) = monitor(&bus, LONG).await;
    let _hold = monitor.hold();
    logind.fake.called("Inhibit", 1).await;
    logind.prepare(true).await;
    let SleepEvent::GoingToSleep(departure) = next(&mut events).await else {
        panic!("not told of the sleep");
    };
    settle().await;
    let mut lock = logind.locks.lock().unwrap()[0].try_clone().unwrap();
    let waiting = tokio::task::spawn_blocking(move || lock.read(&mut [0]).unwrap());
    settle().await;
    assert!(!waiting.is_finished(), "let go before the daemon was ready");
    drop(departure);
    assert_eq!(waiting.await.unwrap(), 0);
    // Asleep, no new inhibitor: logind would refuse it.
    settle().await;
    assert_eq!(logind.fake.calls("Inhibit").len(), 1);
    logind.prepare(false).await;
    assert!(matches!(next(&mut events).await, SleepEvent::Woke));
    logind.fake.called("Inhibit", 2).await;
}

#[tokio::test]
async fn a_daemon_that_is_not_ready_does_not_keep_the_computer_awake() {
    let bus = TestBus::builder().start_or_fail();
    let logind = Logind::start(&bus).await;
    let (monitor, mut events) = monitor(&bus, Duration::from_millis(300)).await;
    let _hold = monitor.hold();
    logind.fake.called("Inhibit", 1).await;
    logind.prepare(true).await;
    let event = next(&mut events).await;
    logind.released(0).await;
    assert!(matches!(event, SleepEvent::GoingToSleep(_)));
    // Nor does one that reads no events at all.
    logind.prepare(false).await;
    logind.fake.called("Inhibit", 2).await;
    logind.prepare(true).await;
    logind.released(1).await;
}

#[tokio::test]
async fn a_logind_that_starts_again_is_asked_again() {
    let bus = TestBus::builder().start_or_fail();
    let first = Logind::start(&bus).await;
    let (monitor, mut events) = monitor(&bus, LONG).await;
    let _hold = monitor.hold();
    first.fake.called("Inhibit", 1).await;
    first.prepare(true).await;
    let _departure = next(&mut events).await;
    first.fake.stop().await;
    let missing = Availability::Unavailable(Unavailable::Missing { service: LOGIND });
    until(&mut monitor.availability(), |now| *now == missing).await;
    // Whoever slept through its end is told of waking up.
    assert!(matches!(next(&mut events).await, SleepEvent::Woke));
    let second = Logind::start(&bus).await;
    second.fake.called("Inhibit", 1).await;
    until(&mut monitor.availability(), |now| {
        *now == Availability::Available
    })
    .await;
}

#[tokio::test]
async fn a_logind_that_takes_over_at_once_is_asked_at_once() {
    let bus = TestBus::builder().start_or_fail();
    let first = Logind::start(&bus).await;
    let (monitor, _events) = monitor(&bus, LONG).await;
    let _hold = monitor.hold();
    first.fake.called("Inhibit", 1).await;
    // The second waits in the queue for the name, so nobody sees it without an owner.
    let second = Logind::start_as(&bus, "org.example.NextLogind").await;
    second
        .fake
        .connection
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "RequestName",
            &(LOGIND, 0_u32),
        )
        .await
        .unwrap();
    first.fake.connection.release_name(LOGIND).await.unwrap();
    second.fake.called("Inhibit", 1).await;
    first.released(0).await;
}

#[tokio::test]
async fn waking_up_is_told_before_the_next_sleep() {
    let bus = TestBus::builder().start_or_fail();
    let logind = Logind::start(&bus).await;
    let (monitor, mut events) = monitor(&bus, LONG).await;
    let _hold = monitor.hold();
    logind.fake.called("Inhibit", 1).await;
    logind.prepare(true).await;
    for round in 0..50 {
        let event = next(&mut events).await;
        assert!(matches!(event, SleepEvent::GoingToSleep(_)), "{round}");
        drop(event);
        logind.prepare(false).await;
        logind.prepare(true).await;
        let event = next(&mut events).await;
        assert!(matches!(event, SleepEvent::Woke), "{round}");
    }
}

#[tokio::test]
async fn a_daemon_that_reads_late_still_learns_things_in_order() {
    let bus = TestBus::builder().start_or_fail();
    let logind = Logind::start(&bus).await;
    let (_monitor, mut events) = monitor(&bus, Duration::from_millis(1)).await;
    // More than the queue holds, unread.
    for _ in 0..30 {
        logind.prepare(true).await;
        logind.prepare(false).await;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    settle().await;
    let mut woke = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(400), events.recv()).await
    {
        woke.push(matches!(event, SleepEvent::Woke));
    }
    // What fitted is in order; the last waking up, told once there was room, stands for the rest.
    let (last, fitted) = woke.split_last().unwrap();
    assert!(*last, "the last waking up was not told");
    for (index, woke) in fitted.iter().enumerate() {
        assert_eq!(*woke, index % 2 == 1, "{index} of {fitted:?}");
    }
}

#[tokio::test]
async fn a_waking_up_that_was_not_told_in_time_is_not_told_while_asleep() {
    let bus = TestBus::builder().start_or_fail();
    let logind = Logind::start(&bus).await;
    let (_monitor, mut events) = monitor(&bus, Duration::from_millis(1)).await;
    for _ in 0..30 {
        logind.prepare(true).await;
        logind.prepare(false).await;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // The queue is full and one waking up waits for room when the computer sleeps again.
    logind.prepare(true).await;
    settle().await;
    let mut woke = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(400), events.recv()).await
    {
        woke.push(matches!(event, SleepEvent::Woke));
    }
    for (index, woke) in woke.iter().enumerate() {
        assert_eq!(*woke, index % 2 == 1, "{index} of {woke:?}");
    }
    logind.prepare(false).await;
    assert!(matches!(next(&mut events).await, SleepEvent::Woke));
}

#[tokio::test]
async fn a_refused_inhibitor_wakes_nobody_while_leaving() {
    let bus = TestBus::builder().start_or_fail();
    let logind = Fake::start(&bus, LOGIND, |call| refuse(call, "org.example.No")).await;
    let (monitor, mut events) = monitor(&bus, LONG).await;
    let _hold = monitor.hold();
    logind.called("Inhibit", 1).await;
    settle().await;
    prepare(&logind.connection, true).await;
    let _departure = next(&mut events).await;
    // When logind would have been asked again.
    tokio::time::sleep(Duration::from_secs(5)).await;
    // How often this thread had nothing left to do, so how often something woke it.
    let rests = || {
        tokio::runtime::Handle::current()
            .metrics()
            .worker_park_count(0)
    };
    let before = rests();
    tokio::time::sleep(Duration::from_secs(1)).await;
    let woken = rests() - before;
    assert!(woken < 50, "woken {woken} times in a second");
    assert_eq!(logind.calls("Inhibit").len(), 1);
}

#[tokio::test]
async fn refusals_silence_nonsense_and_strangers_change_nothing() {
    for kind in ["refuses", "silent", "nonsense"] {
        let bus = TestBus::builder().start_or_fail();
        let logind = Fake::start(&bus, LOGIND, move |call| match kind {
            "refuses" => refuse(call, "org.freedesktop.DBus.Error.AccessDenied"),
            "silent" => Answer::Silence,
            _ => reply(call, &"no file"),
        })
        .await;
        let (monitor, mut events) = monitor(&bus, LONG).await;
        let _hold = monitor.hold();
        let calls = logind.called("Inhibit", 1).await;
        let ours = calls[0].header().sender().unwrap().to_string();
        let stranger = bus.connect().await.unwrap();
        prepare(&stranger, true).await;
        let interface = "org.freedesktop.login1.Manager";
        let to = Some(ours.as_str());
        stranger
            .emit_signal(to, LOGIND_PATH, interface, "PrepareForSleep", &(true,))
            .await
            .unwrap();
        logind
            .connection
            .emit_signal(to, LOGIND_PATH, interface, "PrepareForSleep", &("yes",))
            .await
            .unwrap();
        settle().await;
        assert!(events.try_recv().is_err(), "{kind}");
        // Sleep is still told of, without a delay.
        prepare(&logind.connection, true).await;
        let event = next(&mut events).await;
        assert!(matches!(event, SleepEvent::GoingToSleep(_)), "{kind}");
        assert_eq!(logind.calls("Inhibit").len(), 1, "{kind}");
    }
}
