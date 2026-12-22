//! `FileManager` against a fake OpenURI portal and a fake file manager on a private bus.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

mod support;

use std::{
    collections::HashMap,
    fs::File,
    os::{
        fd::{AsRawFd as _, OwnedFd},
        unix::fs::{MetadataExt as _, PermissionsExt as _},
    },
    path::Path,
    time::Duration,
};

use my_drive_desktop::{
    ActivationToken, PortalFailure, Surroundings, Unavailable,
    files::{FileManager, NotShown, ShownBy},
};
use my_drive_test_bus::TestBus;
use rustix::fs::{Access, Mode, OFlags, access};
use support::{
    Answer, Fake, Options, flag, refuse, reply, request_path, respond, response, returned, settle,
    text,
};
use zbus::message::Message;

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const MANAGER: &str = "org.freedesktop.FileManager1";
const TIMEOUT: Duration = Duration::from_secs(1);

type Request = (String, zbus::OwnedFd, Options);
type Results = HashMap<&'static str, zbus::Variant<'static>>;

/// Whether the portal takes `fd` from an app in a sandbox, as xdg-desktop-portal 1.22.2 decides
/// (`xdp_app_info_get_path_for_fd`, and `handle_open_in_thread_func` without `writable`).
fn takes(fd: &OwnedFd) -> bool {
    let flags = rustix::fs::fcntl_getfl(fd).unwrap();
    if flags.contains(OFlags::PATH) {
        let path = format!("/proc/self/fd/{}", fd.as_raw_fd());
        !flags.contains(OFlags::NOFOLLOW) && access(path, Access::WRITE_OK).is_err()
    } else {
        flags & OFlags::ACCMODE == OFlags::RDONLY
    }
}

/// A portal that responds with `code` to what it takes, and with 2 to what it does not.
async fn portal(bus: &TestBus, code: u32) -> Fake {
    Fake::start(bus, PORTAL, move |call| {
        let (_, fd, options): Request = call.body().deserialize().unwrap();
        let code = if takes(&fd.into()) { code } else { 2 };
        respond(call, &options, code, Results::new())
    })
    .await
}

async fn files(bus: &TestBus, surroundings: Surroundings) -> FileManager {
    FileManager::new(bus.connect().await.unwrap(), surroundings).with_timeouts(TIMEOUT, TIMEOUT)
}

fn open(path: &Path) -> OwnedFd {
    File::open(path).unwrap().into()
}

/// As the engine opens things inside a sync root: without following a link, and not for reading.
fn open_path(path: &Path) -> OwnedFd {
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    rustix::fs::open(path, flags, Mode::empty()).unwrap()
}

/// The device and inode of what a portal call was given.
fn given(call: &Message) -> (u64, u64) {
    let (_, fd, _): Request = call.body().deserialize().unwrap();
    let got = File::from(OwnedFd::from(fd)).metadata().unwrap();
    (got.dev(), got.ino())
}

fn identity(path: &Path) -> (u64, u64) {
    let found = std::fs::symlink_metadata(path).unwrap();
    (found.dev(), found.ino())
}

#[tokio::test]
async fn whatever_the_caller_opened_the_portal_can_take() {
    let bus = TestBus::builder().start_or_fail();
    let portal = portal(&bus, 0).await;
    let files = files(&bus, Surroundings::Flatpak).await;
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path();
    let file = root.join("a.txt");
    std::fs::write(&file, "").unwrap();
    let plain = OFlags::PATH | OFlags::CLOEXEC;
    let plain = rustix::fs::open(root, plain, Mode::empty()).unwrap();
    for folder in [plain, open_path(root), open(root)] {
        let shown = files.open_folder(folder, None).await;
        assert_eq!(shown.unwrap(), ShownBy::Portal);
    }
    let writable: OwnedFd = File::options()
        .read(true)
        .write(true)
        .open(&file)
        .unwrap()
        .into();
    for item in [open_path(&file), open(&file), writable] {
        let shown = files.show_in_folder(item, open_path(root), None).await;
        assert_eq!(shown.unwrap(), ShownBy::Portal);
    }
    let shown = files
        .show_in_folder(open_path(root), open_path(root), None)
        .await;
    assert_eq!(shown.unwrap(), ShownBy::Portal);
    let opened = portal.calls("OpenFile");
    assert_eq!(opened.len(), 3);
    assert!(opened.iter().all(|call| given(call) == identity(root)));
    let shown = portal.calls("OpenDirectory");
    assert_eq!(shown.len(), 4);
    assert!(shown[..3].iter().all(|call| given(call) == identity(&file)));
}

#[tokio::test]
async fn what_cannot_be_opened_is_shown_by_its_folder() {
    let bus = TestBus::builder().start_or_fail();
    let portal = portal(&bus, 0).await;
    let files = files(&bus, Surroundings::Flatpak).await;
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path();
    std::os::unix::fs::symlink("nowhere", root.join("link")).unwrap();
    let pipe = rustix::fs::FileType::Fifo;
    rustix::fs::mknodat(
        rustix::fs::CWD,
        root.join("pipe"),
        pipe,
        Mode::RUSR | Mode::WUSR,
        0,
    )
    .unwrap();
    // Held open, so that opening it again, which is wrong, is seen below instead of waiting.
    let _pipe = File::options()
        .read(true)
        .write(true)
        .open(root.join("pipe"))
        .unwrap();
    let mut items = vec!["link", "pipe"];
    std::fs::write(root.join("secret"), "").unwrap();
    let none = std::fs::Permissions::from_mode(0o000);
    std::fs::set_permissions(root.join("secret"), none).unwrap();
    // To root nothing is unreadable (a CI container).
    if File::open(root.join("secret")).is_err() {
        items.push("secret");
    }
    for (count, name) in items.iter().enumerate() {
        let item = open_path(&root.join(name));
        let shown = files.show_in_folder(item, open_path(root), None).await;
        assert_eq!(shown.unwrap(), ShownBy::Portal, "{name}");
        let calls = portal.calls("OpenFile");
        assert_eq!(calls.len(), count + 1, "{name}");
        assert_eq!(given(&calls[count]), identity(root), "{name}");
    }
    assert!(portal.calls("OpenDirectory").is_empty());
}

#[tokio::test]
async fn only_the_response_to_the_request_itself_counts() {
    // The portal's own failure of another request, before or after its reply to ours.
    for early in [true, false] {
        let bus = TestBus::builder().start_or_fail();
        let portal = Fake::start(&bus, PORTAL, move |call| {
            let (_, _, options): Request = call.body().deserialize().unwrap();
            let handle = zbus::OwnedObjectPath::try_from(request_path(call, &options)).unwrap();
            let other = "/org/freedesktop/portal/desktop/request/1_1/other";
            let other = response(call, other, 2, Results::new());
            let reply = returned(call, &handle);
            Answer::Send(if early {
                vec![other, reply]
            } else {
                vec![reply, other]
            })
        })
        .await;
        let files = files(&bus, Surroundings::Flatpak).await;
        let folder = tempfile::tempdir().unwrap();
        let answer = async {
            let calls = portal.called("OpenFile", 1).await;
            settle().await;
            let (_, _, options): Request = calls[0].body().deserialize().unwrap();
            let path = request_path(&calls[0], &options);
            let own = response(&calls[0], &path, 0, Results::new());
            portal.connection.send(&own).await.unwrap();
        };
        let opening = files.open_folder(open(folder.path()), None);
        let (shown, ()) = tokio::join!(opening, answer);
        assert_eq!(shown.unwrap(), ShownBy::Portal, "{early}");
    }
}

#[tokio::test]
async fn strangers_cannot_crowd_out_an_early_response() {
    let bus = TestBus::builder().start_or_fail();
    let portal = Fake::start(&bus, PORTAL, |_| Answer::Silence).await;
    let files = files(&bus, Surroundings::Flatpak).await;
    let folder = tempfile::tempdir().unwrap();
    let stranger = bus.connect().await.unwrap();
    let answer = async {
        let calls = portal.called("OpenFile", 1).await;
        let (_, _, options): Request = calls[0].body().deserialize().unwrap();
        let path = request_path(&calls[0], &options);
        for _ in 0..300 {
            let noise = response(&calls[0], "/org/example/request", 1, Results::new());
            stranger.send(&noise).await.unwrap();
        }
        // A round trip: the bus has handed all of it on.
        stranger.request_name("org.example.Done").await.unwrap();
        let own = response(&calls[0], &path, 0, Results::new());
        portal.connection.send(&own).await.unwrap();
        let handle = zbus::OwnedObjectPath::try_from(path.as_str()).unwrap();
        let reply = returned(&calls[0], &handle);
        portal.connection.send(&reply).await.unwrap();
    };
    let opening = files.open_folder(open(folder.path()), None);
    let (shown, ()) = tokio::join!(opening, answer);
    assert_eq!(shown.unwrap(), ShownBy::Portal);
}

#[tokio::test]
async fn the_portal_gets_the_open_file_itself() {
    let bus = TestBus::builder().start_or_fail();
    let portal = portal(&bus, 0).await;
    let files = files(&bus, Surroundings::Flatpak).await;
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("a.txt");
    std::fs::write(&file, "").unwrap();
    let token = ActivationToken::new("token-1");
    let shown = files.open_folder(open(folder.path()), token.as_ref()).await;
    assert_eq!(shown.unwrap(), ShownBy::Portal);
    let shown = files
        .show_in_folder(open(&file), open(folder.path()), None)
        .await;
    assert_eq!(shown.unwrap(), ShownBy::Portal);

    for (method, path) in [
        ("OpenFile", folder.path()),
        ("OpenDirectory", file.as_path()),
    ] {
        let calls = portal.calls(method);
        assert_eq!(calls.len(), 1);
        let (_, fd, options): Request = calls[0].body().deserialize().unwrap();
        let got = File::from(OwnedFd::from(fd)).metadata().unwrap();
        let sent = std::fs::metadata(path).unwrap();
        assert_eq!((got.dev(), got.ino()), (sent.dev(), sent.ino()));
        if method == "OpenFile" {
            assert_eq!(text(&options, "activation_token"), "token-1");
            assert!(!flag(&options, "ask"));
        } else {
            assert!(!options.contains_key("activation_token"));
        }
    }
}

#[tokio::test]
async fn a_file_is_never_opened() {
    let bus = TestBus::builder().start_or_fail();
    let portal = portal(&bus, 0).await;
    let files = files(&bus, Surroundings::Native).await;
    let file = tempfile::NamedTempFile::new().unwrap();
    let result = files.open_folder(open(file.path()), None).await;
    assert!(matches!(result, Err(NotShown::NotAFolder)), "{result:?}");
    assert!(portal.calls("OpenFile").is_empty());
}

#[tokio::test]
async fn without_a_portal_the_file_manager_is_asked_by_address() {
    let bus = TestBus::builder().start_or_fail();
    let manager = Fake::start(&bus, MANAGER, |call| reply(call, &())).await;
    let files = files(&bus, Surroundings::Native).await;
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().canonicalize().unwrap().join("50% ü");
    std::fs::create_dir(&path).unwrap();
    let token = ActivationToken::new("token-1");
    let shown = files.open_folder(open(&path), token.as_ref()).await;
    assert_eq!(shown.unwrap(), ShownBy::FileManager);
    let shown = files
        .show_in_folder(open(&path), open(folder.path()), None)
        .await;
    assert_eq!(shown.unwrap(), ShownBy::FileManager);
    for (method, startup_id) in [("ShowFolders", "token-1"), ("ShowItems", "")] {
        let calls = manager.calls(method);
        let (addresses, id): (Vec<String>, String) = calls[0].body().deserialize().unwrap();
        assert_eq!(addresses.len(), 1);
        assert!(addresses[0].starts_with("file:///"), "{addresses:?}");
        assert!(addresses[0].ends_with("/50%25%20%C3%BC"), "{addresses:?}");
        assert_eq!(id, startup_id);
    }
}

#[tokio::test]
async fn the_users_no_and_a_slow_portal_are_followed_by_nothing() {
    let folder = tempfile::tempdir().unwrap();
    let bus = TestBus::builder().start_or_fail();
    let manager = Fake::start(&bus, MANAGER, |call| reply(call, &())).await;
    let files = files(&bus, Surroundings::Native).await;
    let closed = portal(&bus, 1).await;
    let result = files.open_folder(open(folder.path()), None).await;
    assert!(matches!(result, Err(NotShown::Cancelled)), "{result:?}");
    closed.stop().await;
    let _slow = Fake::start(&bus, PORTAL, |call| {
        let path = zbus::OwnedObjectPath::try_from("/org/example/request").unwrap();
        reply(call, &path)
    })
    .await;
    let result = files.open_folder(open(folder.path()), None).await;
    assert!(
        matches!(result, Err(NotShown::PortalTimedOut)),
        "{result:?}"
    );
    assert!(manager.calls("ShowFolders").is_empty());
}

#[tokio::test]
async fn every_failure_has_its_reasons() {
    let folder = tempfile::tempdir().unwrap();
    let bus = TestBus::builder().start_or_fail();
    let native = files(&bus, Surroundings::Native).await;
    let result = native.open_folder(open(folder.path()), None).await;
    assert!(
        matches!(
            result,
            Err(NotShown::Failed {
                portal: PortalFailure::Absent(_),
                file_manager: Some(Unavailable::Missing { .. }),
            })
        ),
        "{result:?}"
    );
    let _portal = Fake::start(&bus, PORTAL, |call| refuse(call, "org.example.No")).await;
    let _manager = Fake::start(&bus, MANAGER, |_| Answer::Silence).await;
    let result = native.open_folder(open(folder.path()), None).await;
    assert!(
        matches!(
            result,
            Err(NotShown::Failed {
                portal: PortalFailure::Refused(_),
                file_manager: Some(Unavailable::NotAnswering { .. }),
            })
        ),
        "{result:?}"
    );
    // In the Flatpak only the portal is asked.
    let sandboxed = files(&bus, Surroundings::Flatpak).await;
    let result = sandboxed.open_folder(open(folder.path()), None).await;
    assert!(
        matches!(
            result,
            Err(NotShown::Failed {
                file_manager: None,
                ..
            })
        ),
        "{result:?}"
    );
}
