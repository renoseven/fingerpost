// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Source-text replace rewrites the matched span in the file's own bytes.
//! A hit in a decoded chunk is that span, not the UTF-8 length of the needle
//! measured from the start of the line. Two hits on one line are not unique.
//! A newline in the needle matches LF or CRLF. The bytes of every other line
//! ending stay, and a newline in the new text is written as the ending of the
//! line the match starts on.

use std::path::{Path, PathBuf};

use fingerpost::{DocumentOptions, EditOptions, Fingerpost, RenderOptions};

const GBK_PREFACE: &[u8] = &[0xc7, 0xb0, 0xd1, 0xd4];

/// A file of at least 8 MiB is cut into chunks. The nominal ranges meet at 8 MiB.
const CHUNK_BOUNDARY: usize = 8 * 1024 * 1024;

/// Middle line of the needle that crosses that boundary, in characters.
/// In UTF-16LE its file bytes outrun the UTF-8 length of the whole needle, so
/// the line after it sits past the overlap the scan reads today.
const BOUNDARY_MIDDLE: usize = 40;

#[test]
fn source_text_gbk_keeps_bytes_around_the_needle() {
    let mut original = GBK_PREFACE.to_vec();
    original.extend_from_slice(b" alpha\n");
    let mut expected = GBK_PREFACE.to_vec();
    expected.extend_from_slice(b" beta\n");
    assert_source_replaced(&original, "gbk", "alpha", "beta", &expected);
}

#[test]
fn source_text_utf16le_keeps_bytes_around_the_needle() {
    let original = utf16_le("ab alpha cd\n");
    let expected = utf16_le("ab beta cd\n");
    assert_source_replaced(&original, "utf-16le", "alpha", "beta", &expected);
}

#[test]
fn source_text_utf32le_keeps_bytes_around_the_needle() {
    let original = utf32_le("ab alpha cd\n");
    let expected = utf32_le("ab beta cd\n");
    assert_source_replaced(&original, "utf-32le", "alpha", "beta", &expected);
}

#[test]
fn source_text_lossy_utf8_keeps_bytes_around_the_needle() {
    // 0xFF does not decode, so the chunk is lossy. The needle is after it,
    // and the valid bytes around the needle stay.
    let original = b"lead\xff\nOK alpha END\n";
    let expected = b"lead\xff\nOK beta END\n";
    assert_source_replaced(original, "utf-8", "alpha", "beta", expected);
}

#[test]
fn source_text_iso_2022_jp_keeps_bytes_around_the_needle() {
    // `ab`, then JIS X 0208 for U+65E5, then ASCII ` alpha cd`.
    let original = b"ab\x1b$BF|\x1b(B alpha cd\n";
    let expected = b"ab\x1b$BF|\x1b(B beta cd\n";
    assert_source_replaced(original, "iso-2022-jp", "alpha", "beta", expected);
}

#[test]
fn adjacent_iso_2022_jp_edits_decode_as_echoed() -> Result<(), Box<dyn std::error::Error>> {
    let encoding = encoding_rs::ISO_2022_JP;
    let (original, _, unmappable) = encoding.encode("日本語\n");
    assert!(!unmappable);
    let (_dir, path) = write_bytes("adjacent.txt", &original);
    let fingerpost = Fingerpost::new();
    let edits = EditOptions::new()
        .edit(None, "日", "A")
        .edit(None, "本", "B");
    let result = fingerpost
        .open_with(&path, DocumentOptions::new().encoding(Some("iso-2022-jp")))?
        .edit(&edits, RenderOptions::new())?;
    assert!(!result.has_failures(), "{result}");
    let bytes = std::fs::read(&path)?;
    let (decoded, malformed) = encoding.decode_without_bom_handling(&bytes);
    assert_eq!(
        (malformed, decoded.as_ref()),
        (false, "AB語\n"),
        "bytes: {bytes:02x?}\necho: {result}"
    );
    assert!(result.to_string().contains("@text\nAB語\n"), "{result}");
    Ok(())
}

#[test]
fn shift_jis_yen_and_overline_round_trip_as_echoed() {
    let (_dir, path) = write_bytes("shift.txt", b"old\n");
    let (bytes, output, failed) = replace_in(&path, "shift_jis", "old", "¥‾");
    let (decoded, malformed) = encoding_rs::SHIFT_JIS.decode_without_bom_handling(&bytes);
    assert!(!malformed);
    if failed {
        assert!(output.starts_with("@error new "), "{output}");
        assert_eq!(bytes, b"old\n");
    } else {
        assert_eq!(bytes, b"\\~\n");
        assert_eq!(
            output,
            format!("@edited 1 shift=0\n@saved\n@text\n{decoded}"),
            "bytes: {bytes:02x?}"
        );
    }
}

#[test]
fn shift_jis_yen_and_overline_are_refused_and_not_written() {
    let (_dir, path) = write_bytes("shift.txt", b"old\n");
    let (bytes, output, failed) = replace_in(&path, "shift_jis", "old", "a\u{a5}\u{203e}");
    assert!(failed, "{output}");
    assert_eq!(
        output,
        "@error new not valid: Shift_JIS cannot write '\u{a5}' '\u{203e}'; write them another way\n"
    );
    assert_eq!(bytes, b"old\n");
    let (bytes, output, failed) = replace_in(&path, "shift_jis", "old", "a\\~");
    assert!(!failed, "{output}");
    assert_eq!(output, "@edited 1 shift=0\n@saved\n@text\na\\~\n");
    assert_eq!(bytes, b"a\\~\n");
}

/// The error lists the first 10 distinct unencodable characters in order of appearance.
#[test]
fn at_most_ten_characters_the_encoding_cannot_write_are_listed() {
    let (_dir, path) = write_bytes("gbk.txt", b"old\n");
    let new = "🅰🅱🅲🅰🅳🅴🅵🅶🅷🅸🅹🅺🅻";
    let (bytes, output, failed) = replace_in(&path, "gbk", "old", new);
    assert!(failed, "{output}");
    assert_eq!(
        output,
        "@error new not valid: GBK cannot write '🅰' '🅱' '🅲' '🅳' '🅴' '🅵' '🅶' '🅷' '🅸' '🅹'; \
         write them another way\n"
    );
    assert_eq!(bytes, b"old\n");
}

#[test]
fn source_text_inside_a_utf8_line_of_cjk_is_cut_at_its_own_bytes() {
    assert_source_replaced(
        "前言后 tail\n".as_bytes(),
        "utf-8",
        "言",
        "X",
        "前X后 tail\n".as_bytes(),
    );
}

#[test]
fn source_text_past_a_redundant_iso_2022_jp_escape_is_not_written() {
    // `ESC ( B` before `b` switches to ASCII where the line already is. Encoding `a` again
    // puts `b` at byte 1, the file has it at byte 7, and the bytes read back at 1 are not `b`.
    let original = b"\x1b(Ba\x1b(Bb\n";
    let (dir, path) = write_bytes("redundant.txt", original);
    let (bytes, output, failed) = replace_in(&path, "iso-2022-jp", "b", "X");
    drop(dir);
    assert!(failed, "{output}");
    assert_eq!(
        output,
        "@error old 1 not valid: bytes there are not ISO-2022-JP\n"
    );
    assert_eq!(bytes, original);
}

#[test]
fn failed_cuts_in_later_groups_leave_the_first_group_unwritten() {
    // The first cut is valid. Each later group has a redundant escape before its match.
    let original = b"first\n\n\x1b(Ba\x1b(Bb\n\n\x1b(Bc\x1b(Bd\n";
    let (_dir, path) = write_bytes("groups.txt", original);
    let fingerpost = Fingerpost::new();
    let edits = EditOptions::new()
        .edit(None, "first", "FIRST")
        .edit(None, "b", "B")
        .edit(None, "d", "D");
    let result = fingerpost
        .open_with(&path, DocumentOptions::new().encoding(Some("iso-2022-jp")))
        .unwrap()
        .edit(&edits, RenderOptions::new())
        .unwrap();
    assert!(result.has_failures());
    assert_eq!(
        result.to_string(),
        "@write applied=0 of=3\n\
         @error old 3 edit=2 not valid: bytes there are not ISO-2022-JP\n\
         @error old 5 edit=3 not valid: bytes there are not ISO-2022-JP\n"
    );
    assert_eq!(std::fs::read(&path).unwrap(), original);
}

#[test]
fn suggested_lines_cannot_authorize_a_cross_section_edit() {
    let original = b"# A\nalpha\n# B\n";
    let (_dir, path) = write_bytes("sections.md", original);
    let fingerpost = Fingerpost::new();
    let document = fingerpost.open(&path).unwrap();
    for old in ["alpha\n# C", "alpha\n# B"] {
        let edits = EditOptions::new().edit(Some("A"), old, "X");
        let result = document.edit(&edits, RenderOptions::new()).unwrap();
        assert!(result.has_failures());
        assert!(
            result
                .to_string()
                .starts_with("@error old not found in A\n"),
            "{result}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }
}

#[test]
fn unique_old_text_under_two_identical_headings_is_not_written() {
    let original = b"# Part\nalpha\n# Part\nbeta\n";
    let (_dir, path) = write_bytes("parts.md", original);
    let fingerpost = Fingerpost::new();
    let document = fingerpost.open(&path).unwrap();
    let not_unique = "@error section Part not unique\n\
                      @section 1-2 bytes=13 path=ambiguous # Part\n\
                      @section 3-4 bytes=12 path=ambiguous # Part\n";
    for old in ["beta", "betx"] {
        let result = document
            .edit(
                &EditOptions::new().edit(Some("Part"), old, "BETA"),
                RenderOptions::new(),
            )
            .unwrap();
        assert!(result.has_failures(), "{result}");
        assert_eq!(result.to_string(), not_unique, "{old:?}");
        assert_eq!(std::fs::read(&path).unwrap(), original, "{old:?}");
    }
}

#[test]
fn real_replacement_character_outside_utf8_blocks_an_edit_of_its_line() {
    // GB18030 writes U+FFFD as four bytes; its text cannot tell it from bytes that did not
    // decode, so its line is not edited, while another line is.
    let original = b"\x84\x31\xa4\x37 ab\nab cd\n";
    let (dir, path) = write_bytes("gb18030.txt", original);
    let (bytes, output, failed) = replace_in(&path, "gb18030", "ab\n", "X\n");
    drop(dir);
    assert!(failed, "{output}");
    assert_eq!(
        output,
        "@error old 1 not valid: bytes there are not gb18030\n"
    );
    assert_eq!(bytes, original);
    assert_source_replaced(
        original,
        "gb18030",
        "cd",
        "X",
        b"\x84\x31\xa4\x37 ab\nab X\n",
    );
}

#[test]
fn deleting_the_first_visible_line_after_a_bom_removes_one_line() {
    let (_dir, path) = write_bytes("bom.txt", b"\xef\xbb\xbffirst\nsecond\n");
    let (bytes, output, failed) = replace_in(&path, "utf-8", "first\n", "");
    assert!(!failed, "{output}");
    assert_eq!(bytes, b"\xef\xbb\xbfsecond\n");
    assert_eq!(output, "@removed 1 shift=-1\n");
}

#[test]
fn source_text_two_hits_on_one_line_is_not_unique() {
    let original = utf16_le("left alpha mid alpha right\n");
    let (dir, path) = write_bytes("two.txt", &original);
    let (bytes, output, failed) = replace_in(&path, "utf-16le", "alpha", "beta");
    drop(dir);
    assert!(failed, "{output}");
    assert_eq!(
        output,
        "@error old 1 not unique\n@lines 1\n@text\nleft alpha mid alpha right\n"
    );
    assert_eq!(bytes, original);
}

#[test]
fn source_text_replaces_multiline_needle_across_crlf() {
    let original = b"keep\r\nfoo\r\nbar\r\ntail\r\n";
    let expected = b"keep\r\nbaz\r\nqux\r\ntail\r\n";
    assert_source_replaced(original, "utf-8", "foo\nbar", "baz\nqux", expected);
}

#[test]
fn source_text_replaces_multiline_needle_across_mixed_endings() {
    // `head` keeps LF, `tail` keeps CRLF, and the break the new text adds is
    // the CRLF of the line the match starts on. The LF after `bar` stays.
    let original = b"head\nfoo\r\nbar\ntail\r\n";
    let expected = b"head\nX\r\nY\ntail\r\n";
    assert_source_replaced(original, "utf-8", "foo\nbar", "X\nY", expected);
}

#[test]
fn source_text_after_a_byte_that_does_not_decode_is_not_cut_from_the_next_line() {
    // One byte that decodes to the three of U+FFFD must not push the cut onto `Z`.
    for original in [b"\xffa\nZ\n", b"a\xff\nZ\n"] {
        let (dir, path) = write_bytes("lossy.txt", original);
        let (bytes, output, failed) = replace_in(&path, "utf-8", "a", "X");
        drop(dir);
        assert!(failed, "{output}");
        assert_eq!(
            output,
            "@error old 1 not valid: bytes there are not UTF-8\n"
        );
        assert_eq!(bytes, original);
    }
}

#[test]
fn source_text_after_a_real_replacement_character_keeps_it() {
    assert_source_replaced(
        "\u{fffd}ab\n".as_bytes(),
        "utf-8",
        "ab",
        "X",
        "\u{fffd}X\n".as_bytes(),
    );
    // The line before does not decode, so the chunk is lossy; U+FFFD on line 2 is real.
    assert_source_replaced(
        b"\xff\n\xef\xbf\xbd ab\n",
        "utf-8",
        "ab",
        "X",
        b"\xff\n\xef\xbf\xbd X\n",
    );
}

#[test]
fn source_text_carriage_return_alone_is_text_and_not_a_line_break() {
    assert_source_replaced(b"a\rb\nc\n", "utf-8", "\rb\nc", "\nZ", b"a\nZ\n");
}

#[test]
fn source_text_crlf_in_the_needle_is_found_exactly() {
    let expected = b"alpha beta\r\nX\r\n";
    for place in ["alpha\r\nbeta", "alpha\nbeta"] {
        let (dir, path) = write_bytes("crlf.txt", b"alpha beta\r\nalpha\r\nbeta\r\n");
        let (bytes, output, failed) = replace_in(&path, "utf-8", place, "X");
        drop(dir);
        assert!(!failed, "{place:?}\n{output}");
        assert_eq!(
            output, "@edited 2 shift=-1\n@saved\n@text\nX\n",
            "{place:?}"
        );
        assert_eq!(
            bytes,
            expected,
            "{place:?}\n{}",
            byte_diff(&bytes, expected)
        );
    }
    // A place that differs only in whitespace does not make the exact one not unique.
    assert_source_replaced(
        b"alpha  beta\r\nalpha\r\nbeta\r\n",
        "utf-8",
        "alpha\r\nbeta",
        "X",
        b"alpha  beta\r\nX\r\n",
    );
}

#[test]
fn distant_edits_keep_the_bytes_between_them() {
    let mut original = b"FIRST line\n".to_vec();
    for number in 0..4_000 {
        original.extend(format!("middle {number}\n").into_bytes());
    }
    original.extend_from_slice(b"LAST line\n");
    let mut expected = b"ONE line\n".to_vec();
    let head = "FIRST line\n".len();
    let tail = "LAST line\n".len();
    expected.extend_from_slice(&original[head..original.len() - tail]);
    expected.extend_from_slice(b"END line\n");
    let (output, written) = edit_with(&original, &[("FIRST", "ONE"), ("LAST", "END")]);
    assert_eq!(
        output,
        "@edited 1 edit=1 shift=0\n@saved\n@text\nONE line\n@edited 4002 edit=2 shift=0\n@saved\n@text\nEND line\n"
    );
    assert!(written == expected);
}

#[test]
fn cuts_on_one_line_are_echoed_as_that_line_once() {
    let original = b"alpha beta gamma\nnext\n";
    let (output, written) = edit_with(original, &[("alpha", "A"), ("gamma", "G")]);
    assert_eq!(
        output,
        "@edited 1 edit=1,2 shift=0\n@saved\n@text\nA beta G\n"
    );
    assert_eq!(written, b"A beta G\nnext\n");

    let (output, written) = edit_with(original, &[("alpha", "A"), ("gammx", "G")]);
    assert!(
        output.starts_with("@write applied=0 of=2\n@error old edit=2 not found\n"),
        "{output}"
    );
    assert_eq!(written, original);
}

#[test]
fn edit_after_a_bom_keeps_it_and_echoes_the_line_without_it() {
    let (output, written) = edit_with(b"\xef\xbb\xbfalpha\nbeta\n", &[("alpha", "ALPHA")]);
    assert_eq!(output, "@edited 1 shift=0\n@saved\n@text\nALPHA\n");
    assert_eq!(written, b"\xef\xbb\xbfALPHA\nbeta\n");
}

#[test]
fn deleting_every_line_leaves_no_bytes() {
    let (output, written) = edit_with(b"alpha\nbeta\n", &[("alpha\nbeta\n", "")]);
    assert_eq!(output, "@removed 1-2 shift=-2\n");
    assert_eq!(written, b"");
}

#[test]
fn last_line_without_a_line_feed_stays_without_one() {
    for (edit, echo, expected) in [
        (
            ("beta", "B1\nB2"),
            "@edited 2-3 shift=1\n@saved\n@text\nB1\nB2\n",
            b"alpha\nB1\nB2".as_slice(),
        ),
        (
            ("alpha\n", "A"),
            "@edited 1 shift=-1\n@saved\n@text\nAbeta\n",
            b"Abeta",
        ),
        (
            ("\nbeta", ""),
            "@edited 1 shift=-1\n@saved\n@text\nalpha\n",
            b"alpha",
        ),
    ] {
        let (output, written) = edit_with(b"alpha\nbeta", &[edit]);
        assert_eq!(output, echo, "{edit:?}");
        assert_eq!(written, expected, "{edit:?}");
    }
}

#[test]
fn six_new_lines_are_echoed_whole_and_seven_by_two_at_each_end() {
    let (output, written) = edit_with(b"x\ny\n", &[("x", "1\n2\n3\n4\n5\n6")]);
    assert_eq!(
        output,
        "@edited 1-6 shift=5\n@saved\n@text\n1\n2\n3\n4\n5\n6\n"
    );
    assert_eq!(written, b"1\n2\n3\n4\n5\n6\ny\n");

    let (output, written) = edit_with(b"x\ny\n", &[("x", "1\n2\n3\n4\n5\n6\n7")]);
    assert_eq!(
        output,
        "@edited 1-7 shift=6\n@saved\n@text 1-2,6-7\n1\n2\n6\n7\n@more text 3-5\n"
    );
    assert_eq!(written, b"1\n2\n3\n4\n5\n6\n7\ny\n");
}

#[test]
fn runs_after_one_that_changes_the_line_count_are_numbered_after_it() {
    for (original, edits, echo, expected) in [
        (
            b"alpha\n\nbeta\n".as_slice(),
            [("alpha", "AL\nPHA"), ("beta", "BETA")],
            "@edited 1-2 edit=1 shift=1\n@saved\n@text\nAL\nPHA\n@edited 4 edit=2 shift=0\n@saved\n@text\nBETA\n",
            b"AL\nPHA\n\nBETA\n".as_slice(),
        ),
        (
            b"a1\na2\n\nbeta\n",
            [("a1\na2", "A"), ("beta", "BETA")],
            "@edited 1 edit=1 shift=-1\n@saved\n@text\nA\n@edited 3 edit=2 shift=0\n@saved\n@text\nBETA\n",
            b"A\n\nBETA\n",
        ),
        (
            b"alpha\n\nbeta\n\ngamma\n",
            [("alpha\n", ""), ("gamma", "G")],
            "@removed 1 edit=1 shift=-1\n@edited 4 edit=2 shift=0\n@saved\n@text\nG\n",
            b"\nbeta\n\nG\n",
        ),
    ] {
        let (output, written) = edit_with(original, &edits);
        assert_eq!(output, echo, "{edits:?}");
        assert_eq!(written, expected, "{edits:?}");
    }
    let original = b"alpha\n\nbeta\n";
    let (output, written) = edit_with(original, &[("alpha", "AL\nPHA"), ("betx", "BETA")]);
    assert!(
        output.starts_with("@write applied=0 of=2\n@error old edit=2 not found\n"),
        "{output}"
    );
    assert_eq!(written, original);
}

#[test]
fn adjacent_edits_echo_one_continuous_run() {
    assert_adjacent_echo(
        b"alpha\nbeta\n",
        &[("alpha", "ALPHA"), ("beta", "BETA")],
        "@edited 1-2 edit=1,2 shift=0\n@saved\n@text\nALPHA\nBETA\n",
        b"ALPHA\nBETA\n",
    );
    // The middle group matches only without its line label. The last line has no terminator.
    assert_adjacent_echo(
        b"left alpha right\r\nbeta  two\r\ngamma end",
        &[("gamma", "G"), ("alpha", "A\nA2"), ("2: beta  two", "2: B")],
        "@edited 1-4 edit=1,2,3 shift=1 loose\n@saved\n@text\nleft A\nA2 right\nB\nG end\n",
        b"left A\r\nA2 right\r\nB\r\nG end",
    );
    assert_adjacent_echo(
        b"alpha beta\ngamma\ndelta\n",
        &[("alpha", "A"), ("beta\n", "B"), ("delta", "D")],
        "@edited 1-2 edit=1,2,3 shift=-1\n@saved\n@text\nA Bgamma\nD\n",
        b"A Bgamma\nD\n",
    );
}

#[test]
fn adjacent_deletions_echo_only_the_lines_left_in_each_run() {
    assert_adjacent_echo(
        b"alpha\nbeta\n",
        &[("alpha\n", ""), ("beta\n", "")],
        "@removed 1-2 edit=1,2 shift=-2\n",
        b"",
    );
    assert_adjacent_echo(
        b"alpha\nbeta\ngamma\n",
        &[("alpha\n", ""), ("beta", "B"), ("gamma\n", "")],
        "@edited 1 edit=1,2,3 shift=-2\n@saved\n@text\nB\n",
        b"B\n",
    );
    assert_adjacent_echo(
        b"a\nb\n\nc\nd\n\ne\nf\n",
        &[
            ("a", "A1\nA2"),
            ("b", "B"),
            ("c\n", ""),
            ("d\n", ""),
            ("e", "E1\nE2"),
            ("f\n", ""),
        ],
        "@edited 1-3 edit=1,2 shift=1\n@saved\n@text\nA1\nA2\nB\n\
         @removed 5-6 edit=3,4 shift=-2\n\
         @edited 6-7 edit=5,6 shift=0\n@saved\n@text\nE1\nE2\n",
        b"A1\nA2\nB\n\n\nE1\nE2\n",
    );
}

#[test]
fn adjacent_edits_share_the_six_line_cutoff_and_output_limit() {
    assert_adjacent_echo(
        b"a\nb\n",
        &[("a", "1\n2\n3"), ("b", "4\n5\n6")],
        "@edited 1-6 edit=1,2 shift=4\n@saved\n@text\n1\n2\n3\n4\n5\n6\n",
        b"1\n2\n3\n4\n5\n6\n",
    );
    assert_adjacent_echo(
        b"a\nb\n",
        &[("a", "1\n2\n3"), ("b", "4\n5\n6\n7")],
        "@edited 1-7 edit=1,2 shift=5\n@saved\n@text 1-2,6-7\n1\n2\n6\n7\n@more text 3-5\n",
        b"1\n2\n3\n4\n5\n6\n7\n",
    );
    let edits = EditOptions::new()
        .edit(None, "alpha", "ALPHA")
        .edit(None, "beta", "BETA");
    let (_dir, path) = write_bytes("limit.txt", b"alpha\nbeta\n");
    let fingerpost = Fingerpost::new();
    let result = fingerpost
        .open(&path)
        .unwrap()
        .edit(&edits, RenderOptions::new().limit(Some(1)))
        .unwrap();
    let echo = "@edited 1-2 edit=1,2 shift=0\n@saved\n@text 1\nALPHA\n@more text 2\n";
    assert_eq!(result.to_string(), echo);
    assert_eq!(result.output_len(), echo.len());
    assert_eq!(std::fs::read(path).unwrap(), b"ALPHA\nBETA\n");
}

#[test]
fn echo_text_past_two_kib_leaves_later_runs_unwritten() {
    let line = format!("token## {}\n\n", "x".repeat(100));
    let original: String = (1..=30)
        .map(|i| line.replace("##", &format!("{i:02}")))
        .collect();
    let pairs: Vec<(String, String)> = (1..=30)
        .map(|i| (format!("token{i:02} "), format!("TOKEN{i:02} ")))
        .collect();
    let edits = pairs.iter().fold(EditOptions::new(), |edits, (old, new)| {
        edits.edit(None, old, new)
    });
    let (_dir, path) = write_bytes("sweep.md", original.as_bytes());
    let fingerpost = Fingerpost::new();
    let echo = fingerpost
        .open(&path)
        .unwrap()
        .edit(&edits, RenderOptions::new().limit(Some(32 * 1024)))
        .unwrap()
        .to_string();
    let written = std::fs::read_to_string(&path).unwrap();
    assert_eq!(written, original.replace("token", "TOKEN"));
    assert_eq!(echo.matches("@edited ").count(), 30, "{echo}");
    let shown = echo.matches("@text\n").count();
    let unwritten = echo.matches("@more text ").count();
    assert_eq!(shown + unwritten, 30, "{echo}");
    assert!((15..30).contains(&shown), "{echo}");
    let text_bytes: usize = echo
        .lines()
        .filter(|line| line.starts_with("TOKEN"))
        .map(|line| line.len() + 1)
        .sum();
    assert!(text_bytes <= 2048, "{text_bytes}");
    assert!(echo.ends_with("@more text 59\n"), "{echo}");

    let (_dir, path) = write_bytes("sweep.md", original.as_bytes());
    let unlimited = fingerpost
        .open(&path)
        .unwrap()
        .edit(&edits, RenderOptions::new().limit(None))
        .unwrap()
        .to_string();
    assert_eq!(unlimited.matches("@text\n").count(), 30);
}

#[test]
fn first_run_echoes_whole_past_two_kib() {
    let long = "y".repeat(500);
    let original = format!("{long} 1\n").repeat(6);
    let new = format!("{long}-1\n").repeat(6);
    let (_dir, path) = write_bytes("long.md", original.as_bytes());
    let fingerpost = Fingerpost::new();
    let echo = fingerpost
        .open(&path)
        .unwrap()
        .edit(
            &EditOptions::new().edit(None, &original, &new),
            RenderOptions::new().limit(Some(32 * 1024)),
        )
        .unwrap()
        .to_string();
    assert_eq!(echo, format!("@edited 1-6 shift=0\n@saved\n@text\n{new}"));
}

/// Checks the batch, then misses by one character.
#[track_caller]
fn assert_adjacent_echo(original: &[u8], edits: &[(&str, &str)], echo: &str, expected: &[u8]) {
    let miss = format!("!{}", edits[0].0);
    let mut failed = edits.to_vec();
    failed[0].0 = &miss;
    let not_written = format!(
        "@write applied=0 of={}\n@error old edit=1 not found\n",
        edits.len()
    );
    let (output, written) = edit_with(original, edits);
    assert_eq!(output, echo, "{edits:?}");
    assert_eq!(written, expected, "{edits:?}");
    let (output, written) = edit_with(original, &failed);
    assert!(output.starts_with(&not_written), "{output}");
    assert_eq!(written, original, "{failed:?}");
}

#[test]
fn run_joining_the_next_line_and_runs_apart_echo_each_run() {
    for (original, edits, echo, expected) in [
        (
            b"alpha\nbeta\n".as_slice(),
            [("alpha\n", "ALPHA"), ("beta", "BETA")],
            "@edited 1 edit=1,2 shift=-1\n@saved\n@text\nALPHABETA\n",
            b"ALPHABETA\n".as_slice(),
        ),
        (
            b"alpha\n\nbeta\n",
            [("alpha", "ALPHA"), ("beta", "BETA")],
            "@edited 1 edit=1 shift=0\n@saved\n@text\nALPHA\n@edited 3 edit=2 shift=0\n@saved\n@text\nBETA\n",
            b"ALPHA\n\nBETA\n",
        ),
    ] {
        let (output, written) = edit_with(original, &edits);
        assert_eq!(output, echo, "{edits:?}");
        assert_eq!(written, expected, "{edits:?}");
    }
}

#[test]
fn source_text_replaces_utf16le_multiline_needle_across_chunk_boundary() {
    let (original, expected) = utf16_crossing_chunk_boundary();
    assert!(original.len() > CHUNK_BOUNDARY);
    assert_eq!(
        &original[CHUNK_BOUNDARY..CHUNK_BOUNDARY + 2],
        utf16_le("\n").as_slice()
    );
    let middle = "B".repeat(BOUNDARY_MIDDLE);
    let needle = format!("ALPHA\n{middle}\nBETA");
    assert_source_replaced(&original, "utf-16le", &needle, "GAMMA\nDELTA", &expected);
}

fn assert_source_replaced(
    original: &[u8],
    encoding: &str,
    place: &str,
    new_text: &str,
    expected: &[u8],
) {
    let (dir, path) = write_bytes("sample.txt", original);
    let (bytes, output, failed) = replace_in(&path, encoding, place, new_text);
    drop(dir);
    assert!(
        bytes == expected,
        "replaced bytes differ (failed={failed})\n{output}\n{}",
        byte_diff(&bytes, expected)
    );
    assert!(!failed, "{output}");
}

fn replace_in(path: &Path, encoding: &str, place: &str, new_text: &str) -> (Vec<u8>, String, bool) {
    let fingerpost = Fingerpost::new();
    let doc = fingerpost
        .open_with(path, DocumentOptions::new().encoding(Some(encoding)))
        .unwrap();
    let result = doc
        .edit(
            &EditOptions::new().edit(None, place, new_text),
            RenderOptions::new(),
        )
        .unwrap();
    let output = result.to_string();
    let failed = result.has_failures();
    (std::fs::read(path).unwrap(), output, failed)
}

/// Writes `original` to a new file, makes `edits` in one call, read as UTF-8, and gives the
/// result as written out and the bytes of the file after.
fn edit_with(original: &[u8], edits: &[(&str, &str)]) -> (String, Vec<u8>) {
    let (_dir, path) = write_bytes("sample.txt", original);
    let fingerpost = Fingerpost::new();
    let document = fingerpost
        .open_with(&path, DocumentOptions::new().encoding(Some("utf-8")))
        .unwrap();
    let options = edits
        .iter()
        .fold(EditOptions::new(), |options, &(old, new)| {
            options.edit(None, old, new)
        });
    let output = document
        .edit(&options, RenderOptions::new())
        .unwrap()
        .to_string();
    (output, std::fs::read(&path).unwrap())
}

fn write_bytes(name: &str, bytes: &[u8]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    (dir, path)
}

fn utf16_le(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn utf32_le(text: &str) -> Vec<u8> {
    text.chars()
        .flat_map(|c| u32::from(c).to_le_bytes())
        .collect()
}

/// UTF-16LE filler, then `zzALPHA`, a newline that starts at 8 MiB, then a long
/// line of `B` and `BETA`. `BETA` starts past the overlap of the chunk that
/// ends on that newline.
fn utf16_crossing_chunk_boundary() -> (Vec<u8>, Vec<u8>) {
    let marker = utf16_le("zzALPHA");
    let marker_at = CHUNK_BOUNDARY - marker.len();
    let filler_line = utf16_le(&format!("{}\n", "x".repeat(64)));
    let mut original = Vec::with_capacity(CHUNK_BOUNDARY + 256);
    while original.len() + filler_line.len() <= marker_at {
        original.extend_from_slice(&filler_line);
    }
    let gap = marker_at - original.len();
    if gap > 0 {
        let chars = (gap - 2) / 2;
        original.extend(std::iter::repeat_n(u16::from(b'x').to_le_bytes(), chars).flatten());
        original.extend_from_slice(&utf16_le("\n"));
    }
    assert_eq!(original.len(), marker_at);
    original.extend_from_slice(&marker);
    let middle = "B".repeat(BOUNDARY_MIDDLE);
    original.extend_from_slice(&utf16_le(&format!("\n{middle}\nBETA\nTAIL\n")));

    let mut expected = original[..marker_at].to_vec();
    expected.extend_from_slice(&utf16_le("zzGAMMA\nDELTA\nTAIL\n"));
    (original, expected)
}

fn byte_diff(actual: &[u8], expected: &[u8]) -> String {
    let shared = actual.len().min(expected.len());
    let at = actual
        .iter()
        .zip(expected.iter())
        .position(|(left, right)| left != right)
        .unwrap_or(shared);
    let from = at.saturating_sub(8);
    let to = at.saturating_add(24);
    format!(
        "first mismatch at {at}, actual len {}, expected len {}\nactual {:02x?}\nexpected {:02x?}",
        actual.len(),
        expected.len(),
        &actual[from..to.min(actual.len())],
        &expected[from..to.min(expected.len())]
    )
}
