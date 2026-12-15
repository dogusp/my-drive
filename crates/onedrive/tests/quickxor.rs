//! `QuickXorHash` (`src/quickxor.rs`) against everything it can be checked with:
//!
//! - rclone's published vectors (`fixtures/quickxor/rclone-vectors.txt`), from rclone's Go
//!   port of Microsoft's C#, used against OneDrive since 2018;
//! - a port of Microsoft's reference C#, statement for statement, and a naive bit-by-bit
//!   implementation written from the definition (`src/quickxor_reference.rs`, reached through
//!   `my_drive_onedrive::fuzzing`); Microsoft publishes the code but no vectors;
//! - vectors of our own around the hash's 20-byte width and its 160-byte period, at 1 MiB and
//!   past 4 GiB (where the length no longer fits in 32 bits), pinned below with the values the
//!   two slow implementations computed, so the fast one, the slow ones and the pinned text must
//!   all change together for a mistake to pass.
//!
//! The throughput check and the recomputation of the multi-GiB vector by the slow
//! implementations are `#[ignore]`d because they take minutes in a debug build; run them in
//! release:
//!
//! ```text
//! cargo test --release -p my-drive-onedrive --test quickxor -- --ignored --nocapture
//! ```

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stderr,
    reason = "tests: a panic is how a test fails, and the throughput is for the person running it"
)]

use std::io::{self, Read, Write as _};
use std::time::Instant;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use my_drive_onedrive::fuzzing::{
    QuickXorMicrosoftReference, QuickXorNaive, quickxor, quickxor_naive,
};
use my_drive_onedrive::{QuickXorHash, QuickXorHasher};

const READ_BUFFER_LEN: usize = QuickXorHasher::READ_BUFFER_LEN;
use proptest::prelude::*;

/// `content`'s hash by the port of Microsoft's C#, in one call.
fn microsoft(content: &[u8]) -> [u8; 20] {
    let mut reference = QuickXorMicrosoftReference::new();
    reference.update(content);
    reference.finish()
}

/// Deterministic content for the vectors: `SplitMix64` (Steele, Lea and Flood, 2014) from
/// `seed`, each output written little-endian. Anyone can regenerate it in a few lines.
fn generated(seed: u64, length: usize) -> Vec<u8> {
    let mut state = seed;
    let mut content = Vec::with_capacity(length + 8);
    while content.len() < length {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        content.extend_from_slice(&z.to_le_bytes());
    }
    content.truncate(length);
    content
}

#[test]
fn rclones_published_vectors() {
    let text = include_str!("fixtures/quickxor/rclone-vectors.txt");
    let mut checked = 0;
    for line in text.lines().filter(|line| !line.starts_with('#')) {
        let fields: Vec<&str> = line.split(' ').collect();
        let [size, content, expected] = fields[..] else {
            panic!("a malformed line: {line:?}");
        };
        let content = if content == "-" {
            Vec::new()
        } else {
            STANDARD.decode(content).unwrap()
        };
        assert_eq!(content.len(), size.parse::<usize>().unwrap());
        let expected: QuickXorHash = expected.parse().unwrap();

        assert_eq!(QuickXorHash::of(&content), expected, "{size} bytes");
        assert_eq!(&microsoft(&content), expected.as_bytes(), "{size} bytes");
        assert_eq!(
            &quickxor_naive(&content),
            expected.as_bytes(),
            "{size} bytes"
        );
        checked += 1;
    }
    assert_eq!(checked, 70);
}

/// Content of `generated(seed, length)` and the hash the port of Microsoft's C# and the naive
/// implementation computed for it (2026-12-15, `cargo test --release -p my-drive-onedrive
/// --test quickxor -- --ignored --nocapture print_the_generated_vectors`).
const GENERATED_VECTORS: &[(u64, usize, &str)] = &[
    (1, 1, "wQAAAAAAAAAAAAAAAQAAAAAAAAA="),
    (2, 19, "Laftvbr/jRpg4RJC4wA/FgABIyA="),
    (3, 20, "jG5F6LBVrgssoAOJXEUg9qCINxg="),
    (4, 21, "S0ybLAA/m7DDwQ0wlQUmlqAGY9A="),
    (5, 159, "e3H60Rx30TMBiDXh864iAgckohA="),
    (6, 160, "X4hPzQMgTc+3vk/7OavfhW+FmQ8="),
    (7, 161, "pJbSLnQHA39LQZYGtQrf1CWrBqk="),
    (8, 319, "C8qDBk/LKvsRY0IM9VuImii2wgw="),
    (9, 320, "Dz3DVwQGlq8js7OILrfTxpB9uW8="),
    (10, 321, "uAGBW4Rbgx1OWbfrxIZz4KURvb0="),
    (11, 1 << 20, "PVuzjAhLFD4aNS7Qs0CeEfiq4tE="),
    (12, (1 << 20) + 1, "8Mvnqm29J2PEZDJ/zk6T/iLupb4="),
];

#[test]
fn generated_vectors_around_the_width_and_the_period() {
    for &(seed, length, expected) in GENERATED_VECTORS {
        let content = generated(seed, length);
        let expected: QuickXorHash = expected.parse().unwrap();
        assert_eq!(QuickXorHash::of(&content), expected, "{length} bytes");
        assert_eq!(&microsoft(&content), expected.as_bytes(), "{length} bytes");
        assert_eq!(
            &quickxor_naive(&content),
            expected.as_bytes(),
            "{length} bytes"
        );
    }
}

#[test]
#[ignore = "prints the vectors pinned in GENERATED_VECTORS; run when they are first written"]
fn print_the_generated_vectors() {
    for &(seed, length, _) in GENERATED_VECTORS {
        let content = generated(seed, length);
        let naive = quickxor_naive(&content);
        assert_eq!(microsoft(&content), naive);
        eprintln!(
            "    ({seed}, {length}, \"{}\"),",
            QuickXorHash::from_bytes(naive)
        );
    }
}

/// The multi-GiB content: a [`BLOCK_LEN`]-byte block of `generated(BLOCK_SEED, …)`, repeated to
/// [`HUGE_LEN`] bytes. The block's length is not a multiple of 160, so each repetition lands on
/// different bits and nothing cancels out.
const BLOCK_SEED: u64 = 0x6d79_2d64_7269_7665;
const BLOCK_LEN: usize = (1 << 20) + 7;
/// 5 GiB and 3 bytes: past 2³², so the length's fifth byte is not zero.
const HUGE_LEN: u64 = (5 << 30) + 3;
/// Its hash, computed by the port of Microsoft's C# and by the naive implementation
/// (`the_multi_gib_vector_recomputed_by_the_slow_implementations`, 2026-12-15).
const HUGE_HASH: &str = "MbD2dpV8afA3QGoj+DHtq9ssCGI=";

/// Gives the multi-GiB content to `update` in pieces whose sizes cycle through odd lengths,
/// without ever holding more than one block.
fn stream_huge_content(mut update: impl FnMut(&[u8])) {
    let block = generated(BLOCK_SEED, BLOCK_LEN);
    let sizes = [1, 159, 160, 4096, 65_537, 20, 1 << 20, 3];
    let mut remaining = HUGE_LEN;
    let mut offset = 0;
    let mut next_size = sizes.iter().cycle();
    while remaining > 0 {
        let size = (*next_size.next().unwrap())
            .min(BLOCK_LEN - offset)
            .min(usize::try_from(remaining).unwrap_or(usize::MAX));
        update(&block[offset..offset + size]);
        offset = (offset + size) % BLOCK_LEN;
        remaining -= size as u64;
    }
}

#[test]
fn a_multi_gib_stream_with_a_length_past_32_bits() {
    let mut hasher = QuickXorHasher::new();
    stream_huge_content(|piece| hasher.update(piece));
    assert_eq!(hasher.byte_count(), HUGE_LEN);
    assert_eq!(hasher.finish(), HUGE_HASH.parse().unwrap());
}

#[test]
#[ignore = "minutes even in release: the slow implementations over 5 GiB; run with --release"]
fn the_multi_gib_vector_recomputed_by_the_slow_implementations() {
    let mut reference = QuickXorMicrosoftReference::new();
    let mut naive = QuickXorNaive::new();
    stream_huge_content(|piece| {
        reference.update(piece);
        naive.update(piece);
    });
    let hash = QuickXorHash::from_bytes(reference.finish());
    eprintln!("the multi-GiB vector: {hash}");
    assert_eq!(naive.finish(), reference.finish());
    assert_eq!(hash, HUGE_HASH.parse().unwrap());
}

#[test]
#[ignore = "a throughput measurement: run with --release --nocapture"]
fn throughput() {
    // 512 MiB, more than any processor's cache, so this measures memory, not cache; hashed
    // 8 times, 4 GiB in all.
    const BUFFER_MIB: u32 = 512;
    const ROUNDS: u32 = 8;
    let buffer = generated(0x7468_726f_7567_6870, (BUFFER_MIB as usize) << 20);
    let rate = |mib: u32, elapsed: std::time::Duration| {
        f64::from(mib) * 1_048_576.0 / elapsed.as_secs_f64() / 1e6
    };

    let started = Instant::now();
    let mut hasher = QuickXorHasher::new();
    for _ in 0..ROUNDS {
        hasher.update(&buffer);
    }
    let in_memory = rate(BUFFER_MIB * ROUNDS, started.elapsed());
    assert_eq!(hasher.byte_count(), u64::from(BUFFER_MIB * ROUNDS) << 20);

    let started = Instant::now();
    let from_reader = QuickXorHash::of_reader(&buffer[..]).unwrap();
    let through_reader = rate(BUFFER_MIB, started.elapsed());
    assert_eq!(from_reader, QuickXorHash::of(&buffer));

    // A file in the page cache: the hash's own cost on top of reading, without the disk's.
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("quickxor-throughput");
    std::fs::write(&path, &buffer).unwrap();
    let started = Instant::now();
    let from_file = QuickXorHash::of_reader(std::fs::File::open(&path).unwrap());
    let through_file = rate(BUFFER_MIB, started.elapsed());
    std::fs::remove_file(&path).unwrap();
    assert_eq!(from_file.unwrap(), from_reader);

    eprintln!(
        "QuickXorHash: {in_memory:.0} MB/s from memory, {through_reader:.0} MB/s through a \
         reader ({READ_BUFFER_LEN}-byte buffer), {through_file:.0} MB/s from a cached file"
    );
    if !cfg!(debug_assertions) {
        assert!(in_memory > 500.0, "slower than 500 MB/s");
        assert!(
            through_reader > 500.0,
            "slower than 500 MB/s through a reader"
        );
        assert!(through_file > 500.0, "slower than 500 MB/s from a file");
    }
}

/// A reader that hands out `content` in pieces of the sizes given, cycling, and is
/// interrupted by a signal before every other piece.
struct Awkward<'a> {
    content: &'a [u8],
    sizes: Vec<usize>,
    next: usize,
    interrupt: bool,
}

impl Read for Awkward<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.interrupt = !self.interrupt;
        if self.interrupt {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let size = self.sizes[self.next % self.sizes.len()]
            .min(buf.len())
            .min(self.content.len());
        self.next += 1;
        let (piece, rest) = self.content.split_at(size);
        buf[..size].copy_from_slice(piece);
        self.content = rest;
        Ok(size)
    }
}

/// A reader that fails after `good` bytes.
struct FailsAfter {
    good: usize,
}

impl Read for FailsAfter {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.good == 0 {
            return Err(io::Error::other("the disk went away"));
        }
        let size = self.good.min(buf.len());
        buf[..size].fill(7);
        self.good -= size;
        Ok(size)
    }
}

#[test]
fn a_reader_is_read_to_its_end_through_the_buffer() {
    let content = generated(21, 3 * READ_BUFFER_LEN + 11);
    let reader = Awkward {
        content: &content,
        sizes: vec![1, READ_BUFFER_LEN, 0x1_0000, 160, 7],
        next: 0,
        interrupt: false,
    };
    assert_eq!(
        QuickXorHash::of_reader(reader).unwrap(),
        QuickXorHash::of(&content)
    );

    let mut hasher = QuickXorHasher::new();
    hasher.update(b"before ");
    let read = hasher.update_from_reader(&content[..1000]).unwrap();
    assert_eq!(read, 1000);
    assert_eq!(hasher.byte_count(), 1007);
    let mut expected = b"before ".to_vec();
    expected.extend_from_slice(&content[..1000]);
    assert_eq!(hasher.finish(), QuickXorHash::of(&expected));
}

#[test]
fn a_reader_error_is_returned() {
    let error = QuickXorHash::of_reader(FailsAfter { good: 300_000 }).unwrap_err();
    assert_eq!(error.to_string(), "the disk went away");

    let mut hasher = QuickXorHasher::new();
    assert!(
        hasher
            .update_from_reader(FailsAfter { good: 300_000 })
            .is_err()
    );
    // What came before the error was added.
    assert_eq!(hasher.byte_count(), 300_000);
}

#[test]
fn a_file_is_hashed_through_the_buffer() {
    // Longer than three buffers and not a multiple of 160, so the last read is short and
    // leaves a block open.
    let content = generated(24, 3 * READ_BUFFER_LEN + 5);
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("quickxor-file");
    std::fs::write(&path, &content).unwrap();
    let hash = QuickXorHash::of_reader(std::fs::File::open(&path).unwrap());
    std::fs::remove_file(&path).unwrap();
    assert_eq!(hash.unwrap(), QuickXorHash::of(&content));
}

#[test]
fn io_copy_feeds_it_too() {
    let content = generated(22, 100_000);
    let mut hasher = QuickXorHasher::default();
    io::copy(&mut &content[..], &mut hasher).unwrap();
    hasher.flush().unwrap();
    assert_eq!(hasher.finish(), QuickXorHash::of(&content));
}

#[test]
fn the_fuzz_entry_point_accepts_what_it_is_given() {
    quickxor(b"");
    quickxor(b"\0");
    quickxor(b"AAAAAAAAAAAAAAAAAAAAAAAAAAA=");
    quickxor(&generated(23, 5000));
}

proptest! {
    #[test]
    fn any_split_gives_the_same_hash(
        content in proptest::collection::vec(any::<u8>(), 0..2000),
        cuts in proptest::collection::vec(any::<prop::sample::Index>(), 0..12),
    ) {
        let mut cuts: Vec<usize> = cuts.iter().map(|cut| cut.index(content.len() + 1)).collect();
        cuts.sort_unstable();
        let mut hasher = QuickXorHasher::new();
        let mut reference = QuickXorMicrosoftReference::new();
        let mut naive = QuickXorNaive::new();
        let mut start = 0;
        for cut in cuts.into_iter().chain([content.len()]) {
            hasher.update(&content[start..cut]);
            reference.update(&content[start..cut]);
            naive.update(&content[start..cut]);
            start = cut;
        }
        let whole = QuickXorHash::of(&content);
        prop_assert_eq!(hasher.finish(), whole);
        prop_assert_eq!(&reference.finish(), whole.as_bytes());
        prop_assert_eq!(&naive.finish(), whole.as_bytes());
        prop_assert_eq!(hasher.byte_count(), content.len() as u64);
    }

    #[test]
    fn the_fast_the_microsoft_and_the_naive_agree(
        content in proptest::collection::vec(any::<u8>(), 0..5000),
    ) {
        let fast = QuickXorHash::of(&content);
        prop_assert_eq!(&microsoft(&content), fast.as_bytes());
        prop_assert_eq!(&quickxor_naive(&content), fast.as_bytes());
    }

    #[test]
    fn the_text_round_trips(bytes in any::<[u8; 20]>()) {
        let hash = QuickXorHash::from_bytes(bytes);
        let text = hash.to_string();
        prop_assert_eq!(text.len(), 28);
        prop_assert_eq!(text.parse::<QuickXorHash>(), Ok(hash));
    }

    #[test]
    fn the_fuzz_entry_point_never_fails(input in proptest::collection::vec(any::<u8>(), 0..3000)) {
        quickxor(&input);
    }

    #[test]
    fn parsing_never_panics_and_accepts_only_canonical_text(text in "[A-Za-z0-9+/=_ -]{0,40}") {
        if let Ok(hash) = text.parse::<QuickXorHash>() {
            prop_assert_eq!(hash.to_string(), text);
        }
    }
}
