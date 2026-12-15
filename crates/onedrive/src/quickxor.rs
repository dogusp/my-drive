//! `QuickXorHash`, OneDrive's content hash (`hashes.quickXorHash`): the only hash Graph
//! guarantees on every kind of drive, personal, work and school alike (ARCHITECTURE §5). Graph
//! still documents it "if available", so a file without one has an unknown hash, never a
//! matching or a different one.
//!
//! # The algorithm
//!
//! Microsoft's definition is its reference implementation in C#,
//! <https://learn.microsoft.com/onedrive/developer/code-snippets/quickxorhash> (checked
//! 2026-12-15). It keeps a 160-bit vector, initially zero. Byte number `k` of the content
//! (counting from 0) is XOR-ed into that vector at bit `11·k mod 160`, its 8 bits running
//! upwards and wrapping from bit 159 back to bit 0. At the end the content's length, as a
//! 64-bit little-endian integer, is XOR-ed into the vector's last 8 bytes (bytes 12 to 19), and
//! the vector is written out as 20 bytes, bit `p` in byte `p / 8` at bit `p % 8`. Graph shows
//! those 20 bytes in standard base64 with padding, 28 characters.
//!
//! # How this implementation computes it
//!
//! Since 11 and 160 have no common factor, `11·k mod 160` depends on `k mod 160` alone: bytes
//! 160 apart land on the same bits. So [`QuickXorHasher::update`] only XORs the content into
//! 160 byte-wide columns (byte `k` into column `k mod 160`), which the compiler turns into wide
//! vector XORs over whole 160-byte blocks, and [`QuickXorHasher::finish`] scatters the 160
//! columns onto the 160-bit vector once. Microsoft's code does the same folding within each
//! call (its inner loop steps 160 bytes); this one carries the columns across calls, so the
//! result never depends on how the content was split.
//!
//! The tests check this implementation against a literal port of Microsoft's C#, a deliberately
//! naive bit-by-bit one written from the definition above, and the published vectors of
//! rclone's Go port of Microsoft's C#, used against OneDrive since 2018 (`tests/quickxor.rs`);
//! the fuzz target `quickxor` does the same with any content split in any way.
//!
//! # Example
//!
//! ```
//! use my_drive_onedrive::{QuickXorHash, QuickXorHasher};
//!
//! let mut hasher = QuickXorHasher::new();
//! hasher.update(b"Hello, ");
//! hasher.update(b"OneDrive");
//! let hash = hasher.finish();
//! assert_eq!(hash, QuickXorHash::of(b"Hello, OneDrive"));
//!
//! // Compared with what Graph reported for the file:
//! let reported: QuickXorHash = "SgAAAAAAAAAAAAAAAQAAAAAAAAA=".parse()?;
//! assert_eq!(QuickXorHash::of(b"J"), reported);
//! # Ok::<(), my_drive_onedrive::InvalidQuickXorHash>(())
//! ```

use std::fmt;
use std::io::{self, Read};
use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

/// The bits each byte moves the position by: byte `k` starts at bit `11·k mod 160`.
const SHIFT: usize = 11;
/// The hash's width in bits.
const WIDTH_BITS: usize = 160;
/// The hash's width in bytes.
const WIDTH_BYTES: usize = WIDTH_BITS / 8;
/// Bytes this many apart start at the same bit (`gcd(SHIFT, WIDTH_BITS) = 1`), so the content
/// folds into this many columns.
const COLUMNS: usize = WIDTH_BITS;
/// Where the content's length (8 bytes, little-endian) is XOR-ed in: the last 8 bytes.
const LENGTH_AT: usize = WIDTH_BYTES - 8;

/// A [`QuickXorHash`] being computed: give it the content in pieces of any size, in order, then
/// [`finish`](Self::finish).
///
/// It also implements [`io::Write`], so [`io::copy`] can feed it.
#[derive(Clone)]
pub struct QuickXorHasher {
    /// Column `c` is the XOR of every content byte whose index is `c` modulo [`COLUMNS`].
    columns: [u8; COLUMNS],
    /// The column the next byte goes into: the length so far modulo [`COLUMNS`].
    next_column: usize,
    /// The content's length so far. It wraps at 2⁶⁴ bytes rather than panic. Microsoft's is a
    /// signed 64-bit count, whose 8 bytes are the same as these all the way to 2⁶⁴; no file
    /// is anywhere near.
    length: u64,
}

impl QuickXorHasher {
    /// The buffer [`update_from_reader`](Self::update_from_reader) and
    /// [`QuickXorHash::of_reader`] read through: 128 KiB, the most either holds in memory
    /// however long the content is.
    pub const READ_BUFFER_LEN: usize = 128 * 1024;

    /// A hasher that has seen nothing yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            columns: [0; COLUMNS],
            next_column: 0,
            length: 0,
        }
    }

    /// Adds the next piece of the content. Pieces may be of any size, empty included; only
    /// their order matters.
    pub fn update(&mut self, mut data: &[u8]) {
        // `usize` is at most 64 bits on every target Rust supports, so this never saturates.
        let added = u64::try_from(data.len()).unwrap_or(u64::MAX);
        self.length = self.length.wrapping_add(added);

        // Finish the block a previous piece left open, so what follows starts at column 0.
        if self.next_column != 0 {
            let take = data.len().min(COLUMNS - self.next_column);
            let (head, rest) = data.split_at(take);
            xor_into(&mut self.columns[self.next_column..], head);
            self.next_column = (self.next_column + take) % COLUMNS;
            data = rest;
            if data.is_empty() {
                return;
            }
        }

        // Whole blocks, 8 columns to a word (byte order does not matter to XOR, as long as the
        // words go back the way they came), on a copy the compiler keeps in vector registers.
        let (blocks, tail) = data.as_chunks::<COLUMNS>();
        if !blocks.is_empty() {
            let mut words = [0_u64; COLUMNS / 8];
            for (word, bytes) in words.iter_mut().zip(self.columns.as_chunks::<8>().0) {
                *word = u64::from_le_bytes(*bytes);
            }
            for block in blocks {
                for (word, bytes) in words.iter_mut().zip(block.as_chunks::<8>().0) {
                    *word ^= u64::from_le_bytes(*bytes);
                }
            }
            for (bytes, word) in self.columns.as_chunks_mut::<8>().0.iter_mut().zip(words) {
                *bytes = word.to_le_bytes();
            }
        }
        xor_into(&mut self.columns, tail);
        self.next_column = tail.len();
    }

    /// Reads `reader` to its end and adds everything it gives, through a buffer of
    /// [`READ_BUFFER_LEN`](Self::READ_BUFFER_LEN) bytes; returns how many bytes it read.
    /// Reads interrupted by a signal are retried; any other error is returned, with the bytes
    /// read before it already added.
    ///
    /// This blocks: in async code, call it from `tokio::task::spawn_blocking`. To make it stop
    /// early, give it a reader that returns an error once asked to.
    ///
    /// # Errors
    ///
    /// The first error `reader` returns other than [`io::ErrorKind::Interrupted`].
    pub fn update_from_reader(&mut self, mut reader: impl Read) -> io::Result<u64> {
        let mut buffer = vec![0_u8; Self::READ_BUFFER_LEN];
        let mut total: u64 = 0;
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => return Ok(total),
                Ok(read) => {
                    // A `Read` that claims more than the buffer holds breaks its contract;
                    // `get` keeps that from becoming a panic here.
                    let piece = buffer.get(..read).ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            "the reader claimed more bytes than the buffer holds",
                        )
                    })?;
                    self.update(piece);
                    total = total.wrapping_add(u64::try_from(read).unwrap_or(u64::MAX));
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }

    /// How many bytes of content it has been given so far.
    #[must_use]
    pub const fn byte_count(&self) -> u64 {
        self.length
    }

    /// The hash of the content given so far. The hasher is left as it was, so more content
    /// may follow.
    #[must_use]
    pub fn finish(&self) -> QuickXorHash {
        let mut vector = [0_u8; WIDTH_BYTES];
        for (column, &byte) in self.columns.iter().enumerate() {
            // Column `c` starts at bit `11·c mod 160` and covers the 8 bits from there,
            // which may straddle two bytes and, from bit 153 on, wrap to byte 0.
            let bit = (column * SHIFT) % WIDTH_BITS;
            let [low, high] = (u16::from(byte) << (bit % 8)).to_le_bytes();
            vector[bit / 8] ^= low;
            vector[(bit / 8 + 1) % WIDTH_BYTES] ^= high;
        }
        for (slot, byte) in vector[LENGTH_AT..]
            .iter_mut()
            .zip(self.length.to_le_bytes())
        {
            *slot ^= byte;
        }
        QuickXorHash(vector)
    }
}

impl Default for QuickXorHasher {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for QuickXorHasher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuickXorHasher")
            .field("byte_count", &self.length)
            .finish_non_exhaustive()
    }
}

impl io::Write for QuickXorHasher {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.update(buf);
        Ok(buf.len())
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        self.update(buf);
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// XORs `source` into the start of `target`, which is at least as long.
fn xor_into(target: &mut [u8], source: &[u8]) {
    for (slot, byte) in target.iter_mut().zip(source) {
        *slot ^= byte;
    }
}

/// The hash itself: the 20 bytes Graph shows, in base64, as a file's `hashes.quickXorHash`.
///
/// [`Display`](fmt::Display) writes Graph's form (standard base64 with padding, 28
/// characters) and [`FromStr`] reads it, accepting nothing else: two hashes are equal exactly
/// when their text is.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct QuickXorHash([u8; WIDTH_BYTES]);

impl QuickXorHash {
    /// The hash's length in bytes.
    pub const LEN: usize = WIDTH_BYTES;

    /// The hash of `content`.
    #[must_use]
    pub fn of(content: &[u8]) -> Self {
        let mut hasher = QuickXorHasher::new();
        hasher.update(content);
        hasher.finish()
    }

    /// The hash of everything `reader` gives until its end, read through a buffer of
    /// [`QuickXorHasher::READ_BUFFER_LEN`] bytes, so a file of any size takes no more memory
    /// than that; [`QuickXorHasher::update_from_reader`] says how errors and interruptions are
    /// handled.
    ///
    /// # Errors
    ///
    /// The first error `reader` returns other than [`io::ErrorKind::Interrupted`].
    pub fn of_reader(reader: impl Read) -> io::Result<Self> {
        let mut hasher = QuickXorHasher::new();
        hasher.update_from_reader(reader)?;
        Ok(hasher.finish())
    }

    /// The hash from its 20 bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; WIDTH_BYTES]) -> Self {
        Self(bytes)
    }

    /// The hash's 20 bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; WIDTH_BYTES] {
        &self.0
    }

    /// Reads Graph's form: standard base64 with padding, 28 characters for 20 bytes.
    ///
    /// # Errors
    ///
    /// [`InvalidQuickXorHash`] for anything else: another length, another alphabet, missing
    /// padding, spaces, or bits after the 20th byte that are not zero.
    pub fn parse(text: &str) -> Result<Self, InvalidQuickXorHash> {
        // Checked first so nothing longer is ever decoded.
        if text.len() != 28 {
            return Err(InvalidQuickXorHash);
        }
        let bytes = STANDARD.decode(text).map_err(|_| InvalidQuickXorHash)?;
        let bytes: [u8; WIDTH_BYTES] = bytes.try_into().map_err(|_| InvalidQuickXorHash)?;
        Ok(Self(bytes))
    }
}

impl fmt::Display for QuickXorHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&STANDARD.encode(self.0))
    }
}

impl fmt::Debug for QuickXorHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "QuickXorHash({self})")
    }
}

impl FromStr for QuickXorHash {
    type Err = InvalidQuickXorHash;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

/// The text given to [`QuickXorHash::parse`] is not a `QuickXorHash` in Graph's form.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not a QuickXorHash: expected 28 characters of standard base64 holding 20 bytes")]
pub struct InvalidQuickXorHash;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_empty_content_hashes_to_zero() {
        assert_eq!(QuickXorHash::of(b"").as_bytes(), &[0; 20]);
        assert_eq!(
            QuickXorHash::of(b"").to_string(),
            "AAAAAAAAAAAAAAAAAAAAAAAAAAA="
        );
    }

    #[test]
    fn one_byte_lands_at_bit_zero_and_the_length_in_byte_twelve() {
        let mut expected = [0_u8; 20];
        expected[0] = 0x4a;
        expected[12] = 1;
        assert_eq!(QuickXorHash::of(b"J").as_bytes(), &expected);
    }

    #[test]
    fn the_columns_cover_every_bit_once() {
        // gcd(11, 160) = 1: the 160 columns start at 160 different bits.
        let mut seen = [false; WIDTH_BITS];
        for column in 0..COLUMNS {
            let bit = (column * SHIFT) % WIDTH_BITS;
            assert!(!seen[bit]);
            seen[bit] = true;
        }
    }

    #[test]
    fn bytes_starting_at_bits_153_to_159_wrap_to_byte_zero() {
        for start_bit in 153..WIDTH_BITS {
            let column = (0..COLUMNS)
                .find(|&c| (c * SHIFT) % WIDTH_BITS == start_bit)
                .unwrap();
            let mut content = vec![0_u8; column + 1];
            content[column] = 0xff;

            let mut expected = [0_u8; 20];
            for bit in (start_bit..start_bit + 8).map(|bit| bit % WIDTH_BITS) {
                expected[bit / 8] |= 1 << (bit % 8);
            }
            for (slot, byte) in expected[LENGTH_AT..]
                .iter_mut()
                .zip((column as u64 + 1).to_le_bytes())
            {
                *slot ^= byte;
            }
            assert_eq!(
                QuickXorHash::of(&content).as_bytes(),
                &expected,
                "start bit {start_bit}"
            );
        }
    }

    #[test]
    fn finish_leaves_the_hasher_usable() {
        let mut hasher = QuickXorHasher::new();
        hasher.update(b"abc");
        let first = hasher.finish();
        assert_eq!(first, hasher.finish());
        hasher.update(b"def");
        assert_eq!(hasher.finish(), QuickXorHash::of(b"abcdef"));
        assert_eq!(hasher.byte_count(), 6);
    }

    #[test]
    fn parsing_reads_graphs_form_only() {
        let hash = QuickXorHash::of(b"some content");
        let text = hash.to_string();
        assert_eq!(text.len(), 28);
        assert_eq!(text.parse::<QuickXorHash>(), Ok(hash));
        for bad in [
            "",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAA",   // no padding
            "AAAAAAAAAAAAAAAAAAAAAAAAAAA==", // too long
            " AAAAAAAAAAAAAAAAAAAAAAAAAA=",  // a space
            "AAAAAAAAAAAAAAAAAAAAAAAAAA-=",  // base64url alphabet
            "AAAAAAAAAAAAAAAAAAAAAAAAAAB=",  // bits after the 20th byte
            "AAAAAAAAAAAAAAAAAAAAAAAAAA==",  // only 19 bytes
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==",
        ] {
            assert_eq!(
                bad.parse::<QuickXorHash>(),
                Err(InvalidQuickXorHash),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn debug_shows_the_hash_and_not_the_columns() {
        let mut hasher = QuickXorHasher::new();
        hasher.update(b"x");
        assert_eq!(
            format!("{hasher:?}"),
            "QuickXorHasher { byte_count: 1, .. }"
        );
        assert_eq!(
            format!("{:?}", QuickXorHash::of(b"")),
            "QuickXorHash(AAAAAAAAAAAAAAAAAAAAAAAAAAA=)"
        );
    }
}
