// SPDX-License-Identifier: MIT
// Copyright (c) Microsoft Corporation
//
// `MicrosoftReference` below is a port of Microsoft's QuickXorHash sample in C#, with its
// comments: https://learn.microsoft.com/onedrive/developer/code-snippets/quickxorhash, whose
// source is docs/code-snippets/quickxorhash.md in https://github.com/OneDrive/onedrive-api-docs
// (commit 8cdff2e5cbd362cf2bb3de9d8f102386af7abddd). The code samples of that repository are
// under its LICENSE-CODE, reproduced here word for word:
//
// The MIT License (MIT)
// Copyright (c) Microsoft Corporation
//
// Permission is hereby granted, free of charge, to any person obtaining a copy of this software and
// associated documentation files (the "Software"), to deal in the Software without restriction,
// including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense,
// and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so,
// subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all copies or substantial
// portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT
// NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
// IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
// WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
// SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

//! Two slow `QuickXorHash` implementations that [`crate::QuickXorHasher`] is checked
//! against, for the tests and the fuzz target only: compiled with the `fuzzing` feature, which
//! no shipped program enables, and reached through [`crate::fuzzing`]. Each is written
//! differently from the fast one, so a mistake would have to be made three times, three ways,
//! to go unseen.
//!
//! **Licence:** this one file, the naive implementation included, is under the MIT licence
//! (Microsoft's, in the header above), inside a project that is GPL-3.0-or-later; it is never
//! installed.

/// A port of Microsoft's reference implementation in C#
/// (<https://learn.microsoft.com/onedrive/developer/code-snippets/quickxorhash>, checked
/// 2026-12-15), statement for statement: the same three 64-bit cells (the last holding 32
/// bits), the same per-call shift bookkeeping and the same two branches for a byte that fits in
/// its cell and one that straddles two. Only the syntax is Rust's.
#[derive(Clone, Debug)]
pub struct MicrosoftReference {
    data: [u64; 3],
    length_so_far: i64,
    shift_so_far: usize,
}

impl Default for MicrosoftReference {
    fn default() -> Self {
        Self::new()
    }
}

impl MicrosoftReference {
    const BITS_IN_LAST_CELL: usize = 32;
    const SHIFT: usize = 11;
    const WIDTH_IN_BITS: usize = 160;

    /// `new QuickXorHash()` in C#.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            data: [0; 3],
            length_so_far: 0,
            shift_so_far: 0,
        }
    }

    /// `HashCore(array, 0, array.Length)`.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        reason = "C#'s `unchecked` casts, kept as they are; lengths stay far below 2⁶³"
    )]
    pub fn update(&mut self, array: &[u8]) {
        let cb_size = array.len();
        let current_shift = self.shift_so_far;

        // The bitvector where we'll start xoring
        let mut vector_array_index = current_shift / 64;

        // The position within the bit vector at which we begin xoring
        let mut vector_offset = current_shift % 64;
        let iterations = cb_size.min(Self::WIDTH_IN_BITS);

        for i in 0..iterations {
            let is_last_cell = vector_array_index == self.data.len() - 1;
            let bits_in_vector_cell = if is_last_cell {
                Self::BITS_IN_LAST_CELL
            } else {
                64
            };

            // There's at least 2 bitvectors before we reach the end of the array
            if vector_offset <= bits_in_vector_cell - 8 {
                let mut j = i;
                while j < cb_size {
                    self.data[vector_array_index] ^= u64::from(array[j]) << vector_offset;
                    j += Self::WIDTH_IN_BITS;
                }
            } else {
                let index1 = vector_array_index;
                let index2 = if is_last_cell {
                    0
                } else {
                    vector_array_index + 1
                };
                let low = bits_in_vector_cell - vector_offset;

                let mut xored_byte: u8 = 0;
                let mut j = i;
                while j < cb_size {
                    xored_byte ^= array[j];
                    j += Self::WIDTH_IN_BITS;
                }
                self.data[index1] ^= u64::from(xored_byte) << vector_offset;
                self.data[index2] ^= u64::from(xored_byte) >> low;
            }
            vector_offset += Self::SHIFT;
            while vector_offset >= bits_in_vector_cell {
                vector_array_index = if is_last_cell {
                    0
                } else {
                    vector_array_index + 1
                };
                vector_offset -= bits_in_vector_cell;
            }
        }

        // Update the starting position in a circular shift pattern
        self.shift_so_far = (self.shift_so_far + Self::SHIFT * (cb_size % Self::WIDTH_IN_BITS))
            % Self::WIDTH_IN_BITS;

        self.length_so_far = self.length_so_far.wrapping_add(cb_size as i64);
    }

    /// `HashFinal()`.
    #[must_use]
    pub fn finish(&self) -> [u8; 20] {
        // Create a byte array big enough to hold all our data
        let mut rgb = [0_u8; (Self::WIDTH_IN_BITS - 1) / 8 + 1];

        // Block copy all our bitvectors to this byte array
        for i in 0..self.data.len() - 1 {
            rgb[i * 8..i * 8 + 8].copy_from_slice(&self.data[i].to_le_bytes());
        }
        let last = self.data.len() - 1;
        let tail = rgb.len() - last * 8;
        rgb[last * 8..].copy_from_slice(&self.data[last].to_le_bytes()[..tail]);

        // XOR the file length with the least significant bits; the expected value is 8 bytes
        // in length, little-endian
        let length_bytes = self.length_so_far.to_le_bytes();
        for (i, byte) in length_bytes.iter().enumerate() {
            rgb[(Self::WIDTH_IN_BITS / 8) - length_bytes.len() + i] ^= byte;
        }
        rgb
    }
}

/// `QuickXorHash` straight from its definition, one bit at a time: a 160-bit circular vector
/// with a position that starts at 0 and moves 11 bits after each byte; each byte's 8 bits are
/// XOR-ed in from the position upwards, wrapping at 160; then the length's 64 bits are XOR-ed in
/// from bit 96. Nothing is folded, nothing is grouped, no cell boundaries exist.
#[must_use]
pub fn naive(content: &[u8]) -> [u8; 20] {
    let mut naive = Naive::new();
    naive.update(content);
    naive.finish()
}

/// [`naive`], given the content in pieces.
#[derive(Clone, Debug)]
pub struct Naive {
    bits: [bool; 160],
    position: usize,
    length: u64,
}

impl Default for Naive {
    fn default() -> Self {
        Self::new()
    }
}

impl Naive {
    /// Nothing seen yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bits: [false; 160],
            position: 0,
            length: 0,
        }
    }

    /// Adds the next piece of the content.
    pub fn update(&mut self, content: &[u8]) {
        for &byte in content {
            for bit in 0..8 {
                if byte & (1 << bit) != 0 {
                    let at = (self.position + bit) % 160;
                    self.bits[at] = !self.bits[at];
                }
            }
            self.position = (self.position + 11) % 160;
            self.length = self.length.wrapping_add(1);
        }
    }

    /// The hash's 20 bytes.
    #[must_use]
    pub fn finish(&self) -> [u8; 20] {
        let mut bits = self.bits;
        for bit in 0..64 {
            if self.length & (1 << bit) != 0 {
                bits[96 + bit] = !bits[96 + bit];
            }
        }
        let mut out = [0_u8; 20];
        for (at, &set) in bits.iter().enumerate() {
            if set {
                out[at / 8] |= 1 << (at % 8);
            }
        }
        out
    }
}
