// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The value of a run of lines: hashing a line, folding the hashes of a run, and joining the
//! values of two runs.

use crate::base::hash;
use crate::document::encoding::LineTerminator;

/// The prime every value is taken modulo: 2^61 − 1.
const PRIME: u64 = (1 << 61) - 1;

/// What the value of a run is multiplied by for each line that follows it.
const BASE: u64 = 0x1E37_79B9_7F4A_7C19;

/// The value of a run of lines, modulo the prime 2^61 − 1: the polynomial prefix sum of the
/// hashes of its lines, `S = (S × R + (h mod P)) mod P` from 0. The value of a run joined from
/// two, of the end of a run and of a window rolled by one line is worked out from the values of
/// the parts, not from the lines.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct RollingHash(u64);

impl RollingHash {
    /// The value of no lines.
    pub const EMPTY: Self = Self(0);

    /// The hash of one line, or of one term topic similarity compares: the XXH3-64 of `text`,
    /// read in place, so hashing allocates nothing and copies nothing. For a line, `text` is
    /// its bytes without its newline and without the carriage return of a CRLF.
    #[must_use]
    pub fn hash_bytes(bytes: &[u8]) -> u64 {
        hash::hash_64(bytes)
    }

    /// The value of one line, with or without its ending.
    #[must_use]
    pub fn hash_line(text: &str) -> Self {
        Self::EMPTY.fold_line(Self::hash_bytes(LineTerminator::strip(text).as_bytes()))
    }

    /// The value of the lines of `text`: a line ends after each `\n`, and its hash
    /// leaves out the `\n` and a `\r` before it. Empty text is the value of no lines.
    #[must_use]
    pub fn hash_lines(text: &str) -> Self {
        if !text.is_empty() && !text.as_bytes().contains(&b'\n') {
            return Self::hash_line(text);
        }
        text.split_inclusive('\n').fold(Self::EMPTY, |value, line| {
            value.fold_line(Self::hash_bytes(LineTerminator::strip(line).as_bytes()))
        })
    }

    /// The value as a number under 2^61 − 1.
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    /// The value of the run valued `self` with one more line hashed `hash`.
    #[must_use]
    pub fn fold_line(self, hash: u64) -> Self {
        Self(Self::add(Self::multiply(self.0, BASE), hash % PRIME))
    }

    /// The value of a run of lines that is the run valued `self` followed by the `count`
    /// lines valued `back`.
    #[must_use]
    pub fn concat(self, back: Self, count: u32) -> Self {
        Self(Self::add(
            Self::multiply(self.0, Self::base_pow(count)),
            back.0,
        ))
    }

    /// The value of the last `count` lines of the run valued `self`, given `front`, the value
    /// of the lines before them.
    #[must_use]
    pub fn without_prefix(self, front: Self, count: u32) -> Self {
        Self(Self::subtract(
            self.0,
            Self::multiply(front.0, Self::base_pow(count)),
        ))
    }

    /// `BASE` to the power `count`, modulo `PRIME`.
    #[must_use]
    fn base_pow(count: u32) -> u64 {
        match count {
            0 => return 1,
            1 => return BASE,
            _ => {}
        }
        let mut result = 1;
        let mut square = BASE;
        let mut exponent = count;
        while exponent > 0 {
            if exponent & 1 == 1 {
                result = Self::multiply(result, square);
            }
            square = Self::multiply(square, square);
            exponent >>= 1;
        }
        result
    }

    /// `a × b` modulo `PRIME`, for `a` and `b` under `PRIME`: 2^61 is 1 modulo `PRIME`, so the
    /// 122-bit product folds cleanly into two 61-bit halves.
    fn multiply(a: u64, b: u64) -> u64 {
        let product = u128::from(a) * u128::from(b);
        let high = u64::try_from(product >> 61).unwrap_or_default();
        let low = u64::try_from(product & u128::from(PRIME)).unwrap_or_default();
        Self::reduce(high + low)
    }

    /// `a + b` modulo `PRIME`, for `a` and `b` under `PRIME`.
    fn add(a: u64, b: u64) -> u64 {
        Self::reduce(a + b)
    }

    /// `a − b` modulo `PRIME`, for `a` and `b` under `PRIME`.
    fn subtract(a: u64, b: u64) -> u64 {
        Self::reduce(a + PRIME - b)
    }

    /// `value` modulo `PRIME`, for `value` under 2^63.
    fn reduce(value: u64) -> u64 {
        let folded = (value & PRIME) + (value >> 61);
        if folded >= PRIME {
            folded - PRIME
        } else {
            folded
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::base::hash;

    use super::RollingHash;

    #[test]
    fn line_hash_matches_hash_64() {
        let crlf = "end\r\n";
        let stripped = crlf.strip_suffix('\n').unwrap().strip_suffix('\r').unwrap();
        let lines = ["", "alpha", "café", stripped];
        for text in lines {
            assert_eq!(
                RollingHash::hash_bytes(text.as_bytes()),
                hash::hash_64(text.as_bytes()),
                "{text:?}"
            );
        }
    }

    #[test]
    fn append_and_base_pow_match_reference_modulo_on_prime_boundaries() {
        use super::{BASE, PRIME};
        let p = u128::from(PRIME);
        let b = u128::from(BASE);
        let edges = [
            0u64,
            1,
            PRIME - 1,
            PRIME,
            PRIME + 1,
            2 * PRIME - 1,
            2 * PRIME,
            2 * PRIME + 1,
            u64::MAX - 1,
            u64::MAX,
        ];
        for &state in &[0u64, 1, BASE, PRIME / 2, PRIME - 1] {
            for &hash in &edges {
                let expected =
                    u64::try_from((u128::from(state) * b + u128::from(hash)) % p).unwrap();
                assert_eq!(
                    RollingHash(state).fold_line(hash).as_u64(),
                    expected,
                    "state={state} hash={hash}"
                );
            }
        }
        let mut x = 0x1234_5678_9abc_def0u64;
        let mut cur = RollingHash::EMPTY;
        let mut ref_cur = 0u128;
        for _ in 0..10_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            cur = cur.fold_line(x);
            ref_cur = (ref_cur * b + u128::from(x)) % p;
            assert_eq!(cur.as_u64(), u64::try_from(ref_cur).unwrap());
        }
    }
}
