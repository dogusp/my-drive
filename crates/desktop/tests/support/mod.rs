//! A programmable service on a private bus: it owns a name, keeps every call it gets and answers
//! each as the test says, with any body at all, or not. Nothing here reaches the user's session.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_panics_doc,
    dead_code,
    unreachable_pub,
    reason = "integration tests and their helpers: a panic is how a test fails, and each test \
              uses its own part of this module"
)]

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::StreamExt as _;
use my_drive_test_bus::TestBus;
use zbus::{
    Connection, MessageStream,
    message::{Message, Type},
};

/// How a call is answered.
pub enum Answer {
    /// With these messages, in this order.
    Send(Vec<Message>),
    /// Never.
    Silence,
}

/// Answers `call` with `body`.
pub fn reply<B>(call: &Message, body: &B) -> Answer
where
    B: zbus::export::serde::Serialize + zbus::DynamicType,
{
    Answer::Send(vec![returned(call, body)])
}

/// The reply to `call`.
pub fn returned<B>(call: &Message, body: &B) -> Message
where
    B: zbus::export::serde::Serialize + zbus::DynamicType,
{
    Message::method_return(&call.header()).build(body).unwrap()
}

/// Answers `call` with the error `name`.
pub fn refuse(call: &Message, name: &str) -> Answer {
    let error = Message::error(&call.header(), name);
    Answer::Send(vec![error.build(&("refused by the test",)).unwrap()])
}

/// Answers a portal request with `code` and `results`, on the path its options ask for.
pub fn respond<B>(call: &Message, options: &Options, code: u32, results: B) -> Answer
where
    B: zbus::export::serde::Serialize + zbus::Type,
{
    let path = request_path(call, options);
    let handle = zbus::OwnedObjectPath::try_from(path.as_str()).unwrap();
    let response = response(call, &path, code, results);
    Answer::Send(vec![returned(call, &handle), response])
}

/// The path the options of a portal request ask for.
pub fn request_path(call: &Message, options: &Options) -> String {
    let sender = call.header().sender().unwrap().to_string();
    let token = text(options, "handle_token");
    format!(
        "/org/freedesktop/portal/desktop/request/{}/{token}",
        sender.trim_start_matches(':').replace('.', "_")
    )
}

/// The response to the portal request `call`, on `path`.
pub fn response<B>(call: &Message, path: &str, code: u32, results: B) -> Message
where
    B: zbus::export::serde::Serialize + zbus::Type,
{
    let sender = call.header().sender().unwrap().to_string();
    Message::signal(path, "org.freedesktop.portal.Request", "Response")
        .destination(sender.as_str())
        .build(&(code, results))
        .unwrap()
}

/// The options of a call.
pub type Options = std::collections::HashMap<String, zbus::OwnedVariant>;

/// The text `name` in `options`.
pub fn text(options: &Options, name: &str) -> String {
    String::try_from(options[name].try_clone().unwrap()).unwrap()
}

/// The yes or no `name` in `options`.
pub fn flag(options: &Options, name: &str) -> bool {
    bool::try_from(options[name].try_clone().unwrap()).unwrap()
}

/// A service made for a test.
pub struct Fake {
    pub connection: Connection,
    calls: Arc<Mutex<Vec<Message>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Fake {
    /// Owns `name` and answers its calls with `answer`.
    pub async fn start(
        bus: &TestBus,
        name: &str,
        answer: impl Fn(&Message) -> Answer + Send + 'static,
    ) -> Self {
        let connection = bus.connect().await.unwrap();
        let mut messages = MessageStream::from(&connection);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let (kept, sender) = (Arc::clone(&calls), connection.clone());
        let task = tokio::spawn(async move {
            while let Some(Ok(message)) = messages.next().await {
                if message.message_type() != Type::MethodCall {
                    continue;
                }
                kept.lock().unwrap().push(message.clone());
                if let Answer::Send(answers) = answer(&message) {
                    for answer in answers {
                        if sender.send(&answer).await.is_err() {
                            return;
                        }
                    }
                }
            }
        });
        connection.request_name(name).await.unwrap();
        Self {
            connection,
            calls,
            task,
        }
    }

    /// The calls of `member` so far.
    pub fn calls(&self, member: &str) -> Vec<Message> {
        let calls = self.calls.lock().unwrap();
        let named = |call: &&Message| call.header().member().unwrap() == member;
        calls.iter().filter(named).cloned().collect()
    }

    /// Waits until `member` was called `count` times, and returns those calls.
    pub async fn called(&self, member: &str, count: usize) -> Vec<Message> {
        eventually(|| self.calls(member).len() >= count).await;
        let calls = self.calls(member);
        assert_eq!(calls.len(), count, "calls of {member}");
        calls
    }

    /// Leaves the bus, as a service that quits.
    pub async fn stop(self) {
        self.task.abort();
        self.connection.close().await.unwrap();
    }
}

/// The member of a call.
pub fn member(call: &Message) -> String {
    call.header().member().unwrap().to_string()
}

/// Waits until `check` holds, for at most ten seconds.
pub async fn eventually(mut check: impl FnMut() -> bool) {
    for _ in 0..500 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the condition did not hold within ten seconds");
}

/// The next value of a channel, within ten seconds.
pub async fn next<T>(receiver: &mut tokio::sync::mpsc::Receiver<T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), receiver.recv())
        .await
        .expect("nothing came within ten seconds")
        .expect("the channel is closed")
}

/// Waits until a watched value fulfils `check`, for at most ten seconds.
pub async fn until<T>(receiver: &mut tokio::sync::watch::Receiver<T>, check: impl Fn(&T) -> bool)
where
    T: std::fmt::Debug,
{
    let waited = tokio::time::timeout(Duration::from_secs(10), receiver.wait_for(|v| check(v)))
        .await
        .map(|value| value.map(drop));
    assert!(waited.is_ok(), "still {:?}", *receiver.borrow());
}

/// Long enough for a message to be read and followed, for tests that nothing happens.
pub async fn settle() {
    tokio::time::sleep(Duration::from_millis(400)).await;
}
