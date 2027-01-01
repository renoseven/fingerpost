[简体中文](../zh-CN/fingerprint.md)

# The Fingerprint Algorithm

A section fingerprint encodes content digests, heading information, and the original position as a string of English words. This document explains how to generate and decode fingerprints, verify sections, and locate changes. It does not define the output format of commands.

## Running Example

The section "Common One-Line Commands" in `tests/fixtures/handbook.en.md` is originally at lines 263–280. After two lines are added at the start of the file, the section moves to lines 265–282 with its content unchanged. The error code statistics are then changed from the top ten to the top five: the line numbers stay the same, but the content is different. Fingerprint verification needs to distinguish these two cases.

## 1 Composition and Bit Layout

Only sections with a heading have fingerprints. The short or long format is chosen by the number of bytes the whole section occupies in the original file. The bit string is laid out from the most significant bit to the least significant bit, and every 12 bits correspond to one word in the word list.

| Type | Applicable sections | Bits | Words | Description |
|---|---|---:|---:|---|
| Short fingerprint | < 4,096 bytes | 144 | 12 | No segment digests |
| Long fingerprint | ≥ 4,096 bytes | 288 | 24 | Contains 6 segment digests, used to narrow the range to reread |

The last 8 bits are the CRC-8 check value of all the other bits. The polynomial is `0x07`, the initial value is `0`, and the computation starts from the most significant bit. The fields are arranged in the following order:

| Field | Bits | Content |
|---|---:|---|
| Content digest | 64 | Digest of all lines of the whole section (including the heading line) |
| Heading digest | 12 | Digest of this section's heading line |
| Parent heading digest | 8 | Digest of the heading line of the direct parent section; `0` if there is no parent section |
| Version | 4 | Currently `1` (XORed, together with the start line and line count, with a 52-bit mask) |
| Start line | 24 | Line number of the heading line, counting from `1` |
| Line count | 24 | Total number of lines in this section, at least `1` |
| Segment digests | 6 × 24 (long fingerprints only) | A 24-bit digest for each of the 6 segments of the body after the heading line |
| Check | 8 | CRC-8 of the first 136 bits (short) or 280 bits (long) |

## 2 Hash and Segment Computation

### 2.1 From a Single Line to Consecutive Lines

The hash of a line is the XXH3-64 of its UTF-8 bytes. The trailing LF or CRLF is removed before the computation, and a CR that occurs on its own is kept.

For consecutive lines, compute the rolling value first, then the digest:

1. Let `P = 2^61 - 1` and `R = 0x1E3779B97F4A7C19`, with the initial value `acc = 0`.
2. Update `acc = (acc * R + (line_hash % P)) % P` in line order. When there are no lines, the rolling value is `0`.
3. Encode the rolling value and the line count each as an 8-byte unsigned little-endian integer, and concatenate them in that order. Compute the XXH3-64 of these 16 bytes and take as many of the high bits as needed as the digest.

### 2.2 Position Mask

Compute a 52-bit mask in the same way, using the content digest of the whole section in place of the rolling value and `0` in place of the line count. Concatenate the version, start line, and line count into 52 bits, then XOR them bitwise with the mask. This makes short sections at nearby positions unlikely to produce the same words for their positions. Decoding uses the same mask to restore the fields.

### 2.3 Segments of Long Sections

A long fingerprint keeps 6 segment digests for the body after the heading line. Cut points depend on nearby content, so a local change does not necessarily shift all later cut points.

1. Divide the body into units. Each subheading forms a unit of its own. Consecutive lines in a paragraph form one unit, which ends at a blank line, a heading, or a new list item.
2. Segment 0 starts at the first line of the body. Let `L` be the length of the body in bytes. For `k = 1, …, 5`, look for unit starts in the interval `[(2k − 1)L/12, (2k + 1)L/12)`, with offsets counted from the start of the body.
3. For each window, choose the unit with the smallest 64-bit digest as the start of that segment. If digests are equal, take the earliest unit. If there is no unit start in the window, the segment is empty.
4. Each non-empty segment extends up to the next non-empty segment, and the last one extends to the end of the body. Compute a 24-bit digest for each segment. An empty segment is computed with rolling value `0` and line count `0`.

## 3 Word List and Decoding

The word list contains 4,096 common English words with an initial capital, each 3–8 letters long. The list is sorted by length first, and alphabetically within the same length.

Candidate words must be a single token in `o200k_base` both on their own and when concatenated, and must have an English Zipf frequency of at least 3 in `wordfreq`. After excluding sensitive words and words miscopied in the word list copying experiment in *Experiments and Evaluation*, preference goes first to words that take few extra tokens in `cl100k_base`, DeepSeek-V3, and GLM-4.5, and then to shorter and more common words.

Decoding treats each capital letter as the start of a word, looks up the words one by one, and restores the bit string. Checks are performed in the following order and stop at the first error:

| Order | Failure | Error reason |
|---:|---|---|
| 1 | A word is not in the word list | `unknown word` |
| 2 | The number of words is neither 12 nor 24 | `words missing or extra` |
| 3 | The last 8 bits do not match the CRC-8 | `check does not match` |
| 4 | The version number is not 1 after unmasking | `unknown version` |
| 5 | The start line or line count is 0 | `no lines` |

## 4 Verification Rules

The original position is checked first. If the original start line is still a heading line, and both the line count and the content digest of the whole section match, the content is judged unchanged (`state=same`). If only the parent heading digest differs, `parent=different` is also marked.

If the original position does not match, the full text is searched for sections whose heading digest and parent heading digest both match. The outcome depends on the number of candidates:

- Exactly one: if both the line count and the content digest match, the section is judged to have moved (`state=moved`); otherwise, its content is judged to have changed (`state=changed`).
- More than one: all candidates are listed and the target is reported as not unique. No candidate is chosen on the caller's behalf by distance or text similarity.
- None: the section is reported as not found. Even if a section with the same name exists, a difference in the parent heading digest cannot be ignored.

### 4.1 From Reading to Verifying Again

Example, from this section of the running example: "Common One-Line Commands". The original text has 18 lines and 1,110 bytes, so it uses a short fingerprint. The following three word strings come from the same handbook and a temporary copy of it.

1. The first read of lines 263–280 gives `AclDavidSansFireNatureVectorsMeetDetailsLangMediumVoidDung`. When it is verified immediately, the original position, line count, and content all match, so the result is `same`.
2. Insert one line of description and one blank line at the start of the file. When the original fingerprint is verified, the original position no longer matches, and the digests of the heading and parent heading lead to a single candidate. The body is unchanged, so the result is `moved`. The new fingerprint for lines 265–282 is `AclDavidSansFireNatureVectorsMeetDetailsLangLeakVoidAxes`.
3. On line 267, change "top ten error codes" to "top five error codes", and change `head -n 10` to `head -n 5`. The line count is still 18, but the content digest is now different. The new fingerprint is `FeaturesFreedomAppsHipBasedForkMeetRadiusCloudBagDotsStick`.
4. Verifying either of the first two fingerprints at this point gives `changed`. Only the third gives `same`.

When a section moves, its start line changes and the check value is recomputed. Different word strings alone therefore do not show that the content has changed.

## 5 Locating the Changed Range

After the content changes, the short fingerprint in the running example can only locate the whole section. A long fingerprint can also use its segment digests to narrow the range to reread.

### 5.1 Matching Unchanged Segments

Split the current body into segments again by the same rules, and compare the 24-bit digests of the old and new segments. Segments with equal digests must correspond one to one in their original order, and each old segment is matched at most once. Adjacent unmatched segments are merged into one range to be verified.

If segments have been reordered, duplicated, or deleted, it may be impossible to establish such a correspondence. For example, there may have been a passage between two adjacent matched segments, while no range to be verified now covers its deletion. In that case the whole section is returned, so that no change is missed.

### 5.2 Stripping Unchanged Text from Both Ends

When cut points move, unchanged text may also be assigned to an adjacent segment. The purpose of stripping is to exclude this text from the range to be verified.

1. Use the matched old segments before and after the current range to determine which old segments it may contain.
2. Working forward from the start of the range, try cuts at unit boundaries and at the end of the range. If the digest of a prefix equals that of the corresponding old segment, remove the prefix and check the next old segment. Skip any empty old segment directly.
3. Working backward from the end of the range, remove unchanged suffixes in the same way. Arrange the remaining range into blocks along unit boundaries. If the changed blocks cannot be determined, or the changes cover the entire body, return the whole section.

### 5.3 Neighboring Lines

To make comparison easier, the nearest unchanged non-blank line is selected on each side of every changed block. A neighboring line must be within the section and must not belong to another changed block. A heading line can serve as a neighboring line. When two blocks share a neighboring line, it is shown only after the first of them.

## 6 Limitations

Heading and position information is used to find a section again, and the content digest is used to verify the body. Fingerprints are not meant for authenticating authors, granting write permission, or preventing malicious tampering.

| Category | Limitation | Example |
|---|---|---|
| Range | The start line and line count have 24 bits each; files with more than 16,777,215 lines are rejected | A log of twenty million lines fails with an error during scanning |
| Locating | If the original position does not match and no candidate matches both the heading and the parent heading, the section cannot be found again | A section is moved and then renamed |
| Duplicate names | If identical content happens to occupy the original position, the section may be judged unchanged; once it has left the original position, no guess is made among multiple candidates | Two sections with the same name under the same parent heading move at the same time |
| Granularity | A long fingerprint locates changes to blocks and does not compare line by line; a short fingerprint returns the whole section | Changing only one line in the running example still returns 18 lines |
| Collisions | Different content may produce the same short digest | Stripping compares only 24-bit digests, so a collision may wrongly exclude a change |
| Evolution | Old fingerprints become invalid after a change to the word list, version, check, or digests | After an upgrade, reread by heading to get a new fingerprint |
