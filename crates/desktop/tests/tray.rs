//! `Tray` against fake watchers on a private bus, read and pressed as a tray does.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

mod support;

use std::{
    collections::HashMap,
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};

use futures_util::StreamExt as _;
use my_drive_desktop::{
    ActivationToken, Availability, Sentence, Unavailable,
    tray::{Tray, TrayBus, TrayCommand, TrayEvent, TrayFolder, TrayIcon, TrayState},
};
use my_drive_test_bus::TestBus;
use support::{Answer, Fake, next, refuse, reply, settle, until};
use tokio::sync::mpsc::Receiver;
use zbus::{Connection, MatchRule, MessageStream, OwnedVariant, Variant, message::Message};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";
const ITEM_PATH: &str = "/StatusNotifierItem";
const TIMEOUT: Duration = Duration::from_secs(1);

fn state(icon: TrayIcon, summary: &str) -> TrayState {
    TrayState {
        icon,
        summary: summary.into(),
        paused: false,
        folders: vec![TrayFolder {
            account: "acc-1".to_owned(),
            name: "OneDrive".to_owned(),
        }],
    }
}

fn started(bus: &TestBus) -> (Tray, Receiver<TrayEvent>) {
    let address = TrayBus::Address(bus.address().to_owned());
    let state = state(TrayIcon::Idle, "Up to date");
    Tray::start_with(address, state, TIMEOUT)
}

async fn watcher(bus: &TestBus) -> Fake {
    Fake::start(bus, WATCHER, |call| reply(call, &())).await
}

/// The name the item registered with, which is where a tray finds it.
async fn registered(watcher: &Fake) -> String {
    let calls = watcher.called("RegisterStatusNotifierItem", 1).await;
    let name: String = calls[0].body().deserialize().unwrap();
    assert_eq!(name, calls[0].header().sender().unwrap().as_str());
    name
}

/// A menu item: number, properties, items below.
type Layout = (i32, HashMap<String, OwnedVariant>, Vec<OwnedVariant>);

/// Icon name, pixels, title and text.
type ToolTip = (String, Vec<(i32, i32, Vec<u8>)>, String, String);

/// A desktop's tray, showing the item of `name`.
struct Host {
    connection: Connection,
    name: String,
}

impl Host {
    async fn new(bus: &TestBus, name: String) -> Self {
        Self {
            connection: bus.connect().await.unwrap(),
            name,
        }
    }

    async fn call<B>(
        &self,
        path: &str,
        interface: &str,
        member: &str,
        body: &B,
    ) -> zbus::Result<Message>
    where
        B: zbus::export::serde::Serialize + zbus::DynamicType,
    {
        self.connection
            .call_method(
                Some(self.name.as_str()),
                path,
                Some(interface),
                member,
                body,
            )
            .await
    }

    async fn property(&self, path: &str, interface: &str, name: &str) -> OwnedVariant {
        let properties = "org.freedesktop.DBus.Properties";
        let reply = self.call(path, properties, "Get", &(interface, name)).await;
        reply.unwrap().body().deserialize().unwrap()
    }

    async fn item<B>(&self, member: &str, body: &B)
    where
        B: zbus::export::serde::Serialize + zbus::DynamicType,
    {
        self.call(ITEM_PATH, ITEM, member, body).await.unwrap();
    }

    async fn menu<B>(&self, member: &str, body: &B) -> zbus::Result<Message>
    where
        B: zbus::export::serde::Serialize + zbus::DynamicType,
    {
        self.call("/StatusNotifierItem/Menu", MENU, member, body)
            .await
    }

    /// The revision of the menu, and the number and label of each item.
    async fn labels(&self) -> (u32, Vec<(i32, String)>) {
        type Item = (i32, HashMap<String, OwnedVariant>, Vec<OwnedVariant>);
        let reply = self
            .menu("GetLayout", &(0_i32, -1_i32, Vec::<String>::new()))
            .await
            .unwrap();
        // As it is on the wire: two values, not one structure of two.
        let signature = b"\x0bu(ia{sv}av)\0";
        let bytes: &[u8] = reply.data();
        assert!(bytes.windows(13).any(|part| part == signature));
        let (revision, (root, _, items)): (u32, Item) = reply.body().deserialize().unwrap();
        assert_eq!(root, 0);
        let items = items.into_iter().map(|item| {
            let item = zbus::Structure::try_from(item).unwrap();
            let (id, properties, _): Item = item.try_into().unwrap();
            let label = properties
                .get("label")
                .map(|label| String::try_from(label.try_clone().unwrap()).unwrap());
            (id, label.unwrap_or_default())
        });
        (revision, items.collect())
    }

    async fn click(&self, id: i32) -> zbus::Result<Message> {
        let data = Variant::from(0_i32);
        self.menu("Event", &(id, "clicked", data, 0_u32)).await
    }
}

fn number(labels: &[(i32, String)], label: &str) -> i32 {
    let found = labels.iter().find(|(_, found)| found.contains(label));
    found
        .unwrap_or_else(|| panic!("no {label} in {labels:?}"))
        .0
}

#[tokio::test]
async fn a_tray_finds_the_item_with_what_the_standard_asks_for() {
    let bus = TestBus::builder().start_or_fail();
    let watcher = watcher(&bus).await;
    let (tray, _events) = started(&bus);
    let host = Host::new(&bus, registered(&watcher).await).await;
    until(&mut tray.availability(), |now| {
        *now == Availability::Available
    })
    .await;
    for (name, signature) in [
        ("Category", "s"),
        ("Id", "s"),
        ("Title", "s"),
        ("Status", "s"),
        ("WindowId", "i"),
        ("IconThemePath", "s"),
        ("Menu", "o"),
        ("ItemIsMenu", "b"),
        ("IconName", "s"),
        ("IconPixmap", "a(iiay)"),
        ("OverlayIconName", "s"),
        ("OverlayIconPixmap", "a(iiay)"),
        ("AttentionIconName", "s"),
        ("AttentionIconPixmap", "a(iiay)"),
        ("AttentionMovieName", "s"),
        ("ToolTip", "(sa(iiay)ss)"),
    ] {
        let value = host.property(ITEM_PATH, ITEM, name).await;
        assert_eq!(value.value_signature().to_string(), signature, "{name}");
    }
    for (name, signature) in [
        ("Version", "u"),
        ("TextDirection", "s"),
        ("Status", "s"),
        ("IconThemePath", "as"),
    ] {
        let value = host.property("/StatusNotifierItem/Menu", MENU, name).await;
        assert_eq!(value.value_signature().to_string(), signature, "{name}");
    }
    let menu = host.property(ITEM_PATH, ITEM, "Menu").await;
    assert_eq!(
        *menu,
        Variant::from(zbus::ObjectPath::try_from("/StatusNotifierItem/Menu").unwrap())
    );
    let icon = host.property(ITEM_PATH, ITEM, "IconName").await;
    assert_eq!(*icon, Variant::from(TrayIcon::Idle.name()));
}

#[tokio::test]
async fn a_click_opens_the_window_with_the_trays_token() {
    let bus = TestBus::builder().start_or_fail();
    let watcher = watcher(&bus).await;
    let (_tray, mut events) = started(&bus);
    let host = Host::new(&bus, registered(&watcher).await).await;
    host.item("ProvideXdgActivationToken", &("token-1",)).await;
    host.item("Activate", &(10_i32, 20_i32)).await;
    let opened = |token| TrayEvent {
        command: TrayCommand::OpenWindow,
        token,
    };
    assert_eq!(
        next(&mut events).await,
        opened(ActivationToken::new("token-1"))
    );
    // Good for one click; a tray without menus gets the window; the rest does nothing.
    host.item("SecondaryActivate", &(0_i32, 0_i32)).await;
    host.item("Scroll", &(5_i32, "vertical")).await;
    host.item("ContextMenu", &(0_i32, 0_i32)).await;
    assert_eq!(next(&mut events).await, opened(None));
    host.item("ProvideXdgActivationToken", &("bad\ntoken",))
        .await;
    host.item("Activate", &(0_i32, 0_i32)).await;
    assert_eq!(next(&mut events).await, opened(None));
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn the_menu_does_what_it_says() {
    let bus = TestBus::builder().start_or_fail();
    let watcher = watcher(&bus).await;
    let (tray, mut events) = started(&bus);
    let host = Host::new(&bus, registered(&watcher).await).await;
    let (revision, labels) = host.labels().await;
    let pause = number(&labels, "Pause syncing");
    for (label, command) in [
        ("Open my-drive", TrayCommand::OpenWindow),
        ("Pause syncing", TrayCommand::Pause),
        ("OneDrive", TrayCommand::OpenFolder("acc-1".to_owned())),
        ("Quit", TrayCommand::Quit),
    ] {
        host.click(number(&labels, label)).await.unwrap();
        assert_eq!(next(&mut events).await.command, command);
    }

    let mut paused = state(TrayIcon::Paused, "Paused");
    paused.paused = true;
    tray.update(paused);
    let mut now = host.labels().await;
    while now.0 == revision {
        tokio::time::sleep(Duration::from_millis(20)).await;
        now = host.labels().await;
    }
    assert_eq!(number(&now.1, "Paused"), number(&labels, "Up to date"));
    // A click on the menu as it was: "Pause" is not taken for "Resume".
    host.click(pause).await.unwrap_err();
    host.click(number(&now.1, "Resume syncing")).await.unwrap();
    assert_eq!(next(&mut events).await.command, TrayCommand::Resume);
}

#[tokio::test]
async fn a_hostile_tray_gets_nothing_done() {
    let bus = TestBus::builder().start_or_fail();
    let watcher = watcher(&bus).await;
    let (_tray, mut events) = started(&bus);
    let host = Host::new(&bus, registered(&watcher).await).await;
    let (_, labels) = host.labels().await;
    let quit = number(&labels, "Quit");
    let none = Variant::from(0_i32);
    for id in [-1, 0, 1, 2, 3, 77, i32::MAX, i32::MIN] {
        let _ = host.click(id).await;
    }
    for event in ["hovered", "opened", "closed", "", "CLICKED"] {
        let body = (quit, event, &none, 0_u32);
        host.menu("Event", &body).await.unwrap();
    }
    host.menu("Event", &("quit", "clicked")).await.unwrap_err();
    host.menu("GetProperty", &(quit, "password"))
        .await
        .unwrap_err();
    host.menu("GetLayout", &(77_i32, -1_i32, Vec::<String>::new()))
        .await
        .unwrap_err();
    let many: Vec<i32> = (0..100_000).map(|_| quit).collect();
    let reply = host
        .menu("GetGroupProperties", &(many, Vec::<String>::new()))
        .await
        .unwrap();
    let group: Vec<(i32, HashMap<String, OwnedVariant>)> = reply.body().deserialize().unwrap();
    assert_eq!(group.len(), 1);
    // There are few properties to ask for: only the first names are looked at.
    let mut names = vec!["x"; 1000];
    names.push("label");
    let reply = host
        .menu("GetGroupProperties", &(vec![quit], &names))
        .await
        .unwrap();
    let group: Vec<(i32, HashMap<String, OwnedVariant>)> = reply.body().deserialize().unwrap();
    assert_eq!(group, [(quit, HashMap::new())]);
    let reply = host
        .menu("GetLayout", &(quit, -1_i32, &names))
        .await
        .unwrap();
    let (_, layout): (u32, Layout) = reply.body().deserialize().unwrap();
    assert!(layout.1.is_empty());
    settle().await;
    assert!(events.try_recv().is_err());
    // Several events in one call, unknown items named in the answer.
    let group = vec![
        (quit, "clicked", &none, 0_u32),
        (77, "clicked", &none, 0_u32),
    ];
    let reply = host.menu("EventGroup", &(group,)).await.unwrap();
    assert_eq!(reply.body().deserialize::<Vec<i32>>().unwrap(), [77]);
    assert_eq!(next(&mut events).await.command, TrayCommand::Quit);
}

#[tokio::test]
async fn a_tray_that_comes_late_or_starts_again_gets_the_icon() {
    let bus = TestBus::builder().start_or_fail();
    let (tray, _events) = started(&bus);
    let mut availability = tray.availability();
    // Stock GNOME: nobody watches for tray icons.
    let missing = Availability::Unavailable(Unavailable::Missing { service: WATCHER });
    until(&mut availability, |now| *now == missing).await;
    let first = watcher(&bus).await;
    let name = registered(&first).await;
    until(&mut availability, |now| *now == Availability::Available).await;
    first.stop().await;
    until(&mut availability, |now| *now == missing).await;
    let second = watcher(&bus).await;
    assert_eq!(registered(&second).await, name);
    until(&mut availability, |now| *now == Availability::Available).await;
}

#[tokio::test]
async fn a_watcher_that_refuses_or_hangs_is_a_reason() {
    let bus = TestBus::builder().start_or_fail();
    let refusing = Fake::start(&bus, WATCHER, |call| refuse(call, "org.example.No")).await;
    let (tray, _events) = started(&bus);
    let mut availability = tray.availability();
    until(&mut availability, |now| {
        matches!(now, Availability::Unavailable(Unavailable::Refused { error, .. }) if error == "org.example.No")
    })
    .await;
    refusing.stop().await;
    let _silent = Fake::start(&bus, WATCHER, |_| Answer::Silence).await;
    until(&mut availability, |now| {
        matches!(
            now,
            Availability::Unavailable(Unavailable::NotAnswering { .. })
        )
    })
    .await;
}

#[tokio::test]
async fn a_watcher_that_is_not_ready_yet_is_asked_again() {
    let bus = TestBus::builder().start_or_fail();
    // It owns its name before its object is there, as a service that is still starting.
    let asked = AtomicU32::new(0);
    let watcher = Fake::start(&bus, WATCHER, move |call| {
        match asked.fetch_add(1, Ordering::Relaxed) {
            0 => refuse(call, "org.freedesktop.DBus.Error.UnknownObject"),
            _ => reply(call, &()),
        }
    })
    .await;
    let (tray, _events) = started(&bus);
    until(&mut tray.availability(), |now| {
        *now == Availability::Available
    })
    .await;
    assert_eq!(watcher.calls("RegisterStatusNotifierItem").len(), 2);
}

#[tokio::test]
async fn changes_are_announced_but_not_all_of_a_burst() {
    let bus = TestBus::builder().start_or_fail();
    let watcher = watcher(&bus).await;
    let (tray, _events) = started(&bus);
    let host = Host::new(&bus, registered(&watcher).await).await;
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(host.name.as_str())
        .build()
        .unwrap();
    let mut signals = MessageStream::for_match_rule(rule, &host.connection, None)
        .await
        .unwrap();
    for files in 0..500 {
        let summary = format!("Syncing · {files} files");
        tray.update(state(TrayIcon::Syncing, &summary));
    }
    tray.update(TrayState {
        summary: Sentence::new().words("Needs <attention>"),
        ..state(TrayIcon::Attention, "")
    });
    let mut heard = Vec::new();
    while let Ok(Some(signal)) =
        tokio::time::timeout(Duration::from_millis(900), signals.next()).await
    {
        heard.push(signal.unwrap().header().member().unwrap().to_string());
    }
    assert!(heard.len() <= 12, "{heard:?}");
    for signal in ["NewIcon", "NewStatus", "NewToolTip", "LayoutUpdated"] {
        assert!(heard.iter().any(|heard| heard == signal), "{heard:?}");
    }
    let status = host.property(ITEM_PATH, ITEM, "Status").await;
    assert_eq!(*status, Variant::from("NeedsAttention"));
    let tip = host.property(ITEM_PATH, ITEM, "ToolTip").await;
    let tip = zbus::Structure::try_from(tip).unwrap();
    let tip: ToolTip = tip.try_into().unwrap();
    assert_eq!(
        (tip.2.as_str(), tip.3.as_str()),
        ("my-drive", "Needs &lt;attention&gt;")
    );
}

#[tokio::test]
async fn turning_the_icon_off_takes_it_off_the_bus() {
    let bus = TestBus::builder().start_or_fail();
    let watcher = watcher(&bus).await;
    let (tray, mut events) = started(&bus);
    let name = registered(&watcher).await;
    drop(tray);
    let gone = async {
        loop {
            let owned: bool = watcher
                .connection
                .call_method(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    Some("org.freedesktop.DBus"),
                    "NameHasOwner",
                    &(name.as_str(),),
                )
                .await
                .unwrap()
                .body()
                .deserialize()
                .unwrap();
            if !owned {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), gone)
        .await
        .expect("the tray's connection is still on the bus");
    assert_eq!(events.recv().await, None);
}
