// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Fingerprints: a section of a document kept in 12 words, or 24 for a section of 4096 bytes
//! or more, which a caller hands back to find the section again and learn whether it moved or
//! changed. A fingerprint keeps the digest of the section's lines, of its heading line and of
//! its parent's heading line, where it started and how many lines it had, a version, and for a
//! large section the digests of the six segments its body is cut into at blocks chosen by their
//! content; a check over all of it comes last. It is taken from the section's lines, their
//! kinds and the heading table, written once as words of the word list and read back from
//! them, and checked against the headings and line values of the file as it is now: where it
//! was, then under a heading line like its own below a heading line like its parent's, of
//! which there must be only one. The segments tell which paragraphs and list items of a section
//! that changed are new, and which lines next to them did not change.

mod segment;
mod words;

pub use segment::ChangedRange;
pub use words::FingerprintWords;

use std::fmt;
use std::str::FromStr;

use crate::base::byte::ByteRange;
use crate::base::hash;
use crate::document::layout::{
    Heading, Layout, LineHashes, LineNumber, LineRange, MAX_LINE_COUNT, ScanPlan, Section,
    WholeFile,
};

use segment::{SEGMENT_BITS, SEGMENT_COUNT, Segments};
use words::{BitBuffer, BitReader, WORD_BITS};

pub use crate::error::FingerprintError;

/// The digest of a run of lines: the top bits of XXH3-64 of the value of the run and its
/// number of lines, each written as 8 little-endian bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Digest(u64);

impl Digest {
    /// The top `width` bits, 1 through 64, of XXH3-64 of `value` and `line_count`; yields 0
    /// when `width` is outside `1..=64`.
    #[must_use]
    pub fn hash(value: u64, line_count: u32, width: u32) -> Self {
        let Some(shift) = u64::BITS.checked_sub(width) else {
            return Self(0);
        };
        let digest_bytes = ((u128::from(line_count) << 64) | u128::from(value)).to_le_bytes();
        Self(
            hash::hash_64(&digest_bytes)
                .checked_shr(shift)
                .unwrap_or_default(),
        )
    }

    /// The digest of `lines` in a file with the line values `hashes`, `width` bits wide.
    #[must_use]
    pub fn from_lines(hashes: LineHashes<'_>, lines: LineRange, width: u32) -> Self {
        Self::hash(hashes.range_hash(lines), lines.line_count(), width)
    }

    /// A digest read back from a fingerprint: its bits as they are.
    #[must_use]
    pub const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    /// The bits of the digest.
    #[must_use]
    pub fn as_u64(self) -> u64 {
        self.0
    }
}

/// A section's fingerprint, decoded: where the section started and how many lines it had,
/// the digests of its lines, of its heading line and of its parent's heading line, and for a
/// section of 4096 bytes or more the digests of the segments of its body.
///
/// It is taken by [`Fingerprint::from_section`], written as words once by
/// [`Fingerprint::to_words`], which `Display` writes too, read back from them by `FromStr`, and
/// checked by [`Fingerprint::verify`], which reads only what [`Fingerprint::SCAN_PLAN`] builds;
/// [`Fingerprint::locate_changes`] and [`Fingerprint::now_and_locate_changes`] tell how
/// precisely a change can be located.
///
/// The bits, most significant first: the digest of the section's lines, 64 bits; of its
/// heading line, 12; of its parent's heading line, 8, or 0 for a section without one; the
/// version, 4 bits, and the first line and the number of lines, 24 bits each, these 52 bits
/// combined by exclusive or with a mask taken from the digest of the lines, so that they do
/// not spell the same words in every fingerprint of a short file; for a large section, the
/// six digests of its segments, 24 bits each; and the CRC-8 of all the bits before it. That is
/// 144 bits, 12 words, or 288, 24 words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    /// The lines of the section, its heading line included (always 1 or more lines).
    lines: LineRange,
    /// The digest of the section's lines, its heading line included.
    content_digest: Digest,
    /// The digest of its heading line.
    heading_digest: Digest,
    /// The digest of the heading line of the section it is in; 0 when none is.
    parent_heading_digest: Digest,
    /// The digests of the segments of its body; `None` for a section under 4096 bytes.
    segments: Option<Segments>,
}

const _: () = {
    assert!(MAX_LINE_COUNT == (1 << Fingerprint::LINE_BITS) - 1);
    let short_bits = (Fingerprint::CONTENT_BITS
        + Fingerprint::HEADING_BITS
        + Fingerprint::PARENT_BITS
        + Fingerprint::VERSIONED_RANGE_BITS
        + Fingerprint::CRC_BITS) as usize;
    assert!(short_bits == Fingerprint::SHORT_WORDS * WORD_BITS as usize);
    let long_bits = short_bits + SEGMENT_COUNT * SEGMENT_BITS as usize;
    assert!(long_bits == Fingerprint::LONG_WORDS * WORD_BITS as usize);
    assert!(long_bits == BitBuffer::CAPACITY_BITS);
};

impl Fingerprint {
    /// What checking a fingerprint reads of the layout: the headings and the value column.
    pub const SCAN_PLAN: ScanPlan = ScanPlan::HEADINGS.union(ScanPlan::PREFIX_HASHES);

    /// The version the fingerprint's bits are written in.
    const VERSION: u64 = 1;

    /// The bits of the version.
    const VERSION_BITS: u32 = 4;

    /// The bits of the first line and of the number of lines, bound to
    /// [`MAX_LINE_COUNT`].
    const LINE_BITS: u32 = MAX_LINE_COUNT.trailing_ones();

    /// Bitmask for a 24-bit line number or line count.
    const LINE_MASK: u64 = MAX_LINE_COUNT as u64;

    /// The bits of the version, the first line and the number of lines, masked together.
    const VERSIONED_RANGE_BITS: u32 = Self::VERSION_BITS + 2 * Self::LINE_BITS;

    /// The bits of the digest of the section's lines.
    const CONTENT_BITS: u32 = 64;

    /// The bits of the digest of the heading line.
    const HEADING_BITS: u32 = 12;

    /// The bits of the digest of the parent's heading line.
    const PARENT_BITS: u32 = 8;

    /// The bits of the check.
    const CRC_BITS: u32 = 8;

    /// The smallest section, in file bytes, whose fingerprint keeps segments.
    const MIN_SECTION_FILE_BYTES_FOR_SEGMENTS: u64 = 4096;

    /// The words of a fingerprint without segments.
    const SHORT_WORDS: usize = 12;

    /// The words of a fingerprint with segments.
    const LONG_WORDS: usize = 24;

    /// Whether `text` has the shape of a fingerprint as defined by the specification: no
    /// whitespace, and at least [`Self::SHORT_WORDS`] (12) parts when split at uppercase
    /// letters.
    #[must_use]
    pub fn has_fingerprint_shape(text: &str) -> bool {
        !text.contains(char::is_whitespace)
            && words::split_at_uppercase(text)
                .nth(Self::SHORT_WORDS - 1)
                .is_some()
    }

    /// The fingerprint of `section`, a section under a heading: its lines, its heading line,
    /// the heading line of the smallest section around it, and from 4096 bytes in the file the
    /// segments of its body. Returns `None` when `section` has no heading, has no lines,
    /// exceeds the 24-bit line limit, its layout lacks [`Self::SCAN_PLAN`], a line the
    /// fingerprint needs is not indexed, or a parent heading line is not indexed.
    #[must_use]
    pub fn from_section(section: &Section<'_>) -> Option<Self> {
        Self::from_section_with_parent_hash(section, None)
    }

    /// [`Self::from_section`], using `parent_hash` for the parent heading line when that line
    /// is not indexed.
    #[must_use]
    pub fn from_section_with_parent_hash(
        section: &Section<'_>,
        parent_hash: Option<u64>,
    ) -> Option<Self> {
        let (hashes, heading, lines) = Self::validated_section(section)?;
        if heading.parent_index().is_some()
            && heading
                .parent_index()
                .and_then(|index| section.layout().headings().get(index))
                .is_some_and(|parent| {
                    section
                        .layout()
                        .line_index()
                        .line_offset(parent.line_number())
                        .is_none()
                })
            && parent_hash.is_none()
        {
            return None;
        }
        let segments = Self::keeps_segments(section).then(|| Segments::new(section));
        let mut fingerprint = Self::build(section.layout(), hashes, heading, lines, segments);
        if parent_hash.is_some() {
            fingerprint.parent_heading_digest =
                Self::parent_digest_on(section.layout(), hashes, heading, parent_hash);
        }
        Some(fingerprint)
    }

    /// Computes the current fingerprint of a changed `section` and locates the changes against
    /// `self` while cutting the body at most once. Returns `None` under the same conditions as
    /// [`Self::from_section`].
    #[must_use]
    pub fn now_and_locate_changes(&self, section: &Section<'_>) -> Option<(Self, ChangeScope)> {
        let (hashes, heading, lines) = Self::validated_section(section)?;
        let (segments, scope) = if Self::keeps_segments(section) {
            let (current, ranges) =
                Segments::of_section_and_partial_changes(self.segments.as_ref(), section);
            (
                Some(current),
                ranges.map_or(ChangeScope::WholeSection, ChangeScope::BodyRanges),
            )
        } else {
            (None, self.locate_changes(section))
        };
        Some((
            Self::build(section.layout(), hashes, heading, lines, segments),
            scope,
        ))
    }

    /// The lines of the section when the fingerprint was taken.
    #[must_use]
    pub fn line_range(&self) -> LineRange {
        self.lines
    }

    /// The fingerprint written as words, worked out once: its fields in order, then the check
    /// over them, each 12 bits as the index of a word in the word list. A result keeps these
    /// words, so measuring its record and writing it do not write the bits again.
    #[must_use]
    pub fn to_words(&self) -> FingerprintWords {
        let mut bits = BitBuffer::new();
        let _ = bits.push_bits(self.content_digest.as_u64(), Self::CONTENT_BITS);
        let _ = bits.push_bits(self.heading_digest.as_u64(), Self::HEADING_BITS);
        let _ = bits.push_bits(self.parent_heading_digest.as_u64(), Self::PARENT_BITS);
        let start = u64::from(self.lines.start().as_u32()) & Self::LINE_MASK;
        let line_count = u64::from(self.lines.line_count()) & Self::LINE_MASK;
        let versioned_range =
            (Self::VERSION << (2 * Self::LINE_BITS)) | (start << Self::LINE_BITS) | line_count;
        let _ = bits.push_bits(
            versioned_range ^ Self::versioned_range_mask(self.content_digest),
            Self::VERSIONED_RANGE_BITS,
        );
        if let Some(segments) = &self.segments {
            for digest in segments.digests() {
                let _ = bits.push_bits(digest.as_u64(), SEGMENT_BITS);
            }
        }
        let check = bits.crc8(bits.bit_count());
        let _ = bits.push_bits(check, Self::CRC_BITS);
        FingerprintWords::from(&bits)
    }

    /// Checks the fingerprint against `layout`, the file as it is now, by its headings and
    /// line values. Where the section was, with the same lines, it is the same, whatever the
    /// heading line above it is now, and whether that line still has the digest of its
    /// parent's is told. Otherwise its candidates are the heading lines whose digest is its
    /// heading's and whose parent's heading line has the digest kept: one is its section,
    /// moved when that has the same lines and changed when not; several are not unique, and
    /// none of them is taken, by where it is or by its lines; none is not found.
    #[must_use]
    pub fn verify<'a>(&self, layout: &'a Layout) -> FingerprintMatch<'a> {
        if !layout.has_plan(Self::SCAN_PLAN) {
            return FingerprintMatch::NotFound;
        }
        let Some(file) = layout.whole_file() else {
            return FingerprintMatch::NotFound;
        };
        if let Some(section) = layout.section_starting_at(self.lines.start())
            && section.line_range() == Some(self.lines)
            && Self::content_digest_at(file, self.lines) == self.content_digest
            && let Some(heading) = section.heading()
        {
            let parent_digest = Self::parent_heading_digest_of(file, heading);
            return FingerprintMatch::Found(FingerprintSection::same(
                section,
                parent_digest != self.parent_heading_digest,
            ));
        }

        let hashes = file.hashes();
        let headings = layout.headings();
        let mut ancestors = AncestorCache::new();
        let mut candidates = Candidates::None;
        for (index, section) in layout.heading_sections().enumerate() {
            let Some(heading) = section.heading() else {
                continue;
            };
            let parent_index = heading.parent_index();
            ancestors.rewind_to(parent_index);
            if Digest::from_lines(
                hashes,
                LineRange::from(heading.line_number()),
                Self::HEADING_BITS,
            ) == self.heading_digest
            {
                let parent_digest = ancestors.parent_digest(parent_index, headings, hashes);
                if parent_digest == self.parent_heading_digest {
                    candidates.push(section);
                }
            }
            // Only headings that enclose at least one inner heading can be a parent of later
            // headings; leaf headings never need to be pushed onto the ancestor cache.
            if heading.section_heading_end() > index + 1 {
                ancestors.push(index, heading.line_number());
            }
        }

        let section = match candidates {
            Candidates::None => return FingerprintMatch::NotFound,
            Candidates::One(section) => section,
            Candidates::Many(sections) => return FingerprintMatch::NotUnique(sections),
        };
        let is_same_content = section.line_range().is_some_and(|lines| {
            lines.line_count() == self.lines.line_count()
                && Self::content_digest_at(file, lines) == self.content_digest
        });
        let found = if is_same_content {
            FingerprintSection::moved(section)
        } else {
            FingerprintSection::changed(section)
        };
        FingerprintMatch::Found(found)
    }

    /// Locates changes within a changed section only when some, but not all, of the
    /// nonempty segments have new digests, each with the lines next to it that did not
    /// change. Otherwise the change covers the whole section.
    #[must_use]
    pub fn locate_changes(&self, section: &Section<'_>) -> ChangeScope {
        self.segments
            .as_ref()
            .and_then(|segments| segments.partial_change_ranges(section))
            .map_or(ChangeScope::WholeSection, ChangeScope::BodyRanges)
    }

    /// Validates that `section` is a heading section whose layout has [`Self::SCAN_PLAN`],
    /// whose start and length fit in 24 bits, and whose lines and parent heading line are
    /// indexed with prefix hashes.
    fn validated_section<'a>(
        section: &Section<'a>,
    ) -> Option<(LineHashes<'a>, &'a Heading, LineRange)> {
        let heading = section.heading()?;
        let lines = section.line_range()?;
        if lines.start().as_u32() > MAX_LINE_COUNT || lines.line_count() > MAX_LINE_COUNT {
            return None;
        }
        let layout = section.layout();
        if !layout.has_plan(Self::SCAN_PLAN) {
            return None;
        }
        let hashes = layout.line_hashes()?;
        layout.line_index().line_offset(lines.start())?;
        layout.line_index().line_offset(lines.end())?;
        Some((hashes, heading, lines))
    }

    /// Whether `section` meets the file-byte threshold for keeping body segments.
    fn keeps_segments(section: &Section<'_>) -> bool {
        let size = section.byte_size().or_else(|| {
            section.line_range().and_then(|range| {
                section
                    .layout()
                    .line_index()
                    .byte_range(range)
                    .map(ByteRange::len)
            })
        });
        size.is_some_and(|size| size >= Self::MIN_SECTION_FILE_BYTES_FOR_SEGMENTS)
    }

    /// Assembles a fingerprint from already-validated section metadata and optional segments.
    fn build(
        layout: &Layout,
        hashes: LineHashes<'_>,
        heading: &Heading,
        lines: LineRange,
        segments: Option<Segments>,
    ) -> Self {
        Self {
            lines,
            content_digest: Digest::from_lines(hashes, lines, Self::CONTENT_BITS),
            heading_digest: Digest::from_lines(
                hashes,
                LineRange::from(lines.start()),
                Self::HEADING_BITS,
            ),
            parent_heading_digest: Self::parent_digest_on(layout, hashes, heading, None),
            segments,
        }
    }

    /// The digest of `heading`'s parent heading line. `parent_hash` is used when the parent
    /// line is not indexed.
    fn parent_digest_on(
        layout: &Layout,
        hashes: LineHashes<'_>,
        heading: &Heading,
        parent_hash: Option<u64>,
    ) -> Digest {
        let Some(parent) = heading
            .parent_index()
            .and_then(|parent_index| layout.headings().get(parent_index))
        else {
            return Digest::from_bits(0);
        };
        if layout
            .line_index()
            .line_offset(parent.line_number())
            .is_some()
        {
            Digest::from_lines(
                hashes,
                LineRange::from(parent.line_number()),
                Self::PARENT_BITS,
            )
        } else if let Some(parent_hash) = parent_hash {
            Digest::hash(parent_hash, 1, Self::PARENT_BITS)
        } else {
            Digest::from_bits(0)
        }
    }

    /// The mask of the version, the first line and the number of lines: the digest, 52 bits
    /// wide, of `content_digest`, the digest of the section's lines, taken as a run of no lines.
    fn versioned_range_mask(content_digest: Digest) -> u64 {
        Digest::hash(content_digest.as_u64(), 0, Self::VERSIONED_RANGE_BITS).as_u64()
    }

    /// The digest of `lines` in `file`.
    fn content_digest_at(file: WholeFile<'_>, lines: LineRange) -> Digest {
        Digest::from_lines(file.hashes(), lines, Self::CONTENT_BITS)
    }

    /// The digest of the parent heading line of `heading` in `file`; 0 when `heading` is top
    /// level. Uses the precomputed O(1) parent link on [`Heading`].
    fn parent_heading_digest_of(file: WholeFile<'_>, heading: &Heading) -> Digest {
        heading
            .parent_index()
            .and_then(|parent_index| file.layout().headings().get(parent_index))
            .map_or(Digest::from_bits(0), |parent| {
                Digest::from_lines(
                    file.hashes(),
                    LineRange::from(parent.line_number()),
                    Self::PARENT_BITS,
                )
            })
    }
}

impl fmt::Display for Fingerprint {
    /// Writes the fingerprint as the words [`Fingerprint::to_words`] gives.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.to_words().fmt(f)
    }
}

impl FromStr for Fingerprint {
    type Err = FingerprintError;

    /// Reads the words without copying the input, even when it turns out to be a heading.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut bits = BitBuffer::new();
        let mut count = 0;
        for word in words::split_at_uppercase(text) {
            let Some(index) = words::word_index(word) else {
                return Err(FingerprintError::UnknownWord);
            };
            if count < Self::LONG_WORDS && !bits.push_bits(index, WORD_BITS) {
                return Err(FingerprintError::InvalidWordCount);
            }
            count += 1;
        }
        if count != Self::SHORT_WORDS && count != Self::LONG_WORDS {
            return Err(FingerprintError::InvalidWordCount);
        }
        let check_at = bits.bit_count() - Self::CRC_BITS as usize;
        if u64::from(bits.crc8(check_at)) != bits.read_bits(check_at, Self::CRC_BITS) {
            return Err(FingerprintError::ChecksumMismatch);
        }
        let mut bit_reader = BitReader::new(&bits);
        let content_digest = Digest::from_bits(bit_reader.read_bits(Self::CONTENT_BITS));
        let heading_digest = Digest::from_bits(bit_reader.read_bits(Self::HEADING_BITS));
        let parent_heading_digest = Digest::from_bits(bit_reader.read_bits(Self::PARENT_BITS));
        let versioned_range = bit_reader.read_bits(Self::VERSIONED_RANGE_BITS)
            ^ Self::versioned_range_mask(content_digest);
        if versioned_range >> (2 * Self::LINE_BITS) != Self::VERSION {
            return Err(FingerprintError::UnsupportedVersion);
        }
        let start = u32::try_from((versioned_range >> Self::LINE_BITS) & Self::LINE_MASK)
            .ok()
            .and_then(LineNumber::new);
        let line_count = u32::try_from(versioned_range & Self::LINE_MASK)
            .ok()
            .filter(|&count| count > 0);
        let lines = start.zip(line_count).and_then(|(start, count)| {
            start
                .as_u32()
                .checked_add(count - 1)
                .and_then(LineNumber::new)
                .and_then(|end| LineRange::new(start, end))
        });
        let Some(lines) = lines else {
            return Err(FingerprintError::InvalidLineRange);
        };
        let segments = (count == Self::LONG_WORDS).then(|| {
            Segments::from(std::array::from_fn::<_, SEGMENT_COUNT, _>(|_| {
                Digest::from_bits(bit_reader.read_bits(SEGMENT_BITS))
            }))
        });
        Ok(Self {
            lines,
            content_digest,
            heading_digest,
            parent_heading_digest,
            segments,
        })
    }
}

/// Inline-first stack of enclosing ancestor headings during [`Fingerprint::verify`], caching
/// each ancestor's 8-bit parent digest on first demand so repeated sibling headings under the
/// same parent never recompute it or walk back up the heading table.
struct AncestorCache {
    inline: [CachedAncestor; Self::INLINE_DEPTH],
    inline_len: usize,
    overflow: Vec<CachedAncestor>,
}

impl AncestorCache {
    const INLINE_DEPTH: usize = 8;

    fn new() -> Self {
        Self {
            inline: [CachedAncestor {
                heading_index: 0,
                line: LineNumber::FIRST,
                digest: None,
            }; Self::INLINE_DEPTH],
            inline_len: 0,
            overflow: Vec::new(),
        }
    }

    /// Rewinds the stack so its top matches `parent_index` (or empties it when `None`).
    fn rewind_to(&mut self, parent_index: Option<usize>) {
        let Some(target) = parent_index else {
            self.inline_len = 0;
            self.overflow.clear();
            return;
        };
        while let Some(top) = self.top() {
            if top.heading_index == target {
                break;
            }
            self.pop();
        }
    }

    /// Returns the cached 8-bit parent digest for `parent_index`, computing and caching it
    /// once on demand.
    fn parent_digest(
        &mut self,
        parent_index: Option<usize>,
        headings: &[Heading],
        hashes: LineHashes<'_>,
    ) -> Digest {
        let Some(parent_index) = parent_index else {
            return Digest::from_bits(0);
        };
        if let Some(top) = self.top_mut()
            && top.heading_index == parent_index
        {
            return *top.digest.get_or_insert_with(|| {
                Digest::from_lines(hashes, LineRange::from(top.line), Fingerprint::PARENT_BITS)
            });
        }
        headings
            .get(parent_index)
            .map_or(Digest::from_bits(0), |parent| {
                Digest::from_lines(
                    hashes,
                    LineRange::from(parent.line_number()),
                    Fingerprint::PARENT_BITS,
                )
            })
    }

    fn top(&self) -> Option<CachedAncestor> {
        if let Some(&last) = self.overflow.last() {
            Some(last)
        } else {
            self.inline_len
                .checked_sub(1)
                .map(|index| self.inline[index])
        }
    }

    fn top_mut(&mut self) -> Option<&mut CachedAncestor> {
        if let Some(last) = self.overflow.last_mut() {
            Some(last)
        } else {
            self.inline_len
                .checked_sub(1)
                .map(|index| &mut self.inline[index])
        }
    }

    fn push(&mut self, heading_index: usize, line: LineNumber) {
        let entry = CachedAncestor {
            heading_index,
            line,
            digest: None,
        };
        if self.inline_len < Self::INLINE_DEPTH {
            self.inline[self.inline_len] = entry;
            self.inline_len += 1;
        } else {
            self.overflow.push(entry);
        }
    }

    fn pop(&mut self) {
        if self.overflow.pop().is_none() && self.inline_len > 0 {
            self.inline_len -= 1;
        }
    }
}

/// One active enclosing heading on [`AncestorCache`].
#[derive(Clone, Copy)]
struct CachedAncestor {
    heading_index: usize,
    line: LineNumber,
    digest: Option<Digest>,
}

/// Zero-allocation accumulator for 0 or 1 matching candidates; allocates a `Vec` only on
/// `NotUnique` (>= 2 candidates) while preserving all candidates in line order.
enum Candidates<'a> {
    None,
    One(Section<'a>),
    Many(Vec<Section<'a>>),
}

impl<'a> Candidates<'a> {
    fn push(&mut self, section: Section<'a>) {
        *self = match std::mem::replace(self, Self::None) {
            Self::None => Self::One(section),
            Self::One(first) => Self::Many(vec![first, section]),
            Self::Many(mut sections) => {
                sections.push(section);
                Self::Many(sections)
            }
        };
    }
}

/// How precisely a fingerprint locates a change in the current section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeScope {
    /// The segments cannot isolate the change.
    WholeSection,
    /// Changed body segments, in line order, each from its first unit through its last, with
    /// the nearest line with text on either side that did not change.
    BodyRanges(Vec<ChangedRange>),
}

/// What checking a fingerprint found: its one section, or no one section, because several
/// could be it or none is.
#[derive(Debug, Clone)]
pub enum FingerprintMatch<'a> {
    /// One section is it.
    Found(FingerprintSection<'a>),
    /// It is not where it was, and more than one section could be it, in line order.
    NotUnique(Vec<Section<'a>>),
    /// No section is it.
    NotFound,
}

/// Internal state of a verified section: only `Same` may carry `is_parent_different = true`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VerifiedOutcome {
    Same { is_parent_different: bool },
    Moved,
    Changed,
}

/// The one section checking a fingerprint found: the section view itself, its state, and, for
/// a section that is the same, whether the heading line of the section it is in no longer has
/// the digest kept. Only a section where it was can be under another parent: elsewhere, a
/// heading line is one of its candidates only under a parent with the digest kept.
#[derive(Debug, Clone, Copy)]
pub struct FingerprintSection<'a> {
    section: Section<'a>,
    outcome: VerifiedOutcome,
}

impl<'a> FingerprintSection<'a> {
    fn same(section: Section<'a>, is_parent_different: bool) -> Self {
        Self {
            section,
            outcome: VerifiedOutcome::Same {
                is_parent_different,
            },
        }
    }

    fn moved(section: Section<'a>) -> Self {
        Self {
            section,
            outcome: VerifiedOutcome::Moved,
        }
    }

    fn changed(section: Section<'a>) -> Self {
        Self {
            section,
            outcome: VerifiedOutcome::Changed,
        }
    }

    /// The state of the section.
    #[must_use]
    pub fn state(&self) -> FingerprintState {
        match self.outcome {
            VerifiedOutcome::Same { .. } => FingerprintState::Same,
            VerifiedOutcome::Moved => FingerprintState::Moved,
            VerifiedOutcome::Changed => FingerprintState::Changed,
        }
    }

    /// Whether the section is the same but the heading line of the section it is in no
    /// longer has the digest the fingerprint kept, written as `parent=different`.
    #[must_use]
    pub fn is_parent_different(&self) -> bool {
        matches!(
            self.outcome,
            VerifiedOutcome::Same {
                is_parent_different: true
            }
        )
    }

    /// The section now, borrowing the layout it was verified against.
    #[must_use]
    pub fn section(&self) -> Section<'a> {
        self.section
    }
}

/// The state of a fingerprint's section as checking found it, written as `state=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FingerprintState {
    /// Where it was, as it was.
    Same,
    /// As it was, somewhere else.
    Moved,
    /// Found, but not as it was.
    Changed,
}

impl FingerprintState {
    /// The word `state=` writes: `same`, `moved` or `changed`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Same => "same",
            Self::Moved => "moved",
            Self::Changed => "changed",
        }
    }
}

impl fmt::Display for FingerprintState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::num::NonZeroUsize;
    use std::str::FromStr;

    use crate::base::worker::WorkerPool;
    use crate::document::chunk::ChunkPool;
    use crate::document::fixture::{ChunkFile, encode_bytes, utf8};
    use crate::document::format::FileFormat;
    use crate::document::layout::{
        Layout, LayoutOptions, LayoutScanner, LineNumber, LineRange, ScanPlan, ScanScratchPool,
        Section,
    };

    use super::Digest;

    fn assert_send_sync_static<T: Send + Sync + 'static>() {}

    const _: fn() = || {
        assert_send_sync_static::<FingerprintError>();
    };

    #[test]
    fn digest_keeps_the_top_bits_and_rejects_out_of_range_widths() {
        let full = Digest::hash(7, 3, 64).as_u64();
        assert_eq!(Digest::hash(7, 3, 24).as_u64(), full >> 40);
        assert_eq!(Digest::hash(7, 3, 12).as_u64(), full >> 52);
        assert_ne!(Digest::hash(7, 4, 64), Digest::hash(7, 3, 64));
        assert_eq!(Digest::hash(7, 3, 0).as_u64(), 0);
        assert_eq!(Digest::hash(7, 3, 65).as_u64(), 0);
        assert_eq!(Digest::hash(7, 3, u32::MAX).as_u64(), 0);
    }
    use super::words::{self, BitBuffer};
    use super::{
        ChangeScope, Fingerprint, FingerprintError, FingerprintMatch, FingerprintSection,
        FingerprintState,
    };

    fn line_no(number: u32) -> LineNumber {
        LineNumber::new(number).unwrap()
    }

    fn line_range(first: u32, last: u32) -> LineRange {
        LineRange::new(line_no(first), line_no(last)).unwrap()
    }

    #[track_caller]
    fn scan(text: &str) -> Layout {
        scan_file(&ChunkFile::write(text.as_bytes(), utf8()))
    }

    #[track_caller]
    fn scan_file(file: &ChunkFile) -> Layout {
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = LayoutOptions {
            format: FileFormat::Markdown,
            plan: ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES,
        };
        LayoutScanner::new(file.reader(), &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap()
    }

    /// The section of `layout` under the heading on line `line`.
    #[track_caller]
    fn section_at(layout: &Layout, line: u32) -> Section<'_> {
        layout.section_starting_at(line_no(line)).unwrap()
    }

    /// The one section checking found, as `found` holds it.
    #[track_caller]
    fn found_section<'a>(found: &FingerprintMatch<'a>) -> FingerprintSection<'a> {
        let FingerprintMatch::Found(section) = found else {
            panic!("expected one section, got {found:?}");
        };
        *section
    }

    /// Heading line numbers of a `NotUnique` match.
    #[track_caller]
    fn not_unique_lines(found: FingerprintMatch<'_>) -> Vec<LineNumber> {
        let FingerprintMatch::NotUnique(sections) = found else {
            panic!("expected NotUnique, got {found:?}");
        };
        sections
            .into_iter()
            .map(|section| section.line_range_or_first().start())
            .collect()
    }

    /// The fingerprint of the section under the heading on line `line` of `text`.
    #[track_caller]
    fn fingerprint_of(text: &str, line: u32) -> Fingerprint {
        let layout = scan(text);
        Fingerprint::from_section(&section_at(&layout, line)).unwrap()
    }

    fn render<S: AsRef<str>>(lines: &[S]) -> String {
        let mut text = String::new();
        for line in lines {
            text.push_str(line.as_ref());
            text.push('\n');
        }
        text
    }

    /// A list item of about 150 bytes with `label` in it.
    fn item(label: &str) -> String {
        let mut line = format!("- item {label} ");
        while line.len() < 150 {
            line.push('x');
        }
        line
    }

    /// A Markdown document: a title, then `## Large` with 40 list items a blank line apart,
    /// over 4096 bytes, then `## After`.
    fn large_lines() -> Vec<String> {
        let mut lines = vec!["# Title".to_owned(), String::new(), "## Large".to_owned()];
        for index in 0..40 {
            lines.push(String::new());
            lines.push(item(&format!("{index:02}")));
        }
        lines.push(String::new());
        lines.push("## After".to_owned());
        lines.push("after body".to_owned());
        lines
    }

    fn small_text() -> String {
        render(&[
            "# Title",
            "intro",
            "## Small",
            "small body one",
            "small body two",
            "## Other",
            "other body",
        ])
    }

    fn word_count(fingerprint: &Fingerprint) -> usize {
        words::split_at_uppercase(&fingerprint.to_string()).count()
    }

    /// The words of `bits` with their check appended.
    fn checked_words(mut bits: BitBuffer) -> String {
        let check = bits.crc8(bits.bit_count());
        assert!(bits.push_bits(check, 8));
        super::FingerprintWords::from(&bits).to_string()
    }

    #[test]
    fn small_section_is_twelve_words_and_reads_back() {
        let text = small_text();
        let fingerprint = fingerprint_of(&text, 3);
        assert_eq!(word_count(&fingerprint), 12);
        assert_eq!(fingerprint.line_range(), line_range(3, 5));
        let written = fingerprint.to_string();
        assert_eq!(
            words::split_at_uppercase(&written).collect::<Vec<_>>(),
            [
                "Mars", "Dec", "Anything", "Grade", "Sol", "Clients", "Part", "Proxy", "Scores",
                "Jane", "Every", "Gps"
            ]
        );
        let parsed = Fingerprint::from_str(&written).unwrap();
        assert_eq!(parsed, fingerprint);
        assert_eq!(parsed.to_string(), written);
        let layout = scan(&text);
        let found = found_section(&parsed.verify(&layout));
        assert_eq!(found.state(), FingerprintState::Same);
        assert_eq!(found.section().line_range_or_first(), line_range(3, 5));
    }

    #[test]
    fn large_section_is_twenty_four_words_and_reads_back() {
        let text = render(&large_lines());
        let fingerprint = fingerprint_of(&text, 3);
        assert_eq!(word_count(&fingerprint), 24);
        assert_eq!(
            words::split_at_uppercase(&fingerprint.to_string()).collect::<Vec<_>>(),
            [
                "Carlos", "Plat", "Reality", "Dex", "Printed", "Avatar", "Halo", "Amp", "Inn",
                "Signal", "Combo", "Month", "Leia", "Carl", "Palm", "Wilson", "Station",
                "Creators", "Inner", "Dir", "Spend", "Young", "Schedule", "Seats"
            ]
        );
        let parsed = Fingerprint::from_str(&fingerprint.to_string()).unwrap();
        assert_eq!(parsed, fingerprint);
        let layout = scan(&text);
        assert_eq!(
            found_section(&parsed.verify(&layout)).state(),
            FingerprintState::Same
        );
    }

    #[test]
    fn concatenated_words_have_fingerprint_shape_and_short_headings_do_not() {
        let written = fingerprint_of(&small_text(), 3).to_string();
        assert!(Fingerprint::has_fingerprint_shape(&written));
        assert!(Fingerprint::has_fingerprint_shape(&format!(
            "Zzzzq{written}"
        )));
        assert!(!Fingerprint::has_fingerprint_shape("Fixed"));
        assert!(!Fingerprint::has_fingerprint_shape("CamelCaseIdentifier"));
        assert!(!Fingerprint::has_fingerprint_shape(&format!(
            "{written} extra"
        )));
    }

    #[test]
    fn root_section_and_a_layout_without_the_scan_plan_give_no_fingerprint() {
        let empty = scan("");
        assert_eq!(Fingerprint::from_section(&empty.root()), None);
        let non_empty = scan(&small_text());
        assert_eq!(Fingerprint::from_section(&non_empty.root()), None);

        let file = ChunkFile::write(b"# Title\nbody\n", utf8());
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let headings_only =
            LayoutScanner::new(file.reader(), &pool, &worker_pool, &ScanScratchPool::new())
                .scan(LayoutOptions {
                    format: FileFormat::Markdown,
                    plan: ScanPlan::HEADINGS,
                })
                .unwrap();
        assert_eq!(
            Fingerprint::from_section(&section_at(&headings_only, 1)),
            None
        );
        let valid = fingerprint_of("# Title\nbody\n", 1);
        assert!(matches!(
            valid.verify(&headings_only),
            FingerprintMatch::NotFound
        ));
    }

    #[test]
    fn segment_threshold_counts_utf16_file_bytes_not_rendered_bytes() {
        let encoding = "utf-16le".parse().unwrap();
        for (bytes, words) in [(4094, 12), (4096, 24)] {
            let text = format!("# A\n{}\n", "x".repeat(bytes / 2 - 5));
            let encoded = encode_bytes(encoding, &text);
            assert_eq!(encoded.len(), bytes);
            let layout = scan_file(&ChunkFile::write(&encoded, encoding));
            let section = section_at(&layout, 1);
            assert_eq!(section.byte_size(), Some(u64::try_from(bytes).unwrap()));
            assert_eq!(
                word_count(&Fingerprint::from_section(&section).unwrap()),
                words
            );
        }
    }

    #[test]
    fn lines_inserted_above_move_the_section() {
        let lines = large_lines();
        let fingerprint = fingerprint_of(&render(&lines), 3);
        let mut moved = lines.clone();
        for index in 0..4 {
            moved.insert(1, format!("inserted {index}"));
        }
        let layout = scan(&render(&moved));
        let found = found_section(&fingerprint.verify(&layout));
        assert_eq!(found.state(), FingerprintState::Moved);
        assert_eq!(found.section().line_range_or_first(), line_range(7, 7 + 81));
    }

    #[test]
    fn changed_line_is_in_the_changed_ranges() {
        let lines = large_lines();
        let fingerprint = fingerprint_of(&render(&lines), 3);
        let mut changed = lines.clone();
        let edited = 3 + 2 * 20;
        changed[edited - 1] = item("edited");
        let text = render(&changed);
        let layout = scan(&text);
        let found = found_section(&fingerprint.verify(&layout));
        assert_eq!(found.state(), FingerprintState::Changed);
        let section = found.section();
        let (fresh, scope) = fingerprint.now_and_locate_changes(&section).unwrap();
        assert_eq!(fresh, Fingerprint::from_section(&section).unwrap());
        assert_eq!(scope, fingerprint.locate_changes(&section));
        let ChangeScope::BodyRanges(changed_ranges) = scope else {
            panic!("one edited item should not require the whole section");
        };
        let edited_line = line_no(u32::try_from(edited).unwrap());
        assert!(
            changed_ranges
                .iter()
                .any(|run| run.lines().contains(edited_line)),
            "{changed_ranges:?}"
        );
        let changed_line_count: u32 = changed_ranges
            .iter()
            .map(|run| run.lines().line_count())
            .sum();
        assert!(
            changed_line_count < section.line_range_or_first().line_count() / 2,
            "{changed_ranges:?} of {:?}",
            section.line_range_or_first()
        );
        for run in &changed_ranges {
            assert!(!run.lines().start().as_u32().is_multiple_of(2), "{run:?}");
        }
    }

    #[test]
    fn edit_to_any_one_unit_is_told_as_one_range_that_holds_it() {
        let lines = large_lines();
        let fingerprint = fingerprint_of(&render(&lines), 3);
        let kept = fingerprint.segments.unwrap();
        let mut moved_a_cut = false;
        for index in 0..40 {
            let edited = 5 + 2 * index;
            let mut changed = lines.clone();
            changed[edited - 1] = item("edited");
            let layout = scan(&render(&changed));
            let section = section_at(&layout, 3);
            moved_a_cut |= super::Segments::new(&section)
                .digests()
                .iter()
                .filter(|digest| !kept.digests().contains(digest))
                .count()
                > 1;
            let ChangeScope::BodyRanges(changed_ranges) = fingerprint.locate_changes(&section)
            else {
                panic!("{edited}: one edited item should not require the whole section");
            };
            let edited_line = line_no(u32::try_from(edited).unwrap());
            assert!(
                matches!(changed_ranges.as_slice(), [range] if range.lines().contains(edited_line)),
                "{edited}: {changed_ranges:?}"
            );
        }
        assert!(moved_a_cut, "no edit moved a cut");
    }

    #[test]
    fn edits_apart_are_told_as_ranges_apart() {
        let lines = large_lines();
        let fingerprint = fingerprint_of(&render(&lines), 3);
        let mut changed = lines.clone();
        for edited in [9, 79] {
            changed[edited - 1] = item("edited");
        }
        let layout = scan(&render(&changed));
        let ChangeScope::BodyRanges(changed_ranges) =
            fingerprint.locate_changes(&section_at(&layout, 3))
        else {
            panic!("two edited items should not require the whole section");
        };
        assert_eq!(changed_ranges.len(), 2, "{changed_ranges:?}");
        for (range, edited) in changed_ranges.iter().zip([9, 79]) {
            assert!(
                range.lines().contains(line_no(edited)),
                "{changed_ranges:?}"
            );
        }
    }

    #[test]
    fn small_section_that_changed_is_told_whole() {
        let text = small_text();
        let fingerprint = fingerprint_of(&text, 3);
        let changed = text.replace("small body two", "small body edited");
        let layout = scan(&changed);
        let found = found_section(&fingerprint.verify(&layout));
        assert_eq!(found.state(), FingerprintState::Changed);
        let section = found.section();
        assert_eq!(
            fingerprint.locate_changes(&section),
            ChangeScope::WholeSection
        );
    }

    #[test]
    fn single_nonempty_segment_cannot_isolate_a_change() {
        let text = format!("# A\n{}\n", "x".repeat(4096));
        let fingerprint = fingerprint_of(&text, 1);
        assert!(fingerprint.segments.is_some());
        let changed = scan(&text.replace('x', "y"));
        assert_eq!(
            fingerprint.locate_changes(&section_at(&changed, 1)),
            ChangeScope::WholeSection
        );
    }

    #[test]
    fn deleting_a_segment_can_leave_only_matching_body_ranges() {
        let first = format!("# A\n- {}\n", "x".repeat(2500));
        let old = format!("{first}- {}\n", "y".repeat(2500));
        let fingerprint = fingerprint_of(&old, 1);
        let layout = scan(&first);
        let found = found_section(&fingerprint.verify(&layout));
        assert_eq!(found.state(), FingerprintState::Changed);
        let section = found.section();
        let segments = fingerprint.segments.unwrap();
        assert_eq!(
            segments.digests()[0],
            super::Segments::new(&section).digests()[0]
        );
        assert_eq!(
            fingerprint.locate_changes(&section),
            ChangeScope::WholeSection
        );
    }

    #[test]
    fn changes_without_a_partial_segment_match_cover_the_whole_section() {
        let text = render(&large_lines());
        let fingerprint = fingerprint_of(&text, 3);
        let segments = fingerprint.segments.unwrap();
        let unchanged = scan(&text);
        assert_eq!(
            segments.partial_change_ranges(&section_at(&unchanged, 3)),
            None
        );
        for edited in [text.replace('x', "y"), "# Title\n\n## Large\n".to_owned()] {
            let layout = scan(&edited);
            let found = found_section(&fingerprint.verify(&layout));
            assert_eq!(found.state(), FingerprintState::Changed);
            let section = found.section();
            assert_eq!(segments.partial_change_ranges(&section), None);
            assert_eq!(
                fingerprint.locate_changes(&section),
                ChangeScope::WholeSection
            );
        }
    }

    #[test]
    fn section_whose_heading_changed_is_not_found() {
        let text = small_text();
        let fingerprint = fingerprint_of(&text, 3);
        let renamed = text.replace("## Small", "## Renamed");
        assert!(matches!(
            fingerprint.verify(&scan(&renamed)),
            FingerprintMatch::NotFound
        ));
    }

    #[test]
    fn heading_of_the_same_parent_is_preferred() {
        let text = render(&[
            "# One", "## Notes", "one body", "# Two", "## Notes", "two body",
        ]);
        let fingerprint = fingerprint_of(&text, 5);
        let changed = text.replace("two body", "two body edited");
        let layout = scan(&changed);
        let found = found_section(&fingerprint.verify(&layout));
        assert_eq!(found.state(), FingerprintState::Changed);
        assert_eq!(found.section().line_range_or_first(), line_range(5, 6));
        let moved = format!("# Zero\n## Notes\nzero body\n{changed}");
        let layout = scan(&moved);
        let found = found_section(&fingerprint.verify(&layout));
        assert_eq!(found.section().line_range_or_first(), line_range(8, 9));
    }

    /// Three releases, each with a `## Fixed` of its own.
    fn releases_text() -> String {
        render(&[
            "# 1.2.0",
            "## Fixed",
            "ALPHA",
            "# 1.1.0",
            "## Fixed",
            "BETA",
            "# 1.0.0",
            "## Fixed",
            "GAMMA_ONLY",
        ])
    }

    #[test]
    fn heading_alike_under_another_parent_is_not_found() {
        let text = releases_text();
        let fingerprint = fingerprint_of(&text, 5);
        let deleted = text.replace("# 1.1.0\n## Fixed\nBETA\n", "");
        assert!(matches!(
            fingerprint.verify(&scan(&deleted)),
            FingerprintMatch::NotFound
        ));
        let renamed = text
            .replace("# 1.1.0\n## Fixed", "# 1.1.1\n## Repaired")
            .replace("BETA", "BETA edited");
        assert!(matches!(
            fingerprint.verify(&scan(&renamed)),
            FingerprintMatch::NotFound
        ));
    }

    #[test]
    fn section_under_its_parent_is_found_however_it_was_kept() {
        let text = releases_text();
        let fingerprint = fingerprint_of(&text, 5);
        let parent_renamed = text.replace("# 1.1.0", "# 1.1.1");
        let layout = scan(&parent_renamed);
        let found = found_section(&fingerprint.verify(&layout));
        assert_eq!(found.state(), FingerprintState::Same);
        let edited_under_new_parent = parent_renamed.replace("BETA", "BETA edited");
        assert!(matches!(
            fingerprint.verify(&scan(&edited_under_new_parent)),
            FingerprintMatch::NotFound
        ));
        assert!(matches!(
            fingerprint.verify(&scan(&format!("intro\n{parent_renamed}"))),
            FingerprintMatch::NotFound
        ));

        let moved = format!("# 1.3.0\n## Fixed\nDELTA\n{text}");
        let layout = scan(&moved);
        let found = found_section(&fingerprint.verify(&layout));
        assert_eq!(found.state(), FingerprintState::Moved);
        assert_eq!(found.section().line_range_or_first(), line_range(8, 9));

        let edited = text.replace("BETA", "BETA edited");
        let layout = scan(&edited);
        let found = found_section(&fingerprint.verify(&layout));
        assert_eq!(found.state(), FingerprintState::Changed);
        assert_eq!(found.section().line_range_or_first(), line_range(5, 6));
    }

    #[test]
    fn two_alike_sections_that_both_have_the_lines_kept_are_not_unique() {
        let text = "# Setup\n## Step\ncheck the cable\n## Step\ncheck the cable\n## Done\nwait\n";
        let fingerprint = fingerprint_of(text, 4);
        assert_eq!(
            not_unique_lines(fingerprint.verify(&scan(&format!("intro\n{text}")))),
            vec![line_no(3), line_no(5)]
        );
    }

    #[test]
    fn alike_sections_under_one_parent_are_not_unique_even_when_one_alone_has_the_lines_kept() {
        let text = "# Setup\n## Step\ncheck the cable\n## Step\nplug it in\n";
        let fingerprint = fingerprint_of(text, 4);
        assert_eq!(
            not_unique_lines(fingerprint.verify(&scan(&format!("intro\n{text}")))),
            vec![line_no(3), line_no(5)]
        );
        let changed_where_it_was = text.replace("plug it in", "plug it in again");
        assert_eq!(
            not_unique_lines(fingerprint.verify(&scan(&changed_where_it_was))),
            vec![line_no(2), line_no(4)]
        );
    }

    #[test]
    fn many_alike_headings_under_one_parent_preserve_all_candidates_in_line_order() {
        let mut text = String::from("# Changelog\n");
        let mut expected = Vec::new();
        for index in 0..200u32 {
            let line = 2 + index * 2;
            expected.push(line_no(line + 1));
            let _ = writeln!(text, "## Fixed\nentry {index}");
        }
        let fingerprint = fingerprint_of(&text, 2);
        let shifted = format!("intro\n{text}");
        let layout = scan(&shifted);
        assert_eq!(not_unique_lines(fingerprint.verify(&layout)), expected);
    }

    #[test]
    fn deep_nesting_beyond_inline_ancestor_cache_finds_parent_accurately() {
        // 10 levels deep (overflows AncestorCache::INLINE_DEPTH = 8) using Markdown levels 1..=6
        // plus nested sibling rewinds.
        let text = "\
# L1
## L2
### L3
#### L4
##### L5
###### Target
body A
# L1b
## L2
### L3
#### L4
##### L5b
###### Target
body B
";
        let fp = fingerprint_of(text, 13);
        let shifted = format!("lead\n{text}");
        let layout = scan(&shifted);
        let found = found_section(&fp.verify(&layout));
        assert_eq!(found.state(), FingerprintState::Moved);
        assert_eq!(found.section().line_range_or_first(), line_range(14, 15));
    }

    #[test]
    fn section_where_it_was_tells_whether_its_parent_heading_is_another() {
        let text = releases_text();
        let fingerprint = fingerprint_of(&text, 5);
        let layout = scan(&text);
        let kept = found_section(&fingerprint.verify(&layout));
        assert_eq!(
            (kept.state(), kept.is_parent_different()),
            (FingerprintState::Same, false)
        );
        let renamed_text = text.replace("# 1.1.0", "# 1.1.1");
        let renamed_layout = scan(&renamed_text);
        let renamed = found_section(&fingerprint.verify(&renamed_layout));
        assert_eq!(
            (renamed.state(), renamed.is_parent_different()),
            (FingerprintState::Same, true)
        );
        let moved_text = format!("# 1.3.0\n## Fixed\nDELTA\n{text}");
        let moved_layout = scan(&moved_text);
        let moved = found_section(&fingerprint.verify(&moved_layout));
        assert_eq!(
            (moved.state(), moved.is_parent_different()),
            (FingerprintState::Moved, false)
        );
    }

    #[test]
    fn changed_range_has_the_nearest_line_with_text_on_either_side_that_did_not_change() {
        let lines = large_lines();
        let fingerprint = fingerprint_of(&render(&lines), 3);
        for edited in [5_u32, 43, 83] {
            let mut changed = lines.clone();
            changed[edited as usize - 1] = item("edited");
            let layout = scan(&render(&changed));
            let ChangeScope::BodyRanges(changed_ranges) =
                fingerprint.locate_changes(&section_at(&layout, 3))
            else {
                panic!("one edited item should not require the whole section");
            };
            let is_changed = |line: u32| {
                changed_ranges
                    .iter()
                    .any(|range| range.lines().contains(line_no(line)))
            };
            // `## Large` is lines 3-84: its heading and the items, on odd lines, have text.
            for range in &changed_ranges {
                let before = range.lines().start().as_u32() - 2;
                let after = range.lines().end().as_u32() + 2;
                assert_eq!(
                    range.unchanged_before(),
                    Some(before).filter(|&line| !is_changed(line)).map(line_no),
                    "{edited}: {changed_ranges:?}"
                );
                assert_eq!(
                    range.unchanged_after(),
                    Some(after)
                        .filter(|&line| line <= 83 && !is_changed(line))
                        .map(line_no),
                    "{edited}: {changed_ranges:?}"
                );
            }
            let edited_range = changed_ranges
                .iter()
                .find(|range| range.lines().contains(line_no(edited)))
                .unwrap();
            if edited == 5 {
                assert_eq!(
                    edited_range.unchanged_before(),
                    Some(line_no(3)),
                    "the heading"
                );
            }
            if edited == 83 {
                assert_eq!(
                    edited_range.unchanged_after(),
                    None,
                    "`## After` is another section"
                );
            }
        }
    }

    #[test]
    fn section_grown_where_it_was_changed() {
        let text = small_text();
        let fingerprint = fingerprint_of(&text, 3);
        let grown = text.replace("## Other", "Other, no longer a heading");
        let layout = scan(&grown);
        let found = found_section(&fingerprint.verify(&layout));
        assert_eq!(found.state(), FingerprintState::Changed);
        assert_eq!(found.section().line_range_or_first(), line_range(3, 7));
    }

    #[test]
    fn fingerprint_parser_reports_unknown_words_before_invalid_word_counts() {
        let fingerprint = fingerprint_of(&small_text(), 3);
        let written = fingerprint.to_string();
        let first_word = words::split_at_uppercase(&written).next().unwrap();

        let unknown = format!("Zzzzq{written}");
        let error = Fingerprint::from_str(&unknown).unwrap_err();
        assert_eq!(error, FingerprintError::UnknownWord);
        assert_eq!(error.to_string(), "unknown word");

        let extra = format!("{written}{first_word}");
        let error = Fingerprint::from_str(&extra).unwrap_err();
        assert_eq!(error, FingerprintError::InvalidWordCount);
        assert_eq!(error.to_string(), "words missing or extra");

        let empty_error = Fingerprint::from_str("").unwrap_err();
        assert_eq!(empty_error, FingerprintError::InvalidWordCount);
        assert_eq!(empty_error.to_string(), "words missing or extra");

        // Extra words past 24 still check UnknownWord first, then InvalidWordCount.
        let thirty_with_unknown = format!("{}Zzzzq", first_word.repeat(29));
        assert_eq!(
            Fingerprint::from_str(&thirty_with_unknown).unwrap_err(),
            FingerprintError::UnknownWord
        );
        let thirty_valid = first_word.repeat(30);
        assert_eq!(
            Fingerprint::from_str(&thirty_valid).unwrap_err(),
            FingerprintError::InvalidWordCount
        );

        let mut words: Vec<&str> = words::split_at_uppercase(&written).collect();
        words[5] = if words[5] == "Mars" { "Dec" } else { "Mars" };
        let error = Fingerprint::from_str(&words.concat()).unwrap_err();
        assert_eq!(error, FingerprintError::ChecksumMismatch);
        assert_eq!(error.to_string(), "check does not match");

        let versioned_range_mask = Fingerprint::versioned_range_mask(Digest::from_bits(0));
        let mut bits = BitBuffer::new();
        assert!(bits.push_bits(0_u8, 64));
        assert!(bits.push_bits(0_u8, 12 + 8));
        let versioned_range = (2 << 48) | (1 << 24) | 1;
        assert!(bits.push_bits(
            versioned_range ^ versioned_range_mask,
            Fingerprint::VERSIONED_RANGE_BITS,
        ));
        let error = Fingerprint::from_str(&checked_words(bits)).unwrap_err();
        assert_eq!(error, FingerprintError::UnsupportedVersion);
        assert_eq!(error.to_string(), "unknown version");

        for versioned_range in [(1 << 48) | (3 << 24), (1 << 48) | 3] {
            let mut bits = BitBuffer::new();
            assert!(bits.push_bits(0_u8, 64));
            assert!(bits.push_bits(0_u8, 12 + 8));
            assert!(bits.push_bits(
                versioned_range ^ versioned_range_mask,
                Fingerprint::VERSIONED_RANGE_BITS,
            ));
            let error = Fingerprint::from_str(&checked_words(bits)).unwrap_err();
            assert_eq!(error, FingerprintError::InvalidLineRange);
            assert_eq!(error.to_string(), "no lines");
        }
    }
}
