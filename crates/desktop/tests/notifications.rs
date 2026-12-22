//! `Notifications` against fake servers and a fake portal on a private bus.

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

use my_drive_desktop::{
    ActivationToken, Sentence, Surroundings, Unavailable,
    notifications::{Activated, MOST_SHOWN, Notification, NotificationKey, Notifications, Pressed},
};
use my_drive_test_bus::TestBus;
use support::{Answer, Fake, Options, member, next, refuse, reply, settle, text};
use tokio::sync::mpsc::Receiver;
use zbus::{Connection, OwnedVariant, Variant, message::Message};

const SERVER: &str = "org.freedesktop.Notifications";
const SERVER_PATH: &str = "/org/freedesktop/Notifications";
const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_INTERFACE: &str = "org.freedesktop.portal.Notification";
const TIMEOUT: Duration = Duration::from_secs(2);

type Notify = (
    String,
    u32,
    String,
    String,
    String,
    Vec<String>,
    Options,
    i32,
);

/// A server with these capabilities, numbering from `first` and keeping a number it replaces.
async fn server(bus: &TestBus, capabilities: &'static [&'static str], first: u32) -> Fake {
    let numbers = AtomicU32::new(first);
    Fake::start(bus, SERVER, move |call| match member(call).as_str() {
        "GetCapabilities" => reply(call, &capabilities.to_vec()),
        "Notify" => {
            let arguments: Notify = call.body().deserialize().unwrap();
            let id = match arguments.1 {
                0 => numbers.fetch_add(1, Ordering::Relaxed),
                replaced => replaced,
            };
            reply(call, &id)
        }
        _ => reply(call, &()),
    })
    .await
}

async fn portal(bus: &TestBus) -> Fake {
    Fake::start(bus, PORTAL, |call| reply(call, &())).await
}

async fn started(
    bus: &TestBus,
    surroundings: Surroundings,
) -> (Notifications, Receiver<Activated>) {
    let connection = bus.connect().await.unwrap();
    Notifications::start_with(connection, surroundings, TIMEOUT)
}

fn key(key: &str) -> NotificationKey {
    NotificationKey::new(key).unwrap()
}

fn conflict() -> Notification {
    Notification {
        title: Sentence::new()
            .name("R&D <plan>.md")
            .words(" changed in two places"),
        body: Sentence::new()
            .words("Both copies were kept in ")
            .name("<b>&")
            .words("."),
        button: Some("Review".to_owned()),
    }
}

fn notify(call: &Message) -> Notify {
    call.body().deserialize().unwrap()
}

async fn signal<B>(from: &Connection, member: &str, body: &B)
where
    B: zbus::export::serde::Serialize + zbus::DynamicType,
{
    from.emit_signal(None::<&str>, SERVER_PATH, SERVER, member, body)
        .await
        .unwrap();
}

fn activated(name: &str, pressed: Pressed, token: Option<&str>) -> Activated {
    Activated {
        key: key(name),
        pressed,
        token: token.and_then(ActivationToken::new),
    }
}

#[tokio::test]
async fn a_notification_is_shown_replaced_and_withdrawn() {
    let bus = TestBus::builder().start_or_fail();
    let server = server(&bus, &["actions", "body", "body-markup"], 7).await;
    let (notifications, _answers) = started(&bus, Surroundings::Native).await;
    notifications.show(key("a"), conflict()).await.unwrap();
    notifications.show(key("b"), conflict()).await.unwrap();
    notifications.show(key("a"), conflict()).await.unwrap();
    let calls: Vec<Notify> = server.calls("Notify").iter().map(notify).collect();
    let (app, replaces, icon, title, body, actions, hints, expires) = &calls[0];
    assert_eq!(app, "my-drive");
    assert_eq!(icon, "io.github.dogusp.MyDrive");
    // The title is never markup; the body is, with this server.
    assert_eq!(title, "\u{2068}R&D <plan>.md\u{2069} changed in two places");
    assert_eq!(
        body,
        "Both copies were kept in \u{2068}&lt;b&gt;&amp;\u{2069}."
    );
    assert_eq!(actions, &["default", "Open my-drive", "button", "Review"]);
    assert_eq!(text(hints, "desktop-entry"), "io.github.dogusp.MyDrive");
    assert_eq!((*replaces, *expires), (0, -1));
    assert_eq!((calls[1].1, calls[2].1), (0, 7));
    // Asked once for as long as the server runs.
    assert_eq!(server.calls("GetCapabilities").len(), 1);

    notifications.withdraw(key("a")).await.unwrap();
    notifications.withdraw(key("a")).await.unwrap();
    notifications.withdraw(key("never")).await.unwrap();
    let closed = server.calls("CloseNotification");
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0].body().deserialize::<u32>().unwrap(), 7);
    notifications.withdraw_all().await;
    assert_eq!(server.calls("CloseNotification").len(), 2);
}

#[tokio::test]
async fn a_plain_server_gets_plain_text_and_nothing_to_press() {
    let bus = TestBus::builder().start_or_fail();
    let server = server(&bus, &["body"], 1).await;
    let (notifications, _answers) = started(&bus, Surroundings::Native).await;
    notifications.show(key("a"), conflict()).await.unwrap();
    let call = notify(&server.calls("Notify")[0]);
    assert_eq!(call.4, "Both copies were kept in \u{2068}<b>&\u{2069}.");
    assert_eq!(call.5, Vec::<String>::new());
}

#[tokio::test]
async fn what_the_user_presses_comes_back_with_its_token() {
    let bus = TestBus::builder().start_or_fail();
    let server = server(&bus, &["actions"], 1).await;
    let (notifications, mut answers) = started(&bus, Surroundings::Native).await;
    notifications.show(key("a"), conflict()).await.unwrap();
    let plain = Notification {
        button: None,
        ..conflict()
    };
    notifications.show(key("b"), plain).await.unwrap();

    let from = &server.connection;
    signal(from, "ActivationToken", &(1_u32, "token-1")).await;
    signal(from, "ActionInvoked", &(1_u32, "button")).await;
    let pressed = next(&mut answers).await;
    assert_eq!(pressed, activated("a", Pressed::Button, Some("token-1")));
    // The token is good for one answer.
    signal(from, "ActionInvoked", &(1_u32, "default")).await;
    let pressed = next(&mut answers).await;
    assert_eq!(pressed, activated("a", Pressed::Notification, None));

    // Never offered, never shown, the wrong shape, closed.
    signal(from, "ActionInvoked", &(2_u32, "button")).await;
    signal(from, "ActionInvoked", &(1_u32, "delete-everything")).await;
    signal(from, "ActionInvoked", &(99_u32, "default")).await;
    signal(from, "ActionInvoked", &("1", "default")).await;
    signal(from, "NotificationClosed", &(1_u32, 2_u32)).await;
    signal(from, "ActionInvoked", &(1_u32, "default")).await;
    // Another program that plays the server.
    let stranger = bus.connect().await.unwrap();
    signal(&stranger, "ActionInvoked", &(2_u32, "default")).await;
    stranger
        .emit_signal(
            Some(notifications_name(&server).as_str()),
            SERVER_PATH,
            SERVER,
            "ActionInvoked",
            &(2_u32, "default"),
        )
        .await
        .unwrap();
    settle().await;
    signal(from, "ActionInvoked", &(2_u32, "default")).await;
    let pressed = next(&mut answers).await;
    assert_eq!(pressed, activated("b", Pressed::Notification, None));
    assert!(answers.try_recv().is_err());

    // A closed one is shown afresh.
    notifications.show(key("a"), conflict()).await.unwrap();
    assert_eq!(notify(server.calls("Notify").last().unwrap()).1, 0);
}

/// The unique name `Notifications` speaks from.
fn notifications_name(server: &Fake) -> String {
    let calls = server.calls("Notify");
    calls[0].header().sender().unwrap().to_string()
}

#[tokio::test]
async fn a_server_that_starts_again_has_forgotten_everything() {
    let bus = TestBus::builder().start_or_fail();
    let first = server(&bus, &["actions", "body-markup"], 5).await;
    let (notifications, mut answers) = started(&bus, Surroundings::Native).await;
    notifications.show(key("a"), conflict()).await.unwrap();
    first.stop().await;
    // Its successor uses the same number for a notification of another program.
    let second = server(&bus, &["body"], 5).await;
    settle().await;
    signal(&second.connection, "ActionInvoked", &(5_u32, "default")).await;
    settle().await;
    assert!(answers.try_recv().is_err());
    // Withdrawing asks the new server nothing: it could close that program's.
    notifications.withdraw(key("a")).await.unwrap();
    assert!(second.calls("CloseNotification").is_empty());
    // Nothing is shown again by itself, and the next one is new.
    assert!(second.calls("Notify").is_empty());
    notifications.show(key("a"), conflict()).await.unwrap();
    let call = notify(&second.calls("Notify")[0]);
    assert_eq!(call.1, 0);
    // What the new server can do counts, not what the old one could.
    assert_eq!(call.4, "Both copies were kept in \u{2068}<b>&\u{2069}.");
    assert_eq!(call.5, Vec::<String>::new());
}

#[tokio::test]
async fn a_notification_right_after_a_restart_is_shown() {
    let bus = TestBus::builder().start_or_fail();
    let (notifications, _answers) = started(&bus, Surroundings::Native).await;
    let mut current = server(&bus, &[], 5).await;
    for _ in 0..30 {
        notifications.show(key("a"), conflict()).await.unwrap();
        current.stop().await;
        current = server(&bus, &[], 5).await;
        notifications.show(key("a"), conflict()).await.unwrap();
        assert_eq!(notify(&current.calls("Notify")[0]).1, 0);
    }
}

#[tokio::test]
async fn a_desktop_without_a_server_is_a_reason_and_a_late_one_is_used() {
    let bus = TestBus::builder().start_or_fail();
    let (notifications, _answers) = started(&bus, Surroundings::Native).await;
    let missing = Unavailable::Missing { service: SERVER };
    let result = notifications.show(key("a"), conflict()).await;
    assert_eq!(result, Err(missing.clone()));
    // Nothing on the screen: nothing to withdraw, and no error.
    notifications.withdraw(key("a")).await.unwrap();
    let _server = server(&bus, &[], 1).await;
    notifications.show(key("a"), conflict()).await.unwrap();

    let (portal, _answers) = started(&bus, Surroundings::Flatpak).await;
    let result = portal.show(key("a"), conflict()).await;
    assert_eq!(result, Err(Unavailable::Missing { service: PORTAL }));
}

#[tokio::test]
async fn hostile_and_silent_servers_are_reasons() {
    for (kind, expected) in [
        ("silent", Unavailable::NotAnswering { service: SERVER }),
        (
            "silent-notify",
            Unavailable::NotAnswering { service: SERVER },
        ),
        ("capabilities", Unavailable::BadAnswer { service: SERVER }),
        ("number", Unavailable::BadAnswer { service: SERVER }),
        ("zero", Unavailable::BadAnswer { service: SERVER }),
        (
            "error",
            Unavailable::Refused {
                service: SERVER,
                error: "org.example.No".to_owned(),
            },
        ),
    ] {
        let bus = TestBus::builder().start_or_fail();
        let _server = Fake::start(&bus, SERVER, move |call| {
            match (member(call).as_str(), kind) {
                (_, "silent") | ("Notify", "silent-notify") => Answer::Silence,
                ("GetCapabilities", "capabilities") => reply(call, &7_u32),
                ("GetCapabilities", _) => reply(call, &vec!["x"; 1000]),
                ("Notify", "number") => reply(call, &"one"),
                ("Notify", "zero") => reply(call, &0_u32),
                _ => refuse(call, "org.example.No"),
            }
        })
        .await;
        let (notifications, _answers) = started(&bus, Surroundings::Native).await;
        let result = notifications.show(key("a"), conflict()).await;
        assert_eq!(result, Err(expected), "{kind}");
    }
}

#[tokio::test]
async fn a_flood_of_signals_holds_nothing_up() {
    let bus = TestBus::builder().start_or_fail();
    let server = server(&bus, &["actions"], 1).await;
    let (notifications, mut answers) = started(&bus, Surroundings::Native).await;
    notifications.show(key("a"), conflict()).await.unwrap();
    for _ in 0..2000 {
        signal(&server.connection, "ActionInvoked", &(1_u32, "default")).await;
    }
    // Nobody read an answer meanwhile.
    notifications.show(key("b"), conflict()).await.unwrap();
    assert_eq!(next(&mut answers).await.key, key("a"));
}

#[tokio::test]
async fn a_stranger_cannot_crowd_out_an_answer() {
    let bus = TestBus::builder().start_or_fail();
    // Its reply to the second notification comes only when the test sends it.
    let numbers = AtomicU32::new(0);
    let server = Fake::start(&bus, SERVER, move |call| match member(call).as_str() {
        "GetCapabilities" => reply(call, &vec!["actions"]),
        "Notify" => match numbers.fetch_add(1, Ordering::Relaxed) {
            0 => reply(call, &1_u32),
            _ => Answer::Silence,
        },
        _ => reply(call, &()),
    })
    .await;
    let (notifications, mut answers) = started(&bus, Surroundings::Native).await;
    notifications.show(key("a"), conflict()).await.unwrap();
    let stranger = bus.connect().await.unwrap();
    let press = async {
        let calls = server.called("Notify", 2).await;
        for _ in 0..500 {
            // Sent straight to us: the bus passes these whatever we asked it for.
            stranger
                .emit_signal(
                    Some(notifications_name(&server).as_str()),
                    SERVER_PATH,
                    SERVER,
                    "ActionInvoked",
                    &(1_u32, "default"),
                )
                .await
                .unwrap();
        }
        settle().await;
        signal(&server.connection, "ActionInvoked", &(1_u32, "button")).await;
        let reply = support::returned(&calls[1], &2_u32);
        server.connection.send(&reply).await.unwrap();
    };
    let (shown, ()) = tokio::join!(notifications.show(key("b"), conflict()), press);
    shown.unwrap();
    let pressed = next(&mut answers).await;
    assert_eq!(pressed, activated("a", Pressed::Button, None));
}

#[tokio::test]
async fn the_close_of_what_was_replaced_does_not_close_the_new_one() {
    let bus = TestBus::builder().start_or_fail();
    // A server that closes the old one, and then shows the new one under its number.
    let server = Fake::start(&bus, SERVER, |call| match member(call).as_str() {
        "GetCapabilities" => reply(call, &vec!["actions"]),
        "Notify" if notify(call).1 != 0 => {
            let closed = Message::signal(SERVER_PATH, SERVER, "NotificationClosed");
            let closed = closed.build(&(7_u32, 3_u32)).unwrap();
            Answer::Send(vec![closed, support::returned(call, &7_u32)])
        }
        _ => reply(call, &7_u32),
    })
    .await;
    let (notifications, mut answers) = started(&bus, Surroundings::Native).await;
    notifications.show(key("a"), conflict()).await.unwrap();
    notifications.show(key("a"), conflict()).await.unwrap();
    settle().await;
    signal(&server.connection, "ActionInvoked", &(7_u32, "default")).await;
    let pressed = next(&mut answers).await;
    assert_eq!(pressed, activated("a", Pressed::Notification, None));
}

#[tokio::test]
async fn only_so_many_stay_on_the_screen() {
    let bus = TestBus::builder().start_or_fail();
    let server = server(&bus, &["actions"], 1).await;
    let (notifications, _answers) = started(&bus, Surroundings::Native).await;
    for number in 0..=MOST_SHOWN {
        let key = key(&format!("k{number}"));
        notifications.show(key, conflict()).await.unwrap();
    }
    let closed = server.calls("CloseNotification");
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0].body().deserialize::<u32>().unwrap(), 1);
}

#[tokio::test]
async fn the_portal_shows_answers_and_withdraws() {
    let bus = TestBus::builder().start_or_fail();
    let first = portal(&bus).await;
    let (notifications, mut answers) = started(&bus, Surroundings::Flatpak).await;
    notifications.show(key("a.1"), conflict()).await.unwrap();
    let calls = first.calls("AddNotification");
    let (id, shown): (String, Options) = calls[0].body().deserialize().unwrap();
    assert_eq!(id, "a.1");
    assert_eq!(
        text(&shown, "body"),
        "Both copies were kept in \u{2068}<b>&\u{2069}."
    );
    assert_eq!(text(&shown, "default-action"), "default");
    let buttons: Vec<Options> = shown["buttons"].try_clone().unwrap().try_into().unwrap();
    assert_eq!(text(&buttons[0], "label"), "Review");
    assert_eq!(text(&buttons[0], "action"), "button");

    // A portal that starts again still knows our keys.
    first.stop().await;
    let second = portal(&bus).await;
    settle().await;
    let invoke = async |id: &str, action: &str, data: Vec<OwnedVariant>| {
        second
            .connection
            .emit_signal(
                None::<&str>,
                PORTAL_PATH,
                PORTAL_INTERFACE,
                "ActionInvoked",
                &(id, action, data),
            )
            .await
            .unwrap();
    };
    let token = HashMap::from([("activation-token", Variant::from("token-2"))]);
    let data = vec![Variant::from(token).try_into_owned().unwrap()];
    invoke("unknown", "default", Vec::new()).await;
    invoke("a.1", "button", data).await;
    let pressed = next(&mut answers).await;
    assert_eq!(pressed, activated("a.1", Pressed::Button, Some("token-2")));

    // One of an earlier run is withdrawn too.
    notifications.withdraw(key("earlier")).await.unwrap();
    let removed = second.calls("RemoveNotification");
    assert_eq!(
        removed[0].body().deserialize::<String>().unwrap(),
        "earlier"
    );
    notifications.withdraw_all().await;
    assert_eq!(second.calls("RemoveNotification").len(), 2);
    invoke("a.1", "default", Vec::new()).await;
    settle().await;
    assert!(answers.try_recv().is_err());
}

#[tokio::test]
async fn the_end_of_the_bus_is_an_answer() {
    let bus = TestBus::builder().start_or_fail();
    let _server = server(&bus, &[], 1).await;
    let (notifications, mut answers) = started(&bus, Surroundings::Native).await;
    notifications.show(key("a"), conflict()).await.unwrap();
    drop(bus);
    assert_eq!(answers.recv().await, None);
    let result = notifications.show(key("a"), conflict()).await;
    assert_eq!(result, Err(Unavailable::BusClosed));
}
