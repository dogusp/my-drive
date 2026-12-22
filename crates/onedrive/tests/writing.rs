//! Writing to the drive against a fake OneDrive that keeps its state and loses answers
//! (`fake_drive`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    unreachable_pub,
    missing_docs,
    reason = "test helpers: a panic is how a test fails"
)]

mod common;
mod fake_drive;

use std::sync::{Arc, Mutex};

use fake_drive::{DRIVE, Elsewhere, FakeDrive, Fault, ROOT, WORK_DRIVE};
use my_drive_onedrive::{
    Cancelled, Destination, DriveId, Error, FileContent, FileHash, ItemId, ItemKind, ItemName,
    KnownVersion, NameFor, NameProblem, QuickXorHash, Recycled, Relocated, Relocation,
    SMALL_UPLOAD_MAX, Timestamp, Upload, UploadEnd, UploadRecord, UploadSession, UploadSource,
    UploadStart, UploadTo, UploadUrl, WriteRefusal, Written,
};
use proptest::prelude::*;

const UNIT: usize = 320 * 1024;
const MIB: usize = 1024 * 1024;

fn drive() -> DriveId {
    DriveId::new(DRIVE).unwrap()
}

fn id(text: &str) -> ItemId {
    ItemId::new(text).unwrap()
}

fn name(text: &str) -> ItemName {
    ItemName::new(text).unwrap()
}

fn at(parent: &str, text: &str) -> Destination {
    Destination {
        parent: id(parent),
        name: name(text),
    }
}

fn content(bytes: &[u8]) -> FileContent {
    FileContent {
        size: bytes.len() as u64,
        hash: QuickXorHash::of(bytes),
    }
}

/// Bytes that differ everywhere, so a mix of two contents is neither of them, and whose hashes
/// differ: `QuickXorHash` is linear, so contents that differ by a pattern may share one.
fn bytes(seed: u8, length: usize) -> Vec<u8> {
    let mut state = u64::from(seed) + 1;
    (0..length)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            state.to_le_bytes()[7]
        })
        .collect()
}

#[test]
fn the_tests_contents_have_hashes_of_their_own() {
    for length in [1, 90, 400, UNIT, 10 * MIB + 77] {
        let [one, two, three] = [1, 2, 3].map(|seed| content(&bytes(seed, length)));
        assert!(one != two && two != three && one != three, "{length}");
    }
}

fn new_file(text: &str, bytes: &[u8]) -> Upload {
    Upload {
        to: UploadTo::New(at(ROOT, text)),
        content: content(bytes),
        modified: Timestamp::from_unix_millis(1_700_000_000_123),
    }
}

/// The version of `item` the drive shows now.
fn known(fake: &FakeDrive, item: &str) -> KnownVersion {
    let state = fake.state();
    let held = state.items[item].content.as_deref().map(content);
    KnownVersion::new(Some(&state.etag(item)), Some(&state.ctag(item)), held).unwrap()
}

fn replacement(fake: &FakeDrive, item: &str, bytes: &[u8]) -> Upload {
    Upload {
        to: UploadTo::Replace {
            item: id(item),
            known: known(fake, item),
        },
        content: content(bytes),
        modified: None,
    }
}

async fn session(fake: &FakeDrive, upload: &Upload) -> UploadSession {
    let drive = DriveId::new(&fake.state().drive).unwrap();
    match fake.graph.start_upload(&drive, upload).await.unwrap() {
        UploadStart::Session(session) => *session,
        UploadStart::Ended(written) => panic!("{written:?}"),
    }
}

async fn go_on(
    fake: &FakeDrive,
    session: &mut UploadSession,
    bytes: &[u8],
) -> Result<UploadEnd, Error> {
    let source = Arc::new(bytes.to_vec());
    fake.graph.continue_upload(session, &source, &|_| {}).await
}

async fn whole_upload(fake: &FakeDrive, upload: &Upload, bytes: &[u8]) -> Written {
    let mut session = session(fake, upload).await;
    match go_on(fake, &mut session, bytes).await.unwrap() {
        UploadEnd::Written(written) => written,
        other => panic!("{other:?}"),
    }
}

/// A session as a new process finds it in the state database.
fn stored(url: &str, record: &UploadRecord) -> UploadSession {
    UploadSession::stored(UploadUrl::new(url.to_owned()).unwrap(), record.clone())
}

fn put_there(relocated: Relocated) -> my_drive_onedrive::DriveItem {
    match relocated {
        Relocated::AlreadyThere(item) => *item,
        other => panic!("{other:?}"),
    }
}

fn done(written: Written) -> my_drive_onedrive::DriveItem {
    match written {
        Written::Done(item) => *item,
        other => panic!("{other:?}"),
    }
}

fn there(written: Written) -> my_drive_onedrive::DriveItem {
    match written {
        Written::AlreadyThere(item) => *item,
        other => panic!("{other:?}"),
    }
}

// --- Folders, moves, times, the recycle bin -------------------------------------------------

#[tokio::test]
async fn a_folder_is_created_once_whatever_happens_to_the_answer() {
    let fake = FakeDrive::start().await;
    let to = at(ROOT, "50% #1 it's");
    let item = done(fake.graph.create_folder(&drive(), &to).await.unwrap());
    assert_eq!(item.name, to.name);
    // Again, as after a crash.
    let again = there(fake.graph.create_folder(&drive(), &to).await.unwrap());
    assert_eq!(again.id, item.id);
    // The answer is lost: found at once.
    for fault in [Fault::LostAfter, Fault::FailedAfter(504)] {
        fake.state().faults = [fault].into();
        let lost = at(
            item.id.as_str(),
            &format!("{fault:?}").replace(['(', ')'], ""),
        );
        there(fake.graph.create_folder(&drive(), &lost).await.unwrap());
    }
    // Nothing was done: an error, and nothing there.
    fake.state().faults = [Fault::LostBefore].into();
    let never = at(ROOT, "never");
    let result = fake.graph.create_folder(&drive(), &never).await;
    assert!(matches!(result, Err(Error::Offline { .. })), "{result:?}");
    assert_eq!(fake.state().find(ROOT, "never"), None);
}

#[tokio::test]
async fn a_folder_does_not_take_a_name_from_anything_else() {
    let fake = FakeDrive::start().await;
    fake.state().add("F!1", ROOT, "Notes", Some(b"text"));
    fake.state().add("D!1", ROOT, "Photos", None);
    for (wanted, holder) in [("Notes", "F!1"), ("photos", "D!1")] {
        match fake
            .graph
            .create_folder(&drive(), &at(ROOT, wanted))
            .await
            .unwrap()
        {
            Written::Refused(WriteRefusal::NameTaken {
                existing: Some(existing),
            }) => {
                assert_eq!(existing.id.as_str(), holder);
            }
            other => panic!("{other:?}"),
        }
    }
    let gone = fake
        .graph
        .create_folder(&drive(), &at("D!9", "x"))
        .await
        .unwrap();
    assert_eq!(gone, Written::Refused(WriteRefusal::ParentGone));
}

#[tokio::test]
async fn a_root_with_another_id_refuses_and_changes_nothing() {
    let fake = FakeDrive::start().await;
    let data = bytes(1, 10);
    let upload = Upload {
        to: UploadTo::New(at("R!0", "a")),
        ..new_file("a", &data)
    };
    let gone = Written::Refused(WriteRefusal::ParentGone);
    match fake.graph.start_upload(&drive(), &upload).await.unwrap() {
        UploadStart::Ended(ended) => assert_eq!(ended, gone),
        UploadStart::Session(_) => panic!("a session in a folder that is not there"),
    }
    let folder = fake.graph.create_folder(&drive(), &at("R!0", "b")).await;
    assert_eq!(folder.unwrap(), gone);
    // While the root cannot be read either, nothing is said about the folder.
    fake.state().faults = [Fault::Refuse(404); 3].into();
    let unknown = fake.graph.create_folder(&drive(), &at("R!0", "b")).await;
    assert!(
        matches!(unknown, Err(Error::Provider { .. })),
        "{unknown:?}"
    );
    assert_eq!(fake.state().items.len(), 1);
}

#[tokio::test]
async fn names_onedrive_cannot_hold_never_leave_the_computer() {
    let fake = FakeDrive::start().await;
    let refused = Written::Refused(WriteRefusal::NameNotAllowed(Some(NameProblem::Character(
        ':',
    ))));
    let graph = &fake.graph;
    assert_eq!(
        graph
            .create_folder(&drive(), &at(ROOT, "a:b"))
            .await
            .unwrap(),
        refused
    );
    let upload = new_file("a:b", b"x");
    assert!(matches!(
        graph.start_upload(&drive(), &upload).await.unwrap(),
        UploadStart::Ended(ended) if ended == refused
    ));
    let source = Arc::new(b"x".to_vec());
    assert_eq!(
        graph
            .upload_small(&drive(), &upload, &source)
            .await
            .unwrap(),
        refused
    );
    fake.state().add("F!1", ROOT, "a", Some(b"x"));
    let known = known(&fake, "F!1");
    let to = Relocation::Rename(name("a:b"));
    assert_eq!(
        graph
            .relocate(&drive(), &id("F!1"), &known, &to, NameFor::File)
            .await
            .unwrap(),
        Relocated::Refused(WriteRefusal::NameNotAllowed(Some(NameProblem::Character(
            ':'
        ))))
    );
    assert!(fake.state().seen.is_empty());
}

#[tokio::test]
async fn an_item_moves_and_is_renamed_only_as_the_version_we_knew() {
    let fake = FakeDrive::start().await;
    fake.state().add("D!1", ROOT, "Folder", None);
    fake.state().add("F!1", ROOT, "a.txt", Some(b"one"));
    fake.state().add("F!2", "D!1", "taken.txt", Some(b"two"));
    let item = id("F!1");
    let relocate = async |known: &KnownVersion, to: Relocation| {
        fake.graph
            .relocate(&drive(), &item, known, &to, NameFor::File)
            .await
            .unwrap()
    };
    let first = known(&fake, "F!1");
    let to = Relocation::MoveAndRename(at("D!1", "b.txt"));
    // One request does both, and the answer is lost.
    fake.state().faults = [Fault::Fine, Fault::Fine, Fault::LostAfter].into();
    let moved = put_there(relocate(&first, to.clone()).await);
    assert_eq!((moved.id.as_str(), moved.name.as_str()), ("F!1", "b.txt"));
    // Again after a crash, with the version from before.
    put_there(relocate(&first, to).await);
    // Something else with that version is refused, and says what is there now.
    match relocate(&first, Relocation::Rename(name("c.txt"))).await {
        Relocated::Refused(WriteRefusal::Changed {
            current: Some(current),
        }) => {
            assert_eq!(current.name.as_str(), "b.txt");
        }
        other => panic!("{other:?}"),
    }
    let second = known(&fake, "F!1");
    fake.state().seen.clear();
    match relocate(&second, Relocation::Rename(name("Taken.txt"))).await {
        Relocated::Refused(WriteRefusal::NameTaken {
            existing: Some(existing),
        }) => {
            assert_eq!(existing.id.as_str(), "F!2");
        }
        other => panic!("{other:?}"),
    }
    // Nobody relies on the server to refuse a taken name here.
    assert!(fake.state().seen.iter().all(|seen| seen.method == "GET"));
    assert_eq!(
        relocate(&second, Relocation::Move(id("D!9"))).await,
        Relocated::Refused(WriteRefusal::ParentGone)
    );
    let back = relocate(&second, Relocation::Move(id(ROOT))).await;
    assert!(matches!(back, Relocated::Done(_)), "{back:?}");
    let third = known(&fake, "F!1");
    fake.state().items.remove("F!1");
    assert_eq!(
        relocate(&third, Relocation::Rename(name("d"))).await,
        Relocated::Refused(WriteRefusal::Gone)
    );
}

#[tokio::test]
async fn deleting_goes_to_the_recycle_bin_and_only_for_the_version_we_knew() {
    let fake = FakeDrive::start().await;
    fake.state().add("F!1", ROOT, "a", Some(b"one"));
    let first = known(&fake, "F!1");
    fake.state().elsewhere = [(0, Elsewhere::Write("F!1".to_owned(), b"new".to_vec()))].into();
    match fake
        .graph
        .recycle(&drive(), &id("F!1"), &first)
        .await
        .unwrap()
    {
        Recycled::Refused(WriteRefusal::Changed {
            current: Some(current),
        }) => {
            assert_eq!(current.size, Some(3));
        }
        other => panic!("{other:?}"),
    }
    let second = known(&fake, "F!1");
    fake.state().faults = [Fault::LostAfter].into();
    let recycle = async || fake.graph.recycle(&drive(), &id("F!1"), &second).await;
    assert_eq!(recycle().await.unwrap(), Recycled::AlreadyGone);
    assert_eq!(recycle().await.unwrap(), Recycled::AlreadyGone);
    let state = fake.state();
    assert_eq!(state.recycled.len(), 1);
    assert_eq!(state.recycled[0].1.content.as_deref(), Some(&b"new"[..]));
    let deletes: Vec<_> = (state.seen.iter())
        .filter(|seen| seen.method == "DELETE")
        .collect();
    assert_eq!(deletes.len(), 3);
    assert!(
        deletes
            .iter()
            .all(|seen| seen.path.ends_with("/items/F!1") && seen.if_match.is_some())
    );
}

#[tokio::test]
async fn a_delete_whose_drive_cannot_be_read_is_not_taken_for_done() {
    let fake = FakeDrive::start().await;
    fake.state().add("F!1", ROOT, "a", Some(b"one"));
    let known = known(&fake, "F!1");
    // The delete says 404, so does the item, and so does the drive's root.
    fake.state().faults = [Fault::Refuse(404), Fault::Refuse(404), Fault::Refuse(404)].into();
    let result = fake.graph.recycle(&drive(), &id("F!1"), &known).await;
    assert!(matches!(result, Err(Error::Provider { .. })), "{result:?}");
}

#[tokio::test]
async fn a_time_is_set_alone() {
    let fake = FakeDrive::start().await;
    fake.state().add("F!1", ROOT, "a", Some(b"one"));
    let known = known(&fake, "F!1");
    let time = Timestamp::from_unix_millis(1_700_000_000_123).unwrap();
    let set = async || {
        fake.graph
            .set_modified(&drive(), &id("F!1"), &known, time)
            .await
    };
    let first = set().await.unwrap();
    assert!(
        matches!(&first, Relocated::Done(item) if item.modified == Some(time)),
        "{first:?}"
    );
    put_there(set().await.unwrap());
    let body = fake.state().seen[0].body.clone();
    assert_eq!(
        String::from_utf8(body).unwrap(),
        r#"{"fileSystemInfo":{"lastModifiedDateTime":"2023-11-14T22:13:20.123Z"}}"#
    );
}

#[tokio::test]
async fn throttling_is_obeyed_and_refusals_keep_their_meaning() {
    let fake = FakeDrive::start().await;
    fake.state().faults = [Fault::Refuse(429), Fault::Refuse(503)].into();
    done(
        fake.graph
            .create_folder(&drive(), &at(ROOT, "a"))
            .await
            .unwrap(),
    );
    fake.state().faults = [Fault::Refuse(429); 4].into();
    let result = fake.graph.create_folder(&drive(), &at(ROOT, "b")).await;
    assert!(matches!(result, Err(Error::Throttled { .. })), "{result:?}");
    for (status, refusal) in [
        (423, WriteRefusal::Locked),
        (507, WriteRefusal::QuotaFull),
        (413, WriteRefusal::TooLarge),
    ] {
        fake.state().faults = [Fault::Refuse(status)].into();
        let written = fake
            .graph
            .create_folder(&drive(), &at(ROOT, "b"))
            .await
            .unwrap();
        assert_eq!(written, Written::Refused(refusal));
    }
    fake.state().faults = [Fault::Refuse(403)].into();
    let written = fake
        .graph
        .create_folder(&drive(), &at(ROOT, "b"))
        .await
        .unwrap();
    assert!(matches!(
        written,
        Written::Refused(WriteRefusal::NoPermission(_))
    ));
    // An access token that is too old: a new one, and the write goes on.
    fake.state().faults = [Fault::Refuse(401)].into();
    done(
        fake.graph
            .create_folder(&drive(), &at(ROOT, "b"))
            .await
            .unwrap(),
    );
}

// --- Uploads ----------------------------------------------------------------------------------

#[tokio::test]
async fn a_new_file_arrives_whole_with_its_time() {
    let fake = FakeDrive::start().await;
    let data = bytes(1, 10 * MIB + 5);
    let upload = new_file("big #1.bin", &data);
    let mut session = session(&fake, &upload).await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let end = fake
        .graph
        .continue_upload(&mut session, &Arc::new(data.clone()), &move |record| {
            let sizes = (record.sent.size, record.sending.size);
            sink.lock().unwrap().push(sizes);
        })
        .await
        .unwrap();
    let UploadEnd::Written(written) = end else {
        panic!("{end:?}")
    };
    let item = done(written);
    assert_eq!(item.modified, upload.modified);
    let (first, all) = (10 * MIB as u64, data.len() as u64);
    assert_eq!(*seen.lock().unwrap(), [(0, first), (first, all)]);
    let state = fake.state();
    assert_eq!(state.items[item.id.as_str()].content.as_ref(), Some(&data));
    // One session, two parts, no look at the drive in between.
    let methods: Vec<_> = state.seen.iter().map(|seen| seen.method.as_str()).collect();
    assert_eq!(methods, ["POST", "PUT", "PUT"]);
    let body = String::from_utf8(state.seen[0].body.clone()).unwrap();
    assert!(
        body.contains(&format!("\"fileSize\":{}", data.len())),
        "{body}"
    );
}

#[tokio::test]
async fn new_content_replaces_only_what_we_knew() {
    let fake = FakeDrive::start().await;
    let (old, new, other) = (bytes(1, 100), bytes(2, 3 * UNIT + 7), bytes(3, 50));
    fake.state().add("F!1", ROOT, "a", Some(&old));
    let upload = replacement(&fake, "F!1", &new);
    done(whole_upload(&fake, &upload, &new).await);
    {
        let state = fake.state();
        assert_eq!(state.items["F!1"].content.as_ref(), Some(&new));
        // The content's own tag, the last look right before the last part, and that one short.
        assert_eq!(state.seen[0].if_match.as_deref(), Some("\"c:F!1,1\""));
        let last: Vec<_> = state.seen.iter().rev().take(2).collect();
        assert_eq!(
            (last[1].method.as_str(), last[0].method.as_str()),
            ("GET", "PUT")
        );
        assert!(last[0].body.len() <= UNIT);
    }
    // The same call again, as after a crash that lost the outcome.
    let again = fake.graph.start_upload(&drive(), &upload).await.unwrap();
    assert!(
        matches!(again, UploadStart::Ended(Written::AlreadyThere(_))),
        "{again:?}"
    );

    // Changed before the session: refused at once.
    let upload = replacement(&fake, "F!1", &old);
    fake.state().write_elsewhere("F!1", &other);
    let refused = fake.graph.start_upload(&drive(), &upload).await.unwrap();
    assert!(matches!(
        refused,
        UploadStart::Ended(Written::Refused(WriteRefusal::Changed { current: Some(_) }))
    ));
    assert_eq!(fake.state().items["F!1"].content.as_ref(), Some(&other));
}

#[tokio::test]
async fn a_change_during_the_parts_stops_the_last_one() {
    // Whether or not the server itself checks at the end.
    for checks_at_the_end in [true, false] {
        for before_request in 1..=2 {
            let fake = FakeDrive::start().await;
            let (old, new, other) = (bytes(1, 100), bytes(2, 2 * UNIT + 7), bytes(3, 50));
            fake.state().add("F!1", ROOT, "a", Some(&old));
            fake.state().checks_at_the_end = checks_at_the_end;
            let upload = replacement(&fake, "F!1", &new);
            let edit = Elsewhere::Write("F!1".to_owned(), other.clone());
            fake.state().elsewhere = [(before_request, edit)].into();
            let written = whole_upload(&fake, &upload, &new).await;
            assert!(
                matches!(
                    written,
                    Written::Refused(WriteRefusal::Changed { current: Some(_) })
                ),
                "{written:?}"
            );
            let state = fake.state();
            assert_eq!(state.items["F!1"].content.as_ref(), Some(&other));
            assert_eq!(state.open_sessions(), 0, "the session is ended");
        }
    }
}

#[tokio::test]
async fn a_rename_elsewhere_does_not_stop_new_content() {
    let fake = FakeDrive::start().await;
    let new = bytes(2, UNIT + 1);
    fake.state().add("F!1", ROOT, "a", Some(b"old"));
    let upload = replacement(&fake, "F!1", &new);
    let rename = |name: &str| Elsewhere::Rename("F!1".to_owned(), name.to_owned());
    fake.state().elsewhere = [(0, rename("b")), (2, rename("c"))].into();
    let item = done(whole_upload(&fake, &upload, &new).await);
    assert_eq!(item.name.as_str(), "c");
}

#[tokio::test]
async fn new_tags_on_the_same_content_do_not_stop_an_upload() {
    let fake = FakeDrive::start().await;
    let (old, new) = (bytes(1, 100), bytes(2, 200));
    fake.state().add("F!1", ROOT, "a", Some(&old));
    // As on a work drive: only the eTag is known, and it moved by itself.
    let etag = fake.state().etag("F!1");
    fake.state().items.get_mut("F!1").unwrap().etag = 7;
    let upload = |content_known| Upload {
        to: UploadTo::Replace {
            item: id("F!1"),
            known: KnownVersion::new(Some(&etag), None, content_known).unwrap(),
        },
        content: content(&new),
        modified: None,
    };
    // Without the content nobody can tell, so it is a change.
    let refused = fake
        .graph
        .start_upload(&drive(), &upload(None))
        .await
        .unwrap();
    assert!(matches!(
        refused,
        UploadStart::Ended(Written::Refused(WriteRefusal::Changed { .. }))
    ));
    done(whole_upload(&fake, &upload(Some(content(&old))), &new).await);
    assert_eq!(fake.state().items["F!1"].content.as_ref(), Some(&new));
}

#[tokio::test]
async fn a_name_taken_during_the_upload_stays_with_who_took_it() {
    let fake = FakeDrive::start().await;
    let (new, other) = (bytes(1, 700), bytes(2, 5));
    let theirs = Elsewhere::Create(ROOT.to_owned(), "A.txt".to_owned(), other.clone());
    fake.state().elsewhere = [(1, theirs)].into();
    let written = whole_upload(&fake, &new_file("a.txt", &new), &new).await;
    assert!(matches!(
        written,
        Written::Refused(WriteRefusal::NameTaken { existing: Some(_) })
    ));
    let state = fake.state();
    let holder = state.find(ROOT, "a.txt").unwrap();
    assert_eq!(state.items[&holder].content.as_ref(), Some(&other));
    assert_eq!(state.open_sessions(), 0);
}

#[tokio::test]
async fn an_upload_goes_on_after_a_restart_where_the_server_got_to() {
    let fake = FakeDrive::start().await;
    let data = bytes(1, 20 * MIB + 9);
    let upload = new_file("a", &data);
    let mut first = session(&fake, &upload).await;
    // The second part breaks, and so does every question after it.
    fake.state().faults = [Fault::Fine, Fault::LostBefore, Fault::LostBefore].into();
    let records = Mutex::new(first.record().clone());
    let keep = |record: &UploadRecord| *records.lock().unwrap() = record.clone();
    let source = Arc::new(data.clone());
    let result = fake.graph.continue_upload(&mut first, &source, &keep).await;
    assert!(matches!(result, Err(Error::Offline { .. })), "{result:?}");
    // Only what the state database keeps.
    let mut stored = stored(first.url().expose_secret(), &records.lock().unwrap());
    fake.state().seen.clear();
    let UploadEnd::Written(written) = go_on(&fake, &mut stored, &data).await.unwrap() else {
        panic!("expired");
    };
    let item = done(written);
    let state = fake.state();
    assert_eq!(state.items[item.id.as_str()].content.as_ref(), Some(&data));
    let sent: Vec<usize> = state.seen.iter().map(|seen| seen.body.len()).collect();
    assert_eq!(sent, [0, 10 * MIB, 9], "the first part is not sent again");
}

#[tokio::test]
async fn an_expired_session_is_told_from_a_finished_one() {
    let fake = FakeDrive::start().await;
    let data = bytes(1, 500);
    let upload = new_file("a", &data);
    let mut session = session(&fake, &upload).await;
    fake.state().expire_sessions();
    assert_eq!(
        go_on(&fake, &mut session, &data).await.unwrap(),
        UploadEnd::StartAgain
    );
    // The last part's answer is lost: the session is gone because the file is there.
    let mut session = self::session(&fake, &upload).await;
    fake.state().faults = [Fault::LostAfter].into();
    let UploadEnd::Written(written) = go_on(&fake, &mut session, &data).await.unwrap() else {
        panic!("expired");
    };
    there(written);
    assert_eq!(fake.state().items.len(), 2);
}

#[tokio::test]
async fn a_session_that_takes_less_than_it_was_sent_gets_the_rest() {
    let fake = FakeDrive::start().await;
    let data = bytes(1, 3 * UNIT + 11);
    fake.state().takes = Some(UNIT / 2 + 1);
    done(whole_upload(&fake, &new_file("a", &data), &data).await);
    let state = fake.state();
    let made = state.find(ROOT, "a").unwrap();
    assert_eq!(state.items[&made].content.as_ref(), Some(&data));
}

#[tokio::test]
async fn a_file_saved_during_its_upload_never_becomes_a_mix() {
    let fake = FakeDrive::start().await;
    let (hashed, saved) = (bytes(1, 10 * MIB + 5), bytes(2, 10 * MIB + 5));
    for shown in [saved.clone(), saved[..100].to_vec()] {
        let upload = new_file("a", &hashed);
        let mut session = session(&fake, &upload).await;
        let end = go_on(&fake, &mut session, &shown).await.unwrap();
        assert_eq!(
            end,
            UploadEnd::Written(Written::Refused(WriteRefusal::LocalChanged))
        );
        assert_eq!(fake.state().find(ROOT, "a"), None);
        assert_eq!(fake.state().open_sessions(), 0);
    }
}

#[tokio::test]
async fn an_answer_about_something_else_is_never_done() {
    let fake = FakeDrive::start().await;
    let data = bytes(1, 5);
    fake.state().mistaken = Some(("v1.0.0".to_owned(), "v2.0.0".to_owned()));
    let upload = new_file("v1.0.0", &data);
    match whole_upload(&fake, &upload, &data).await {
        Written::Misplaced {
            name: Some(name), ..
        } => assert_eq!(name.as_str(), "v2.0.0"),
        other => panic!("{other:?}"),
    }
    // The wrong item is left where it is.
    assert!(fake.state().find(ROOT, "v2.0.0").is_some());
    assert!(fake.state().recycled.is_empty());

    fake.state().alters = true;
    let written = whole_upload(&fake, &new_file("a.docx", &data), &data).await;
    assert!(matches!(written, Written::Altered(_)), "{written:?}");
}

#[tokio::test]
async fn an_answer_without_parent_or_hash_is_asked_for_again() {
    let fake = FakeDrive::start().await;
    fake.state().terse = true;
    let data = bytes(1, 5);
    let upload = new_file("a", &data);
    let mut session = session(&fake, &upload).await;
    let result = go_on(&fake, &mut session, &data).await;
    // Even the item itself says nothing: not confirmed, so not done.
    assert!(
        !matches!(result, Ok(UploadEnd::Written(Written::Done(_)))),
        "{result:?}"
    );
    fake.state().terse = false;
    let again = fake.graph.start_upload(&drive(), &upload).await.unwrap();
    assert!(matches!(
        again,
        UploadStart::Ended(Written::AlreadyThere(_))
    ));
}

#[tokio::test]
async fn a_session_that_cannot_be_used_leaves_the_single_request() {
    let fake = FakeDrive::start().await;
    let data = bytes(1, 5000);
    let source = Arc::new(data.clone());
    let upload = new_file("a", &data);
    fake.state().closed_sessions = true;
    let mut session = session(&fake, &upload).await;
    let no_session = UploadEnd::Written(Written::Refused(WriteRefusal::NoSession));
    assert_eq!(go_on(&fake, &mut session, &data).await.unwrap(), no_session);
    let item = done(
        fake.graph
            .upload_small(&drive(), &upload, &source)
            .await
            .unwrap(),
    );
    assert_eq!(item.modified, upload.modified);
    assert!(matches!(
        item.kind,
        ItemKind::File {
            hash: FileHash::Known(_),
            ..
        }
    ));
    there(
        fake.graph
            .upload_small(&drive(), &upload, &source)
            .await
            .unwrap(),
    );

    // An address that is not Microsoft's gets nothing.
    fake.state().session_host = Some("https://evil.example".to_owned());
    let upload = new_file("b", &data);
    let mut session = self::session(&fake, &upload).await;
    fake.state().seen.clear();
    assert_eq!(go_on(&fake, &mut session, &data).await.unwrap(), no_session);
    assert!(fake.state().seen.iter().all(|seen| seen.method == "GET"));
}

#[tokio::test]
async fn a_large_file_whose_session_closed_goes_in_one_request() {
    let fake = FakeDrive::start().await;
    let data = bytes(1, 10 * MIB + 77);
    let upload = new_file("a", &data);
    let mut first = session(&fake, &upload).await;
    fake.state().faults = [Fault::Fine, Fault::Refuse(401)].into();
    let no_session = UploadEnd::Written(Written::Refused(WriteRefusal::NoSession));
    assert_eq!(go_on(&fake, &mut first, &data).await.unwrap(), no_session);
    let source = Arc::new(data.clone());
    let small = fake.graph.upload_small(&drive(), &upload, &source).await;
    let item = done(small.unwrap());
    assert_eq!(item.modified, upload.modified);
    {
        let state = fake.state();
        assert_eq!(state.items[item.id.as_str()].content.as_ref(), Some(&data));
    }
    // More than Graph takes in one request is not read at all.
    let mut upload = new_file("b", b"");
    upload.content.size = SMALL_UPLOAD_MAX + 1;
    let small = fake.graph.upload_small(&drive(), &upload, &source).await;
    assert_eq!(small.unwrap(), Written::Refused(WriteRefusal::TooLarge));
}

#[tokio::test]
async fn empty_and_small_files_in_one_request() {
    let fake = FakeDrive::start().await;
    let empty = new_file("empty", b"");
    let none = fake.graph.start_upload(&drive(), &empty).await.unwrap();
    assert!(matches!(
        none,
        UploadStart::Ended(Written::Refused(WriteRefusal::NoSession))
    ));
    let nothing = Arc::new(Vec::new());
    done(
        fake.graph
            .upload_small(&drive(), &empty, &nothing)
            .await
            .unwrap(),
    );

    // Truncating a file that changed elsewhere meanwhile, then one that did not.
    fake.state().add("F!1", ROOT, "a", Some(b"one"));
    let truncate = replacement(&fake, "F!1", b"");
    fake.state().write_elsewhere("F!1", b"theirs");
    let refused = fake
        .graph
        .upload_small(&drive(), &truncate, &nothing)
        .await
        .unwrap();
    assert!(matches!(
        refused,
        Written::Refused(WriteRefusal::Changed { current: Some(_) })
    ));
    let truncate = replacement(&fake, "F!1", b"");
    fake.state().faults = [Fault::Fine, Fault::LostAfter].into();
    there(
        fake.graph
            .upload_small(&drive(), &truncate, &nothing)
            .await
            .unwrap(),
    );
    assert_eq!(fake.state().items["F!1"].content.as_deref(), Some(&b""[..]));

    let changed = fake
        .graph
        .upload_small(
            &drive(),
            &new_file("b", b"hashed"),
            &Arc::new(b"saved!".to_vec()),
        )
        .await
        .unwrap();
    assert_eq!(changed, Written::Refused(WriteRefusal::LocalChanged));
}

#[tokio::test]
async fn a_cancelled_upload_leaves_nothing() {
    let fake = FakeDrive::start().await;
    let data = bytes(1, 500);
    let session = session(&fake, &new_file("a", &data)).await;
    let cancel = async || fake.graph.cancel_upload(&session).await.unwrap();
    // An address that does not open ends nothing, and says so.
    fake.state().closed_sessions = true;
    assert_eq!(cancel().await, Cancelled::LeftToExpire);
    assert_eq!(fake.state().open_sessions(), 1);
    fake.state().closed_sessions = false;
    assert_eq!(cancel().await, Cancelled::Ended);
    assert_eq!(cancel().await, Cancelled::Ended);
    assert_eq!(fake.state().open_sessions(), 0);
    let foreign = stored("https://evil.example/up/x", session.record());
    let left = fake.graph.cancel_upload(&foreign).await.unwrap();
    assert_eq!(left, Cancelled::LeftToExpire);
    assert_eq!(fake.state().items.len(), 1);
}

/// The drive is asked after a lost answer; the write itself is not sent a second time.
#[tokio::test]
async fn no_write_is_sent_twice_after_a_lost_answer() {
    for fault in [
        Fault::LostAfter,
        Fault::FailedAfter(500),
        Fault::FailedAfter(504),
    ] {
        let fake = FakeDrive::start().await;
        fake.state().add("F!1", ROOT, "one", Some(b"one"));
        let writes = |fake: &FakeDrive| {
            let mut state = fake.state();
            let count = state
                .seen
                .iter()
                .filter(|seen| seen.method != "GET")
                .count();
            state.seen.clear();
            count
        };
        let data = bytes(1, 100);
        let source = Arc::new(data.clone());
        let lose = || fake.state().faults = [fault].into();

        lose();
        there(
            fake.graph
                .create_folder(&drive(), &at(ROOT, "folder"))
                .await
                .unwrap(),
        );
        assert_eq!(writes(&fake), 1, "a folder, {fault:?}");

        let version = known(&fake, "F!1");
        let to = Relocation::Rename(name("two"));
        // After the looks at the item and at who has the name.
        fake.state().faults = [Fault::Fine, Fault::Fine, fault].into();
        let moved = fake
            .graph
            .relocate(&drive(), &id("F!1"), &version, &to, NameFor::File)
            .await;
        put_there(moved.unwrap());
        assert_eq!(writes(&fake), 1, "a rename, {fault:?}");

        // After both looks at who has the name.
        fake.state().faults = [Fault::Fine, Fault::Fine, fault].into();
        let small = new_file("small", &data);
        there(
            fake.graph
                .upload_small(&drive(), &small, &source)
                .await
                .unwrap(),
        );
        // The content once; then the time, which the lost answer had left for later.
        let methods: Vec<_> = (fake.state().seen.iter())
            .map(|seen| seen.method.clone())
            .filter(|method| method != "GET")
            .collect();
        assert_eq!(methods, ["PUT", "PATCH"], "a small file, {fault:?}");
        writes(&fake);

        let large = new_file("session", &data);
        let mut open = session(&fake, &large).await;
        lose();
        let UploadEnd::Written(written) = go_on(&fake, &mut open, &data).await.unwrap() else {
            panic!("expired");
        };
        there(written);
        let parts = (fake.state().seen.iter())
            .filter(|seen| seen.method == "PUT")
            .count();
        assert_eq!(parts, 1, "a part, {fault:?}");
        writes(&fake);

        let version = known(&fake, "F!1");
        lose();
        let recycled = fake.graph.recycle(&drive(), &id("F!1"), &version).await;
        assert_eq!(recycled.unwrap(), Recycled::AlreadyGone);
        assert_eq!(writes(&fake), 1, "a delete, {fault:?}");
    }
}

// --- What the review of 2026-12-22 found --------------------------------------------------------

/// A server that does not check at the end, and an edit elsewhere while ours is told to wait.
#[tokio::test]
async fn the_request_that_makes_the_file_never_goes_out_on_an_old_look() {
    for drive in [DRIVE, WORK_DRIVE] {
        for status in [429, 503] {
            // The look, the last part told to wait, the edit; on a work drive also the commit.
            let waits = if drive == DRIVE { vec![2] } else { vec![2, 4] };
            for wait in waits {
                let fake = FakeDrive::start_with(drive).await;
                let (new, theirs) = (bytes(2, 700), bytes(3, 50));
                fake.state().add("F!1", ROOT, "a", Some(b"old"));
                fake.state().checks_at_the_end = false;
                let mut faults = vec![Fault::Fine; wait];
                faults.push(Fault::Refuse(status));
                fake.state().faults = faults.into();
                let edit = Elsewhere::Write("F!1".to_owned(), theirs.clone());
                fake.state().elsewhere = [(wait + 1, edit)].into();
                let written = whole_upload(&fake, &replacement(&fake, "F!1", &new), &new).await;
                assert!(
                    matches!(written, Written::Refused(WriteRefusal::Changed { .. })),
                    "{drive} {status} {wait}: {written:?}"
                );
                assert_eq!(fake.state().items["F!1"].content.as_ref(), Some(&theirs));
                assert!(!in_the_window(&fake.state()));
            }
        }
    }
}

#[tokio::test]
async fn one_request_looks_again_too_and_breaks_off_when_the_item_changed() {
    let (new, theirs) = (bytes(2, 2 * MIB + 5), bytes(3, 50));
    let source = Arc::new(new.clone());
    // Told to wait after the first look, the second, and the content; or the edit between looks.
    for (faults, edit_at) in [
        (vec![Fault::Fine, Fault::Fine, Fault::Refuse(429)], 3),
        (vec![], 1),
    ] {
        let fake = FakeDrive::start().await;
        fake.state().add("F!1", ROOT, "a", Some(b"old"));
        fake.state().checks_at_the_end = false;
        let upload = replacement(&fake, "F!1", &new);
        fake.state().faults = faults.into();
        let edit = Elsewhere::Write("F!1".to_owned(), theirs.clone());
        fake.state().elsewhere = [(edit_at, edit)].into();
        let written = fake.graph.upload_small(&drive(), &upload, &source).await;
        let written = written.unwrap();
        assert!(
            matches!(written, Written::Refused(WriteRefusal::Changed { .. })),
            "{written:?}"
        );
        assert_eq!(fake.state().items["F!1"].content.as_ref(), Some(&theirs));
    }
}

/// The parts of four files hang. Graph is still asked, and a fifth file does not look at its item
/// before its own turn has come.
#[tokio::test]
async fn parts_have_a_queue_of_their_own_and_nobody_looks_before_his_turn() {
    // The part that hangs is the deciding one, or one before it.
    for size in [100, 2 * UNIT + 5] {
        four_uploads_hang(size).await;
    }
}

async fn four_uploads_hang(size: usize) {
    let fake = Arc::new(FakeDrive::start().await);
    let mut running = Vec::new();
    for number in 1..=5 {
        let item = format!("F!{number}");
        let new = bytes(2, if number == 5 { 100 } else { size });
        fake.state().add(&item, ROOT, &item, Some(b"old"));
        let upload = replacement(&fake, &item, &new);
        let mut session = session(&fake, &upload).await;
        fake.state().holds_parts = true;
        fake.state().seen.clear();
        let fake = Arc::clone(&fake);
        running.push(tokio::spawn(async move {
            go_on(&fake, &mut session, &new).await.unwrap()
        }));
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    }
    let looked = fake.state().seen.len();
    assert_eq!(looked, 0, "the fifth looked at its item while it waits");
    let folder = async {
        let to = at(ROOT, "folder");
        fake.graph.create_folder(&drive(), &to).await.unwrap()
    };
    let folder = tokio::time::timeout(std::time::Duration::from_secs(5), folder).await;
    done(folder.expect("held up by parts"));
    // The fifth's item changes while it waits.
    fake.state().write_elsewhere("F!5", b"theirs");
    fake.state().checks_at_the_end = false;
    fake.state().holds_parts = false;
    let mut ends = Vec::new();
    for upload in running {
        ends.push(upload.await.unwrap());
    }
    let last = ends.pop().unwrap();
    assert!(
        ends.iter()
            .all(|end| matches!(end, UploadEnd::Written(Written::Done(_))))
    );
    assert!(
        matches!(
            &last,
            UploadEnd::Written(Written::Refused(WriteRefusal::Changed { .. }))
        ),
        "{last:?}"
    );
}

#[tokio::test]
async fn a_work_drives_new_content_appears_only_with_its_commit() {
    let fake = FakeDrive::start_with(WORK_DRIVE).await;
    let new = bytes(2, 2 * UNIT + 5);
    fake.state().add("F!1", ROOT, "a", Some(b"old"));
    let upload = replacement(&fake, "F!1", &new);
    done(whole_upload(&fake, &upload, &new).await);
    {
        let state = fake.state();
        let methods: Vec<_> = state.seen.iter().map(|seen| seen.method.as_str()).collect();
        assert_eq!(methods, ["POST", "PUT", "GET", "PUT", "GET", "POST"]);
        assert!(state.seen[5].body.is_empty() && state.seen[5].path.starts_with("/up/"));
        assert_eq!(state.items["F!1"].content.as_ref(), Some(&new));
    }

    // The process ends when everything is there but the commit; the next one makes the file.
    let newer = bytes(4, 900);
    let upload = replacement(&fake, "F!1", &newer);
    let mut open = session(&fake, &upload).await;
    fake.state().faults = [Fault::Fine, Fault::Fine, Fault::Fine, Fault::LostBefore]
        .into_iter()
        .chain([Fault::Fine; 4])
        .chain([Fault::LostBefore])
        .collect();
    let records = Mutex::new(open.record().clone());
    let keep = |record: &UploadRecord| *records.lock().unwrap() = record.clone();
    let source = Arc::new(newer.clone());
    let first = fake.graph.continue_upload(&mut open, &source, &keep).await;
    assert!(matches!(first, Err(Error::Offline { .. })), "{first:?}");
    assert_eq!(fake.state().items["F!1"].content.as_ref(), Some(&new));
    fake.state().faults.clear();
    let mut again = stored(open.url().expose_secret(), &records.lock().unwrap());
    let UploadEnd::Written(written) = go_on(&fake, &mut again, &newer).await.unwrap() else {
        panic!("not over");
    };
    done(written);
    assert_eq!(fake.state().items["F!1"].content.as_ref(), Some(&newer));

    // The commit's answer is lost.
    let newest = bytes(5, 800);
    let upload = replacement(&fake, "F!1", &newest);
    fake.state().faults = [Fault::Fine; 4]
        .into_iter()
        .chain([Fault::LostAfter])
        .collect();
    there(whole_upload(&fake, &upload, &newest).await);
}

#[tokio::test]
async fn a_session_never_gets_another_files_bytes() {
    let fake = FakeDrive::start().await;
    let (first, second) = (bytes(1, 20 * MIB), bytes(2, 20 * MIB));
    let upload = new_file("a", &first);
    let mut open = session(&fake, &upload).await;
    fake.state().faults = [Fault::Fine, Fault::LostBefore, Fault::LostBefore].into();
    let records = Mutex::new(open.record().clone());
    let keep = |record: &UploadRecord| *records.lock().unwrap() = record.clone();
    let source = Arc::new(first.clone());
    let cut = fake.graph.continue_upload(&mut open, &source, &keep).await;
    assert!(cut.is_err(), "{cut:?}");
    // A new process, and the file holds something else.
    let mut again = stored(open.url().expose_secret(), &records.lock().unwrap());
    let end = go_on(&fake, &mut again, &second).await.unwrap();
    assert_eq!(end, UploadEnd::StartAgain);
    assert_eq!(fake.state().find(ROOT, "a"), None);
    assert_eq!(fake.state().open_sessions(), 0);
}

/// The file held something else while its first part went out, and is right again now: its hash
/// is the upload's, what the server has is not.
#[tokio::test]
async fn a_session_that_was_sent_something_else_starts_again() {
    struct Flips(Vec<u8>, Vec<u8>, std::sync::atomic::AtomicBool);
    impl UploadSource for Flips {
        fn read_exact_at(&self, buffer: &mut [u8], offset: u64) -> std::io::Result<()> {
            let right = self.2.load(std::sync::atomic::Ordering::SeqCst);
            let shown = if right { &self.0 } else { &self.1 };
            shown.read_exact_at(buffer, offset)
        }
    }
    let fake = FakeDrive::start().await;
    let (right, wrong) = (bytes(1, 20 * MIB), bytes(2, 20 * MIB));
    let upload = new_file("a", &right);
    let mut open = session(&fake, &upload).await;
    let source = Arc::new(Flips(right.clone(), wrong, false.into()));
    fake.state().faults = [Fault::Fine, Fault::LostBefore, Fault::LostBefore].into();
    let records = Mutex::new(open.record().clone());
    let keep = |record: &UploadRecord| {
        if record.sending.size < 20 * MIB as u64 {
            *records.lock().unwrap() = record.clone();
        }
        source.2.store(true, std::sync::atomic::Ordering::SeqCst);
    };
    // In the same process the bytes that went out count.
    let end = fake
        .graph
        .continue_upload(&mut open, &source, &keep)
        .await
        .unwrap();
    assert_eq!(
        end,
        UploadEnd::Written(Written::Refused(WriteRefusal::LocalChanged))
    );
    // In another one the record does.
    fake.state().faults.clear();
    let mut open = session(&fake, &upload).await;
    source.2.store(false, std::sync::atomic::Ordering::SeqCst);
    fake.state().faults = [Fault::LostAfter, Fault::LostBefore].into();
    let cut = fake.graph.continue_upload(&mut open, &source, &keep).await;
    assert!(cut.is_err(), "{cut:?}");
    let mut again = stored(open.url().expose_secret(), &records.lock().unwrap());
    let end = fake
        .graph
        .continue_upload(&mut again, &source, &|_| {})
        .await;
    assert_eq!(end.unwrap(), UploadEnd::StartAgain);
    assert_eq!(fake.state().find(ROOT, "a"), None);
}

/// The answer to a part is lost and the process ends: the record names the part on its way too.
#[tokio::test]
async fn a_part_that_arrived_unanswered_is_not_sent_again() {
    let fake = FakeDrive::start().await;
    let data = bytes(1, 10 * MIB + 9);
    let mut open = session(&fake, &new_file("a", &data)).await;
    fake.state().faults = [Fault::LostAfter, Fault::LostBefore].into();
    let records = Mutex::new(open.record().clone());
    let keep = |record: &UploadRecord| *records.lock().unwrap() = record.clone();
    let source = Arc::new(data.clone());
    let cut = fake.graph.continue_upload(&mut open, &source, &keep).await;
    assert!(cut.is_err(), "{cut:?}");
    fake.state().seen.clear();
    let mut again = stored(open.url().expose_secret(), &records.lock().unwrap());
    let UploadEnd::Written(written) = go_on(&fake, &mut again, &data).await.unwrap() else {
        panic!("not over");
    };
    done(written);
    let sent: Vec<usize> = fake
        .state()
        .seen
        .iter()
        .map(|seen| seen.body.len())
        .collect();
    assert_eq!(sent, [0, 9]);
}

#[tokio::test]
async fn only_the_services_own_answer_is_an_altered_upload() {
    for terse in [false, true] {
        let fake = FakeDrive::start().await;
        fake.state().alters = true;
        fake.state().terse_uploads = terse;
        let data = bytes(1, 500);
        let upload = new_file("a.docx", &data);
        let Written::Altered(item) = whole_upload(&fake, &upload, &data).await else {
            panic!("not altered");
        };
        // Recorded as the remote side, the next upload replaces it like any other version.
        let next = bytes(2, 600);
        let next_upload = Upload {
            to: UploadTo::Replace {
                item: item.id.clone(),
                known: KnownVersion::of(&item).unwrap(),
            },
            content: content(&next),
            modified: None,
        };
        done(whole_upload(&fake, &next_upload, &next).await);
    }
    // The answer says too little, and somebody edits the file before it is read again.
    let fake = FakeDrive::start().await;
    fake.state().terse_uploads = true;
    let (new, theirs) = (bytes(1, 500), bytes(2, 60));
    fake.state().add("F!1", ROOT, "a", Some(b"old"));
    let upload = replacement(&fake, "F!1", &new);
    let edit = Elsewhere::Write("F!1".to_owned(), theirs.clone());
    fake.state().elsewhere = [(3, edit)].into();
    match whole_upload(&fake, &upload, &new).await {
        Written::Refused(WriteRefusal::Changed {
            current: Some(current),
        }) => assert_eq!(current.size, Some(60)),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_moved_item_with_another_content_is_not_the_known_version() {
    let fake = FakeDrive::start().await;
    fake.state().add("F!1", ROOT, "a", Some(b"one"));
    let version = known(&fake, "F!1");
    let to = Relocation::Rename(name("b"));
    let rename = async || {
        let item = id("F!1");
        fake.graph
            .relocate(&drive(), &item, &version, &to, NameFor::File)
            .await
            .unwrap()
    };
    // Its answer is lost, and somebody writes before the drive is asked.
    fake.state().faults = [Fault::Fine, Fault::Fine, Fault::LostAfter].into();
    let edit = Elsewhere::Write("F!1".to_owned(), b"theirs".to_vec());
    fake.state().elsewhere = [(3, edit)].into();
    for _ in 0..2 {
        match rename().await {
            Relocated::OtherContent(item) => assert_eq!(item.size, Some(6)),
            other => panic!("{other:?}"),
        }
    }
    // A folder has no content to doubt.
    fake.state().add("D!1", ROOT, "folder", None);
    let etag = fake.state().etag("D!1");
    let version = KnownVersion::new(Some(&etag), None, None).unwrap();
    let to = Relocation::Rename(name("other"));
    let moved = fake
        .graph
        .relocate(&drive(), &id("D!1"), &version, &to, NameFor::Folder)
        .await;
    assert!(matches!(moved.unwrap(), Relocated::Done(_)));
}

#[tokio::test]
async fn a_locked_file_or_a_full_drive_keeps_the_session() {
    for (status, refusal) in [(423, WriteRefusal::Locked), (507, WriteRefusal::QuotaFull)] {
        for (drive, before) in [(DRIVE, 1), (WORK_DRIVE, 1), (WORK_DRIVE, 3)] {
            let fake = FakeDrive::start_with(drive).await;
            let new = bytes(1, 500);
            fake.state().add("F!1", ROOT, "a", Some(b"old"));
            let mut open = session(&fake, &replacement(&fake, "F!1", &new)).await;
            let mut faults = vec![Fault::Fine; before];
            faults.push(Fault::Refuse(status));
            fake.state().faults = faults.into();
            let records = Mutex::new(open.record().clone());
            let keep = |record: &UploadRecord| *records.lock().unwrap() = record.clone();
            let source = Arc::new(new.clone());
            let end = fake.graph.continue_upload(&mut open, &source, &keep).await;
            assert_eq!(end.unwrap(), UploadEnd::Later(refusal.clone()));
            assert_eq!(fake.state().open_sessions(), 1);
            let mut again = stored(open.url().expose_secret(), &records.lock().unwrap());
            let UploadEnd::Written(written) = go_on(&fake, &mut again, &new).await.unwrap() else {
                panic!("not over");
            };
            done(written);
        }
    }
}

#[tokio::test]
async fn the_second_try_names_the_item_just_read() {
    let fake = FakeDrive::start().await;
    let (old, new) = (bytes(1, 100), bytes(2, 200));
    fake.state().add("F!1", ROOT, "a", Some(&old));
    let upload = replacement(&fake, "F!1", &new);
    // Both tags move, the content does not.
    {
        let mut state = fake.state();
        let item = state.items.get_mut("F!1").unwrap();
        (item.etag, item.ctag) = (5, 6);
    }
    session(&fake, &upload).await;
    let tags: Vec<_> = (fake.state().seen.iter())
        .filter_map(|seen| seen.if_match.clone())
        .collect();
    assert_eq!(tags, ["\"c:F!1,1\"", "\"F!1,5\""]);
}

#[tokio::test]
async fn a_file_the_service_is_still_making_is_waited_for() {
    let fake = FakeDrive::start().await;
    let data = bytes(1, 500);
    let mut open = session(&fake, &new_file("a", &data)).await;
    // `504`; the session wants nothing more; the file is not there at the first look.
    fake.state().faults = [Fault::Late(3)].into();
    let UploadEnd::Written(written) = go_on(&fake, &mut open, &data).await.unwrap() else {
        panic!("given up");
    };
    there(written);
    assert_eq!(fake.state().items.len(), 2);
}

#[tokio::test]
async fn a_lost_answer_does_not_cost_a_small_file_its_time() {
    let fake = FakeDrive::start().await;
    let data = bytes(1, 500);
    let upload = new_file("a", &data);
    fake.state().faults = [Fault::Fine, Fault::Fine, Fault::LostAfter].into();
    let source = Arc::new(data);
    let written = fake.graph.upload_small(&drive(), &upload, &source).await;
    assert_eq!(there(written.unwrap()).modified, upload.modified);
}

#[tokio::test]
async fn a_file_saved_during_its_one_request_makes_no_file() {
    let fake = FakeDrive::start().await;
    let (hashed, saved) = (bytes(1, 3 * MIB), bytes(2, 3 * MIB));
    let upload = new_file("a", &hashed);
    for shown in [saved.clone(), saved[..2 * MIB].to_vec()] {
        let source = Arc::new(shown);
        let written = fake.graph.upload_small(&drive(), &upload, &source).await;
        assert_eq!(
            written.unwrap(),
            Written::Refused(WriteRefusal::LocalChanged)
        );
    }
    assert!(fake.state().seen.iter().all(|seen| seen.method == "GET"));
    assert_eq!(fake.state().items.len(), 1);
}

#[test]
fn debug_output_has_no_names() {
    let private = [
        format!("{:?}", new_file("PRIVATE", b"x")),
        format!("{:?}", Relocation::MoveAndRename(at("P", "PRIVATE"))),
        format!("{:?}", Relocation::Rename(name("PRIVATE"))),
    ];
    assert!(
        private.iter().all(|text| !text.contains("PRIVATE")),
        "{private:?}"
    );
}

// --- What the second look of 2026-12-22 found ----------------------------------------------------

/// A file somebody saves while it is uploaded.
struct Changing {
    now: Mutex<Vec<u8>>,
}

impl Changing {
    fn with(content: &[u8]) -> Arc<Self> {
        Arc::new(Self {
            now: Mutex::new(content.to_vec()),
        })
    }

    fn becomes(&self, content: &[u8]) {
        *self.now.lock().unwrap() = content.to_vec();
    }
}

impl UploadSource for Changing {
    fn read_exact_at(&self, buffer: &mut [u8], offset: u64) -> std::io::Result<()> {
        self.now.lock().unwrap().read_exact_at(buffer, offset)
    }
}

/// The file is another one for a moment, its first part goes out, the connection breaks, the file
/// is right again: the same session object must know what was sent.
#[tokio::test]
async fn a_session_used_again_remembers_what_it_sent() {
    let (right, wrong) = (bytes(1, 20 * MIB), bytes(2, 20 * MIB));
    // The server took the first part, or all it did was lose it, and it may still arrive.
    for first in [Fault::LostAfter, Fault::LostBefore] {
        let fake = FakeDrive::start().await;
        let mut open = session(&fake, &new_file("a", &right)).await;
        let source = Changing::with(&wrong);
        fake.state().faults = [first, Fault::LostBefore].into();
        let cut = fake
            .graph
            .continue_upload(&mut open, &source, &|_| {})
            .await;
        assert!(matches!(cut, Err(Error::Offline { .. })), "{cut:?}");
        assert_eq!(open.record().sending, content(&wrong[..10 * MIB]));
        source.becomes(&right);
        let end = fake
            .graph
            .continue_upload(&mut open, &source, &|_| {})
            .await;
        assert_eq!(end.unwrap(), UploadEnd::StartAgain, "{first:?}");
        assert_eq!(fake.state().find(ROOT, "a"), None);
        assert_eq!(fake.state().open_sessions(), 0);
    }
}

#[tokio::test]
async fn a_server_that_stands_elsewhere_ends_the_session() {
    let data = bytes(1, 20 * MIB);
    // The first part, and the one that would make the file.
    for before in [0, 1] {
        let fake = FakeDrive::start().await;
        let mut open = session(&fake, &new_file("a", &data)).await;
        fake.state().faults = vec![Fault::Fine; before].into();
        fake.state().faults.push_back(Fault::Refuse(416));
        fake.state().seen.clear();
        let end = go_on(&fake, &mut open, &data).await.unwrap();
        assert_eq!(end, UploadEnd::StartAgain);
        let state = fake.state();
        let parts = state
            .seen
            .iter()
            .filter(|seen| seen.method == "PUT")
            .count();
        assert_eq!(parts, before + 1, "sent on after a 416");
        assert_eq!((state.find(ROOT, "a"), state.open_sessions()), (None, 0));
    }
    // The part had made the file: that is what counts.
    let fake = FakeDrive::start().await;
    let small = bytes(1, 500);
    let mut open = session(&fake, &new_file("a", &small)).await;
    fake.state().faults = [Fault::FailedAfter(416)].into();
    let UploadEnd::Written(written) = go_on(&fake, &mut open, &small).await.unwrap() else {
        panic!("started again");
    };
    there(written);
}

#[tokio::test]
async fn each_answer_moves_the_end_of_the_session() {
    // What the fake drive says when a session is made, and with every answer after that.
    let made = Timestamp::from_unix_millis(1_798_536_115_523);
    let moved = Timestamp::from_unix_millis(1_798_622_515_523);
    let fake = FakeDrive::start().await;
    let data = bytes(1, 10 * MIB + 9);
    let mut open = session(&fake, &new_file("a", &data)).await;
    assert_eq!(open.record().expires, made);
    let reported = Mutex::new(Vec::new());
    let keep = |record: &UploadRecord| reported.lock().unwrap().push(record.expires);
    let source = Arc::new(data.clone());
    done(
        match fake.graph.continue_upload(&mut open, &source, &keep).await {
            Ok(UploadEnd::Written(written)) => written,
            other => panic!("{other:?}"),
        },
    );
    assert_eq!(*reported.lock().unwrap(), [made, moved]);
    // Asking where it stands does too: this file is one part, whose answer has no such time.
    let small = bytes(1, 9);
    let mut open = session(&fake, &new_file("b", &small)).await;
    let mut again = stored(open.url().expose_secret(), open.record());
    assert_eq!(again.record().expires, made);
    go_on(&fake, &mut again, &small).await.unwrap();
    assert_eq!(again.record().expires, moved);
    // And it is known although the run ended in an error.
    open = session(&fake, &new_file("c", &data)).await;
    fake.state().faults = [Fault::Fine, Fault::LostBefore, Fault::LostBefore].into();
    assert!(go_on(&fake, &mut open, &data).await.is_err());
    assert_eq!(open.record().expires, moved);
}

/// No answer has a hash, and somebody writes as many bytes before the item is read again.
#[tokio::test]
async fn an_answers_size_says_nothing_about_a_later_version() {
    let fake = FakeDrive::start().await;
    let (new, theirs) = (bytes(1, 500), bytes(2, 500));
    fake.state().add("F!1", ROOT, "a", Some(b"old"));
    fake.state().hashless = true;
    let upload = replacement(&fake, "F!1", &new);
    let edit = Elsewhere::Write("F!1".to_owned(), theirs.clone());
    fake.state().elsewhere = [(3, edit)].into();
    let mut open = session(&fake, &upload).await;
    let end = go_on(&fake, &mut open, &new).await;
    assert!(matches!(end, Err(Error::InvalidResponse { .. })), "{end:?}");
    let end = go_on(&fake, &mut open, &new).await.unwrap();
    assert!(
        matches!(
            &end,
            UploadEnd::Written(Written::Refused(WriteRefusal::Changed { .. }))
        ),
        "{end:?}"
    );
    // Without that edit the tags vouch for the item.
    let fake = FakeDrive::start().await;
    fake.state().hashless = true;
    fake.state().add("F!1", ROOT, "a", Some(b"old"));
    done(whole_upload(&fake, &replacement(&fake, "F!1", &new), &new).await);
}

/// The name is given to something else while the rename is told to wait.
#[tokio::test]
async fn a_rename_told_to_wait_looks_the_name_up_again() {
    for status in [429, 503, 401] {
        let fake = FakeDrive::start().await;
        fake.state().add("F!1", ROOT, "a", Some(b"one"));
        let version = known(&fake, "F!1");
        fake.state().faults = [Fault::Fine, Fault::Fine, Fault::Refuse(status)].into();
        let taken = Elsewhere::Create(ROOT.to_owned(), "b".to_owned(), b"theirs".to_vec());
        fake.state().elsewhere = [(3, taken)].into();
        let to = Relocation::Rename(name("b"));
        let item = id("F!1");
        let relocate = async || {
            fake.graph
                .relocate(&drive(), &item, &version, &to, NameFor::File)
                .await
                .unwrap()
        };
        let refused = relocate().await;
        assert!(
            matches!(
                refused,
                Relocated::Refused(WriteRefusal::NameTaken { existing: Some(_) })
            ),
            "{refused:?}"
        );
        let methods = |fake: &FakeDrive| -> Vec<String> {
            let state = fake.state();
            state.seen.iter().map(|seen| seen.method.clone()).collect()
        };
        assert_eq!(
            methods(&fake),
            ["GET", "GET", "PATCH", "GET", "GET"],
            "{status}"
        );
        // The name is free again: the same waits, and it is done.
        let theirs = fake.state().find(ROOT, "b").unwrap();
        fake.state().items.remove(&theirs);
        fake.state().seen.clear();
        fake.state().faults = [Fault::Fine, Fault::Fine, Fault::Refuse(status)].into();
        assert!(matches!(relocate().await, Relocated::Done(_)));
        assert_eq!(
            methods(&fake),
            ["GET", "GET", "PATCH", "GET", "GET", "PATCH"]
        );
    }
}

/// Two renames hang. The third looks at nothing before its turn, and other requests go on.
#[tokio::test]
async fn a_rename_waits_for_its_turn_before_it_looks() {
    let fake = Arc::new(FakeDrive::start().await);
    fake.state().holds_parts = true;
    let mut running = Vec::new();
    for number in 1..=3 {
        let item = format!("F!{number}");
        fake.state().add(&item, ROOT, &item, Some(b"x"));
        let version = known(&fake, &item);
        fake.state().seen.clear();
        let fake = Arc::clone(&fake);
        running.push(tokio::spawn(async move {
            let to = Relocation::Rename(name(&format!("new {number}")));
            let item = id(&item);
            fake.graph
                .relocate(&drive(), &item, &version, &to, NameFor::File)
                .await
                .unwrap()
        }));
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    }
    assert_eq!(
        fake.state().seen.len(),
        0,
        "the third looked while it waits"
    );
    done(
        fake.graph
            .create_folder(&drive(), &at(ROOT, "folder"))
            .await
            .unwrap(),
    );
    fake.state().holds_parts = false;
    for moved in running {
        assert!(matches!(moved.await.unwrap(), Relocated::Done(_)));
    }
}

// --- Any interruption -------------------------------------------------------------------------

fn fault() -> impl Strategy<Value = Fault> {
    prop_oneof![
        3 => Just(Fault::Fine),
        2 => Just(Fault::LostBefore),
        3 => Just(Fault::LostAfter),
        1 => prop_oneof![Just(500), Just(502), Just(504)].prop_map(Fault::FailedAfter),
        2 => prop_oneof![Just(500), Just(503), Just(429), Just(401), Just(423), Just(507)]
            .prop_map(Fault::Refuse),
    ]
}

/// What there is of an upload's session.
#[derive(Default)]
struct Kept {
    /// In the state database.
    stored: Mutex<Option<(String, UploadRecord)>>,
    /// In the process, which goes on with it as it is; gone when the process dies.
    live: Mutex<Option<UploadSession>>,
}

impl Kept {
    fn forget(&self) {
        *self.stored.lock().unwrap() = None;
        *self.live.lock().unwrap() = None;
    }
}

/// Whether the engine would try again later by itself.
fn later(written: &Written) -> bool {
    matches!(
        written,
        Written::Refused(WriteRefusal::Locked | WriteRefusal::QuotaFull)
    )
}

/// One run of the engine's step, from what was kept, with `data` in the local file. `None`: not
/// over yet.
async fn step(fake: &FakeDrive, upload: &Upload, data: &[u8], kept: &Kept) -> Option<Written> {
    let drive = DriveId::new(&fake.state().drive).unwrap();
    // Lost with the future when the process dies meanwhile.
    let live = kept.live.lock().unwrap().take();
    let known = kept.stored.lock().unwrap().clone();
    let session = live.or_else(|| known.map(|(address, record)| stored(&address, &record)));
    let Some(mut session) = session else {
        match fake.graph.start_upload(&drive, upload).await {
            Ok(UploadStart::Ended(written)) => return Some(written).filter(|end| !later(end)),
            Ok(UploadStart::Session(session)) => {
                let address = session.url().expose_secret().to_owned();
                *kept.stored.lock().unwrap() = Some((address, session.record().clone()));
                *kept.live.lock().unwrap() = Some(*session);
            }
            Err(_) => {}
        }
        return None;
    };
    let address = session.url().expose_secret().to_owned();
    let source = Arc::new(data.to_vec());
    let keep = |record: &UploadRecord| {
        *kept.stored.lock().unwrap() = Some((address.clone(), record.clone()));
    };
    let end = fake
        .graph
        .continue_upload(&mut session, &source, &keep)
        .await;
    let written = match end {
        // What `WriteRefusal::NoSession` asks for: the single request.
        Ok(UploadEnd::Written(Written::Refused(WriteRefusal::NoSession))) => {
            kept.forget();
            let small = fake.graph.upload_small(&drive, upload, &source).await;
            small.ok().filter(|end| !later(end))
        }
        Ok(UploadEnd::Written(written)) => Some(written),
        Ok(UploadEnd::StartAgain) => {
            kept.forget();
            None
        }
        Ok(UploadEnd::Later(_)) | Err(_) => {
            *kept.live.lock().unwrap() = Some(session);
            None
        }
    };
    // Saved meanwhile: the engine looks at the file again, which is the right one later.
    if written == Some(Written::Refused(WriteRefusal::LocalChanged)) {
        kept.forget();
        return None;
    }
    written
}

/// Whether the change elsewhere came in the one moment nobody can close: after the look at the
/// item was answered and before the request that makes the file arrived.
fn in_the_window(state: &fake_drive::State) -> bool {
    let Some(at) = state.changed_at else {
        return false;
    };
    let looked = at > 0 && {
        let look = &state.seen[at - 1];
        look.method == "GET" && look.path.ends_with("/items/F!1")
    };
    looked && state.seen.get(at).is_some_and(|seen| seen.method != "GET")
}

fn run<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 96, ..ProptestConfig::default() })]

    /// However an upload is interrupted (answers lost before or after the work, the process
    /// killed, its record of the session lost, the sessions expired, the local file another one for
    /// a while, somebody else writing), and with the session's object used again or not, the
    /// drive shows the old version, the new one or theirs, never a mix; nothing of theirs is
    /// overwritten, also by a server that checks nothing at the end, but for the one moment
    /// `in_the_window` names; and once the interruptions end, the outcome says what the drive holds.
    #[test]
    fn an_interrupted_upload_is_old_or_new_never_a_mix(
        replace in any::<bool>(),
        work in any::<bool>(),
        checks_at_the_end in any::<bool>(),
        size in prop_oneof![1..2000_usize, (UNIT - 2)..(3 * UNIT), Just(10 * MIB + 77)],
        faults in proptest::collection::vec(fault(), 0..14),
        crashes in proptest::collection::vec(1..20_usize, 0..4),
        forgets in any::<bool>(),
        expires_at in proptest::option::of(1..5_usize),
        elsewhere in proptest::option::of(0..16_usize),
        saved_in in proptest::collection::vec(0..6_usize, 0..3),
    ) {
        run(async {
            let fake = FakeDrive::start_with(if work { WORK_DRIVE } else { DRIVE }).await;
            fake.state().checks_at_the_end = checks_at_the_end;
            let (old, new, theirs) = (bytes(1, 400), bytes(2, size), bytes(3, 90));
            // What the local file holds for some runs in between.
            let other = bytes(4, size);
            let upload = if replace {
                fake.state().add("F!1", ROOT, "a.bin", Some(&old));
                replacement(&fake, "F!1", &new)
            } else {
                new_file("a.bin", &new)
            };
            {
                let mut state = fake.state();
                state.faults = faults.into();
                state.crashes = crashes;
                if let Some(at) = elsewhere {
                    let change = if replace {
                        Elsewhere::Write("F!1".to_owned(), theirs.clone())
                    } else {
                        Elsewhere::Create(ROOT.to_owned(), "a.bin".to_owned(), theirs.clone())
                    };
                    state.elsewhere = [(at, change)].into();
                }
            }
            let kept = Kept::default();
            let mut outcome = None;
            for round in 0..60 {
                if expires_at == Some(round) {
                    fake.state().expire_sessions();
                }
                let data = if saved_in.contains(&round) { &other } else { &new };
                let ended = tokio::select! {
                    biased;
                    () = fake.crashed.notified() => {
                        if forgets {
                            kept.forget();
                        }
                        None
                    }
                    ended = step(&fake, &upload, data, &kept) => ended,
                };
                if ended.is_some() {
                    outcome = ended;
                    break;
                }
            }
            let state = fake.state();
            let holder = state.find(ROOT, "a.bin");
            let holds = holder.as_ref().and_then(|id| state.items[id].content.clone());
            for shown in &state.shown {
                assert!([&old, &new, &theirs].contains(&shown), "a mix of {} bytes", shown.len());
            }
            if checks_at_the_end || !in_the_window(&state) {
                assert!(!state.replaced.contains(&theirs), "theirs was overwritten");
            }
            assert!(state.items.len() <= 2, "a duplicate");
            match outcome.expect("the upload never ended") {
                // Theirs may have come after ours.
                Written::Done(_) | Written::AlreadyThere(_) => assert!(state.shown.contains(&new)),
                Written::Refused(WriteRefusal::Changed { .. } | WriteRefusal::NameTaken { .. }) => {
                    assert_eq!(holds.as_ref(), Some(&theirs));
                }
                other => panic!("{other:?}"),
            }
        });
    }

    /// A folder, a move and a delete, each repeated until it is over: done exactly once.
    #[test]
    fn other_writes_are_done_once(
        faults in proptest::collection::vec(fault(), 0..12),
        crashes in proptest::collection::vec(1..12_usize, 0..4),
    ) {
        run(async {
            let fake = FakeDrive::start().await;
            fake.state().add("D!1", ROOT, "Folder", None);
            fake.state().add("F!1", ROOT, "a", Some(b"one"));
            fake.state().add("F!2", ROOT, "b", Some(b"two"));
            let (first, second) = (known(&fake, "F!1"), known(&fake, "F!2"));
            fake.state().faults = faults.into();
            fake.state().crashes = crashes;
            let to = Relocation::MoveAndRename(at("D!1", "moved"));
            let (mut created, mut moved, mut deleted) = (false, false, false);
            for _ in 0..60 {
                let round = async {
                    if !created {
                        let folder = at(ROOT, "New");
                        match fake.graph.create_folder(&drive(), &folder).await {
                            Ok(Written::Done(_) | Written::AlreadyThere(_)) => created = true,
                            Ok(other) if later(&other) => {}
                            Ok(other) => panic!("{other:?}"),
                            Err(_) => {}
                        }
                    }
                    if !moved {
                        let item = id("F!1");
                        match fake.graph.relocate(&drive(), &item, &first, &to, NameFor::File).await {
                            Ok(Relocated::Done(_) | Relocated::AlreadyThere(_)) => moved = true,
                            Ok(Relocated::Refused(why)) if later(&Written::Refused(why.clone())) => {}
                            Ok(other) => panic!("{other:?}"),
                            Err(_) => {}
                        }
                    }
                    if !deleted {
                        match fake.graph.recycle(&drive(), &id("F!2"), &second).await {
                            Ok(Recycled::Done | Recycled::AlreadyGone) => deleted = true,
                            Ok(Recycled::Refused(why)) if later(&Written::Refused(why.clone())) => {}
                            Ok(other @ Recycled::Refused(_)) => panic!("{other:?}"),
                            Err(_) => {}
                        }
                    }
                };
                tokio::select! {
                    biased;
                    () = fake.crashed.notified() => {}
                    () = round => {}
                }
                if created && moved && deleted {
                    break;
                }
            }
            assert!(created && moved && deleted, "never over");
            let state = fake.state();
            assert_eq!(state.items.len(), 4, "the root, two folders and the moved file");
            assert_eq!(state.recycled.len(), 1);
            assert_eq!(state.find("D!1", "moved").as_deref(), Some("F!1"));
            assert!(state.find(ROOT, "New").is_some());
        });
    }
}
