//! The program itself, run as a user runs it, against the daemon's own D-Bus interface with a
//! fake core behind it, on a private bus. Nothing here reaches the user's session bus.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

use std::{path::PathBuf, process::Output, sync::Arc, time::Duration};

use my_drive_ipc::{
    About, CallerPolicy, DEVELOPMENT_VARIABLE, DaemonInterface, serve,
    testing::{FakeAccount, FakeBackend, FakeState, FakeTree},
    types::{
        AccountDetails, AccountKind, AccountState, AccountStatus, AccountStorage, AccountSummary,
        FolderContents, FolderTreeStatus, RemoteFolderPage, RemoteSubfolder, StorageLevel,
        TreeProblem,
    },
};
use my_drive_test_bus::TestBus;
use serde_json::Value;

const PROGRAM: &str = env!("CARGO_BIN_EXE_my-drive-cli");

fn account(n: u8, name: &str, email: &str) -> FakeAccount {
    FakeAccount {
        summary: AccountSummary {
            id: format!("{n:032x}"),
            name: name.to_owned(),
            provider: "onedrive".to_owned(),
            kind: AccountKind::Personal,
            email: email.to_owned(),
            state: AccountState::SetupNotFinished,
            setup_finished: false,
        },
        status: AccountStatus {
            state: AccountState::SetupNotFinished,
            reason: None,
            email: email.to_owned(),
        },
        storage: AccountStorage {
            used: None,
            total: None,
            level: StorageLevel::Normal,
            updated_at: None,
            checking: false,
            last_error: None,
        },
        details: AccountDetails {
            client_id: String::new(),
            builtin_client_id: true,
        },
    }
}

fn contents(folders: u64, files: u64, bytes: u64) -> FolderContents {
    FolderContents {
        folders,
        files,
        bytes,
    }
}

fn sub(id: &str, name: &str, has_subfolders: bool, bytes: u64) -> RemoteSubfolder {
    RemoteSubfolder {
        id: id.to_owned(),
        name: name.to_owned(),
        has_subfolders,
        excluded: false,
        contents: Some(contents(u64::from(has_subfolders), 1, bytes)),
    }
}

/// Documents with Work in it, Pictures, and a name that would clear the screen and turn the text
/// around.
fn tree() -> FakeTree {
    let page = |id: &str, path: &[&str], subfolders| RemoteFolderPage {
        id: id.to_owned(),
        path: path.iter().map(|&name| name.to_owned()).collect(),
        contents: Some(contents(4, 5, 4096)),
        subfolders,
        ..RemoteFolderPage::default()
    };
    FakeTree {
        status: FolderTreeStatus {
            complete: true,
            up_to_date: true,
            revision: 7,
            ..FolderTreeStatus::default()
        },
        folders: vec![
            page(
                "ROOT",
                &[],
                vec![
                    sub("DOC", "Documents", true, 2048),
                    RemoteSubfolder {
                        excluded: true,
                        ..sub("PIC", "Pictures", false, 1_258_291)
                    },
                    sub("BAD", "x\u{1b}[2J\u{202e}y\nz", false, 0),
                ],
            ),
            page("DOC", &["Documents"], vec![sub("WORK", "Work", false, 12)]),
        ],
        ..FakeTree::default()
    }
}

struct World {
    bus: TestBus,
    fake: Arc<FakeBackend>,
    _daemon: zbus::Connection,
}

impl World {
    /// A daemon with `accounts` and [`tree`], which takes `own` for its own programs.
    async fn trusting(accounts: Vec<FakeAccount>, own: &str) -> Self {
        let bus = TestBus::builder().start_or_fail();
        let daemon = bus.connect().await.unwrap();
        let fake = Arc::new(FakeBackend::new(FakeState {
            accounts,
            tree: tree(),
            ..FakeState::default()
        }));
        let about = About {
            version: "1".to_owned(),
            redirect_uri: "http://localhost".to_owned(),
        };
        let own = std::fs::canonicalize(own).unwrap();
        let interface = DaemonInterface::new(about, fake.clone(), CallerPolicy::trusting([own]));
        std::mem::forget(serve(&daemon, interface).await.unwrap());
        Self {
            bus,
            fake,
            _daemon: daemon,
        }
    }

    async fn new(accounts: Vec<FakeAccount>) -> Self {
        Self::trusting(accounts, PROGRAM).await
    }

    async fn run(&self, arguments: &[&str]) -> Ran {
        run(&self.bus, arguments, true).await
    }
}

struct Ran {
    code: i32,
    out: String,
    err: String,
}

/// Runs the program on `bus`, which is also its system bus: never the real one.
async fn run(bus: &TestBus, arguments: &[&str], unchecked: bool) -> Ran {
    let mut command = bus.command(PathBuf::from(PROGRAM));
    command
        .args(arguments)
        .env("DBUS_SYSTEM_BUS_ADDRESS", bus.address())
        .env_remove("MY_DRIVE_LOG")
        // A machine without a desktop.
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove(DEVELOPMENT_VARIABLE);
    if unchecked {
        command.env(DEVELOPMENT_VARIABLE, "1");
    }
    let Output {
        status,
        stdout,
        stderr,
    } = tokio::time::timeout(
        Duration::from_secs(40),
        tokio::process::Command::from(command).output(),
    )
    .await
    .unwrap()
    .unwrap();
    Ran {
        code: status.code().unwrap(),
        out: String::from_utf8(stdout).unwrap(),
        err: String::from_utf8(stderr).unwrap(),
    }
}

fn one() -> Vec<FakeAccount> {
    vec![account(1, "Personal", "ada@example.com")]
}

fn two() -> Vec<FakeAccount> {
    let mut accounts = one();
    accounts.push(account(2, "Contoso", "ada@contoso.example"));
    accounts
}

#[tokio::test(flavor = "multi_thread")]
async fn the_top_level_is_shown_with_dangerous_names_escaped() {
    let world = World::new(one()).await;
    let ran = world.run(&["folders"]).await;
    assert_eq!((ran.code, ran.err.as_str()), (0, ""), "{}", ran.out);
    let lines: Vec<&str> = ran.out.lines().collect();
    assert_eq!(
        lines,
        [
            "    SIZE     FILES  FOLDER",
            "    4 KB         5  /",
            "    2 KB         1    Documents",
            "  1.2 MB         1    Pictures  (not kept)",
            "     0 B         1    x\\u{1b}[2J\\u{202e}y\\nz",
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_path_and_a_depth_are_followed() {
    let world = World::new(two()).await;
    let ran = world.run(&["folders", "contoso", "--depth", "2"]).await;
    assert_eq!(ran.code, 0, "{}", ran.err);
    assert!(ran.out.contains("    Documents\n"), "{}", ran.out);
    assert!(ran.out.contains("      Work\n"), "{}", ran.out);
    for account in ["ADA@example.com", "Personal", &format!("{:032x}", 1)] {
        let ran = world.run(&["folders", account, "Documents"]).await;
        assert_eq!(ran.code, 0, "{}", ran.err);
        assert!(ran.out.contains("  /Documents\n"), "{}", ran.out);
        assert!(!ran.out.contains("Pictures"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn json_holds_the_names_as_they_are() {
    let world = World::new(one()).await;
    let ran = world.run(&["folders", "--json", "--depth", "9"]).await;
    assert_eq!((ran.code, ran.err.as_str()), (0, ""));
    assert!(!ran.out.contains(['\u{1b}', '\u{202e}']));
    let shown: Value = serde_json::from_str(&ran.out).unwrap();
    assert_eq!(shown["status"]["complete"], true);
    assert_eq!(shown["folder"]["contents"]["bytes"], 4096);
    let folders = shown["folders"].as_array().unwrap();
    let paths: Vec<String> = folders
        .iter()
        .map(|folder| folder["path"].to_string())
        .collect();
    assert_eq!(paths.len(), 4);
    assert_eq!(folders[1]["path"], serde_json::json!(["Documents", "Work"]));
    assert_eq!(folders[3]["path"][0], "x\u{1b}[2J\u{202e}y\nz");

    let ran = world.run(&["accounts", "--json"]).await;
    let shown: Value = serde_json::from_str(&ran.out).unwrap();
    assert_eq!(shown["accounts"][0]["email"], "ada@example.com");
    assert_eq!(shown["accounts"][0]["state"], "setup_not_finished");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_folder_is_shown_whole() {
    let world = World::new(one()).await;
    world.fake.state().tree.folders[0].subfolders = (0..1201)
        .map(|n| sub(&format!("ID{n:05}"), &format!("F{n:05}"), false, 1))
        .collect();
    let ran = world.run(&["folders"]).await;
    assert_eq!(ran.code, 0, "{}", ran.err);
    assert_eq!(ran.out.lines().count(), 1203);
    assert!(ran.out.ends_with("F01200\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_not_there_is_said_with_its_status() {
    let world = World::new(two()).await;
    let ran = world.run(&["folders"]).await;
    assert_eq!(ran.code, 2);
    assert!(ran.err.contains("Personal") && ran.err.contains("Contoso"));
    let ran = world.run(&["folders", "nobody\u{1b}"]).await;
    assert_eq!(ran.code, 4);
    assert!(ran.err.contains("nobody\\u{1b}"), "{}", ran.err);
    let ran = world.run(&["folders", "Personal", "/Nowhere"]).await;
    assert_eq!((ran.code, ran.out.as_str()), (4, ""));
    assert!(
        ran.err.contains("there is no folder /Nowhere"),
        "{}",
        ran.err
    );
    let ran = world.run(&["fetch"]).await;
    assert_eq!(ran.code, 2);
    assert!(ran.err.contains("--help"), "{}", ran.err);

    let nobody = World::new(Vec::new()).await;
    assert_eq!(nobody.run(&["folders"]).await.code, 4);
    let ran = nobody.run(&["accounts"]).await;
    assert_eq!((ran.code, ran.out.as_str()), (0, ""));
    assert!(ran.err.contains("No accounts yet"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tree_that_is_not_whole_says_so() {
    let world = World::new(one()).await;
    {
        let mut state = world.fake.state();
        state.tree.status.complete = false;
        state.tree.status.up_to_date = false;
        state.tree.status.problem = Some(TreeProblem::Offline);
        for folder in &mut state.tree.folders {
            folder.contents = None;
            for subfolder in &mut folder.subfolders {
                subfolder.contents = None;
            }
        }
    }
    let ran = world.run(&["folders"]).await;
    assert_eq!(ran.code, 0);
    assert!(
        ran.out.contains("       …         …    Documents\n"),
        "{}",
        ran.out
    );
    assert!(
        ran.err.contains("hasn't been read whole yet"),
        "{}",
        ran.err
    );
    assert!(ran.err.contains("can't be reached"), "{}", ran.err);

    world.fake.state().tree.folders.clear();
    let ran = world.run(&["folders"]).await;
    assert_eq!((ran.code, ran.out.as_str()), (5, ""));
    assert!(ran.err.contains("can't be reached"), "{}", ran.err);
}

/// A tree being written is asked for again, for a while.
#[tokio::test(flavor = "multi_thread")]
async fn a_busy_daemon_is_asked_again_but_not_for_ever() {
    let world = World::new(one()).await;
    world.fake.state().tree.busy = 2;
    let ran = world.run(&["folders"]).await;
    assert_eq!((ran.code, ran.err.as_str()), (0, ""));
    assert!(ran.out.contains("Documents"), "{}", ran.out);
    assert_eq!(world.fake.state().tree.busy, 0);

    world.fake.state().tree.busy = 1000;
    let ran = world.run(&["folders"]).await;
    assert_eq!((ran.code, ran.out.as_str()), (1, ""));
    assert!(ran.err.contains("being written"), "{}", ran.err);
    assert_eq!(world.fake.state().tree.busy, 990);
}

/// The program that owns the daemon's name is checked as the window checks it: here nothing
/// vouches for it, and nothing is asked of it.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_that_is_not_the_daemon_is_refused() {
    let world = World::new(one()).await;
    for arguments in [&["accounts"][..], &["folders"]] {
        let ran = run(&world.bus, arguments, false).await;
        assert_eq!((ran.code, ran.out.as_str()), (3, ""), "{}", ran.err);
        assert!(
            ran.err.contains("not taken for the my-drive daemon"),
            "{}",
            ran.err
        );
    }
    assert_eq!(world.fake.state().calls, Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn no_daemon_and_no_bus_have_their_own_status() {
    let bus = TestBus::builder().start_or_fail();
    let ran = run(&bus, &["accounts"], true).await;
    assert_eq!(ran.code, 3, "{}", ran.err);
    assert!(ran.err.contains("not running"), "{}", ran.err);
    let mut command = bus.command(PathBuf::from(PROGRAM));
    let output = command
        .arg("accounts")
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent/bus")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
}

/// The daemon decides who is its own command line; to another copy it gives no folder names.
#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_that_does_not_know_the_program_gives_no_folders() {
    let world = World::trusting(one(), "/proc/self/exe").await;
    assert_eq!(world.run(&["accounts"]).await.code, 0);
    let ran = world.run(&["folders"]).await;
    assert_eq!((ran.code, ran.out.as_str()), (1, ""));
    assert!(ran.err.contains("my-drive"), "{}", ran.err);
}

/// `my-drive-cli folders | head`: a reader that has seen enough is no failure.
#[tokio::test(flavor = "multi_thread")]
async fn a_closed_output_is_no_failure() {
    let world = World::new(one()).await;
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let mut command = world.bus.command(PathBuf::from(PROGRAM));
    command
        .arg("folders")
        .env(DEVELOPMENT_VARIABLE, "1")
        .stdout(writer)
        .stderr(std::process::Stdio::piped());
    let output = tokio::process::Command::from(command)
        .output()
        .await
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("write"));
}
