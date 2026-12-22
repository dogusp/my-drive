//! The live tests that write. **They touch one folder only**: `my-drive live tests` in the root of
//! the test account's drive. Each test makes a folder of its own in it, writes to nothing whose id
//! it did not get from there, and moves that folder to the recycle bin at the end, also after a
//! failure. What a killed run leaves is in that one folder.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use my_drive_onedrive::{
    Cancelled, Destination, DriveId, DriveItem, FileContent, Graph, ItemAnswer, ItemChange, ItemId,
    ItemKind, ItemName, KnownVersion, NameFor, QuickXorHash, Recycled, Relocated, Relocation,
    Timestamp, Upload, UploadEnd, UploadRecord, UploadSession, UploadStart, UploadTo, UploadUrl,
    WriteRefusal, Written, probing,
};

use super::{Live, enumerate, live_account, stored_session};

const FOLDER: &str = "my-drive live tests";

/// A folder of one test.
struct Place {
    graph: Graph,
    drive: DriveId,
    folder: DriveItem,
}

fn text(error: impl std::fmt::Debug) -> String {
    format!("{error:?}")
}

fn at(parent: &ItemId, name: &str) -> Destination {
    Destination {
        parent: parent.clone(),
        name: ItemName::new(name).unwrap(),
    }
}

/// The item of a write that has to have worked.
fn done(what: &str, written: Written) -> Result<DriveItem, String> {
    match written {
        Written::Done(item) | Written::AlreadyThere(item) => Ok(*item),
        other => Err(format!("{what}: {other:?}")),
    }
}

/// Runs `test` in a new folder and recycles the folder, whatever the test said.
async fn in_a_folder(name: &str, test: impl AsyncFnOnce(&Place) -> Live) -> Live {
    let Some(kind) = live_account()? else {
        return Ok(());
    };
    let (session, identity, _) = stored_session(kind)?;
    let graph = Graph::new(session);
    let drive = DriveId::new(identity.drive_id()).map_err(text)?;
    let (items, _, _) = enumerate(&graph, &drive, false).await?;
    let root = items
        .into_values()
        .find_map(|item| match item {
            ItemChange::Present(item) if item.kind == ItemKind::Root => Some(item.id),
            _ => None,
        })
        .ok_or("delta shows no root")?;
    let ours = graph.create_folder(&drive, &at(&root, FOLDER)).await;
    let ours = done("the tests' folder", ours.map_err(text)?)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let own = at(&ours.id, &format!("{name} {}", now.as_millis()));
    let folder = done(
        "a test's folder",
        graph.create_folder(&drive, &own).await.map_err(text)?,
    )?;
    let place = Place {
        graph,
        drive,
        folder,
    };
    let result = test(&place).await;
    let removed = place.remove().await;
    result.and(removed)
}

impl Place {
    /// Its version changes with everything put in it, so it is read first.
    async fn remove(&self) -> Live {
        let ItemAnswer::Present(now) = self.now(&self.folder.id).await? else {
            return Err("the test's folder is gone".to_owned());
        };
        let known = KnownVersion::of(&now).map_err(text)?;
        let recycled = self.graph.recycle(&self.drive, &now.id, &known).await;
        match recycled.map_err(text)? {
            Recycled::Done | Recycled::AlreadyGone => Ok(()),
            Recycled::Refused(why) => Err(format!("the test's folder stays: {why:?}")),
        }
    }

    async fn now(&self, item: &ItemId) -> Result<ItemAnswer, String> {
        self.graph.item(&self.drive, item).await.map_err(text)
    }

    fn new_file(&self, name: &str, bytes: &[u8]) -> Upload {
        upload(UploadTo::New(at(&self.folder.id, name)), bytes)
    }

    async fn start(&self, upload: &Upload) -> Result<UploadSession, String> {
        match self.graph.start_upload(&self.drive, upload).await {
            Ok(UploadStart::Session(session)) => Ok(*session),
            other => Err(format!("no session: {other:?}")),
        }
    }

    async fn go_on(&self, session: &mut UploadSession, bytes: &[u8]) -> Result<Written, String> {
        let source = Arc::new(bytes.to_vec());
        let end = self.graph.continue_upload(session, &source, &|_| {}).await;
        match end {
            Ok(UploadEnd::Written(written)) => Ok(written),
            other => Err(format!("the session ended: {other:?}")),
        }
    }

    async fn put(&self, upload: &Upload, bytes: &[u8]) -> Result<Written, String> {
        let mut session = self.start(upload).await?;
        self.go_on(&mut session, bytes).await
    }

    async fn put_small(&self, upload: &Upload, bytes: &[u8]) -> Result<Written, String> {
        let source = Arc::new(bytes.to_vec());
        let written = self.graph.upload_small(&self.drive, upload, &source).await;
        written.map_err(text)
    }
}

fn upload(to: UploadTo, bytes: &[u8]) -> Upload {
    Upload {
        to,
        content: FileContent {
            size: bytes.len() as u64,
            hash: QuickXorHash::of(bytes),
        },
        modified: Timestamp::from_unix_millis(1_700_000_000_000),
    }
}

fn replacing(item: &DriveItem, bytes: &[u8]) -> Upload {
    let known = KnownVersion::of(item).unwrap();
    let item = item.id.clone();
    upload(UploadTo::Replace { item, known }, bytes)
}

/// Bytes that are not the same twice.
fn bytes(seed: u64, length: usize) -> Vec<u8> {
    let mut state = seed;
    (0..length)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (state >> 56) as u8
        })
        .collect()
}

#[tokio::test]
#[ignore = "live: needs MY_DRIVE_LIVE=1 and a stored test account sign-in; writes to its folder"]
async fn live_files_arrive_under_the_names_they_were_given() -> Live {
    in_a_folder("names", async |place| {
        let mut wrong = Vec::new();
        for name in [
            "v1.0.0",
            "v2.0",
            "50% #1.txt",
            "%41+b&c='d'.txt",
            "Ünï — 文.txt",
            "a;b@c.txt",
        ] {
            let data = bytes(1, 1000);
            let file = place.new_file(name, &data);
            match place.put(&file, &data).await? {
                Written::Done(item) if item.modified == file.modified => {}
                other => wrong.push(format!("{name}, session: {other:?}")),
            }
            let small = place.new_file(&format!("small {name}"), &data);
            match place.put_small(&small, &data).await? {
                Written::Done(item) if item.modified == small.modified => {}
                other => wrong.push(format!("{name}, one request: {other:?}")),
            }
            let folder = at(&place.folder.id, &format!("folder {name}"));
            let made = place.graph.create_folder(&place.drive, &folder).await;
            done(name, made.map_err(text)?)?;
        }
        let empty = place.new_file("empty", b"");
        done("an empty file", place.put_small(&empty, b"").await?)?;
        if wrong.is_empty() {
            Ok(())
        } else {
            Err(wrong.join("\n"))
        }
    })
    .await
}

#[tokio::test]
#[ignore = "live: needs MY_DRIVE_LIVE=1 and a stored test account sign-in; writes to its folder"]
async fn live_nothing_is_overwritten_blindly() -> Live {
    in_a_folder("conditions", async |place| {
        let (one, two, three) = (bytes(1, 900), bytes(2, 700_000), bytes(3, 800));
        let first = done(
            "new",
            place.put(&place.new_file("a.bin", &one), &one).await?,
        )?;
        // The name is taken, in another case too, for both ways and for a folder.
        for name in ["a.bin", "A.BIN"] {
            let again = place.new_file(name, &three);
            let session = place.graph.start_upload(&place.drive, &again).await;
            // The refusal may come at the end of the session only.
            let written = match session.map_err(text)? {
                UploadStart::Ended(written) => written,
                UploadStart::Session(mut session) => place.go_on(&mut session, &three).await?,
            };
            taken("a session", &written, &first)?;
            taken(
                "one request",
                &place.put_small(&again, &three).await?,
                &first,
            )?;
            let folder = at(&place.folder.id, name);
            let folder = place.graph.create_folder(&place.drive, &folder).await;
            taken("a folder", &folder.map_err(text)?, &first)?;
        }
        let second = done(
            "new content",
            place.put(&replacing(&first, &two), &two).await?,
        )?;
        // The old version is known no more: for new content in both ways, a name and a delete.
        let stale = replacing(&first, &three);
        let session = place.graph.start_upload(&place.drive, &stale).await;
        match session.map_err(text)? {
            UploadStart::Ended(Written::Refused(WriteRefusal::Changed { .. })) => {}
            other => return Err(format!("a session for an old version: {other:?}")),
        }
        changed("one request", &place.put_small(&stale, &three).await?)?;
        let old = KnownVersion::of(&first).map_err(text)?;
        let to = Relocation::Rename(ItemName::new("b.bin").unwrap());
        let renamed = (place.graph)
            .relocate(&place.drive, &first.id, &old, &to, NameFor::File)
            .await;
        match renamed.map_err(text)? {
            Relocated::Refused(WriteRefusal::Changed { .. }) => {}
            other => return Err(format!("a rename of an old version: {other:?}")),
        }
        match place.graph.recycle(&place.drive, &first.id, &old).await {
            Ok(Recycled::Refused(WriteRefusal::Changed { .. })) => {}
            other => return Err(format!("a delete of an old version: {other:?}")),
        }
        match place.now(&first.id).await? {
            ItemAnswer::Present(now) if now.size == second.size => Ok(()),
            other => Err(format!("the file is not the second version: {other:?}")),
        }
    })
    .await
}

fn taken(what: &str, written: &Written, by: &DriveItem) -> Live {
    match written {
        Written::Refused(WriteRefusal::NameTaken {
            existing: Some(existing),
        }) if existing.id == by.id => Ok(()),
        other => Err(format!("{what} for a name that is taken: {other:?}")),
    }
}

fn changed(what: &str, written: &Written) -> Live {
    match written {
        Written::Refused(WriteRefusal::Changed { .. }) => Ok(()),
        other => Err(format!("{what} for an old version: {other:?}")),
    }
}

/// Does the service check a session's `If-Match` again when it completes? Our look before the last
/// part does not count on it; this prints what it would do without.
#[tokio::test]
#[ignore = "live: needs MY_DRIVE_LIVE=1 and a stored test account sign-in; writes to its folder"]
async fn live_a_change_during_a_session_wins() -> Live {
    in_a_folder("sessions", async |place| {
        let (one, two, three) = (bytes(1, 900), bytes(2, 700_000), bytes(3, 800));
        let first = done(
            "new",
            place.put(&place.new_file("a.bin", &one), &one).await?,
        )?;
        let slow = replacing(&first, &two);
        let mut session = place.start(&slow).await?;
        if let ItemAnswer::Present(now) = place.now(&first.id).await? {
            eprintln!(
                "making a session changes the eTag: {}, the cTag: {}",
                now.etag != first.etag,
                now.ctag != first.ctag
            );
        }
        done(
            "meanwhile",
            place.put_small(&replacing(&first, &three), &three).await?,
        )?;
        changed("the session", &place.go_on(&mut session, &two).await?)?;
        match place.now(&first.id).await? {
            ItemAnswer::Present(now) if now.size == Some(800) => Ok(()),
            other => Err(format!("the newer content is not there: {other:?}")),
        }
    })
    .await
}

#[tokio::test]
#[ignore = "live: needs MY_DRIVE_LIVE=1 and a stored test account sign-in; writes to its folder"]
async fn live_a_large_upload_goes_on_after_a_restart_and_can_be_cancelled() -> Live {
    in_a_folder("resume", async |place| {
        let data = bytes(1, 25 * 1024 * 1024 + 3);
        let file = place.new_file("large.bin", &data);
        let mut session = place.start(&file).await?;
        // The future is dropped when the second part is to go out, as when the process ends.
        let source = Arc::new(data.clone());
        let (step, mut steps) = tokio::sync::mpsc::unbounded_channel();
        let progress = move |record: &UploadRecord| {
            let _ = step.send(record.clone());
        };
        let second = async {
            steps.recv().await;
            steps.recv().await
        };
        let record = tokio::select! {
            end = place.graph.continue_upload(&mut session, &source, &progress) => {
                return Err(format!("not interrupted: {end:?}"));
            }
            record = second => record.ok_or("no record")?,
        };
        let kept = UploadUrl::new(session.url().expose_secret().to_owned()).map_err(text)?;
        let mut kept = UploadSession::stored(kept, record);
        done("resumed", place.go_on(&mut kept, &data).await?)?;

        let never = place.new_file("never.bin", &data);
        let mut session = place.start(&never).await?;
        match place.graph.cancel_upload(&session).await {
            Ok(Cancelled::Ended) => {}
            other => return Err(format!("cancelled: {other:?}")),
        }
        match (place.graph)
            .continue_upload(&mut session, &source, &|_| {})
            .await
        {
            Ok(UploadEnd::StartAgain) => Ok(()),
            other => Err(format!("a cancelled session: {other:?}")),
        }
    })
    .await
}

#[tokio::test]
#[ignore = "live: needs MY_DRIVE_LIVE=1 and a stored test account sign-in; writes to its folder"]
async fn live_items_move_get_their_time_and_go_to_the_recycle_bin() -> Live {
    in_a_folder("moves", async |place| {
        let folder = at(&place.folder.id, "to");
        let folder = place.graph.create_folder(&place.drive, &folder).await;
        let folder = done("a folder", folder.map_err(text)?)?;
        let data = bytes(1, 900);
        let file = done("new", place.put(&place.new_file("a", &data), &data).await?)?;
        let known = KnownVersion::of(&file).map_err(text)?;
        let to = Relocation::MoveAndRename(at(&folder.id, "b"));
        let relocate = async || {
            (place.graph)
                .relocate(&place.drive, &file.id, &known, &to, NameFor::File)
                .await
                .map_err(text)
        };
        let moved = match relocate().await? {
            Relocated::Done(item) => item,
            other => return Err(format!("a move: {other:?}")),
        };
        // The same call again, as after a lost answer.
        match relocate().await? {
            Relocated::AlreadyThere(_) => {}
            other => return Err(format!("the move again: {other:?}")),
        }
        let time = Timestamp::from_unix_millis(1_600_000_000_000).unwrap();
        let known = KnownVersion::of(&moved).map_err(text)?;
        let timed = (place.graph)
            .set_modified(&place.drive, &moved.id, &known, time)
            .await;
        let timed = match timed.map_err(text)? {
            Relocated::Done(item) => item,
            other => return Err(format!("a time: {other:?}")),
        };
        if timed.modified != Some(time) {
            return Err(format!("another time: {:?}", timed.modified));
        }
        let known = KnownVersion::of(&timed).map_err(text)?;
        for expected in [Recycled::Done, Recycled::AlreadyGone] {
            let recycled = place.graph.recycle(&place.drive, &timed.id, &known).await;
            if recycled.as_ref().ok() != Some(&expected) {
                return Err(format!("{recycled:?} instead of {expected:?}"));
            }
        }
        Ok(())
    })
    .await
}

/// Is a `PATCH` onto a taken name refused? Graph documents it for new items only, so
/// `Graph::relocate` looks first; this asks the service without the look.
#[tokio::test]
#[ignore = "live: needs MY_DRIVE_LIVE=1 and a stored test account sign-in; writes to its folder"]
async fn live_a_rename_onto_a_taken_name_is_refused_by_the_service() -> Live {
    in_a_folder("taken", async |place| {
        let (one, two) = (bytes(1, 900), bytes(2, 800));
        let first = done(
            "new",
            place.put(&place.new_file("a.bin", &one), &one).await?,
        )?;
        let second = done(
            "new",
            place.put(&place.new_file("b.bin", &two), &two).await?,
        )?;
        let drive = place.drive.as_str();
        for query in ["", "?@microsoft.graph.conflictBehavior=fail"] {
            let path = format!("drives/{drive}/items/{}{query}", second.id.as_str());
            let body = r#"{"name":"a.bin"}"#.to_owned();
            let tag = second.etag.as_deref();
            let (status, _) = probing::graph(&place.graph, "PATCH", &path, tag, body)
                .await
                .map_err(text)?;
            eprintln!("a PATCH onto a taken name, with {query:?}: {status}");
            let ItemAnswer::Present(now) = place.now(&first.id).await? else {
                return Err(format!("the PATCH ({status}) removed who had the name"));
            };
            if now.size != Some(900) || status < 400 {
                return Err(format!("the PATCH was answered {status}"));
            }
        }
        Ok(())
    })
    .await
}

/// What the request that makes a file of a deferred session does on this drive, and whether it
/// honours `If-Match`. Work and school drives: the empty `POST` this crate sends. Personal
/// drives: the `PUT` with `@microsoft.graph.sourceUrl`, whose page leaves open what this crate
/// would have to know before it could use it (ARCHITECTURE §5).
#[tokio::test]
#[ignore = "live: needs MY_DRIVE_LIVE=1 and a stored test account sign-in; writes to its folder"]
async fn live_a_deferred_session_makes_no_file_before_its_commit() -> Live {
    in_a_folder("commit", async |place| {
        let (old, new, theirs) = (bytes(1, 900), bytes(2, 700), bytes(3, 800));
        let first = done(
            "new",
            place.put(&place.new_file("a.bin", &old), &old).await?,
        )?;
        let drive = place.drive.as_str();
        let tag = first.etag.as_deref();
        let path = format!(
            "drives/{drive}/items/{}/createUploadSession",
            first.id.as_str()
        );
        let body = r#"{"item":{"@microsoft.graph.conflictBehavior":"replace"},"deferCommit":true}"#;
        let (status, answer) = probing::graph(&place.graph, "POST", &path, tag, body.to_owned())
            .await
            .map_err(text)?;
        let address = (serde_json::from_str::<serde_json::Value>(&answer).ok())
            .and_then(|answer| Some(answer["uploadUrl"].as_str()?.to_owned()))
            .ok_or_else(|| format!("no deferred session: {status}"))?;
        let url = UploadUrl::new(address.clone()).map_err(text)?;
        let (status, _) = probing::session(&place.graph, &url, Some(new.clone()))
            .await
            .map_err(text)?;
        eprintln!("the last part of a deferred session: {status}");
        match place.now(&first.id).await? {
            ItemAnswer::Present(now) if now.size == Some(900) => {}
            other => return Err(format!("the file is there before the commit: {other:?}")),
        }
        // Somebody else writes: does the commit of the older version go through?
        done(
            "theirs",
            place
                .put_small(&replacing(&first, &theirs), &theirs)
                .await?,
        )?;
        let (status, _) = if drive.len() > 16 {
            probing::session(&place.graph, &url, None).await
        } else {
            let folder = place.folder.name.as_str().replace(' ', "%20");
            let path = format!(
                "drives/{drive}/root:/{}/{folder}",
                FOLDER.replace(' ', "%20")
            );
            let body = serde_json::json!({
                "name": "a.bin",
                "@microsoft.graph.conflictBehavior": "replace",
                "@microsoft.graph.sourceUrl": address,
            });
            probing::graph(&place.graph, "PUT", &path, tag, body.to_string()).await
        }
        .map_err(text)?;
        let ItemAnswer::Present(now) = place.now(&first.id).await? else {
            return Err(format!("the commit ({status}) removed the file"));
        };
        eprintln!(
            "a commit for a version that is gone: {status}; it replaced the newer one: {}",
            now.size == Some(700)
        );
        Ok(())
    })
    .await
}

/// The addresses of April 2027, today: the same upload session with `tempauth` taken out of its
/// address, which `SharePoint` then opens only with its own token. Needs the work test account and
/// its agreement to `MyFiles.Write` (ROADMAP, M4); it says which of the two is missing.
#[tokio::test]
#[ignore = "live: needs MY_DRIVE_LIVE=1 and a stored test account sign-in; writes to its folder"]
async fn live_an_upload_address_without_tempauth_opens_with_sharepoints_token() -> Live {
    in_a_folder("sharepoint token", async |place| {
        if place.drive.as_str().len() <= 16 {
            eprintln!("skipped: a personal drive has no SharePoint address");
            return Ok(());
        }
        let bytes: Vec<u8> = (0..11 * 1024 * 1024_u32)
            .map(|at| at.to_le_bytes()[1] ^ 0x5a)
            .collect();
        let upload = place.new_file("a.bin", &bytes);
        let session = place.start(&upload).await?;
        let mut address = url::Url::parse(session.url().expose_secret()).map_err(text)?;
        let rest: Vec<(String, String)> = (address.query_pairs().into_owned())
            .filter(|(name, _)| !name.eq_ignore_ascii_case("tempauth"))
            .collect();
        address.query_pairs_mut().clear().extend_pairs(rest);
        let address = UploadUrl::new(address.into()).map_err(text)?;
        match probing::sharepoint_token(&place.graph, &address).await {
            Ok(Some(_)) => {}
            Ok(None) => return Err("the session is not on a SharePoint host".to_owned()),
            Err(error) => {
                let details = error.details_text().unwrap_or_default();
                return Err(format!("no token: {error}\n{details}"));
            }
        }
        let mut session = UploadSession::stored(address, session.record().clone());
        let item = done("the upload", place.go_on(&mut session, &bytes).await?)?;
        if item.size != Some(bytes.len() as u64) {
            return Err(format!("another size: {:?}", item.size));
        }
        Ok(())
    })
    .await
}
