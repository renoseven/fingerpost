// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! 64-bit and 128-bit non-cryptographic byte hashing.

use xxhash_rust::xxh3::{self, Xxh3Default};

/// Computes the 64-bit hash of `bytes`.
#[must_use]
pub fn hash_64(bytes: &[u8]) -> u64 {
    xxh3::xxh3_64(bytes)
}

/// Computes the 128-bit hash of `bytes`.
#[must_use]
pub fn hash_128(bytes: &[u8]) -> u128 {
    xxh3::xxh3_128(bytes)
}

/// Streaming byte hasher whose output matches [`hash_128`].
pub struct Hasher128 {
    state: Xxh3Default,
}

impl Hasher128 {
    /// Nothing hashed yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: Xxh3Default::new(),
        }
    }

    /// Feeds `bytes`, the next piece.
    pub fn update(&mut self, bytes: &[u8]) {
        self.state.update(bytes);
    }

    /// The 128-bit digest of the bytes fed so far.
    #[must_use]
    pub fn finish(&self) -> u128 {
        self.state.digest128()
    }
}

impl Default for Hasher128 {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{Hasher128, hash_64, hash_128};

    #[test]
    fn hashing_in_pieces_matches_hash_128() {
        let bytes = b"alpha\nbeta\ngamma\n";
        let mut hasher = Hasher128::new();
        hasher.update(&bytes[..3]);
        hasher.update(&[]);
        hasher.update(&bytes[3..]);
        assert_eq!(hasher.finish(), hash_128(bytes));
    }

    #[test]
    fn hash_64_distinguishes_inputs() {
        assert_ne!(hash_64(b"alpha"), hash_64(b"beta"));
        assert_eq!(hash_64(b"alpha"), hash_64(b"alpha"));
    }
}
