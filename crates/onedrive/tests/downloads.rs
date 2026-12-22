//! Downloads against the fake Graph and content host of `content_host/`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    reason = "test helpers: a panic is how a test fails, and test files are small"
)]

mod common;
mod content_host;

use std::future::pending;
use std::io::{self, Read as _, Seek as _, Write as _};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use common::{Account, fixture, json, token_fixture};
use content_host::{Act, Canned, HashGiven, SECRET, Setup, Tag, canned, drive, item, remote};
use my_drive_onedrive::{
    Checked, DownloadError, Downloaded, Error, FileHash, FileVersion, Graph, Partial, PartialFile,
    Progress, QuickXorHash, QuickXorHasher, Refusal,
};
use proptest::prelude::*;
use tokio::io::AsyncWrite;

fn bytes(length: usize) -> Vec<u8> {
    (0..length).map(|n| (n * 7 + n / 251) as u8).collect()
}

fn not_found() -> Canned {
    canned(404, &fixture("graph-error-404-item.json"))
}

/// The partial a restarted daemon makes of its temporary file.
fn reread(file: &[u8]) -> Partial {
    let mut hasher = QuickXorHasher::new();
    hasher.update(file);
    Partial::from_written(hasher)
}

#[tokio::test]
async fn a_whole_file_arrives_and_the_token_stays_with_graph() {
    for length in [0, 1, 159, 160, 161, 1_000_000] {
        let setup = Setup::new(&bytes(length)).await;
        let (result, file) = setup.fresh().await;
        let done = result.unwrap();
        assert_eq!(file, bytes(length));
        assert_eq!(done.size, length as u64);
        assert_eq!(done.hash, QuickXorHash::of(&file));
        assert_eq!(done.checked, Checked::Hash);
        // An empty file's hash is proven without asking anyone.
        let fetched = usize::from(length > 0);
        assert_eq!(setup.counts(), (fetched, 0, fetched));
        for head in &setup.world().seen {
            assert!(!head.contains("authorization"), "{head}");
            assert!(!head.contains("fake-access-token"), "{head}");
            assert!(!head.contains("accept-encoding"), "{head}");
        }
    }
}

#[tokio::test]
async fn a_large_file_streams_in_small_pieces() {
    /// Counts and hashes; keeps nothing.
    struct Sink(QuickXorHasher, usize);
    impl AsyncWrite for Sink {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            data: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.0.update(data);
            self.1 = self.1.max(data.len());
            Poll::Ready(Ok(data.len()))
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }
    let content = bytes(48 * 1024 * 1024);
    let setup = Setup::new(&content).await;
    setup.acts([Act::Cut(20_000_000)]);
    let version = setup.version();
    let (drive, item) = (drive(), item());
    let mut sink = Sink(QuickXorHasher::new(), 0);
    let mut last = Progress {
        received: 0,
        total: 0,
    };
    setup
        .graph
        .download(
            remote(&drive, &item, &version),
            &mut Partial::new(),
            &mut sink,
            |progress| {
                assert!(progress.received > last.received);
                last = progress;
            },
            pending(),
        )
        .await
        .unwrap();
    assert_eq!(sink.0.finish(), QuickXorHash::of(&content));
    assert_eq!(last.received, content.len() as u64);
    assert_eq!(last.total, content.len() as u64);
    assert!(sink.1 <= 1024 * 1024, "a piece of {} bytes", sink.1);
    assert_eq!(setup.counts(), (1, 0, 2));
}

#[tokio::test]
async fn a_broken_transfer_goes_on_with_a_range() {
    let setup = Setup::new(&bytes(5000)).await;
    setup.acts([Act::Cut(1200), Act::Stall(800), Act::NoLength(500)]);
    let (result, file) = setup.fresh().await;
    assert_eq!(result.unwrap().checked, Checked::Hash);
    assert_eq!(file, bytes(5000));
    let world = setup.world();
    assert!(!world.seen[0].contains("range:"));
    for (index, from) in [(1, 1200), (2, 2000), (3, 2500)] {
        assert!(
            world.seen[index].contains(&format!("range: bytes={from}-\r\n")),
            "{}",
            world.seen[index]
        );
    }
    assert_eq!(world.contents.len(), 1);
}

#[tokio::test]
async fn a_range_that_is_not_the_one_asked_for_is_never_joined() {
    for bad in [
        Act::ShiftedRange(3),
        Act::ShiftedRangeNoLength(3),
        Act::NoContentRange,
        Act::IgnoreRange(usize::MAX),
        Act::Status(416, ""),
        Act::Corrupt,
    ] {
        let setup = Setup::new(&bytes(5000)).await;
        setup.acts([Act::Cut(1200), bad.clone()]);
        let (result, file) = setup.fresh().await;
        if bad == Act::Corrupt {
            // Joined from two answers, and one of them wrong: one unbroken answer will tell.
            for tag in [Tag::Strong, Tag::Weak, Tag::None] {
                let setup = Setup::new(&bytes(5000)).await;
                setup.world().tag = tag;
                setup.acts([Act::Cut(1200), Act::Corrupt]);
                let (result, _) = setup.fresh().await;
                assert!(
                    matches!(result, Err(DownloadError::PartialUnusable)),
                    "{result:?}"
                );
            }
        } else {
            result.unwrap_or_else(|error| panic!("{bad:?}: {error:?}"));
            assert_eq!(file, bytes(5000), "{bad:?}");
        }
    }
}

#[tokio::test]
async fn a_restart_goes_on_from_what_the_file_holds() {
    let content = bytes(5000);
    for (written, hash) in [
        (2000, HashGiven::Right),
        (5000, HashGiven::Right),
        (2000, HashGiven::Missing),
        (5000, HashGiven::Missing),
    ] {
        let setup = Setup::new(&content).await;
        setup.world().hash = hash;
        let version = setup.version();
        let mut file = content[..written].to_vec();
        let mut partial = reread(&file);
        setup.get(&version, &mut partial, &mut file).await.unwrap();
        assert_eq!(file, content);
        let world = setup.world();
        match hash {
            HashGiven::Right => assert_eq!(world.seen.len(), usize::from(written < 5000)),
            // Without a hash the file's bytes are compared with the whole content again.
            _ => assert!(world.seen.len() == 1 && !world.seen[0].contains("range:")),
        }
    }
}

#[tokio::test]
async fn a_damaged_partial_is_found() {
    let content = bytes(5000);
    for (written, hash) in [
        (2000, HashGiven::Right),
        (5000, HashGiven::Right),
        (2000, HashGiven::Missing),
        (5000, HashGiven::Missing),
    ] {
        let setup = Setup::new(&content).await;
        setup.world().hash = hash;
        let version = setup.version();
        let mut file = content[..written].to_vec();
        file[1500..].fill(0); // As after a power cut.
        let mut partial = reread(&file);
        let result = setup.get(&version, &mut partial, &mut file).await;
        assert!(
            matches!(result, Err(DownloadError::PartialUnusable)),
            "{written} {hash:?}: {result:?}"
        );
        assert!(!partial.can_continue());
        // Used again all the same, it is refused.
        let result = setup.get(&version, &mut partial, &mut file).await;
        assert!(matches!(result, Err(DownloadError::PartialUnusable)));
    }
    // Longer than the file.
    let setup = Setup::new(&content).await;
    let mut file = bytes(5001);
    let mut partial = reread(&file);
    let result = setup.get(&setup.version(), &mut partial, &mut file).await;
    assert!(matches!(result, Err(DownloadError::PartialUnusable)));
}

#[tokio::test]
async fn a_change_in_the_middle_is_said_and_never_mixed() {
    let old = bytes(5000);
    let mut same_size = old.clone();
    same_size.reverse();
    for next in [same_size, bytes(4000), bytes(6000)] {
        for hash in [HashGiven::Right, HashGiven::Missing] {
            for tag in [Tag::Strong, Tag::Weak, Tag::None] {
                let setup = Setup::new(&old).await;
                {
                    let mut world = setup.world();
                    world.next = Some(next.clone());
                    world.hash = hash;
                    world.tag = tag;
                }
                setup.acts([Act::Cut(1200), Act::Change]);
                let (result, _) = setup.fresh().await;
                let Err(DownloadError::Changed { current }) = result else {
                    panic!("{} {hash:?} {tag:?}: {result:?}", next.len());
                };
                assert_eq!(*current, setup.version());
                // What it says is what the next download needs.
                let (result, file) = setup.fresh().await;
                result.unwrap();
                assert_eq!(file, next);
            }
        }
    }
}

/// Graph still describes the old version while the host already sends the new one, of the same
/// size, and there is no hash: only the host's tags, or the bytes themselves, can tell.
#[tokio::test]
async fn a_host_ahead_of_graph_is_not_joined_without_a_hash() {
    let old = bytes(5000);
    let new: Vec<u8> = old.iter().rev().copied().collect();
    for tag in [Tag::Strong, Tag::Weak, Tag::None] {
        let setup = Setup::new(&old).await;
        {
            let mut world = setup.world();
            world.hash = HashGiven::Missing;
            world.tag = tag;
            world.next = Some(new.clone());
            let described = world.item_json();
            world.item = Some(canned(200, &described));
        }
        setup.acts([Act::Cut(1200), Act::Change]);
        let (result, file) = setup.fresh().await;
        assert!(
            matches!(result, Err(DownloadError::PartialUnusable)),
            "{tag:?}: {result:?}"
        );
        assert_eq!(file, old[..1200]);
    }
}

#[tokio::test]
async fn a_file_without_a_usable_hash_says_what_was_checked() {
    for (hash, checked) in [
        (HashGiven::Missing, Checked::SizeOnlyHashMissing),
        (HashGiven::Malformed, Checked::SizeOnlyHashMalformed),
    ] {
        for length in [0, 3000] {
            let setup = Setup::new(&bytes(length)).await;
            setup.world().hash = hash;
            let (result, file) = setup.fresh().await;
            assert_eq!(result.unwrap().checked, checked);
            assert_eq!(file, bytes(length));
            // What is there was asked before and after.
            assert_eq!(setup.counts().1, 2);
        }
    }
    // Delta had no hash, Graph has one now.
    let setup = Setup::new(&bytes(3000)).await;
    let mut version = setup.version();
    version.hash = FileHash::Missing;
    let mut file = Vec::new();
    let done = setup
        .get(&version, &mut Partial::new(), &mut file)
        .await
        .unwrap();
    assert_eq!(done.checked, Checked::Hash);
}

#[tokio::test]
async fn content_that_is_not_what_graph_describes_is_never_the_file() {
    // The right length and other bytes.
    let setup = Setup::new(&bytes(3000)).await;
    setup.acts([Act::Corrupt]);
    let (result, file) = setup.fresh().await;
    assert!(
        matches!(result, Err(DownloadError::ContentDiffers { hash: Some(hash), .. }) if hash == QuickXorHash::of(&file)),
        "{result:?}"
    );

    // More bytes than Graph says, without saying so: none past the end is written.
    let setup = Setup::new(&bytes(3000)).await;
    setup.acts([Act::Longer]);
    let (result, file) = setup.fresh().await;
    assert!(
        matches!(result, Err(DownloadError::ContentDiffers { .. })),
        "{result:?}"
    );
    assert!(file.len() <= 3000);

    let setup = Setup::new(&bytes(3000)).await;
    setup.acts([Act::Encoded]);
    let (result, file) = setup.fresh().await;
    assert!(matches!(
        result,
        Err(DownloadError::Provider(Error::InvalidResponse { .. }))
    ));
    assert_eq!(file, b"");
}

/// A file of which Graph describes `size` bytes with another hash than those it serves.
async fn served_otherwise(content: &[u8], size: usize) -> Setup {
    let setup = Setup::new(content).await;
    setup.world().described = Some((size, QuickXorHash::of(b"what Graph says")));
    setup
}

#[tokio::test]
async fn what_is_served_twice_the_same_is_accepted_and_said() {
    for size in [3000, 5000, 100] {
        for direct in [false, true] {
            let setup = served_otherwise(&bytes(3000), size).await;
            setup.world().direct = direct;
            let version = setup.version();
            let mut partial = Partial::new();
            let mut file = Vec::new();
            let done = setup.get(&version, &mut partial, &mut file).await.unwrap();
            assert_eq!(file, bytes(3000));
            assert_eq!((done.size, done.hash), (3000, QuickXorHash::of(&file)));
            let expected = Checked::AsServed {
                described: Box::new(version),
                served_size: 3000,
                served_hash: QuickXorHash::of(&file),
            };
            assert_eq!(done.checked, expected);
            assert!(!partial.can_continue());
            // Another length is asked for once more before it is believed; the last fetch, with
            // an address of its own, is the one that confirms.
            let fetches = if size == 3000 { 2 } else { 3 };
            assert_eq!(setup.counts().0, fetches);
            assert_eq!(setup.counts().2, fetches);
        }
    }
    // An HTML file may be sent as HTML.
    let setup = served_otherwise(&bytes(3000), 5000).await;
    setup.world().mime = Some("text/html; charset=utf-8");
    setup.world().name = "page.HTML";
    let (result, _) = setup.fresh().await;
    assert!(matches!(result.unwrap().checked, Checked::AsServed { .. }));
}

#[tokio::test]
async fn what_could_be_a_fault_is_never_accepted_as_served() {
    async fn refused(setup: Setup, later: bool, why: &str) {
        let version = setup.version();
        let (mut file, mut partial) = (Vec::new(), Partial::new());
        let result = setup.get(&version, &mut partial, &mut file).await;
        assert!(
            matches!(result, Err(DownloadError::ContentDiffers { try_later, .. }) if try_later == later),
            "{why}: {result:?}"
        );
        assert!(!partial.can_continue(), "{why}");
    }
    for size in [3000, 5000] {
        let setup = served_otherwise(&bytes(3000), size).await;
        setup.world().mime = Some("Text/HTML");
        refused(setup, false, "an error page").await;

        // The confirming fetch brings other bytes.
        let setup = served_otherwise(&bytes(3000), size).await;
        let before = if size == 3000 { 1 } else { 2 };
        setup.acts((0..=before).map(|n| {
            if n == before {
                Act::Corrupt
            } else {
                Act::Serve
            }
        }));
        refused(setup, false, "two different contents").await;

        // The confirming fetch does not say how long it is.
        let setup = served_otherwise(&bytes(3000), size).await;
        setup.acts((0..=before).map(|n| {
            if n == before {
                Act::NoLength(3000)
            } else {
                Act::Serve
            }
        }));
        refused(setup, false, "a confirmation without a length").await;

        let setup = served_otherwise(&bytes(3000), size).await;
        let without = setup.world().item_json().replace(r#""cTag":"\"c1\"","#, "");
        assert!(!without.contains("cTag"));
        setup.world().item = Some(canned(200, &without));
        refused(setup, false, "no cTag to tell a change").await;
    }
    refused(served_otherwise(b"", 5000).await, false, "nothing").await;

    // The content changes for the confirming fetch, and the cTag alone shows it.
    let setup = served_otherwise(&bytes(3000), 3000).await;
    setup.world().next = Some(bytes(3000));
    setup.acts([Act::Serve, Act::Change]);
    refused(setup, true, "another cTag").await;
}

/// A connection that broke, or an answer without a length, is no reason to call the file refused:
/// the next start may bring it unbroken.
#[tokio::test]
async fn what_did_not_come_in_one_piece_is_started_again() {
    for act in [Act::Cut(1000), Act::NoLength(3000)] {
        let setup = served_otherwise(&bytes(3000), 3000).await;
        setup.acts([act]);
        let version = setup.version();
        let (drive, item) = (drive(), item());
        let file = remote(&drive, &item, &version);
        let mut partial = PartialFile::open(temporary(b"")).await.unwrap();
        let result = partial
            .download(&setup.graph, file, |_| {}, pending())
            .await;
        assert!(
            matches!(result, Err(DownloadError::PartialUnusable)),
            "{result:?}"
        );
        let done = partial
            .download(&setup.graph, file, |_| {}, pending())
            .await
            .unwrap();
        assert!(matches!(done.checked, Checked::AsServed { .. }));
        assert_eq!(content_of(partial).await, bytes(3000));
    }
}

/// The content's host is behind: it sends the version before, every time the same, while Graph
/// describes the new one.
#[tokio::test]
async fn the_version_before_is_not_accepted_as_served() {
    const CHANGED: Option<&str> = Some("2001-02-03T04:05:06Z");
    for size in [3000, 5000] {
        for (modified, date) in [
            // A second short of an hour; the local clock would say decades.
            (CHANGED, Some("Sat, 03 Feb 2001 05:05:05 GMT")),
            // Changed after Graph's own time.
            (CHANGED, Some("Sat, 03 Feb 2001 03:00:00 GMT")),
            (CHANGED, None),
            (CHANGED, Some("yesterday")),
            (None, Some("Sat, 03 Feb 2001 05:05:06 GMT")),
            (Some("nonsense"), Some("Sat, 03 Feb 2001 05:05:06 GMT")),
        ] {
            let setup = served_otherwise(&bytes(3000), size).await;
            setup.world().modified = modified;
            setup.world().date = date;
            let (result, _) = setup.fresh().await;
            assert!(
                matches!(
                    result,
                    Err(DownloadError::ContentDiffers {
                        try_later: true,
                        ..
                    })
                ),
                "{size} {modified:?} {date:?}: {result:?}"
            );
            // Known before the confirming fetch, which is not made.
            assert_eq!(setup.counts().2, if size == 3000 { 1 } else { 2 });
        }
        // An hour by Graph's clock, though this machine's is far behind it.
        let setup = served_otherwise(&bytes(3000), size).await;
        setup.world().modified = Some("2090-02-03T04:05:06Z");
        setup.world().date = Some("Fri, 03 Feb 2090 05:05:06 GMT");
        let (result, _) = setup.fresh().await;
        assert!(matches!(result.unwrap().checked, Checked::AsServed { .. }));
    }
}

#[tokio::test]
async fn the_bytes_already_held_are_not_accepted_as_a_new_version() {
    let (drive, item) = (drive(), item());
    for size in [3000, 5000] {
        for (held, refused) in [(bytes(3000), true), (bytes(2999), false)] {
            let setup = served_otherwise(&bytes(3000), size).await;
            let version = setup.version();
            let mut file = remote(&drive, &item, &version);
            file.held = Some(QuickXorHash::of(&held));
            let mut partial = Partial::new();
            let result = setup
                .graph
                .download(file, &mut partial, &mut Vec::new(), |_| {}, pending())
                .await;
            if refused {
                assert!(
                    matches!(
                        result,
                        Err(DownloadError::ContentDiffers {
                            try_later: true,
                            ..
                        })
                    ),
                    "{result:?}"
                );
            } else {
                assert!(matches!(result.unwrap().checked, Checked::AsServed { .. }));
            }
            assert!(!partial.can_continue());
        }
    }
    // Bytes that Graph does describe are the version wanted, held before or not.
    let setup = Setup::new(&bytes(3000)).await;
    let version = setup.version();
    let mut file = remote(&drive, &item, &version);
    file.held = Some(QuickXorHash::of(&bytes(3000)));
    let done = setup
        .graph
        .download(
            file,
            &mut Partial::new(),
            &mut Vec::new(),
            |_| {},
            pending(),
        )
        .await
        .unwrap();
    assert_eq!(done.checked, Checked::Hash);
}

#[tokio::test]
async fn a_change_while_confirming_is_a_change() {
    let setup = served_otherwise(&bytes(3000), 3000).await;
    setup.world().hash = HashGiven::Right;
    setup.world().next = Some(bytes(3000));
    let version = setup.version();
    let (drive, item) = (drive(), item());
    let result = setup
        .graph
        .download(
            remote(&drive, &item, &version),
            &mut Partial::new(),
            &mut Vec::new(),
            |_| {
                let mut world = setup.world();
                world.described = Some((4000, QuickXorHash::of(b"new")));
                world.version += 1;
            },
            pending(),
        )
        .await;
    let Err(DownloadError::Changed { current }) = result else {
        panic!("{result:?}");
    };
    assert_eq!(*current, setup.version());
}

// --- Content directly from Graph, as from April 2027 ------------------------------------------

#[tokio::test]
async fn graph_may_give_the_content_itself() {
    // Whole, broken off and gone on with, silent, and given without a range at first. That the
    // token is on every request to Graph and on no other is the fake host's to check.
    for length in [0, 1, 5000] {
        let setup = Setup::new(&bytes(length)).await;
        setup.world().direct = true;
        let (result, file) = setup.fresh().await;
        assert_eq!(result.unwrap().checked, Checked::Hash);
        assert_eq!(file, bytes(length));
    }
    let setup = Setup::new(&bytes(5000)).await;
    setup.world().direct = true;
    setup.acts([Act::Cut(1200), Act::Stall(800), Act::ShiftedRange(3)]);
    let (result, file) = setup.fresh().await;
    assert_eq!(result.unwrap().checked, Checked::Hash);
    assert_eq!(file, bytes(5000));
    {
        let world = setup.world();
        assert_eq!(world.contents.len(), 4);
        assert!(!world.contents[0].contains("range:"));
        assert!(world.contents[1].contains("range: bytes=1200-\r\n"));
        assert!(world.contents[2].contains("range: bytes=2000-\r\n"));
        // After the wrong range the whole again, its start compared.
        assert!(!world.contents[3].contains("range:"));
    }

    // After a restart the form is not known: no range is sent until it is.
    let setup = Setup::new(&bytes(5000)).await;
    setup.world().direct = true;
    let mut file = bytes(2000);
    let mut partial = reread(&file);
    let version = setup.version();
    setup.get(&version, &mut partial, &mut file).await.unwrap();
    assert_eq!(file, bytes(5000));
    let world = setup.world();
    assert_eq!(world.contents.len(), 2);
    assert!(!world.contents[0].contains("range:"));
    assert!(world.contents[1].contains("range: bytes=2000-\r\n"));
}

#[tokio::test]
async fn content_from_graph_meets_throttling_refusals_and_a_new_form() {
    let setup = Setup::new(&bytes(5000)).await;
    setup.world().direct = true;
    setup.world().answers = [
        Canned(429, "retry-after: 0\r\n".to_owned(), String::new()),
        canned(500, ""),
        canned(401, &fixture("graph-error-401.json")),
    ]
    .into();
    let refreshed = token_fixture(
        "token-refreshed.json",
        &setup.fake.client_id(),
        Account::Personal,
    );
    setup.fake.on_refresh(json(200, &refreshed), 1).await;
    let (result, file) = setup.fresh().await;
    result.unwrap();
    assert_eq!(file, bytes(5000));

    // From redirects to content in the middle of a file.
    let setup = Setup::new(&bytes(5000)).await;
    setup.acts([Act::Cut(1200), Act::Status(403, "")]);
    let version = setup.version();
    let (drive, item) = (drive(), item());
    let mut file = Vec::new();
    setup
        .graph
        .download(
            remote(&drive, &item, &version),
            &mut Partial::new(),
            &mut file,
            |_| setup.world().direct = true,
            pending(),
        )
        .await
        .unwrap();
    assert_eq!(file, bytes(5000));
}

/// The time an answer may take is counted between its pieces, not for the whole of it.
#[tokio::test]
async fn a_long_transfer_is_not_cut_off() {
    for direct in [false, true] {
        let setup = Setup::new(&bytes(300)).await;
        setup.world().direct = direct;
        setup.acts([Act::Trickle(10)]);
        let started = Instant::now();
        let (result, _) = setup.fresh().await;
        result.unwrap();
        // Longer than the two seconds of silence the tests allow.
        assert!(started.elapsed() > Duration::from_secs(2));
        assert_eq!(setup.counts().2, 1);
    }
}

#[tokio::test]
async fn a_trickling_host_is_given_up_on_and_the_partial_kept() {
    let setup = Setup::new(&bytes(3000)).await;
    setup.acts([Act::Trickle(50)]);
    let version = setup.version();
    let (mut file, mut partial) = (Vec::new(), Partial::new());
    let started = Instant::now();
    let result = setup.get(&version, &mut partial, &mut file).await;
    assert!(
        matches!(result, Err(DownloadError::Interrupted)),
        "{result:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(6));
    assert!(partial.can_continue() && partial.received() > 0);
    setup.get(&version, &mut partial, &mut file).await.unwrap();
    assert_eq!(file, bytes(3000));

    // One byte an answer: every try brings something new, and still there is an end and no rush.
    let setup = Setup::new(&bytes(3000)).await;
    setup.acts((0..3000).map(|_| Act::Cut(1)));
    let started = Instant::now();
    let (result, _) = setup.fresh().await;
    let requests = setup.counts().2;
    if result.is_err() {
        assert!(started.elapsed() < Duration::from_secs(6));
    }
    assert!(
        started.elapsed() >= Duration::from_millis(requests as u64),
        "{requests} requests in {:?}",
        started.elapsed()
    );
}

/// Longer than the three seconds the tests look at a host's speed for.
const OUR_WAIT: Duration = Duration::from_millis(3500);

#[tokio::test]
async fn waiting_for_a_permit_is_not_the_hosts_slowness() {
    let setup = Setup::new(&bytes(3000)).await;
    setup.world().item_delay = OUR_WAIT;
    // Too few bytes for the time that passes, were all of it the host's.
    setup.acts([Act::Cut(50), Act::Status(403, ""), Act::Cut(1)]);
    let version = setup.version();
    let (drive, item) = (drive(), item());
    let mut file = Vec::new();
    let mut others = Vec::new();
    let started = Instant::now();
    setup
        .graph
        .download(
            remote(&drive, &item, &version),
            &mut Partial::new(),
            &mut file,
            |_| {
                // The account's four requests are taken while a new address is needed.
                while others.len() < 4 {
                    let graph = setup.graph.clone();
                    others.push(tokio::spawn(async move {
                        graph
                            .item(&content_host::drive(), &content_host::item())
                            .await
                    }));
                }
            },
            pending(),
        )
        .await
        .unwrap();
    assert_eq!(file, bytes(3000));
    assert!(started.elapsed() >= OUR_WAIT);
    for other in others {
        other.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn refreshing_the_token_is_not_the_hosts_slowness() {
    let setup = Setup::new(&bytes(3000)).await;
    setup
        .world()
        .answers
        .push_back(canned(401, &fixture("graph-error-401.json")));
    setup.acts([Act::Cut(1)]);
    let refreshed = token_fixture(
        "token-refreshed.json",
        &setup.fake.client_id(),
        Account::Personal,
    );
    let slow = json(200, &refreshed).set_delay(OUR_WAIT);
    setup.fake.on_refresh(slow, 1).await;
    let started = Instant::now();
    let (result, file) = setup.fresh().await;
    result.unwrap();
    assert_eq!(file, bytes(3000));
    assert!(started.elapsed() >= OUR_WAIT);
}

/// Another request of the account refreshes the token while the download needs it.
#[tokio::test]
async fn waiting_for_another_requests_refresh_is_not_the_hosts_slowness() {
    let setup = Setup::new(&bytes(3000)).await;
    // The server errors give the other request the time to find its token refused.
    setup.acts([
        Act::Cut(50),
        Act::Status(500, ""),
        Act::Status(500, ""),
        Act::Status(403, ""),
        Act::Cut(1),
    ]);
    let refreshed = token_fixture(
        "token-refreshed.json",
        &setup.fake.client_id(),
        Account::Personal,
    );
    let slow = json(200, &refreshed).set_delay(OUR_WAIT);
    setup.fake.on_refresh(slow, 1).await;
    let version = setup.version();
    let (drive, item) = (drive(), item());
    let (mut file, mut other) = (Vec::new(), None);
    let started = Instant::now();
    setup
        .graph
        .download(
            remote(&drive, &item, &version),
            &mut Partial::new(),
            &mut file,
            |_| {
                if other.is_none() {
                    let refused = canned(401, &fixture("graph-error-401.json"));
                    setup.world().item = Some(refused);
                    let graph = setup.graph.clone();
                    other = Some(tokio::spawn(async move {
                        let (drive, item) = (content_host::drive(), content_host::item());
                        graph.item(&drive, &item).await
                    }));
                }
            },
            pending(),
        )
        .await
        .unwrap();
    assert_eq!(file, bytes(3000));
    assert!(started.elapsed() >= OUR_WAIT);
}

#[tokio::test]
async fn a_range_nobody_asked_for_is_not_taken() {
    for direct in [false, true] {
        let setup = Setup::new(&bytes(3000)).await;
        setup.world().direct = direct;
        setup.acts([Act::Unasked, Act::Status(416, "")]);
        let (result, file) = setup.fresh().await;
        result.unwrap();
        assert_eq!(file, bytes(3000));
        assert_eq!(setup.counts().2, 3);
    }
    let setup = Setup::new(&bytes(3000)).await;
    setup.acts([(); 9].map(|()| Act::Unasked));
    let (result, file) = setup.fresh().await;
    assert!(matches!(result, Err(DownloadError::Interrupted)));
    assert_eq!(file, b"");
    assert_eq!(setup.counts().2, 4);
}

// --- What a partial remembers --------------------------------------------------------------------

/// All of one version is written and the last check fails; then there is another version of
/// the same size, without a hash. Its download must not end with the old one's bytes.
#[tokio::test]
async fn a_partial_is_not_taken_for_another_version() {
    let old = bytes(3000);
    let new: Vec<u8> = old.iter().rev().copied().collect();
    for tag in [Tag::Strong, Tag::None] {
        let setup = Setup::new(&old).await;
        setup.world().hash = HashGiven::Missing;
        setup.world().tag = tag;
        let version = setup.version();
        let (drive, item) = (drive(), item());
        let (mut file, mut partial) = (Vec::new(), Partial::new());
        let result = setup
            .graph
            .download(
                remote(&drive, &item, &version),
                &mut partial,
                &mut file,
                |_| setup.world().item = Some(canned(500, "")),
                pending(),
            )
            .await;
        assert!(matches!(result, Err(DownloadError::Provider(_))));
        assert!(partial.can_continue());
        assert_eq!(file, old);
        {
            let mut world = setup.world();
            world.item = None;
            world.content.clone_from(&new);
            world.version += 1;
        }
        let version = setup.version();
        let result = setup.get(&version, &mut partial, &mut file).await;
        assert!(
            matches!(result, Err(DownloadError::PartialUnusable)),
            "{result:?}"
        );
        assert!(!partial.can_continue());
    }
}

/// A new version that begins with the old one's bytes goes on from them, once compared.
#[tokio::test]
async fn a_partial_of_another_version_is_compared_and_used() {
    for hash in [HashGiven::Right, HashGiven::Missing] {
        let setup = Setup::new(&bytes(3000)).await;
        setup.world().hash = hash;
        setup.acts([Act::Cut(1000), Act::Status(429, "retry-after: 3600\r\n")]);
        let version = setup.version();
        let (mut file, mut partial) = (Vec::new(), Partial::new());
        let result = setup.get(&version, &mut partial, &mut file).await;
        assert!(result.is_err() && partial.received() == 1000);
        setup.world().content = bytes(4000);
        setup.world().version += 1;
        let version = setup.version();
        setup.get(&version, &mut partial, &mut file).await.unwrap();
        assert_eq!(file, bytes(4000));
        assert!(!setup.world().seen[2].contains("range:"));
    }
}

#[tokio::test]
async fn a_finished_partial_is_used_up() {
    let setup = Setup::new(&bytes(3000)).await;
    let version = setup.version();
    let (mut file, mut partial) = (Vec::new(), Partial::new());
    setup.get(&version, &mut partial, &mut file).await.unwrap();
    assert!(!partial.can_continue());
    let result = setup.get(&version, &mut partial, &mut file).await;
    assert!(matches!(result, Err(DownloadError::PartialUnusable)));
}

#[tokio::test]
async fn damage_is_remembered_when_the_reason_cannot_be_asked() {
    let setup = Setup::new(&bytes(5000)).await;
    setup.world().item = Some(canned(500, ""));
    let version = setup.version();
    let mut file = bytes(2000);
    file[1500..].fill(0);
    let mut partial = reread(&file);
    let result = setup.get(&version, &mut partial, &mut file).await;
    assert!(
        matches!(result, Err(DownloadError::Provider(_))),
        "{result:?}"
    );
    assert!(!partial.can_continue());
}

#[tokio::test]
async fn a_range_that_cannot_be_trusted_is_remembered_between_calls() {
    let setup = Setup::new(&bytes(5000)).await;
    let failure = || Act::Status(500, "");
    setup.acts([
        Act::Cut(1200),
        Act::NoContentRange,
        failure(),
        failure(),
        failure(),
    ]);
    let version = setup.version();
    let (mut file, mut partial) = (Vec::new(), Partial::new());
    let result = setup.get(&version, &mut partial, &mut file).await;
    assert!(result.is_err() && partial.can_continue());
    let asked = setup.counts().2;
    setup.get(&version, &mut partial, &mut file).await.unwrap();
    assert_eq!(file, bytes(5000));
    assert!(!setup.world().seen[asked].contains("range:"));
}

#[tokio::test]
async fn a_failed_flush_does_not_hide_the_error() {
    let setup = Setup::new(&bytes(3000)).await;
    setup.acts([(); 9].map(|()| Act::Status(500, "")));
    let version = setup.version();
    let mut partial = Partial::new();
    let mut writer = Failing {
        room: 100,
        on_flush: true,
        hangs: false,
    };
    let (drive, item) = (drive(), item());
    let file = remote(&drive, &item, &version);
    let result = setup
        .graph
        .download(file, &mut partial, &mut writer, |_| {}, pending())
        .await;
    assert!(
        matches!(result, Err(DownloadError::Provider(_))),
        "{result:?}"
    );
    assert!(!partial.can_continue());
}

// --- The temporary file ----------------------------------------------------------------------

/// A file open for reading and writing whose name is gone already.
fn temporary(content: &[u8]) -> std::fs::File {
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = format!("my-drive-download-{}-{count}", std::process::id());
    let path = std::env::temp_dir().join(name);
    let mut file = std::fs::File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    std::fs::remove_file(&path).unwrap();
    file.write_all(content).unwrap();
    file
}

async fn content_of(partial: PartialFile) -> Vec<u8> {
    let mut file = partial.into_file().await.unwrap();
    let mut content = Vec::new();
    file.rewind().unwrap();
    file.read_to_end(&mut content).unwrap();
    content
}

#[tokio::test]
async fn a_partial_file_goes_on_and_starts_again_by_itself() {
    let content = bytes(5000);
    let (drive, item) = (drive(), item());
    // New, left by a restart (its cursor anywhere), damaged, too long.
    let mut damaged = content[..2000].to_vec();
    damaged[1500..].fill(0);
    for (written, again) in [
        (Vec::new(), false),
        (content[..2000].to_vec(), false),
        (content.clone(), false),
        (damaged, true),
        (bytes(6000), true),
    ] {
        let setup = Setup::new(&content).await;
        let version = setup.version();
        let file = remote(&drive, &item, &version);
        let mut temporary = temporary(&written);
        temporary.seek(io::SeekFrom::Start(7)).unwrap();
        let mut partial = PartialFile::open(temporary).await.unwrap();
        assert_eq!(partial.received(), written.len() as u64);
        let mut result = partial
            .download(&setup.graph, file, |_| {}, pending())
            .await;
        assert_eq!(result.is_err(), again, "{result:?}");
        if again {
            assert!(!partial.can_continue());
            result = partial
                .download(&setup.graph, file, |_| {}, pending())
                .await;
        }
        assert_eq!(result.unwrap().size, 5000);
        assert_eq!(content_of(partial).await, content);
    }
}

#[tokio::test]
async fn a_partial_file_someone_else_wrote_to_is_not_finished() {
    let setup = Setup::new(&bytes(3000)).await;
    let version = setup.version();
    let (drive, item) = (drive(), item());
    let file = remote(&drive, &item, &version);
    let temporary = temporary(b"");
    let other = temporary.try_clone().unwrap();
    let mut partial = PartialFile::open(temporary).await.unwrap();
    let result = partial
        .download(
            &setup.graph,
            file,
            |_| other.set_len(9000).unwrap(),
            pending(),
        )
        .await;
    assert!(matches!(result, Err(DownloadError::Write(_))), "{result:?}");
    assert!(!partial.can_continue());
    partial
        .download(&setup.graph, file, |_| {}, pending())
        .await
        .unwrap();
    assert_eq!(content_of(partial).await, bytes(3000));
}

#[tokio::test]
async fn an_expired_address_is_renewed_and_the_transfer_goes_on() {
    for status in [400, 401, 403, 404, 410, 302] {
        let setup = Setup::new(&bytes(3000)).await;
        setup.acts([
            Act::Cut(1000),
            Act::Status(status, "location: https://login.example.com/\r\n"),
        ]);
        let (result, file) = setup.fresh().await;
        result.unwrap();
        assert_eq!(file, bytes(3000));
        assert_eq!(setup.counts(), (2, 0, 3), "{status}");
    }
    // Fresh ones refused too: the host's answer, after a look at the item.
    let setup = Setup::new(&bytes(3000)).await;
    setup.acts([(); 9].map(|()| Act::Status(403, "")));
    let (result, _) = setup.fresh().await;
    let Err(DownloadError::Provider(error)) = result else {
        panic!("{result:?}");
    };
    assert_eq!(error.details().unwrap().http_status, Some(403));
    assert_eq!(setup.counts(), (3, 1, 3));
}

#[tokio::test]
async fn throttling_and_server_errors_are_waited_out_and_given_up_on() {
    let setup = Setup::new(&bytes(3000)).await;
    setup.acts([
        Act::Status(429, "retry-after: 1\r\n"),
        Act::Status(503, ""),
        Act::Cut(1000),
        Act::Status(500, ""),
        Act::Status(509, ""),
        Act::Status(504, ""),
    ]);
    let started = Instant::now();
    let (result, file) = setup.fresh().await;
    result.unwrap();
    assert_eq!(file, bytes(3000));
    assert!(started.elapsed() >= Duration::from_secs(1));

    // A wait too long to hold: the caller's, with the partial kept.
    let setup = Setup::new(&bytes(3000)).await;
    setup.acts([Act::Cut(1000), Act::Status(429, "retry-after: 3600\r\n")]);
    let version = setup.version();
    let (mut file, mut partial) = (Vec::new(), Partial::new());
    let error = setup
        .get(&version, &mut partial, &mut file)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, DownloadError::Provider(Error::Throttled { retry_after: Some(wait) }) if wait.as_secs() == 3600),
        "{error:?}"
    );
    assert!(partial.can_continue());
    assert_eq!((partial.received(), file.len()), (1000, 1000));
    // Later (the account's throttle holds what follows for its limit, two seconds here).
    setup.get(&version, &mut partial, &mut file).await.unwrap();
    assert_eq!(file, bytes(3000));

    for (act, tries) in [
        (Act::Status(500, ""), 4),
        (Act::Status(429, ""), 4),
        (Act::Cut(0), 4),
        (Act::Status(418, ""), 1),
    ] {
        let setup = Setup::new(&bytes(3000)).await;
        setup.acts([(); 9].map(|()| act.clone()));
        let (result, _) = setup.fresh().await;
        assert!(!matches!(
            result,
            Ok(_) | Err(DownloadError::PartialUnusable)
        ));
        assert_eq!(setup.counts().2, tries, "{act:?}");
    }
}

#[tokio::test]
async fn what_graph_refuses_has_its_own_answer() {
    // Deleted before the download.
    let setup = Setup::new(&bytes(3000)).await;
    {
        let mut world = setup.world();
        world.item = Some(not_found());
        world.answers.push_back(not_found());
    }
    assert!(matches!(setup.fresh().await.0, Err(DownloadError::Gone)));

    // Deleted in the middle: the address stops working, and there is no other.
    let setup = Setup::new(&bytes(3000)).await;
    setup.acts([Act::Cut(1000), Act::Status(404, "")]);
    let version = setup.version();
    let (drive, item) = (drive(), item());
    let result = setup
        .graph
        .download(
            remote(&drive, &item, &version),
            &mut Partial::new(),
            &mut Vec::new(),
            |_| {
                let mut world = setup.world();
                world.item = Some(not_found());
                world.answers = [not_found()].into();
            },
            pending(),
        )
        .await;
    assert!(matches!(result, Err(DownloadError::Gone)), "{result:?}");

    // A 404 for the content of a file that is there is not a deletion.
    let setup = Setup::new(&bytes(3000)).await;
    setup.world().answers.push_back(not_found());
    let result = setup.fresh().await.0;
    assert!(
        matches!(
            &result,
            Err(DownloadError::Provider(Error::Provider { .. }))
        ),
        "{result:?}"
    );

    let folder = r#"{"id":"A1B2C3D4E5F6A7B!101","name":"x","parentReference":{"id":"p"},"package":{"type":"oneNote"}}"#;
    for (status, body, item, wanted) in [
        (
            403,
            fixture("graph-error-403-malware.json"),
            None,
            Refusal::Malware,
        ),
        (
            400,
            r#"{"error":{"code":"notSupported"}}"#.to_owned(),
            Some(canned(200, folder)),
            Refusal::NotAFile,
        ),
        (
            403,
            fixture("graph-error-403.json"),
            None,
            Refusal::AccessDenied,
        ),
    ] {
        let setup = Setup::new(&bytes(3000)).await;
        {
            let mut world = setup.world();
            world.answers.push_back(canned(status, &body));
            world.item = item;
        }
        let (result, file) = setup.fresh().await;
        assert!(
            matches!(&result, Err(DownloadError::Refused { refusal, .. }) if *refusal == wanted),
            "{wanted:?}: {result:?}"
        );
        assert_eq!(file, b"");
        assert_eq!(setup.counts().2, 0);
    }
}

#[tokio::test]
async fn an_address_off_the_rule_is_never_asked() {
    for location in [
        None,
        Some("/relative"),
        Some("http://files.example.com/SECRETADDRESS"),
        Some("https://10.0.0.1/SECRETADDRESS"),
        Some("https://localhost/SECRETADDRESS"),
        Some("https://user:pw@files.example.com/SECRETADDRESS"),
    ] {
        let setup = Setup::new(&bytes(10)).await;
        let header = location.map_or_else(String::new, |to| format!("location: {to}\r\n"));
        let redirect = Canned(302, header, String::new());
        setup.world().answers.push_back(redirect);
        let (result, _) = setup.fresh().await;
        let error = result.unwrap_err();
        assert!(
            matches!(
                &error,
                DownloadError::Provider(Error::InvalidResponse { .. })
            ),
            "{location:?}: {error:?}"
        );
        assert!(!format!("{error:?} {error}").contains(SECRET));
    }
}

#[tokio::test]
async fn a_rejected_token_is_refreshed_once() {
    let setup = Setup::new(&bytes(3000)).await;
    setup
        .world()
        .answers
        .push_back(canned(401, &fixture("graph-error-401.json")));
    let refreshed = token_fixture(
        "token-refreshed.json",
        &setup.fake.client_id(),
        Account::Personal,
    );
    setup.fake.on_refresh(json(200, &refreshed), 1).await;
    let (result, file) = setup.fresh().await;
    result.unwrap();
    assert_eq!(file, bytes(3000));
}

#[tokio::test]
async fn cancelling_keeps_the_partial() {
    for silent in [Act::Stall(1000), Act::Hang] {
        let setup = Setup::new(&bytes(3000)).await;
        setup.acts([silent.clone()]);
        let version = setup.version();
        let (mut file, mut partial) = (Vec::new(), Partial::new());
        let (drive, item) = (drive(), item());
        let started = Instant::now();
        let error = setup
            .graph
            .download(
                remote(&drive, &item, &version),
                &mut partial,
                &mut file,
                |_| {},
                tokio::time::sleep(Duration::from_millis(500)),
            )
            .await
            .unwrap_err();
        assert!(matches!(error, DownloadError::Cancelled), "{error:?}");
        assert!(started.elapsed() < Duration::from_millis(1900));
        assert!(partial.can_continue());
        assert_eq!(partial.received(), file.len() as u64);
        setup.get(&version, &mut partial, &mut file).await.unwrap();
        assert_eq!(file, bytes(3000));
    }
}

/// A writer that fails, at a write or only when flushed, or never finishes a write.
struct Failing {
    room: usize,
    on_flush: bool,
    hangs: bool,
}

impl AsyncWrite for Failing {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let taken = data.len().min(self.room);
        if taken == 0 && !self.on_flush {
            if self.hangs {
                return Poll::Pending;
            }
            return Poll::Ready(Err(io::ErrorKind::StorageFull.into()));
        }
        self.room = self.room.saturating_sub(taken);
        Poll::Ready(Ok(if self.on_flush { data.len() } else { taken }))
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(if self.on_flush {
            Err(io::ErrorKind::StorageFull.into())
        } else {
            Ok(())
        })
    }
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn a_failed_or_dropped_write_ends_the_partial() {
    let (drive, item) = (drive(), item());
    for (on_flush, hangs) in [(false, false), (true, false), (false, true)] {
        let setup = Setup::new(&bytes(3000)).await;
        let version = setup.version();
        let mut partial = Partial::new();
        let mut writer = Failing {
            room: 100,
            on_flush,
            hangs,
        };
        let download = setup.graph.download(
            remote(&drive, &item, &version),
            &mut partial,
            &mut writer,
            |_| {},
            pending(),
        );
        let result = tokio::time::timeout(Duration::from_secs(1), download).await;
        if hangs {
            assert!(result.is_err());
        } else {
            let error = result.unwrap().unwrap_err();
            assert!(matches!(error, DownloadError::Write(_)), "{error:?}");
        }
        assert!(!partial.can_continue());
    }
}

#[tokio::test]
async fn at_most_four_files_are_fetched_at_a_time() {
    let setup = Setup::new(&bytes(3000)).await;
    setup.acts([(); 4].map(|()| Act::Stall(10)));
    let version = setup.version();
    let running: Vec<_> = (0..5)
        .map(|_| {
            // An account's limit, not that of one handle.
            let (graph, version) = (Graph::new(setup.session.clone()), version.clone());
            tokio::spawn(async move {
                let (drive, item) = (drive(), item());
                let file = remote(&drive, &item, &version);
                graph
                    .download(
                        file,
                        &mut Partial::new(),
                        &mut Vec::new(),
                        |_| {},
                        pending(),
                    )
                    .await
                    .map(|done| done.size)
            })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(setup.counts().2, 4);
    for download in running {
        assert_eq!(download.await.unwrap().unwrap(), 3000);
    }
}

// --- Any cuts and resumes -------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Case {
    length: usize,
    /// The content that may take its place: its length, or the same length reversed.
    next: Option<usize>,
    hash: HashGiven,
    tag: Tag,
    acts: Vec<Act>,
    /// How much a temporary file holds at the start, and whether a byte of it is wrong.
    written: usize,
    damaged: bool,
    /// Whether each call starts from the file read back, as after a restart.
    restarts: bool,
    /// The first call is cancelled after this many pieces, if at all, and the next version, if
    /// there is one, is there and wanted when the second begins, with the partial kept.
    cancelled: Option<usize>,
}

fn act() -> impl Strategy<Value = Act> {
    prop_oneof![
        4 => (0..3000_usize).prop_map(Act::Cut),
        2 => (0..4000_usize).prop_map(Act::IgnoreRange),
        1 => (0..3000_usize).prop_map(Act::NoLength),
        1 => Just(Act::Longer),
        1 => (1..500_u64).prop_map(Act::ShiftedRange),
        2 => (1..500_u64).prop_map(Act::ShiftedRangeNoLength),
        1 => Just(Act::Unasked),
        1 => Just(Act::NoContentRange),
        1 => Just(Act::Status(403, "")),
        1 => Just(Act::Status(503, "retry-after: 0\r\n")),
        1 => Just(Act::Status(500, "")),
        1 => Just(Act::Status(416, "")),
        1 => Just(Act::Change),
        1 => Just(Act::Corrupt),
        1 => Just(Act::Serve),
    ]
}

fn case() -> impl Strategy<Value = Case> {
    (
        0..3000_usize,
        proptest::option::of(prop_oneof![3 => Just(usize::MAX), 1 => 0..3000_usize]),
        prop_oneof![Just(HashGiven::Right), Just(HashGiven::Missing)],
        prop_oneof![Just(Tag::Strong), Just(Tag::Weak), Just(Tag::None)],
        proptest::collection::vec(act(), 0..8),
        // Nothing written is the only start whose bytes are known to be of one source.
        prop_oneof![Just(0), 0..3500_usize],
        any::<bool>(),
        any::<bool>(),
        proptest::option::of(1..3_usize),
    )
        .prop_map(
            |(length, next, hash, tag, mut acts, written, damaged, restarts, cancelled)| {
                if hash == HashGiven::Missing {
                    // A byte flipped on the way, under the right length and tag, is what only a
                    // hash can find.
                    acts.retain(|act| *act != Act::Corrupt);
                }
                Case {
                    length,
                    next,
                    hash,
                    tag,
                    acts,
                    written: written.min(length),
                    damaged,
                    restarts,
                    cancelled,
                }
            },
        )
}

/// A download that is cancelled after `pieces` pieces.
async fn cancelled_after(
    setup: &Setup,
    pieces: usize,
    version: &FileVersion,
    partial: &mut Partial,
    file: &mut Vec<u8>,
) -> Result<Downloaded, DownloadError> {
    let cancel = Arc::new(tokio::sync::Notify::new());
    let mut left = pieces;
    let (drive, item) = (drive(), item());
    setup
        .graph
        .download(
            remote(&drive, &item, version),
            partial,
            file,
            |_| {
                left = left.saturating_sub(1);
                if left == 0 {
                    cancel.notify_one();
                }
            },
            cancel.notified(),
        )
        .await
}

/// Runs `case` the way the module documentation tells a caller to, and checks every answer.
async fn check(setup: &Setup, case: &Case) -> Result<(), TestCaseError> {
    let content = bytes(case.length);
    let next = case.next.map(|length| {
        if length == usize::MAX {
            content.iter().rev().copied().collect()
        } else {
            bytes(length)
        }
    });
    {
        let mut world = setup.world();
        world.content.clone_from(&content);
        world.next = next;
        world.version += 1;
        world.hash = case.hash;
        world.tag = case.tag;
        world.seen.clear();
        world.acts = case.acts.iter().cloned().collect();
    }
    let mut wanted = setup.version();
    let mut wanted_bytes = content.clone();
    let mut file = content[..case.written].to_vec();
    if case.damaged
        && let Some(last) = file.last_mut()
    {
        *last ^= 0x40;
    }
    let mut partial = reread(&file);
    for call in 0..30 {
        let result = match case.cancelled {
            Some(pieces) if call == 0 => {
                cancelled_after(setup, pieces, &wanted, &mut partial, &mut file).await
            }
            _ => setup.get(&wanted, &mut partial, &mut file).await,
        };
        match result {
            Ok(done) if matches!(done.checked, Checked::AsServed { .. }) => {
                // The same wrong byte twice in a row is what nothing can tell from a file that
                // is served so; it has to be said.
                let wrong = case.acts.iter().filter(|act| **act == Act::Corrupt).count();
                prop_assert!(wrong >= 2, "right bytes, or none served twice: {:?}", done);
                prop_assert_eq!(done.hash, QuickXorHash::of(&file));
                return Ok(());
            }
            Ok(done) => {
                prop_assert!(file == wanted_bytes, "wrong bytes reported as right");
                prop_assert_eq!(done.size, file.len() as u64);
                return Ok(());
            }
            Err(error) => {
                if partial.can_continue() {
                    prop_assert_eq!(partial.received(), file.len() as u64);
                    if case.restarts {
                        partial = reread(&file);
                    }
                } else {
                    file.clear();
                    partial = Partial::new();
                }
                if matches!(error, DownloadError::Cancelled) {
                    let mut world = setup.world();
                    if let Some(next) = world.next.take() {
                        world.content = next;
                        world.version += 1;
                    }
                    wanted = world.version();
                    wanted_bytes.clone_from(&world.content);
                } else if let DownloadError::Changed { current } = error {
                    wanted = *current;
                    wanted_bytes.clone_from(&setup.world().content);
                    prop_assert_eq!(&wanted, &setup.version());
                }
            }
        }
    }
    Err(TestCaseError::fail("the download never came to an end"))
}

#[test]
fn any_cuts_and_resumes_give_the_right_bytes_or_an_error() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let setup = runtime.block_on(Setup::new(&[]));
    proptest!(|(case in case())| {
        runtime.block_on(check(&setup, &case))?;
    });
}
