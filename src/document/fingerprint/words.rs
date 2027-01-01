// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Fingerprint word representation: the 4096-word table, stack bit packing and reading, CRC-8
//! verification, and [`FingerprintWords`], a fingerprint's precomputed word indices.

use std::fmt;

/// The word list: 4096 words, one per line, sorted by length and then by letter. Each is one
/// token of `o200k_base`, written alone or after another word of the list.
const WORDLIST: &str = include_str!("wordlist.txt");

/// The bits a word stands for.
pub const WORD_BITS: u32 = 12;

/// The number of words in the word list: 2^12.
const WORD_COUNT: usize = 1 << WORD_BITS;

/// The most words a fingerprint takes: 24.
const MAX_WORDS: usize = 24;

/// The 64-bit storage slots of [`BitBuffer`]: enough for all [`BitBuffer::CAPACITY_BITS`] bits.
const BIT_STORAGE_U64_SLOTS: usize = (MAX_WORDS * WORD_BITS as usize).div_ceil(u64::BITS as usize);

/// Compares two ASCII words by length first, then lexicographically, returning whether `a < b`.
const fn is_strictly_before(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    if a.len() != b.len() {
        return a.len() < b.len();
    }
    let mut index = 0usize;
    while index < a.len() {
        if a[index] != b[index] {
            return a[index] < b[index];
        }
        index += 1;
    }
    false
}

/// Checks that `word` is non-empty, starts with an ASCII uppercase letter, and continues with
/// ASCII lowercase letters only.
const fn is_valid_word_shape(word: &str) -> bool {
    let bytes = word.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_uppercase() {
        return false;
    }
    let mut index = 1usize;
    while index < bytes.len() {
        if !bytes[index].is_ascii_lowercase() {
            return false;
        }
        index += 1;
    }
    true
}

/// Splits `WORDLIST` at compile time into a fixed array and verifies exact count, shape, and
/// strict `(length, lex)` ordering so binary search and uppercase splitting hold by construction.
#[expect(
    clippy::large_stack_arrays,
    reason = "evaluated at compile time to populate static WORDS in rodata"
)]
const fn build_words() -> [&'static str; WORD_COUNT] {
    let mut words = [""; WORD_COUNT];
    let bytes = WORDLIST.as_bytes();
    let mut index = 0usize;
    let mut pos = 0usize;
    while pos < bytes.len() && index < WORD_COUNT {
        let start = pos;
        while pos < bytes.len() && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
            pos += 1;
        }
        let (_, tail) = WORDLIST.split_at(start);
        let (word, _) = tail.split_at(pos - start);
        assert!(
            is_valid_word_shape(word),
            "wordlist.txt entries must be capitalized ASCII words"
        );
        if index > 0 {
            assert!(
                is_strictly_before(words[index - 1], word),
                "wordlist.txt must be strictly sorted by (length, lex)"
            );
        }
        words[index] = word;
        index += 1;
        while pos < bytes.len() && (bytes[pos] == b'\n' || bytes[pos] == b'\r') {
            pos += 1;
        }
    }
    assert!(
        index == WORD_COUNT,
        "wordlist.txt must contain exactly 4096 words"
    );
    assert!(
        pos == bytes.len(),
        "wordlist.txt must not contain more than 4096 words"
    );
    words
}

/// The words of the word list, indexed by their 0-based 12-bit code, split at compile time.
static WORDS: [&str; WORD_COUNT] = build_words();

/// The polynomial of the check, CRC-8 with x^8 + x^2 + x + 1.
const CRC_POLYNOMIAL: u8 = 0x07;

/// Precomputed byte-wise CRC-8 lookup table for [`CRC_POLYNOMIAL`].
const fn build_crc_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut byte = 0u8;
    loop {
        let mut crc = byte;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x80 == 0 {
                crc << 1
            } else {
                (crc << 1) ^ CRC_POLYNOMIAL
            };
            bit += 1;
        }
        table[byte as usize] = crc;
        if byte == u8::MAX {
            break;
        }
        byte += 1;
    }
    table
}

/// Lookup table for byte-wise CRC-8 updates.
const CRC_TABLE: [u8; 256] = build_crc_table();

/// The 0-based index `word` stands for in the word list; `None` when it is not in the list.
/// The list is sorted by length and then by letter, so it is searched in that order.
#[must_use]
pub fn word_index(word: &str) -> Option<u16> {
    WORDS
        .binary_search_by(|probe| probe.len().cmp(&word.len()).then_with(|| probe.cmp(&word)))
        .ok()
        .and_then(|index| u16::try_from(index).ok())
}

/// Splits `text` before each Unicode uppercase character after the first character.
pub fn split_at_uppercase(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let end = rest
            .char_indices()
            .skip(1)
            .find(|&(_, c)| c.is_uppercase())
            .map_or(rest.len(), |(index, _)| index);
        let (word, tail) = rest.split_at_checked(end)?;
        rest = tail;
        (!word.is_empty()).then_some(word)
    })
}

/// The bits of a fingerprint, most significant first, in a buffer on the stack with room for
/// the longest fingerprint: written field by field, or pushed word by word when it is read
/// back.
#[derive(Debug, Clone, Default)]
pub struct BitBuffer {
    storage: [u64; BIT_STORAGE_U64_SLOTS],
    len: usize,
}

impl BitBuffer {
    /// Maximum number of bits this buffer can hold (exactly [`MAX_WORDS`] words).
    pub const CAPACITY_BITS: usize = MAX_WORDS * WORD_BITS as usize;

    /// No bits yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The number of bits kept.
    #[must_use]
    pub fn bit_count(&self) -> usize {
        self.len
    }

    /// Appends the low `width` bits of `value`, most significant first. Returns `false`
    /// without changing the buffer when `width > 64` or the bits would exceed
    /// [`Self::CAPACITY_BITS`].
    #[must_use]
    pub fn push_bits(&mut self, value: impl Into<u64>, width: u32) -> bool {
        if width > u64::BITS {
            return false;
        }
        let Some(new_len) = self.len.checked_add(width as usize) else {
            return false;
        };
        if new_len > Self::CAPACITY_BITS {
            return false;
        }
        let value = value.into();
        for shift in (0..width).rev() {
            let index = self.len;
            if let Some(slot) = self.storage.get_mut(index / 64)
                && (value >> shift) & 1 == 1
            {
                *slot |= 1 << (63 - index % 64);
            }
            self.len += 1;
        }
        true
    }

    /// The `width` bits from bit `start`, at most 64, as a number; bits past those kept are 0.
    #[must_use]
    pub fn read_bits(&self, start: usize, width: u32) -> u64 {
        (0..width.min(u64::BITS) as usize).fold(0, |value, offset| {
            (value << 1) | u64::from(self.is_set(start + offset))
        })
    }

    /// The check over the first `bit_count` bits: their CRC-8, with the polynomial 0x07 and
    /// the register starting at 0, the bits taken most significant first.
    #[must_use]
    pub fn crc8(&self, bit_count: usize) -> u8 {
        let bit_count = bit_count.min(self.len);
        let full_bytes = bit_count / 8;
        let mut crc: u8 = 0;
        for byte_index in 0..full_bytes {
            let slot = self.storage.get(byte_index / 8).copied().unwrap_or(0);
            let byte = slot.to_be_bytes()[byte_index % 8];
            crc = CRC_TABLE[usize::from(crc ^ byte)];
        }
        for index in (full_bytes * 8)..bit_count {
            let top = crc >> 7;
            crc <<= 1;
            if top ^ u8::from(self.is_set(index)) == 1 {
                crc ^= CRC_POLYNOMIAL;
            }
        }
        crc
    }

    /// The bit at `index`, from 0; false past the bits kept.
    #[must_use]
    fn is_set(&self, index: usize) -> bool {
        index < self.len
            && self
                .storage
                .get(index / 64)
                .is_some_and(|slot| (slot >> (63 - index % 64)) & 1 == 1)
    }

    /// The 0-based word indices: each 12 bits, the last padded with zeros.
    fn word_indices(&self) -> impl Iterator<Item = u16> + '_ {
        (0..self.len)
            .step_by(WORD_BITS as usize)
            .filter_map(|start| u16::try_from(self.read_bits(start, WORD_BITS)).ok())
    }
}

/// A fingerprint as it is written: the 0-based index of each of its words in the word list,
/// taken once from its bits and kept on the stack. `Display` writes the words; a record that
/// is measured and then written, or a result written twice, writes the same words each time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FingerprintWords {
    word_indices: [u16; MAX_WORDS],
    len: usize,
}

impl FingerprintWords {
    /// Writes each word into `out`, looked up in the word list by its index, as `Display`
    /// writes them, without going through a formatter.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns, or `fmt::Error` for an index past the word list.
    pub fn write_into<W: fmt::Write + ?Sized>(&self, out: &mut W) -> fmt::Result {
        for &index in self.word_indices.get(..self.len).unwrap_or_default() {
            out.write_str(WORDS.get(usize::from(index)).ok_or(fmt::Error)?)?;
        }
        Ok(())
    }
}

impl From<&BitBuffer> for FingerprintWords {
    /// The 0-based word indices of `bits`: each 12 bits, the last padded with zeros; at most
    /// 24 of them (guaranteed by [`BitBuffer::CAPACITY_BITS`]).
    fn from(bits: &BitBuffer) -> Self {
        let mut word_indices = [0; MAX_WORDS];
        let mut len = 0;
        for (slot, index) in word_indices.iter_mut().zip(bits.word_indices()) {
            *slot = index;
            len += 1;
        }
        Self { word_indices, len }
    }
}

impl fmt::Display for FingerprintWords {
    /// Writes each word, looked up in the word list by its index.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_into(f)
    }
}

/// The fields of a fingerprint's bits, read from the start one after another.
#[derive(Debug)]
pub struct BitReader<'a> {
    bits: &'a BitBuffer,
    position: usize,
}

impl<'a> BitReader<'a> {
    /// The reader of `bits` from the first.
    #[must_use]
    pub fn new(bits: &'a BitBuffer) -> Self {
        Self { bits, position: 0 }
    }

    /// The next `width` bits, at most 64, as a number; bits past those kept are 0.
    pub fn read_bits(&mut self, width: u32) -> u64 {
        let value = self.bits.read_bits(self.position, width);
        self.position += width as usize;
        value
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BitBuffer, BitReader, FingerprintWords, WORD_BITS, WORDS, split_at_uppercase, word_index,
    };

    /// CRC-8 with the polynomial 0x07, byte by byte, as the standard table-free form.
    fn crc8_reference(bytes: &[u8]) -> u8 {
        let mut crc: u8 = 0;
        for &byte in bytes {
            crc ^= byte;
            for _ in 0..8 {
                crc = if crc & 0x80 == 0 {
                    crc << 1
                } else {
                    (crc << 1) ^ 0x07
                };
            }
        }
        crc
    }

    #[test]
    fn word_list_has_4096_sorted_capitalized_words() {
        assert_eq!(WORDS.len(), 1 << WORD_BITS);
        for (expected, &word) in WORDS.iter().enumerate() {
            assert_ne!(word, "");
            assert_eq!(split_at_uppercase(word).collect::<Vec<_>>(), [word]);
            assert_eq!(word_index(word), Some(u16::try_from(expected).unwrap()));
            if expected > 0 {
                let prev = WORDS[expected - 1];
                assert!(
                    (prev.len(), prev) < (word.len(), word),
                    "out of order at {expected}: {prev} vs {word}"
                );
            }
        }
    }

    #[test]
    fn check_is_crc_8_of_the_bits() {
        let mut bits = BitBuffer::new();
        for byte in b"123456789" {
            assert!(bits.push_bits(*byte, 8));
        }
        assert_eq!(bits.crc8(bits.bit_count()), 0xF4);
        assert_eq!(bits.crc8(bits.bit_count()), crc8_reference(b"123456789"));
        assert_eq!(bits.crc8(16), crc8_reference(b"12"));
    }

    #[test]
    fn fields_read_back_as_written() {
        let mut bits = BitBuffer::new();
        assert!(bits.push_bits(u64::MAX - 5, 64));
        assert!(bits.push_bits(0xABC_u16, 12));
        assert!(bits.push_bits(1_u8, 4));
        assert!(bits.push_bits(0x00FF_FFFF_u32, 24));
        assert_eq!(bits.bit_count(), 104);
        let mut bit_reader = BitReader::new(&bits);
        assert_eq!(bit_reader.read_bits(64), u64::MAX - 5);
        assert_eq!(bit_reader.read_bits(12), 0xABC);
        assert_eq!(bit_reader.read_bits(4), 1);
        assert_eq!(bit_reader.read_bits(24), 0x00FF_FFFF);
        assert_eq!(bit_reader.read_bits(8), 0);
    }

    #[test]
    fn words_are_twelve_bits_each_the_last_padded() {
        let mut bits = BitBuffer::new();
        assert!(bits.push_bits(5_u16, 12));
        assert!(bits.push_bits(1_u8, 1));
        let words = FingerprintWords::from(&bits);
        let expected = format!("{}{}", WORDS[5], WORDS[0x800]);
        assert_eq!(words.to_string(), expected);
    }

    #[test]
    fn bits_past_the_buffer_are_not_kept() {
        let mut bits = BitBuffer::new();
        assert!(!bits.push_bits(1_u8, 65));
        assert_eq!(bits.bit_count(), 0);
        for _ in 0..24 {
            assert!(bits.push_bits(0x5A5_u16, 12));
        }
        assert_eq!(bits.bit_count(), BitBuffer::CAPACITY_BITS);
        assert!(!bits.push_bits(1_u8, 1));
        assert_eq!(bits.bit_count(), BitBuffer::CAPACITY_BITS);
        assert_eq!(bits.read_bits(0, 12), 0x5A5);
    }
}
