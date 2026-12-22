//! The account's folder tree: read from a fake Graph into the account's state database, shown
//! through the interface's calls, and what happens when the feed, the database or the account
//! ends in the middle of it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

mod common;

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use common::{
    Account, Daemon, DeltaReply, ItemReply, QuotaAnswer, Unwritable, World, caller, deleted,
    eventually, file, folder, root,
};
use my_drive_core::Core;
use my_drive_ipc::{
    Backend as _, DaemonError, Event,
    types::{
        FindResult, FolderContents, FolderTreeStatus, FolderTreeSummary, Page, RemoteFolderPage,
        SignOutResult, SignOutStep, TreeNotice, TreeProblem, UnusableReason, WhenStoreUnreachable,
    },
};
use my_drive_state::{AccountKey, DriveId, Error as StateError, Fate, ItemId, OpenEvent, Store};
use my_drive_test_bus::keyring::{FakePrompter, KeyringState, PromptAnswer};

async fn world() -> World {
    World::new(Some(KeyringState::Unlocked)).await
}

/// Signs `account` in; its feed starts.
async fn add(world: &World, daemon: &mut Daemon, account: Account) -> String {
    world.microsoft.script(|script| script.sign_in_as = account);
    let id = daemon
        .core
        .begin_sign_in(caller(1), "onedrive".to_owned(), None)
        .await
        .unwrap();
    daemon.events.sign_in(&id).await.1.unwrap()
}

async fn status(core: &Core, id: &str) -> FolderTreeStatus {
    core.folder_tree_status(id.to_owned()).await.unwrap()
}

/// Waits until the tree's status is as `accept` wants, and returns it.
async fn until(
    core: &Core,
    id: &str,
    accept: impl Fn(&FolderTreeStatus) -> bool,
) -> FolderTreeStatus {
    let deadline = Instant::now() + common::WAIT;
    loop {
        let status = status(core, id).await;
        if accept(&status) {
            return status;
        }
        assert!(Instant::now() < deadline, "still {status:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Waits until a round ended well.
async fn read_whole(core: &Core, id: &str) -> FolderTreeStatus {
    until(core, id, |status| {
        status.checked_at.is_some() && status.up_to_date && !status.reading
    })
    .await
}

async fn list(core: &Core, id: &str, folder: Option<&str>) -> RemoteFolderPage {
    core.list_remote_folders(id.to_owned(), folder.map(str::to_owned), None, 500)
        .await
        .unwrap()
}

fn names(page: &RemoteFolderPage) -> Vec<&str> {
    page.subfolders
        .iter()
        .map(|folder| folder.name.as_str())
        .collect()
}

fn tokens(world: &World) -> Vec<String> {
    world.microsoft.script(|script| {
        script
            .delta_requests
            .iter()
            .map(|(_, token)| token.clone())
            .collect()
    })
}

fn databases(world: &World) -> PathBuf {
    world.state_folder().join("state")
}

/// The files of account `id` among the state databases.
fn files_of(world: &World, id: &str) -> Vec<String> {
    let Ok(folder) = std::fs::read_dir(databases(world)) else {
        return Vec::new();
    };
    folder
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.contains(id))
        .collect()
}

/// The database file of account `id`.
fn database(world: &World, id: &str) -> PathBuf {
    let name = files_of(world, id)
        .into_iter()
        .find(|name| {
            !["-wal", "-shm", ".lock"]
                .iter()
                .any(|end| name.ends_with(end))
        })
        .unwrap();
    databases(world).join(name)
}

fn remove_database(path: &Path) {
    std::fs::remove_file(path).unwrap();
    for end in ["-wal", "-shm"] {
        let mut beside = path.as_os_str().to_owned();
        beside.push(end);
        let _ = std::fs::remove_file(beside);
    }
}

/// A small drive in two pages: Documents (with Work in it) and Pictures.
fn small_drive(world: &World) {
    world.microsoft.script(|script| {
        script.delta.insert(
            "",
            DeltaReply::Next(
                vec![
                    root(),
                    folder("DOC", "ROOT", "Documents"),
                    file("F1", "DOC", "a.txt", 100),
                    folder("PIC", "ROOT", "Pictures"),
                ],
                "two",
            ),
        );
        script.delta.insert(
            "two",
            DeltaReply::Last(
                vec![
                    folder("WORK", "DOC", "Work"),
                    file("F2", "WORK", "b.txt", 1000),
                    file("F3", "ROOT", "c.txt", 7),
                ],
                "after",
            ),
        );
    });
}

/// What a test does to a state database while the daemon is stopped.
type Damage<'a> = Box<dyn Fn() + 'a>;

fn is_error(result: &Result<impl std::fmt::Debug, DaemonError>, name: &str) {
    let text = format!("{result:?}");
    assert!(text.starts_with(&format!("Err({name}(")), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drive_is_listed_page_by_page_and_shown_level_by_level() {
    let world = world().await;
    small_drive(&world);
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    let core = daemon.core.clone();
    let status = read_whole(&core, &id).await;
    assert!(status.complete && status.revision > 0, "{status:?}");
    assert_eq!((status.problem, status.retry_at), (None, None));
    assert_eq!(status.notice, None);
    daemon
        .events
        .wait_for(|event| {
            matches!(event, Event::FolderTreeChanged(account) if *account == id).then_some(())
        })
        .await;

    let top = list(&core, &id, None).await;
    assert_eq!(names(&top), ["Documents", "Pictures"]);
    assert_eq!((top.id.as_str(), top.path.len()), ("ROOT", 0));
    assert_eq!((top.files, top.file_bytes, top.more), (1, 7, false));
    let all = FolderContents {
        folders: 3,
        files: 3,
        bytes: 1107,
    };
    assert_eq!(top.contents, Some(all));
    assert!(top.subfolders[0].has_subfolders && !top.subfolders[1].has_subfolders);
    assert_eq!(top.subfolders[0].contents.unwrap().bytes, 1100);
    let work = list(&core, &id, Some("WORK")).await;
    assert_eq!(work.path, ["Documents", "Work"]);

    let summary = core.folder_tree_summary(id.clone()).await.unwrap();
    assert_eq!((summary.folders, summary.bytes), (Some(3), Some(1107)));
    assert_eq!(summary.kept_bytes, Some(1107));
    assert_eq!(summary.revision, Some(status.revision));

    let find = async |path: &[&str]| {
        let path = path.iter().map(|&name| name.to_owned()).collect();
        core.find_remote_folder(id.clone(), path).await.unwrap()
    };
    assert_eq!(
        find(&["documents", "WORK"]).await.id.as_deref(),
        Some("WORK")
    );
    assert_eq!(find(&[]).await.id.as_deref(), Some("ROOT"));
    assert_eq!(find(&["Nothing"]).await.result, FindResult::NotFound);
    assert_eq!(find(&["c.txt"]).await.result, FindResult::NotAFolder);

    is_error(
        &core
            .list_remote_folders(id.clone(), Some("F1".to_owned()), None, 10)
            .await,
        "UnknownFolder",
    );
    is_error(
        &core.folder_tree_status("0".repeat(32)).await,
        "UnknownAccount",
    );
    is_error(&core.selection("0".repeat(32)).await, "UnknownAccount");
    assert_eq!(tokens(&world), ["", "two"]);
    // The drive's id is asked for in its canonical form.
    let drive = world
        .microsoft
        .script(|script| script.delta_requests[0].0.clone());
    assert_eq!(drive, "0a1b2c3d4e5f6a7b");
    daemon.stop().await;
}

/// The database of account `id`, once the daemon has stopped. Its lock can outlast the stop a little
/// on a busy machine: closing has a time limit, and another test's child process holds a copy of
/// every open file until its program starts.
fn open_database(world: &World, id: &str) -> Store {
    let (folder, key) = (databases(world), AccountKey::new(id).unwrap());
    let deadline = Instant::now() + common::WAIT;
    loop {
        match Store::open(&folder, &key, None) {
            Err(StateError::InUse { .. }) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            opened => {
                let opened = opened.unwrap();
                assert_eq!(opened.event, OpenEvent::Opened);
                return opened.store;
            }
        }
    }
}

/// The drive the account file names.
fn drive_of(world: &World) -> DriveId {
    let file = world.account_file_json();
    DriveId::new(
        file["accounts"][0]["identity"]["drive_id"]
            .as_str()
            .unwrap(),
    )
    .unwrap()
}

/// What the database knows of `items` and how many questions it has left.
fn fates(world: &World, id: &str, items: &[&str]) -> (Vec<Fate>, usize) {
    let store = open_database(world, id);
    let key = store.drive(&drive_of(world)).unwrap().unwrap();
    store
        .tree(key)
        .settled(|tree| {
            let fates = items
                .iter()
                .map(|item| tree.fate(&ItemId::new(item).unwrap()))
                .collect::<Result<_, _>>()?;
            Ok((fates, tree.questions(None, 100)?.len()))
        })
        .unwrap()
}

fn asked_about(world: &World) -> Vec<String> {
    let mut asked = world
        .microsoft
        .script(|script| script.item_requests.clone());
    asked.sort();
    asked
}

/// A world with the small drive read whole, that looks for changes all the time once
/// `changes` are put in.
async fn read_drive(timing: impl FnOnce(&mut my_drive_core::Timing)) -> (World, Daemon, String) {
    let mut world = world().await;
    world.timing.changes = Duration::from_millis(100);
    timing(&mut world.timing);
    small_drive(&world);
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    read_whole(&daemon.core, &id).await;
    (world, daemon, id)
}

/// A folder is reported deleted and nothing is said of what was in it: the drive is asked for each
/// item, all the answers count, and no page of changes is asked for meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn what_went_with_a_folder_is_asked_for() {
    const SLOW: Duration = Duration::from_millis(400);
    let (world, daemon, id) = read_drive(|_| ()).await;
    world.microsoft.script(|script| {
        // Moved out, and with its id in small letters, as Graph may write it.
        let moved = ItemReply::Is(file("f2", "ROOT", "b.txt", 1000));
        script
            .items
            .insert("F2".to_owned(), ItemReply::After(SLOW, Box::new(moved)));
        let gone = DeltaReply::Last(vec![deleted("DOC", "ROOT")], "gone");
        script.delta.insert("after", gone);
    });
    eventually(async || {
        tokens(&world)
            .iter()
            .filter(|token| *token == "gone")
            .count()
            > 2
    })
    .await;
    daemon.stop().await;
    // Twice for what is gone: once more as proof.
    assert_eq!(asked_about(&world), ["F1", "F1", "F2", "WORK", "WORK"]);
    let tokens = tokens(&world);
    assert_eq!(tokens.iter().filter(|token| token.is_empty()).count(), 1);
    world.microsoft.script(|script| {
        let first = *script.item_times.iter().min().unwrap();
        let meanwhile = script
            .delta_times
            .iter()
            .filter(|at| **at > first && **at < first + SLOW);
        assert_eq!(meanwhile.count(), 0);
    });
    let (fates, questions) = fates(&world, &id, &["DOC", "WORK", "F1", "F2"]);
    assert_eq!(questions, 0);
    assert!(
        matches!(
            &fates[..],
            [Fate::Gone(_), Fate::Gone(_), Fate::Gone(_), Fate::Present(file)]
                if file.id.as_str() == "F2"
        ),
        "{fates:?}"
    );
}

/// A listing misses a folder but not the file in it: when the folder proves to be gone the file is
/// a question too, and is asked for in the same round.
#[tokio::test(flavor = "multi_thread")]
async fn answers_that_bring_questions_are_followed() {
    let (world, daemon, id) = read_drive(|_| ()).await;
    world.microsoft.script(|script| {
        let without_work = vec![
            root(),
            folder("DOC", "ROOT", "Documents"),
            file("F1", "DOC", "a.txt", 100),
            folder("PIC", "ROOT", "Pictures"),
            file("F2", "WORK", "b.txt", 1000),
            file("F3", "ROOT", "c.txt", 7),
        ];
        script
            .delta
            .insert("", DeltaReply::Last(without_work, "again"));
        script
            .delta
            .insert("after", DeltaReply::Resync("resyncChangesApplyDifferences"));
    });
    eventually(async || asked_about(&world).len() >= 4).await;
    let done = tokens(&world).len();
    eventually(async || tokens(&world).len() > done + 2).await;
    assert_eq!(read_whole(&daemon.core, &id).await.problem, None);
    daemon.stop().await;
    assert_eq!(asked_about(&world), ["F2", "F2", "WORK", "WORK"]);
    let (fates, questions) = fates(&world, &id, &["WORK", "F2"]);
    assert_eq!(questions, 0);
    assert!(
        matches!(&fates[..], [Fate::Gone(_), Fate::Gone(_)]),
        "{fates:?}"
    );
}

/// Folders that are there after all have the drive listed in full: once for all of them.
#[tokio::test(flavor = "multi_thread")]
async fn folders_that_are_there_after_all_list_the_drive_once() {
    let (world, daemon, id) = read_drive(|_| ()).await;
    world.microsoft.script(|script| {
        let items = [
            folder("DOC", "ROOT", "Documents"),
            folder("PIC", "ROOT", "Pictures"),
            folder("WORK", "DOC", "Work"),
        ];
        for item in &items {
            let id = item["id"].as_str().unwrap().to_owned();
            script.items.insert(id, ItemReply::Is(item.clone()));
        }
        script
            .delta
            .insert("", DeltaReply::Last(vec![root()], "again"));
        script
            .delta
            .insert("after", DeltaReply::Resync("resyncChangesApplyDifferences"));
        // The listing they ask for has them again.
        script.delta.insert("again", {
            let mut all = vec![root()];
            all.extend(items);
            DeltaReply::Last(all, "whole")
        });
    });
    eventually(async || asked_about(&world).len() >= 9).await;
    let done = tokens(&world).len();
    eventually(async || tokens(&world).len() > done + 2).await;
    daemon.stop().await;
    let whole = tokens(&world)
        .iter()
        .filter(|token| token.is_empty())
        .count();
    // The first one, the resync, and one for the answers.
    assert_eq!(whole, 3);
    let (fates, _) = fates(&world, &id, &["DOC", "PIC", "WORK"]);
    assert!(
        fates.iter().all(|fate| matches!(fate, Fate::Present(_))),
        "{fates:?}"
    );
}

/// An item the drive says nothing about stays a question, holds up neither the others nor the
/// changes, and is asked about again later.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_without_an_answer_rests_alone() {
    let (world, daemon, id) = read_drive(|timing| {
        timing.retry_min = Duration::from_secs(2);
        timing.retry_max = Duration::from_secs(2);
    })
    .await;
    world.microsoft.script(|script| {
        script.items.insert("F1".to_owned(), ItemReply::Status(403));
        let gone = DeltaReply::Last(vec![deleted("DOC", "ROOT")], "gone");
        script.delta.insert("after", gone);
    });
    let about_f1 = || {
        world.microsoft.script(|script| -> Vec<Instant> {
            let asked = script.item_requests.iter().zip(&script.item_times);
            asked
                .filter(|(id, _)| *id == "F1")
                .map(|(_, at)| *at)
                .collect()
        })
    };
    eventually(async || {
        tokens(&world)
            .iter()
            .filter(|token| *token == "gone")
            .count()
            > 4
    })
    .await;
    assert_eq!(read_whole(&daemon.core, &id).await.problem, None);
    world.microsoft.script(|script| script.items.clear());
    let refused = about_f1().len();
    // Asked again, and once more as proof.
    eventually(async || about_f1().len() >= refused + 2).await;
    for pair in about_f1()[..=refused].windows(2) {
        assert!(pair[1] - pair[0] >= Duration::from_secs(2), "{pair:?}");
    }
    let done = tokens(&world).len();
    eventually(async || tokens(&world).len() > done + 1).await;
    daemon.stop().await;
    let (fates, questions) = fates(&world, &id, &["DOC", "F1"]);
    assert_eq!(questions, 0);
    assert!(
        matches!(&fates[..], [Fate::Gone(_), Fate::Gone(_)]),
        "{fates:?}"
    );
}

/// Throttled while it asks, the feed waits Microsoft's time, whoever asks, and keeps the answers it
/// has.
#[tokio::test(flavor = "multi_thread")]
async fn being_throttled_while_asking_keeps_the_answers() {
    let (world, daemon, id) = read_drive(|timing| timing.check_now_gap = Duration::ZERO).await;
    world.microsoft.script(|script| {
        let slow = ItemReply::After(Duration::from_secs(1), Box::new(ItemReply::Throttled(3)));
        script.items.insert("F1".to_owned(), slow);
        let gone = DeltaReply::Last(vec![deleted("DOC", "ROOT")], "gone");
        script.delta.insert("after", gone);
    });
    let core = &daemon.core;
    until(core, &id, |status| {
        status.problem == Some(TreeProblem::Throttled)
    })
    .await;
    let asked = (asked_about(&world), tokens(&world).len());
    assert_eq!(asked.0, ["F1", "F2", "F2", "WORK", "WORK"]);
    core.check_now(id.clone()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!((asked_about(&world), tokens(&world).len()), asked);
    world.microsoft.script(|script| script.items.clear());
    assert_eq!(
        until(core, &id, |status| status.problem.is_none())
            .await
            .problem,
        None
    );
    daemon.stop().await;
    assert_eq!(
        asked_about(&world),
        ["F1", "F1", "F1", "F2", "F2", "WORK", "WORK"]
    );
    assert_eq!(fates(&world, &id, &[]).1, 0);
}

/// A drive that answers for nothing is asked about a few items only, then waited for.
#[tokio::test(flavor = "multi_thread")]
async fn a_drive_that_answers_nothing_is_not_asked_for_everything() {
    const FILES: usize = 100;
    let mut world = world().await;
    world.timing.changes = Duration::from_millis(100);
    world.timing.retry_min = Duration::from_secs(60);
    world.timing.retry_max = Duration::from_secs(60);
    world.microsoft.script(|script| {
        let mut items = vec![root(), folder("DOC", "ROOT", "Documents")];
        for n in 0..FILES {
            items.push(file(&format!("F{n}"), "DOC", &format!("{n}.txt"), 1));
            script.items.insert(format!("F{n}"), ItemReply::Status(500));
        }
        script.delta.insert("", DeltaReply::Last(items, "after"));
    });
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    read_whole(&daemon.core, &id).await;
    world.microsoft.script(|script| {
        let gone = DeltaReply::Last(vec![deleted("DOC", "ROOT")], "gone");
        script.delta.insert("after", gone);
    });
    until(&daemon.core, &id, |status| {
        status.problem == Some(TreeProblem::Provider)
    })
    .await;
    let asked: std::collections::HashSet<_> = asked_about(&world).into_iter().collect();
    assert!((8..=12).contains(&asked.len()), "{asked:?}");
    daemon.stop().await;
    assert_eq!(fates(&world, &id, &[]).1, FILES);
}

/// `CheckNow` reads the changes at once; a removed folder leaves the tree.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_on_request_reads_the_changes() {
    let mut world = world().await;
    world.timing.check_now_gap = Duration::ZERO;
    small_drive(&world);
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Work).await;
    let core = daemon.core.clone();
    let first = read_whole(&core, &id).await;
    world.microsoft.script(|script| {
        script.delta.insert(
            "after",
            DeltaReply::Last(
                vec![deleted("PIC", "ROOT"), folder("NEW", "ROOT", "New")],
                "later",
            ),
        );
    });
    eventually(async || {
        core.check_now(id.clone()).await.unwrap();
        status(&core, &id).await.revision > first.revision
    })
    .await;
    read_whole(&core, &id).await;
    assert_eq!(names(&list(&core, &id, None).await), ["Documents", "New"]);
    daemon.stop().await;
}

/// The daemon stops while a page is on its way: the next start goes on from that page, and shows
/// meanwhile what it has.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_goes_on_from_the_last_page() {
    let world = world().await;
    small_drive(&world);
    let second = world.microsoft.script(|script| {
        let second = script.delta["two"].clone();
        script.delta.insert(
            "two",
            DeltaReply::After(Duration::from_secs(60), Box::new(second.clone())),
        );
        second
    });
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    eventually(async || tokens(&world) == ["", "two"]).await;
    let core = daemon.core.clone();
    let partial = status(&core, &id).await;
    assert!(partial.reading && !partial.complete, "{partial:?}");
    // What is there is shown, without totals that would be wrong.
    let top = list(&core, &id, None).await;
    assert_eq!(names(&top), ["Documents", "Pictures"]);
    assert_eq!(top.contents, None);
    assert_eq!(top.subfolders[0].contents, None);
    let summary = core.folder_tree_summary(id.clone()).await.unwrap();
    assert_eq!(summary, my_drive_ipc::types::FolderTreeSummary::default());
    let stopping = Instant::now();
    daemon.stop().await;
    assert!(stopping.elapsed() < Duration::from_secs(4), "{stopping:?}");

    world
        .microsoft
        .script(|script| script.delta.insert("two", second));
    let daemon = world.core().await;
    let status = read_whole(&daemon.core, &id).await;
    assert_eq!(status.notice, None);
    assert_eq!(tokens(&world), ["", "two", "two"]);
    let summary = daemon.core.folder_tree_summary(id).await.unwrap();
    assert_eq!(summary.files, Some(3));
    daemon.stop().await;
}

/// A resync lists the drive again; the old tree stays to be seen, and what the new listing does
/// not have is gone from it.
#[tokio::test(flavor = "multi_thread")]
async fn a_resync_lists_the_drive_again() {
    let mut world = world().await;
    world.timing.changes = Duration::from_millis(100);
    small_drive(&world);
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    let core = daemon.core.clone();
    read_whole(&core, &id).await;
    world.microsoft.script(|script| {
        script.delta.insert(
            "",
            DeltaReply::After(
                Duration::from_millis(500),
                Box::new(DeltaReply::Last(
                    vec![root(), folder("DOC", "ROOT", "Papers")],
                    "again",
                )),
            ),
        );
        script
            .delta
            .insert("after", DeltaReply::Resync("resyncChangesApplyDifferences"));
    });
    let during = until(&core, &id, |status| !status.up_to_date).await;
    assert!(during.complete, "{during:?}");
    assert_eq!(
        names(&list(&core, &id, None).await),
        ["Documents", "Pictures"]
    );
    until(&core, &id, |status| status.up_to_date).await;
    let top = list(&core, &id, None).await;
    assert_eq!(names(&top), ["Papers"]);
    assert_eq!(status(&core, &id).await.problem, None);
    daemon.stop().await;
}

/// Puts the drive's second page out of reach: its link is refused every time. Gives back the page.
fn refuse_the_second_page(world: &World) -> DeltaReply {
    small_drive(world);
    world
        .microsoft
        .script(|script| script.delta.insert("two", DeltaReply::Status(400)).unwrap())
}

/// A refused link starts the listing again; one that is refused every time makes the feed rest and
/// say so. Asked at once, or shown in the window, it goes on resting: neither may have the drive
/// listed over and over. Nor does a sign-in again end the rest.
#[tokio::test(flavor = "multi_thread")]
async fn a_feed_that_cannot_be_followed_rests() {
    let mut world = world().await;
    world.timing.check_now_gap = Duration::ZERO;
    world.timing.rest_gap = Duration::from_secs(60 * 60);
    let good = refuse_the_second_page(&world);
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    let core = daemon.core.clone();
    let resting = until(&core, &id, |status| status.problem.is_some()).await;
    assert_eq!(resting.problem, Some(TreeProblem::ChangesUnreadable));
    assert!(!resting.reading && !resting.complete);
    let retry = resting.retry_at.unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!(
        retry > i64::try_from(now).unwrap() + 5 * 60 * 60,
        "{resting:?}"
    );
    let asked = tokens(&world).len();
    assert!((4..=8).contains(&asked), "{:?}", tokens(&world));

    world
        .microsoft
        .script(|script| script.delta.insert("two", good));
    core.check_now(id.clone()).await.unwrap();
    let operation = core
        .reauthenticate_account(caller(1), id.clone())
        .await
        .unwrap();
    daemon.events.sign_in(&operation).await.1.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(tokens(&world).len(), asked);
    assert_eq!(status(&core, &id).await.problem, resting.problem);
    daemon.stop().await;
}

/// `CheckNow` ends a rest; showing the account in the window only checks the account.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_check_on_request_ends_a_rest() {
    let mut world = world().await;
    world.timing.check_now_gap = Duration::ZERO;
    world.timing.stale = Duration::ZERO;
    world.timing.rest_gap = Duration::ZERO;
    let good = refuse_the_second_page(&world);
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    let core = daemon.core.clone();
    until(&core, &id, |status| status.problem.is_some()).await;
    let asked = tokens(&world).len();
    world
        .microsoft
        .script(|script| script.delta.insert("two", good));

    let quotas = || world.microsoft.script(|script| script.quota_requests);
    let checked = quotas();
    eventually(async || {
        for (account, page) in [(None, Page::Settings), (Some(id.clone()), Page::Account)] {
            core.report_view(caller(1), account, page, true)
                .await
                .unwrap();
        }
        quotas() > checked
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(tokens(&world).len(), asked);

    eventually(async || {
        core.check_now(id.clone()).await.unwrap();
        status(&core, &id).await.up_to_date
    })
    .await;
    assert_eq!(read_whole(&core, &id).await.problem, None);
    daemon.stop().await;
}

/// The time Microsoft gave is kept through a sign-in again and a sign-out that failed, and the
/// feed goes on by itself after it: never before, and without anyone asking.
#[tokio::test(flavor = "multi_thread")]
async fn a_wait_for_microsoft_outlives_the_feed_it_began_in() {
    const WAIT: u64 = 4;
    for again in [true, false] {
        let world = world().await;
        small_drive(&world);
        let good = world.microsoft.script(|script| {
            script
                .delta
                .insert("", DeltaReply::Throttled(WAIT))
                .unwrap()
        });
        let mut daemon = world.core().await;
        let id = add(&world, &mut daemon, Account::Personal).await;
        let core = daemon.core.clone();
        until(&core, &id, |status| {
            status.problem == Some(TreeProblem::Throttled)
        })
        .await;
        let asked = tokens(&world).len();
        world
            .microsoft
            .script(|script| script.delta.insert("", good));
        if again {
            let operation = core
                .reauthenticate_account(caller(1), id.clone())
                .await
                .unwrap();
            daemon.events.sign_in(&operation).await.1.unwrap();
        } else {
            let _unwritable = Unwritable::new(&world);
            let result = sign_out(&mut daemon, &id, WhenStoreUnreachable::Defer).await;
            assert_eq!(result, SignOutResult::Failed);
        }
        assert_eq!(read_whole(&core, &id).await.problem, None);
        let times = world.microsoft.script(|script| script.delta_times.clone());
        let waited = times[asked] - times[asked - 1];
        assert!(waited >= Duration::from_secs(WAIT), "{waited:?}");
        daemon.stop().await;
    }
}

/// A server that takes a folder away and brings it back in every sequence has the drive listed again
/// each time, which stops after a few.
#[tokio::test(flavor = "multi_thread")]
async fn a_drive_that_wants_listing_again_and_again_rests() {
    let mut world = world().await;
    world.timing.changes = Duration::from_millis(50);
    small_drive(&world);
    world.microsoft.script(|script| {
        // Read once whole, with Pictures; after that every listing lacks it and every change
        // brings it back.
        script.delta.insert(
            "after",
            DeltaReply::Last(vec![deleted("PIC", "ROOT")], "back"),
        );
        script.delta.insert(
            "back",
            DeltaReply::Last(vec![folder("PIC", "ROOT", "Pictures")], "back"),
        );
    });
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    let core = daemon.core.clone();
    eventually(async || tokens(&world).contains(&"after".to_owned())).await;
    world.microsoft.script(|script| {
        script
            .delta
            .insert("", DeltaReply::Last(vec![root()], "back"))
    });
    let resting = until(&core, &id, |status| status.problem.is_some()).await;
    assert_eq!(resting.problem, Some(TreeProblem::ListedTooOften));
    assert!(resting.complete && !resting.up_to_date && !resting.reading);
    let asked = tokens(&world).len();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(tokens(&world).len(), asked);
    daemon.stop().await;
}

/// A page that is no page is never applied, and counts as a failure of the feed.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_cannot_be_read_is_refused_whole() {
    let world = world().await;
    small_drive(&world);
    world
        .microsoft
        .script(|script| script.delta.insert("two", DeltaReply::Garbage));
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    let status = until(&daemon.core, &id, |status| status.problem.is_some()).await;
    assert_eq!(status.problem, Some(TreeProblem::ChangesUnreadable));
    assert!(!status.complete);
    daemon.stop().await;
}

/// Trouble at Microsoft says nothing about the link: the same page is asked for again, never
/// sooner than Microsoft said.
#[tokio::test(flavor = "multi_thread")]
async fn trouble_at_microsoft_is_waited_out_at_the_same_page() {
    let mut world = world().await;
    world.timing.check_now_gap = Duration::ZERO;
    // As long as one answer to the fake's: the client itself waits out short times.
    world.timing.throttled = Duration::from_secs(1);
    small_drive(&world);
    let good = world
        .microsoft
        .script(|script| script.delta.insert("two", DeltaReply::Status(501)).unwrap());
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    let core = daemon.core.clone();
    let failed = until(&core, &id, |status| status.problem.is_some()).await;
    assert_eq!(failed.problem, Some(TreeProblem::Provider));
    assert!(failed.retry_at.is_some());
    // Many more failures than the feed would give up after.
    eventually(async || tokens(&world).len() > 6).await;
    assert_eq!(
        tokens(&world)
            .iter()
            .filter(|token| token.is_empty())
            .count(),
        1
    );

    world
        .microsoft
        .script(|script| script.delta.insert("two", DeltaReply::Throttled(3600)));
    until(&core, &id, |status| {
        status.problem == Some(TreeProblem::Throttled)
    })
    .await;
    let asked = tokens(&world).len();
    for _ in 0..5 {
        core.check_now(id.clone()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(tokens(&world).len(), asked);
    daemon.stop().await;

    // A restart asks again: the wait is not kept in the file.
    world
        .microsoft
        .script(|script| script.delta.insert("two", good));
    let daemon = world.core().await;
    read_whole(&daemon.core, &id).await;
    assert_eq!(
        tokens(&world)
            .iter()
            .filter(|token| token.is_empty())
            .count(),
        1
    );
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drive_that_is_not_there_is_said_so() {
    let world = world().await;
    world
        .microsoft
        .script(|script| script.delta.insert("", DeltaReply::Status(404)));
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    until(&daemon.core, &id, |status| {
        status.problem == Some(TreeProblem::DriveNotFound)
    })
    .await;
    is_error(
        &daemon
            .core
            .list_remote_folders(id.clone(), None, None, 10)
            .await,
        "TreeNotReady",
    );
    daemon.stop().await;
}

/// Nothing is asked of the drive before the identity check passed: another account's sign-in
/// reads nothing.
#[tokio::test(flavor = "multi_thread")]
async fn another_accounts_sign_in_reads_no_drive() {
    let world = world().await;
    small_drive(&world);
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    read_whole(&daemon.core, &id).await;
    daemon.stop().await;
    let before = tokens(&world).len();
    world
        .microsoft
        .script(|script| script.graph_as = Some(Account::OtherPersonal));
    let daemon = world.core().await;
    let core = &daemon.core;
    until(core, &id, |status| {
        status.problem == Some(TreeProblem::NeedsSignIn)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(tokens(&world).len(), before);
    // What is known is still shown.
    assert!(status(core, &id).await.complete);
    assert_eq!(
        names(&list(core, &id, None).await),
        ["Documents", "Pictures"]
    );
    daemon.stop().await;
}

async fn sign_out(daemon: &mut Daemon, id: &str, when: WhenStoreUnreachable) -> SignOutResult {
    let operation = daemon
        .core
        .sign_out(caller(1), id.to_owned(), when)
        .await
        .unwrap();
    match daemon.events.sign_out(&operation).await.pop() {
        Some(SignOutStep::Finished { result, .. }) => result,
        other => panic!("{other:?}"),
    }
}

/// A sign-out while a page is on its way ends at once and leaves nothing of the drive behind.
#[tokio::test(flavor = "multi_thread")]
async fn a_sign_out_during_a_fetch_deletes_the_database() {
    for when in [WhenStoreUnreachable::Refuse, WhenStoreUnreachable::Defer] {
        let world = world().await;
        small_drive(&world);
        world.microsoft.script(|script| {
            let second = script.delta["two"].clone();
            script.delta.insert(
                "two",
                DeltaReply::After(Duration::from_secs(60), Box::new(second)),
            );
        });
        let mut daemon = world.core().await;
        let id = add(&world, &mut daemon, Account::Personal).await;
        eventually(async || tokens(&world) == ["", "two"]).await;
        assert_ne!(files_of(&world, &id), Vec::<String>::new());
        let started = Instant::now();
        assert_eq!(sign_out(&mut daemon, &id, when).await, SignOutResult::Ok);
        eventually(async || {
            files_of(&world, &id).is_empty()
                && world.account_file_json()["pending_database_deletions"]
                    .as_array()
                    .unwrap()
                    .is_empty()
        })
        .await;
        assert!(started.elapsed() < Duration::from_secs(10));
        is_error(
            &daemon.core.folder_tree_status(id.clone()).await,
            "UnknownAccount",
        );
        daemon.stop().await;
        assert_eq!(files_of(&world, &id), Vec::<String>::new());
    }
}

/// "Remove anyway" whose write fails changes nothing: the account keeps its tree, now and at the
/// next start.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_that_cannot_be_written_keeps_the_database() {
    let world = world().await;
    small_drive(&world);
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    read_whole(&daemon.core, &id).await;
    {
        let _unwritable = Unwritable::new(&world);
        let result = sign_out(&mut daemon, &id, WhenStoreUnreachable::Defer).await;
        assert_eq!(result, SignOutResult::Failed);
    }
    // Another account's removal wakes the worker.
    let other = add(&world, &mut daemon, Account::Work).await;
    sign_out(&mut daemon, &other, WhenStoreUnreachable::Defer).await;
    eventually(async || files_of(&world, &other).is_empty()).await;
    assert_eq!(names(&list(&daemon.core, &id, None).await).len(), 2);
    daemon.stop().await;
    let daemon = world.core().await;
    let status = read_whole(&daemon.core, &id).await;
    assert_eq!((status.complete, status.notice), (true, None));
    daemon.stop().await;
}

/// Whatever a failed write of "Remove anyway" left in the file, the account comes back into it,
/// without anything else that writes: the keyring is locked, so no check runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_that_failed_is_taken_back_in_the_file() {
    let world = world().await;
    small_drive(&world);
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    read_whole(&daemon.core, &id).await;
    world.keyring().lock().await.unwrap();
    {
        let unwritable = Unwritable::new(&world);
        let result = sign_out(&mut daemon, &id, WhenStoreUnreachable::Defer).await;
        assert_eq!(result, SignOutResult::Failed);
        // As if the write had failed after the file was in place.
        let mut file = world.account_file_json();
        file["accounts"] = serde_json::json!([]);
        std::fs::write(unwritable.moved.join("accounts.json"), file.to_string()).unwrap();
    }
    eventually(async || world.account_file_json()["accounts"][0]["id"] == id.as_str()).await;
    daemon.stop().await;
}

/// A refused sign-out whose way back cannot be written at once: it is written as soon as it can
/// be, so the next start does not finish the sign-out the user did not get.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_sign_out_is_taken_back_in_the_file_too() {
    let world = world().await;
    small_drive(&world);
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    read_whole(&daemon.core, &id).await;
    world.keyring().lock().await.unwrap();
    let _prompter = FakePrompter::serve(&world.bus, [], PromptAnswer::Hang)
        .await
        .unwrap();
    let operation = daemon
        .core
        .sign_out(caller(1), id.clone(), WhenStoreUnreachable::Refuse)
        .await
        .unwrap();
    daemon
        .events
        .wait_for(|event| {
            matches!(
                event,
                Event::SignOutProgress {
                    step: SignOutStep::WaitingForKeyring,
                    ..
                }
            )
            .then_some(())
        })
        .await;
    let marked = || {
        world.account_file_json()["accounts"][0]
            .get("pending")
            .is_some()
    };
    assert!(marked());
    {
        let _unwritable = Unwritable::new(&world);
        daemon
            .core
            .cancel_sign_out(caller(1), operation.clone())
            .await
            .unwrap();
        daemon.events.sign_out(&operation).await;
        assert!(marked());
    }
    eventually(async || !marked()).await;
    daemon.stop().await;
    let daemon = world.core().await;
    assert_eq!(daemon.core.list_accounts().await.unwrap().len(), 1);
    assert_eq!(names(&list(&daemon.core, &id, None).await).len(), 2);
    daemon.stop().await;
}

/// The daemon stopped between removing the account and deleting its database: the next start
/// deletes it, and only it.
#[tokio::test(flavor = "multi_thread")]
async fn a_database_left_by_a_crash_is_deleted_at_the_next_start() {
    let world = world().await;
    small_drive(&world);
    let mut daemon = world.core().await;
    let gone = add(&world, &mut daemon, Account::Personal).await;
    let marked = add(&world, &mut daemon, Account::Work).await;
    let kept = add(&world, &mut daemon, Account::OtherWork).await;
    for id in [&gone, &marked, &kept] {
        read_whole(&daemon.core, id).await;
    }
    daemon.stop().await;
    let mut file = world.account_file_json();
    let accounts = file["accounts"].as_array_mut().unwrap();
    accounts.retain(|account| account["id"] != gone.as_str());
    accounts
        .iter_mut()
        .find(|account| account["id"] == marked.as_str())
        .unwrap()["pending"] = "signing_out".into();
    file["pending_database_deletions"] = serde_json::json!([gone]);
    std::fs::write(world.account_file(), file.to_string()).unwrap();
    // One nobody remembers: the account file may have been replaced, so it is not touched.
    let stranger = "f".repeat(32);
    let copy = database(&world, &kept)
        .to_str()
        .unwrap()
        .replace(kept.as_str(), &stranger);
    std::fs::copy(database(&world, &kept), &copy).unwrap();

    let daemon = world.core().await;
    eventually(async || files_of(&world, &gone).is_empty() && files_of(&world, &marked).is_empty())
        .await;
    read_whole(&daemon.core, &kept).await;
    assert_ne!(files_of(&world, &kept), Vec::<String>::new());
    assert!(Path::new(&copy).exists());
    daemon.stop().await;
}

/// What the account file says about a lost, damaged or exchanged database, across restarts,
/// until the user has seen it.
#[tokio::test(flavor = "multi_thread")]
async fn a_database_that_is_not_the_accounts_own_is_reported() {
    let world = world().await;
    small_drive(&world);
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    read_whole(&daemon.core, &id).await;
    daemon
        .core
        .set_selection(id.clone(), vec!["PIC".to_owned()])
        .await
        .unwrap();
    daemon.stop().await;
    let path = database(&world, &id);
    let old = std::fs::read(&path).unwrap();

    let cases: [(TreeNotice, Damage<'_>); 4] = [
        (TreeNotice::Lost, Box::new(|| remove_database(&path))),
        (
            TreeNotice::Replaced,
            Box::new(|| {
                remove_database(&path);
                std::fs::write(&path, vec![b'x'; 8192]).unwrap();
            }),
        ),
        // Sound for SQLite, but with an id in it that my-drive would refuse to read.
        (
            TreeNotice::Replaced,
            Box::new(|| {
                let mut bytes = std::fs::read(&path).unwrap();
                let mut found = 0;
                for at in 0..bytes.len() - 4 {
                    if &bytes[at..at + 4] == b"WORK" {
                        bytes[at + 2] = b' ';
                        found += 1;
                    }
                }
                assert!(found > 0);
                std::fs::write(&path, &bytes).unwrap();
            }),
        ),
        (
            TreeNotice::Exchanged,
            Box::new(|| {
                remove_database(&path);
                std::fs::write(&path, &old).unwrap();
            }),
        ),
    ];
    for (expected, damage) in cases {
        damage();
        for _ in 0..2 {
            let daemon = world.core().await;
            let status = until(&daemon.core, &id, |status| status.notice.is_some()).await;
            assert_eq!(status.notice, Some(expected));
            assert!(status.notice_at.is_some());
            read_whole(&daemon.core, &id).await;
            daemon.stop().await;
        }
        let mut daemon = world.core().await;
        read_whole(&daemon.core, &id).await;
        // Only the old copy still has the choice.
        let excluded = daemon.core.selection(id.clone()).await.unwrap().excluded;
        assert_eq!(
            excluded.len(),
            usize::from(expected == TreeNotice::Exchanged)
        );
        while daemon.events.seen().is_empty() {
            daemon.events.wait_for(|_| Some(())).await;
        }
        daemon.core.dismiss_tree_notice(id.clone()).await.unwrap();
        assert_eq!(status(&daemon.core, &id).await.notice, None);
        daemon.stop().await;
        let daemon = world.core().await;
        read_whole(&daemon.core, &id).await;
        assert_eq!(status(&daemon.core, &id).await.notice, None);
        daemon.stop().await;
    }
}

/// A database of a newer my-drive is left as it is, and the account works without it.
#[tokio::test(flavor = "multi_thread")]
async fn a_newer_database_is_left_alone() {
    let world = world().await;
    small_drive(&world);
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    read_whole(&daemon.core, &id).await;
    daemon.stop().await;
    let path = database(&world, &id);
    // SQLite's `user_version` (the schema's), at byte 60 of the file.
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[60..64].copy_from_slice(&9999_u32.to_be_bytes());
    std::fs::write(&path, &bytes).unwrap();

    let daemon = world.core().await;
    let core = &daemon.core;
    until(core, &id, |status| {
        status.problem == Some(TreeProblem::DatabaseNewer)
    })
    .await;
    is_error(
        &core.list_remote_folders(id.clone(), None, None, 10).await,
        "Failed",
    );
    assert_eq!(status(core, &id).await.notice, None);
    eventually(async || {
        core.account_storage(id.clone())
            .await
            .unwrap()
            .updated_at
            .is_some()
    })
    .await;
    daemon.stop().await;
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

/// A folder with more subfolders than one answer gives, in pages without a gap or a repeat.
#[tokio::test(flavor = "multi_thread")]
async fn a_large_folder_is_given_in_pages() {
    const COUNT: usize = 1201;
    let world = world().await;
    world.microsoft.script(|script| {
        let mut items = vec![root()];
        // Two names twice, as in the middle of a swap: told apart by their ids.
        items.extend(
            (0..COUNT).map(|n| folder(&format!("ID{n:05}"), "ROOT", &format!("F{:05}", n / 2))),
        );
        script.delta.insert("", DeltaReply::Last(items, "after"));
    });
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    let core = &daemon.core;
    read_whole(core, &id).await;
    let mut seen = Vec::new();
    let mut after = None;
    let mut sizes = Vec::new();
    loop {
        let page = core
            .list_remote_folders(id.clone(), None, after, 500)
            .await
            .unwrap();
        sizes.push(page.subfolders.len());
        seen.extend(page.subfolders.iter().map(|folder| folder.id.clone()));
        after = page
            .subfolders
            .last()
            .map(|folder| (folder.name.clone(), folder.id.clone()));
        if !page.more {
            break;
        }
    }
    assert_eq!(sizes, [500, 500, 201]);
    let expected: Vec<String> = (0..COUNT).map(|n| format!("ID{n:05}")).collect();
    assert_eq!(seen, expected);
    daemon.stop().await;
}

/// The excluded folders: stored, kept across restarts, all or none, and in the totals; they can
/// be changed while signed out of the network.
#[tokio::test(flavor = "multi_thread")]
async fn excluded_folders_are_stored() {
    let world = world().await;
    small_drive(&world);
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    let core = daemon.core.clone();
    let before = read_whole(&core, &id).await;
    core.folder_tree_summary(id.clone()).await.unwrap();
    core.set_selection(id.clone(), vec!["DOC".to_owned()])
        .await
        .unwrap();
    assert!(status(&core, &id).await.revision > before.revision);
    let summary = core.folder_tree_summary(id.clone()).await.unwrap();
    assert_eq!((summary.bytes, summary.kept_bytes), (Some(1107), Some(7)));
    assert_eq!(summary.kept_folders, Some(1));
    let top = list(&core, &id, None).await;
    assert!(top.subfolders[0].excluded && !top.subfolders[1].excluded);
    assert!(list(&core, &id, Some("DOC")).await.subfolders[0].excluded);
    // Graph writes an id in capitals or not, and it is the same folder, once.
    core.set_selection(id.clone(), vec!["doc".to_owned(), "Doc".to_owned()])
        .await
        .unwrap();
    assert_eq!(core.selection(id.clone()).await.unwrap().excluded, ["DOC"]);
    assert!(list(&core, &id, None).await.subfolders[0].excluded);
    let inside = list(&core, &id, Some("doc")).await;
    assert!(inside.excluded && inside.contents.is_some());
    assert_eq!(names(&inside), ["Work"]);
    // A file, the top level and an unknown id refuse the whole list.
    for wrong in ["F3", "ROOT", "NOWHERE"] {
        is_error(
            &core
                .set_selection(id.clone(), vec!["PIC".to_owned(), wrong.to_owned()])
                .await,
            "UnknownFolder",
        );
    }
    assert_eq!(core.selection(id.clone()).await.unwrap().excluded, ["DOC"]);
    daemon.stop().await;

    world
        .microsoft
        .script(|script| script.delta.insert("after", DeltaReply::Status(501)));
    let daemon = world.core().await;
    let core = &daemon.core;
    assert_eq!(core.selection(id.clone()).await.unwrap().excluded, ["DOC"]);
    core.set_selection(id.clone(), Vec::new()).await.unwrap();
    let summary = core.folder_tree_summary(id.clone()).await.unwrap();
    assert_eq!(summary.kept_bytes, Some(1107));
    daemon.stop().await;
}

/// While the drive is listed again the last figures are given, but none of an old choice of
/// folders; and a start in the middle of it gives none, rather than the sums of a mixture.
#[tokio::test(flavor = "multi_thread")]
async fn totals_are_never_of_a_mixture_or_an_old_choice() {
    let mut world = world().await;
    world.timing.changes = Duration::from_millis(100);
    small_drive(&world);
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    let core = daemon.core.clone();
    read_whole(&core, &id).await;
    let before = core.folder_tree_summary(id.clone()).await.unwrap();
    world.microsoft.script(|script| {
        let page = vec![root(), folder("DOC", "ROOT", "Documents")];
        script.delta.insert("", DeltaReply::Next(page, "slow"));
        let slow = DeltaReply::Last(vec![folder("PIC", "ROOT", "Pictures")], "again");
        let slow = DeltaReply::After(Duration::from_secs(60), Box::new(slow));
        script.delta.insert("slow", slow);
        script
            .delta
            .insert("after", DeltaReply::Resync("resyncChangesApplyDifferences"));
    });
    eventually(async || tokens(&world).contains(&"slow".to_owned())).await;
    assert_eq!(core.folder_tree_summary(id.clone()).await.unwrap(), before);
    core.set_selection(id.clone(), vec!["DOC".to_owned()])
        .await
        .unwrap();
    let after = core.folder_tree_summary(id.clone()).await.unwrap();
    assert_eq!(
        after,
        FolderTreeSummary {
            kept_folders: None,
            kept_files: None,
            kept_bytes: None,
            ..before.clone()
        }
    );
    // What a folder holds is the same whatever is chosen.
    let top = list(&core, &id, None).await;
    assert_eq!(top.contents.map(|contents| contents.bytes), before.bytes);
    assert!(top.subfolders[0].excluded);
    daemon.stop().await;

    let daemon = world.core().await;
    let core = &daemon.core;
    let summary = core.folder_tree_summary(id.clone()).await.unwrap();
    assert_eq!(summary, FolderTreeSummary::default());
    assert_eq!(list(core, &id, None).await.contents, None);
    world.microsoft.script(|script| {
        let last = DeltaReply::Last(vec![folder("PIC", "ROOT", "Pictures")], "again");
        script.delta.insert("slow", last);
    });
    daemon.stop().await;
    let daemon = world.core().await;
    read_whole(&daemon.core, &id).await;
    let summary = daemon.core.folder_tree_summary(id).await.unwrap();
    assert_eq!((summary.folders, summary.kept_folders), (Some(2), Some(1)));
    daemon.stop().await;
}

/// A level that changes between two of its pages is read again: the second page is of the new one.
#[tokio::test(flavor = "multi_thread")]
async fn a_level_that_changes_between_pages_is_read_again() {
    let mut world = world().await;
    world.timing.check_now_gap = Duration::ZERO;
    small_drive(&world);
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    let core = daemon.core.clone();
    let first = read_whole(&core, &id).await;
    let page = async |after: Option<(&str, &str)>| {
        let after = after.map(|(name, id)| (name.to_owned(), id.to_owned()));
        core.list_remote_folders(id.clone(), None, after, 1)
            .await
            .unwrap()
    };
    let one = page(None).await;
    assert_eq!((names(&one), one.more), (vec!["Documents"], true));
    world.microsoft.script(|script| {
        let changes = vec![deleted("PIC", "ROOT"), folder("NEW", "ROOT", "New")];
        script
            .delta
            .insert("after", DeltaReply::Last(changes, "later"));
    });
    eventually(async || {
        core.check_now(id.clone()).await.unwrap();
        status(&core, &id).await.revision > first.revision
    })
    .await;
    let two = page(Some(("Documents", "DOC"))).await;
    assert_eq!((names(&two), two.more), (vec!["New"], false));
    daemon.stop().await;
}

/// What no tree can hold is listed with its reason, in pages.
#[tokio::test(flavor = "multi_thread")]
async fn items_without_a_place_are_listed() {
    let world = world().await;
    world.microsoft.script(|script| {
        script.delta.insert(
            "",
            DeltaReply::Last(
                vec![
                    root(),
                    folder("DOC", "ROOT", "Documents"),
                    folder("A", "DOC", "bad/name"),
                    file("A1", "A", "inside.txt", 1),
                    file("B1", "NEVER", "lost.txt", 1),
                ],
                "after",
            ),
        );
    });
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Personal).await;
    let core = &daemon.core;
    read_whole(core, &id).await;
    let page = core.list_unusable_items(id.clone(), None, 1).await.unwrap();
    assert!(page.more);
    let first = &page.items[0];
    assert_eq!(first.id, "A");
    assert_eq!(first.name.as_deref(), Some("bad/name"));
    assert_eq!(
        first.parent_path.as_deref(),
        Some(&["Documents".to_owned()][..])
    );
    assert_eq!((first.reason, first.below), (UnusableReason::Name, 1));
    let page = core
        .list_unusable_items(id.clone(), Some("A".to_owned()), 10)
        .await
        .unwrap();
    assert!(!page.more);
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].id, "NEVER");
    assert_eq!(page.items[0].reason, UnusableReason::FolderMissing);
    let summary = core.folder_tree_summary(id.clone()).await.unwrap();
    assert_eq!(summary.unusable, Some(2));
    daemon.stop().await;
}

/// An organisation gave the user a new OneDrive: its tree is read, and nothing of the old one is
/// shown.
#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_drive_has_its_own_tree() {
    let world = world().await;
    small_drive(&world);
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Work).await;
    read_whole(&daemon.core, &id).await;
    let old = drive_of(&world);
    daemon.stop().await;
    world.microsoft.script(|script| {
        script.graph_as = Some(Account::WorkNewDrive);
        script.delta.insert(
            "",
            DeltaReply::Last(vec![root(), folder("X", "ROOT", "Fresh")], "fresh"),
        );
        script.delta.insert("after", DeltaReply::Status(404));
    });
    let daemon = world.core().await;
    let core = &daemon.core;
    eventually(async || {
        core.list_remote_folders(id.clone(), None, None, 10)
            .await
            .is_ok_and(|page| names(&page) == ["Fresh"])
    })
    .await;
    assert_eq!(read_whole(core, &id).await.problem, None);
    daemon.stop().await;
    let account = &world.account_file_json()["accounts"][0];
    assert_eq!(account.get("replaced_drives"), None);
    let store = open_database(&world, &id);
    assert_eq!(store.drive(&old).unwrap(), None);
    let new = DriveId::new(account["identity"]["drive_id"].as_str().unwrap()).unwrap();
    assert!(store.drive(&new).unwrap().is_some());
}

/// The old drive's tree and excluded folders stay while the account file still names the old
/// drive: the next start begins with that one.
#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_drive_is_kept_until_the_new_one_is_written_down() {
    let mut world = world().await;
    world.timing.check_now_gap = Duration::ZERO;
    small_drive(&world);
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Work).await;
    let core = daemon.core.clone();
    read_whole(&core, &id).await;
    core.set_selection(id.clone(), vec!["PIC".to_owned()])
        .await
        .unwrap();
    let old = drive_of(&world);
    {
        let _unwritable = Unwritable::new(&world);
        world.microsoft.script(|script| {
            script.graph_as = Some(Account::WorkNewDrive);
            let fresh = vec![root(), folder("X", "ROOT", "Fresh")];
            script.delta.insert("", DeltaReply::Last(fresh, "fresh"));
        });
        eventually(async || {
            core.check_now(id.clone()).await.unwrap();
            core.list_remote_folders(id.clone(), None, None, 10)
                .await
                .is_ok_and(|page| names(&page) == ["Fresh"])
        })
        .await;
        // A round of its own, after the account changed.
        let asked = tokens(&world).len();
        eventually(async || {
            core.check_now(id.clone()).await.unwrap();
            tokens(&world).len() > asked + 1
        })
        .await;
        drop(core);
        daemon.stop().await;
    }
    assert_eq!(drive_of(&world), old);
    let store = open_database(&world, &id);
    let key = store.drive(&old).unwrap().unwrap();
    assert_eq!(store.tree(key).exclusions().unwrap().len(), 1);
}

/// The new drive is taken, and its tree read, also when the storage cannot be read: the old
/// drive's id is never used after the identity check.
#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_drive_is_taken_though_the_quota_fails() {
    let world = world().await;
    small_drive(&world);
    let mut daemon = world.core().await;
    let id = add(&world, &mut daemon, Account::Work).await;
    read_whole(&daemon.core, &id).await;
    let old = world.account_file_json()["accounts"][0]["identity"]["drive_id"].clone();
    daemon.stop().await;
    let asked = tokens(&world).len();
    world.microsoft.script(|script| {
        script.graph_as = Some(Account::WorkNewDrive);
        script.quota = QuotaAnswer::Status(501);
        let fresh = vec![root(), folder("X", "ROOT", "Fresh")];
        script.delta.insert("", DeltaReply::Last(fresh, "fresh"));
    });
    let daemon = world.core().await;
    let core = &daemon.core;
    eventually(async || {
        core.list_remote_folders(id.clone(), None, None, 10)
            .await
            .is_ok_and(|page| names(&page) == ["Fresh"])
    })
    .await;
    let drives: Vec<String> = world.microsoft.script(|script| {
        let new = script.delta_requests[asked..].iter();
        new.map(|(drive, _)| drive.clone()).collect()
    });
    assert!(drives.iter().all(|drive| *drive != old), "{drives:?}");
    assert_ne!(
        world.account_file_json()["accounts"][0]["identity"]["drive_id"],
        old
    );
    daemon.stop().await;
}
