//! The window's appearance follows the Settings portal end to end: a fake
//! `org.freedesktop.portal.Desktop` on a private bus, read whole with `ReadAll`, then followed
//! through `SettingChanged`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

mod support;

use std::time::Duration;

use my_drive::{
    appearance::{Appearance, Desktop, Scheme, Watch},
    connection::Bus,
};
use my_drive_test_bus::TestBus;
use support::fake_portal::FakePortal;
use tokio::sync::mpsc;

const APPEARANCE: &str = "org.freedesktop.appearance";

/// How long an expected report may take.
const TIMEOUT: Duration = Duration::from_secs(10);

/// How long to watch that nothing is reported.
const QUIET: Duration = Duration::from_millis(800);

struct Reports {
    received: mpsc::UnboundedReceiver<Appearance>,
    _watch: Watch,
}

impl Reports {
    fn follow(bus: &TestBus, desktop: Desktop) -> Self {
        let (sender, received) = mpsc::unbounded_channel();
        let watch = Watch::spawn(
            &tokio::runtime::Handle::current(),
            Bus::Address(bus.address().to_owned()),
            desktop,
            move |appearance| {
                let _ = sender.send(appearance);
            },
        );
        Self {
            received,
            _watch: watch,
        }
    }

    async fn next(&mut self) -> Appearance {
        tokio::time::timeout(TIMEOUT, self.received.recv())
            .await
            .expect("no appearance reported in time")
            .expect("the watch stopped")
    }

    async fn until(&mut self, wanted: impl Fn(&Appearance) -> bool) -> Appearance {
        loop {
            let appearance = self.next().await;
            if wanted(&appearance) {
                return appearance;
            }
        }
    }

    async fn quiet(&mut self) {
        if let Ok(Some(appearance)) = tokio::time::timeout(QUIET, self.received.recv()).await {
            panic!("unexpected report {appearance:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_portal_is_read_whole_then_followed() {
    let bus = TestBus::builder().start_or_fail();
    let portal = FakePortal::start(bus.address()).await.unwrap();
    portal.set(APPEARANCE, "color-scheme", 1);
    portal.set(APPEARANCE, "contrast", 0);

    let mut reports = Reports::follow(&bus, Desktop::Other);
    let first = reports.next().await;
    assert_eq!(first.scheme, Scheme::Dark);
    assert!(!first.high_contrast);
    assert_eq!(portal.read_alls(), 1);

    portal.change(APPEARANCE, "color-scheme", 2).await.unwrap();
    assert_eq!(reports.next().await.scheme, Scheme::Light);
    portal.change(APPEARANCE, "contrast", 1).await.unwrap();
    assert!(reports.next().await.high_contrast);
    portal
        .change(APPEARANCE, "reduced-motion", 1)
        .await
        .unwrap();
    assert!(reports.next().await.reduced_motion);

    // A setting the rules do not read changes nothing, and is not reported.
    portal.change(APPEARANCE, "accent-color", 7).await.unwrap();
    portal
        .change("org.example.other", "color-scheme", 1)
        .await
        .unwrap();
    reports.quiet().await;
    // Nothing is read again: changes come by signal.
    assert_eq!(portal.read_alls(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_made_while_reading_is_not_missed() {
    let bus = TestBus::builder().start_or_fail();
    let portal = FakePortal::start(bus.address()).await.unwrap();
    portal.set(APPEARANCE, "color-scheme", 2);
    // Sent after the window subscribed and before the read's answer, which still says light.
    portal.change_during_next_read(APPEARANCE, "color-scheme", 1);

    let mut reports = Reports::follow(&bus, Desktop::Other);
    let dark = reports
        .until(|appearance| appearance.scheme == Scheme::Dark)
        .await;
    assert_eq!(dark.scheme, Scheme::Dark);
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_portal_nothing_is_reported() {
    let bus = TestBus::builder().start_or_fail();
    let mut reports = Reports::follow(&bus, Desktop::Other);
    reports.quiet().await;
}
