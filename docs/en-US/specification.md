[简体中文](../zh-CN/specification.md)

# fingerpost Command-Line and MCP Specification

This document defines input, commands, output, and error handling. It does not cover internal implementation.

[Command Line](#3-command-line) · [Output Format](#4-output-format) · [Output of Each Command](#5-output-of-each-command) · [Exit Codes and Call Errors](#6-exit-codes-and-call-errors) · [MCP Server](#7-mcp-server)

## Running Example

The "Common One-Line Commands" section of `tests/fixtures/handbook.en.md` contains an example that counts error codes. To change it from the top ten to the top five, the description and the command must be changed together. The examples below are run with Bash from the repository root. Reads use the original handbook; edits are made only on a temporary copy.

## 1 Input

### 1.1 Binary Files and Character Encoding

fingerpost first checks the file header, then determines the encoding, and finally checks the decoded text for control characters. The sampling range and sample size are based on the encoding sampling experiment in *Experiments and Evaluation*.

#### File Header Check

If the start of the file matches the magic number of a known binary format, the file is refused with exit code `2`, even when an encoding is specified explicitly. The check covers PDF (`%PDF`), ZIP and its derived formats (`PK\x03\x04`, such as DOCX, XLSX, and EPUB), ELF, Windows executables (`MZ`), PNG, JPEG, GIF, gzip, and SQLite.

#### Encoding Selection

The encoding is selected in the following order. Once selected, it is not changed, even if later bytes cannot be decoded.

1. If `--encoding` specifies a non-empty encoding name on the command line, that encoding is used. Otherwise, the encoding is detected automatically by the following steps.
2. UTF-8, UTF-16, or UTF-32 is recognized from the byte order mark (BOM).
3. If the first 8 KiB contain a zero byte, UTF-32 without a BOM and then UTF-16 without a BOM are tried, little-endian before big-endian for each.
4. A sample is checked for valid UTF-8. The sample starts at the first non-ASCII byte and runs to the end of the line containing the 512th non-ASCII byte, up to 1 MiB. A pure ASCII file is treated as UTF-8.
5. If the sample is not valid UTF-8, `chardetng` infers the encoding.

A UTF-32 sample without a BOM must consist entirely of valid Unicode scalar values. A UTF-16 sample must not contain unpaired surrogate code units, and its code units whose high byte is zero must meet all three of these conditions: there are at least 4 of them, they make up 5% or more of all code units in the sample, and they are at least twice as numerous as the code units whose low byte is zero. Both encodings exclude U+FFFE and U+FFFF.

#### Control Characters and Output Encoding

If the decoded text of the first 8 KiB of the file contains U+0000 or any other disallowed control character, the program refuses the file as binary with exit code `2`. Within U+0000 to U+001F, only `\t`, `\n`, `\r`, `\x0c`, `\x08`, `\x07`, and `\x1b` are allowed.

When a NUL is encountered after the first 8 KiB, `read` and `find` stop at that line, output `@error`, and exit with code `1`; `edit` reports a call error, writes nothing, and exits with code `2`.

Output always uses UTF-8 and LF. Both LF and CRLF in the input count as line breaks; a lone CR stays within its line. Bytes that cannot be decoded are replaced with `U+FFFD`. `bytes=` is counted in bytes of the original file, and the total file size includes the BOM.

### 1.2 Formats and Headings

Files with the extension `.md`, `.mdc`, `.mdx`, or `.markdown` are read as Markdown by default; all other files are read as plain text. `--format` accepts only `markdown` and `text`. For example, reading an `.rst` file directly treats it as plain text, while specifying `--format rst` is an error.

Two kinds of Markdown headings are recognized:

- ATX headings: 1–6 `#` characters at the start of a line give the level and are separated from the heading text by whitespace. Closing `#` characters at the end are removed when the heading is extracted.
- Setext headings: an underline of `=` or `-` below an ordinary paragraph marks a level-1 or level-2 heading, respectively.

Text inside code fences, indented code, HTML blocks, and comments does not count as a heading. Neither does standalone bold text. A metadata block delimited by `---` at the start of the file is ignored only if it is closed.

### 1.3 Block Splitting

A section body of no more than 2,000 bytes is kept as one block. A longer body is split preferentially at blank lines between paragraphs; blank lines inside fences are not paragraph boundaries. The window, threshold, and block sizes come from the block splitting experiment in *Experiments and Evaluation*.

1. When a single paragraph exceeds 8,000 bytes, it is split preferentially at blank lines within the paragraph, then at the least-indented lines, and finally at line ends. A single line is never split.
2. Whole fragments are sampled on both sides of each paragraph boundary, with a target length of 1,000 bytes per side. The TextTiling topic-shift score is computed from the cosine similarity of the word sets. The text is split when the score reaches 0.2, with two exceptions: the preceding paragraph ends with a colon, or ordinary text is immediately followed by code or a table.
3. If a block still exceeds 8,000 bytes, it is split again, preferentially where the topic-shift score is highest. A block under 500 bytes is merged where possible into the adjacent block with which it is more coherent, but the merged block must not exceed 8,000 bytes.

## 2 Error Classification

| Class | Typical cases | Command-line output | Exit code | MCP |
|---|---|---|---:|---|
| Business failure | Target not found, match not unique, original text does not match, or line number out of range | `@error` record on standard output | `1` | `isError: false` |
| Call error | Invalid argument, file read or write failure, concurrent modification detected, or internal program error | `error: …` on standard error | `2` | `isError: true` |

A business failure means that the request is valid but at least one target could not be processed. A call error means that the program could not complete the call. Common argument errors include:

- `find` is given no pattern or an empty pattern, or the regular expression specified with `-r` is invalid.
- `old` or `end` of `edit` is empty, or `old` or `new` contains a line break when `--all` is used.
- The fingerprint specified with `--section` is invalid, or the program does not recognize the specified encoding name or format name.

## 3 Command Line

The basic usage is `fingerpost <command> <file> [arguments…]`. Except for `prompt`, which takes no file name, each call processes exactly one regular file. fingerpost does not expand wildcards, and everything after `--` is treated as a positional argument.

### 3.1 Commands and Options

| Command | Common options | Purpose |
|---|---|---|
| `read file [heading\|line\|fingerprint…]` | `-n` line-number prefix, `-b` brief, `-d N` depth | Reads sections or line ranges, or checks fingerprints; returns the outline when no target is given |
| `find file pattern…` | `-n`, `-b`, `--section`, `--whole`, `-i`, `-r`, `-w` | Searches for multiple patterns and groups hits by smallest section (`--whole` and `-b` are mutually exclusive) |
| `edit file --old original --new replacement` | `--section`, `--all`, `--end` | Replaces by original text; the edits in a batch either all take effect or none are written; `-n` is not supported |
| `prompt [--skill]` | `--skill` | Outputs CLI instructions for coding agents; `--skill` adds a YAML file header |

### 3.2 Option Scope and Environment Variables

#### Global Options

- `-v, --verbose`: writes diagnostics to standard error; repeat it for more detail. It can be placed before or after the subcommand.
- `-h, --help`: shows help. For example, `fingerpost --help` lists the subcommands, and `fingerpost read --help` lists the options of read.
- `-V, --version`: shows the version.

#### File Operation Options and Environment Variables

The following options apply only to `read`, `find`, and `edit`. They must be written after the subcommand and may come before or after the file name. For example, `fingerpost read --format text handbook.en.md 265` reads line 265 as plain text. `prompt` does not accept these options and does not read the corresponding environment variables.

| Option | Environment variable | Default behavior |
|---|---|---|
| `--encoding NAME` | None | Detects the file encoding automatically |
| `--format FORMAT` | None | Determines the format from the file extension |
| `-l, --limit N` | `FINGERPOST_LIMIT` | Output is not limited; `0` also means unlimited |
| `--threads N` | `FINGERPOST_THREADS` | Selects the number of threads automatically; `0` also means automatic |

Command-line options take precedence over environment variables. The program does not read configuration files or `.env`.

### 3.3 Files and Read Targets

The `@file` record shows only the file name. Call errors show the supplied path with `/` for path separators and the same control character escaping as labels. On Unix, a backslash in a file name is not a separator and stays unchanged.

Multiple targets can follow the file name of `read`. Each target is resolved in the following order:

1. Line number: accepts a single line, a closed range, a comma-separated list, and `file:line`, for example `265`, `263-280`, and `265,267`.
2. Fingerprint: a target that starts with `fp=` is decoded only as a fingerprint. A target that has no prefix and no whitespace and splits at uppercase letters into at least 12 segments reports a fingerprint error if decoding fails. Even if a valid fingerprint finds no section, it is not then looked up as a heading.
3. Heading: any other target is matched by heading text or path.

Everything from `fp=` to the end of a record line can also be copied and passed as one argument. Parsing skips the `state=`, `parent=`, and `path=` fields; the remaining heading label must match the target section.

### 3.4 Headings and Section Scope

Headings are matched in the following order. Once a match is found, later methods are not tried:

1. The original text, including heading markers, is identical.
2. The text is the same after removing markers, applying NFKC normalization, converting to lowercase, and collapsing whitespace.
3. All words in the query appear, without cutting into the middle of an ASCII word.

Leading `#` characters in a heading give the level to match preferentially, and `A > B` denotes a heading path. Plain text has no headings; search by content or read by line instead.

- `read`: if one heading matches multiple sections and their original text totals more than 8 KiB, only the candidate sections are listed.
- `find` and `edit`: `--section` is parsed as a fingerprint first, and then heading matching is tried. After excluding subsections already contained in other matched sections, exactly one section must remain.

### 3.5 Search Patterns

By default, `find` is case-sensitive and matches literally. A run of whitespace in a pattern can match spaces, tabs, and at most one line break with its indentation. It does not cross blank lines, and neither side of the line break may be a heading, a code fence marker, or a table row.

- `-i` ignores case.
- `-r` parses all patterns with Rust `regex` syntax.
- `-w` restricts matching to whole words; a run of consecutive Chinese characters counts as one word.

### 3.6 Pairing of Edit Options

`--old` and `--new` appear in pairs; an empty `--new` means deletion. `--section`, `--all`, and `--end` each apply only to their corresponding edit.

- Single edit: the scoping options can be placed before, between, or after this pair of arguments.
- Multiple edits: a scoping option between a pair of `--old` and `--new` applies to that edit; any other scoping option applies to the first `--old` after it. The Nth occurrence of each scoping option must correspond to the Nth edit. For example, when only one edit needs `--section`, that edit must be placed first.
- `--all` and `--end` cannot both be used on the same edit.

## 4 Output Format

Default output consists of `@` record lines and original text lines. The number of body lines in `read` and `edit` is determined by the line numbers in `@text` or in the preceding record; additional unchanged neighboring lines are marked with `N- `. Do not treat body lines that start with `@` as records.

The body of `find` is not preceded by `@text`. To distinguish lines individually, add `-n`: hit lines start with `N: `, and context starts with `N- `.

### 4.1 Records and Truncation

- Heading path: when the body starts with a unique heading, the heading is not repeated. Outside the outline, a duplicate heading is extended upward to the shortest heading path that locates it uniquely. If ambiguity remains, it is marked `path=ambiguous`, and a label that could point to another section or be taken for a field is omitted.
- Label escaping: line feeds and carriage returns are written as `\n` and `\r`, tabs are kept, and other control characters are written as three-digit octal `\ddd`. A `@block` label in the outline is cut to 40 columns and followed by `…`.
- Brief output: `read -b` omits ordinary records and fingerprints when retrieving original text by heading or line number. `find -b` omits section labels and context. Both keep the business failure record `@error` and the omission notice `@more`.
- Byte budget: counted in UTF-8 bytes actually output, including records, line numbers, and line breaks. Output is truncated by line, and at least the first body line is kept. The `@more` added by truncation and the `@more section` produced by `--depth` do not count toward the budget.
- Retained records: `@error`, the `@similar` immediately following it, `@replaced`, and the `@section` returned after editing with a fingerprint are output even when they exceed the budget. The actual output may therefore exceed the number of bytes specified by `--limit`.
- Line number summary: after `@more` and `@replaced` merge adjacent line numbers, if at least two ranges remain between the first 64 ranges and the last range, the middle part can be abbreviated as `,…,`, with `hits=N next=M` appended at the end.

### 4.2 Record Grammar

```
record  = "@" kind object? lines? field* label? tail?
kind    = "file" | "section" | "block" | "lines" | "pattern" | "text"
        | "edited" | "saved" | "removed" | "replaced" | "write" | "more" | "error" | "similar"
object  = SP ( "section" | "text" | "lines" | "pattern" | "old" | "end" | "fingerprint" | "new" )
lines   = SP item ( "," item )* summary?
item    = INT | INT "-" INT
summary = ",…," item SP "hits=" INT SP "next=" INT
field   = SP "edit=" INT ( "," INT )*
        | SP "applied=" INT SP "of=" INT
        | SP "kind=" "whitespace"
        | SP "hits=" INT
        | SP "count=" INT
        | SP "remaining=" INT
        | SP "bytes=" INT
        | SP "sections=" INT SP "blocks=" INT
        | SP ( "encoding=" | "newline=" ) WORD
        | SP "fp=" WORD
        | SP "state=" ( "same" | "moved" | "changed" )
        | SP "parent=" "different"
        | SP "shift=" "-"? INT
        | SP "loose"
        | SP "path=ambiguous"
label   = SP TEXT
tail    = SP "not found" ( SP "in" SP TEXT )? ( ":" SP TEXT )? | SP "not unique" | SP "not valid" ( ":" SP TEXT )?
        | SP "changed since its fingerprint;" SP TEXT
        | SP match ( SP "seen=" item ( "," item )* )?
        | SP "different case: lines=" item ( "," item )*
match   = "match=inline" | "match=wrapped"
        | "match=inline lines=" starts SP "match=wrapped lines=" starts
starts  = item ( "," item )* ",…"?
```

`field` entries appear in the order listed above, at most one of each kind. For mixed hits, each `lines=` lists at most 40 lines and ends with `,…` if there are more.

## 5 Output of Each Command

### 5.1 Outline (`read` without Targets)

The default outline expands to the first level at which multiple headings appear and summarizes the unlisted sections and blocks at the end. When `--depth N` is specified, the outline expands to that depth, and omitted lower-level sections are marked as `@more section` in their original positions. An empty file outputs only `@file bytes=0 <file name>`.

For example, when the budget is only enough to list the block before the document title and the title itself, 15 sections remain unexpanded:

```console
$ fingerpost read tests/fixtures/handbook.en.md -l 165
@file 1-361 bytes=27958 handbook.en.md
@block 1-3 bytes=329 🧭 Terminal Handbook (Original test …
@section 5-361 bytes=27628 # Terminal Handbook
@more sections=15 blocks=0
```

### 5.2 `find`

`find` first lists the match results of each pattern, then outputs the body grouped by the smallest section containing the hit lines. The same line is output only once. Omitted ranges and the whole-section content requested by `--whole` come last. For example:

```console
$ fingerpost find -n tests/fixtures/handbook.en.md 'error code'
@pattern hits=1 error code match=inline
@section 263-280 ## Common One-Line Commands
265: - To list the top ten error codes by frequency, filter, sort, and count on one line: `sort errors.log | uniq -c | sort -rn | head -n 10`.
```

- `hits` counts distinct starting lines of matches. When one line has multiple matches, `count` additionally gives the total number of matches. `match` distinguishes inline matches from matches that span lines, and `seen` lists lines already output for earlier patterns.
- When a single pattern hits no more than 5 starting lines, the text unit containing each hit line is returned as well. If the unit exceeds 8 lines, only 1 line before and 1 line after are included. When the budget is insufficient, context is omitted first, and the patterns take turns outputting new hit lines.
- Each pattern outputs at most 40 lines of hit body text. The remaining hits are summarized by section in at most 15 `@more section` records, and the rest are merged into `@more text`. Patterns whose hit lines could not be output are indicated with `@more pattern`.
- When there is no match, `@error pattern hits=0 … not found` is output. If the pattern would match literally only after removing the `\` before punctuation, the corresponding line numbers are given as a hint. If only the case differs and `-i` is not enabled, `@similar pattern different case: lines=…` is appended.
- `--section` limits the search to one section and its subsections. A fingerprint here is used only for locating; whether the content has changed is not checked. `--whole` returns the hit sections by the rules of `read` and shares the output budget with the search results.

### 5.3 `read`

Output follows the order of the request. In default mode, a section with a heading that is read in full is given with its fingerprint; the same applies when a read by lines covers exactly the whole section.

For example, take this section from the running example: "Common One-Line Commands". Limit the budget to 230 bytes and observe which lines are not returned:

```console
$ fingerpost read tests/fixtures/handbook.en.md 'one-line commands' -l 230
@section 263-280
@text 263-266
## Common One-Line Commands

- To list the top ten error codes by frequency, filter, sort, and count on one line: `sort errors.log | uniq -c | sort -rn | head -n 10`.

@more text 267-280
```

When the remaining body is needed, run `fingerpost read tests/fixtures/handbook.en.md 267-280`. To obtain the fingerprint of the whole section, remove `-l 230` and read by heading again, making sure that no other budget limit applies.

- When a parent section and its subsection are requested together, the subsection is not repeated if the parent has been output in full. When the budget is insufficient, the parent's own body is output first, and the remaining budget is then used for the specified subsections. Other direct subsections are marked as `@more section`.
- When a heading is not found, `@error section <original string> not found` is output, followed by at most 3 `@similar section` records (with a Ratcliff/Obershelp similarity of at least 0.5). When a fingerprint fails to decode, `@error fingerprint <original string> not valid: <reason>` is output.
- If any heading or valid fingerprint fails to locate a section, the outline is appended once after the results of all targets. The outline budget is the smaller of the remaining bytes and 8 KiB.

### 5.4 Checking by Fingerprint

Run `fingerpost read tests/fixtures/handbook.en.md 'one-line commands'`, then pass `fp=` from the first line, together with the complete word string after it, back to `read`. If the file has not changed, the check result is a single line:

```console
$ fingerpost read tests/fixtures/handbook.en.md fp=AclDavidSansFireNatureVectorsMeetDetailsLangMediumVoidDung
@section 263-280 state=same ## Common One-Line Commands
```

- `state=same`: the section's content and position are unchanged; the fingerprint is not output again. If the parent heading has changed, `parent=different` is added.
- `state=moved`: the section's content is unchanged, but its position has changed. Only one section record is output, containing the new line numbers and the new fingerprint. `--brief` omits the new fingerprint.
- `state=changed`: the new line numbers and the new fingerprint are written. A short section is returned whole; for a long section, `@block … state=changed` is returned preferentially, and the whole section is returned when the range cannot be narrowed. When the budget allows, a block output in full is accompanied by one unchanged non-blank neighboring line before and one after, prefixed with `N- `.
- If the same batch of requests has already output the whole section, the body is not repeated. `--brief` gives only the state and block records, without the body.
- When the candidates are not unique, `@error section <original lines> not unique` and all candidates are output, without the outline. When there is no candidate, `@error section <original lines> not found` is output with the outline.

### 5.5 `edit`

All edits in a batch are based on the file as it was before editing, and replacement ranges must not overlap. If any edit fails, nothing in the batch is written.

#### Matching the Original Text

1. Literal matching, after normalizing CRLF to LF. `--all` uses only this step and allows multiple matches; neither the original text nor the new text may contain a line break.
2. When a match is possible only by relaxing whitespace, nothing is written. `@error old <lines> kind=whitespace not found` and the exact original text in the file are returned.
3. If every line has an `N:`, `N: `, or `N- ` prefix, literal matching is tried again after removing the prefixes. On success, the result is marked `loose`. The new text must have prefixes on all lines or on none; otherwise `@error new not valid: line labels on some lines only` is reported.

#### Scope and Write Conditions

`--section` must locate exactly one section. When a fingerprint limits the scope, writing is allowed only if the check result is `same` or `moved`; otherwise the check result is returned.

With `--end`, the replacement range runs from the start of `--old` to the end of the uniquely matching `--end` after it, both inclusive. This kind of replacement requires a section fingerprint. If no fingerprint is provided, the program writes nothing; instead, it returns the current fingerprint with `@section` and marks the original text to be replaced with `@lines`.

#### Example: Original Text Differs Only in Whitespace

`--old` has two spaces between `head` and `-n`, while the file has only one. The command returns the original text in the file, exits with code `1`, and writes nothing:

```console
$ demo=$(mktemp -d) && cp tests/fixtures/handbook.en.md "$demo/handbook.en.md" &&
  fingerpost edit "$demo/handbook.en.md" --old 'head  -n 10' --new 'head -n 5'
@error old 265 kind=whitespace not found
@lines 265 ## Common One-Line Commands
@text
- To list the top ten error codes by frequency, filter, sort, and count on one line: `sort errors.log | uniq -c | sort -rn | head -n 10`.
```

#### Example: Two Replacements on One Line

In a new temporary copy, one line of explanation and one blank line are added at the start of the file, so the target line moves from line 265 to line 267. Both replacements use the section fingerprint from before the shift, and one space is kept between `head` and `-n` as in the original text:

```console
$ demo=$(mktemp -d) && file="$demo/handbook.en.md" &&
  { printf '> New handbook\n\n'; cat tests/fixtures/handbook.en.md; } > "$file" &&
  section='fp=AclDavidSansFireNatureVectorsMeetDetailsLangMediumVoidDung' &&
  fingerpost edit "$file" \
    --section "$section" --old 'top ten error codes' --new 'top five error codes' \
    --section "$section" --old 'head -n 10' --new 'head -n 5'
@edited 267 edit=1,2 shift=0 ## Common One-Line Commands
@saved
@text
- To list the top five error codes by frequency, filter, sort, and count on one line: `sort errors.log | uniq -c | sort -rn | head -n 5`.
@section 265-282 fp=FeaturesFreedomAppsHipBasedForkMeetRadiusCloudBagDotsStick ## Common One-Line Commands
```

`edit=1,2` means that both edits fall on the same line. `shift=0` means that this batch of replacements did not change subsequent line numbers; it does not count the two lines inserted before the operation began.

#### Example: Section Already Changed

In the same session, go on to run `fingerpost edit "$file" --section "$section" --old 'errors.log' --new 'api-errors.log'`. `$section` is still the old fingerprint. Even though the file name can still be matched, the command returns `@error section`, `state=changed`, and the current original text, with exit code `1`.

First compare against the current body to confirm that the edit still applies, then retry with the new fingerprint and the exact original text. Removing the fingerprint skips the check of the section content.

#### Results and Errors

- `@replaced` for `--all` comes first and contains `count`, `remaining`, and `shift=0`, without the body. Adjacent edits are merged for display, and whole-line deletions use `@removed`.
- Ordinary edits are echoed with `@edited`, `@saved`, and `@text`. When the budget allows, up to 6 lines are written in full; longer runs show the first 2 and last 2 lines and `@more text`. After the first run, a cumulative body budget of 2 KiB also applies. A passage replacement also includes one unchanged non-blank neighboring line before and one after, along with any blank lines in between.
- On a business failure, multiple edits first write `@write applied=0 of=N`, then `@error` for each failed item. When the original text is not found, at most one approximate passage is given; when it is not unique or matches only outside the section, at most five candidates are given. Approximate results are for retrying only.
- The new text keeps the original encoding and the line break style of the line it is on. Nothing is written if the new text cannot be encoded, the target original text cannot be decoded, or the file would exceed 16,777,215 lines after the edit. The file is verified again before writing back; if a concurrent modification is detected, `run again` is reported (exit code 2).

## 6 Exit Codes and Call Errors

- `0`: success. A check that finds a change or a move also counts as success. Help, version, and a pipe closed downstream also return `0`.
- `1`: business failure. Find and read keep the successful results of the same batch, while edit writes nothing in the batch.
- `2`: call error. If `file '…' was edited, but output may be incomplete` is reported, the file has been modified and only the echo failed. Check the file before retrying to avoid writing twice.
- `101`: Rust's default panic exit code.

A call error starts with `error: <message>`. If there are underlying causes, a blank line is followed by `Caused by:` and then the causes one by one, each line indented by 4 spaces. `-v` is not required.

The command line checks usage and the encoding and format names before opening the file. Other arguments are validated before scanning. In the table below, `…` stands for the path as passed in.

| Situation | Message after `error:` |
|---|---|
| The file cannot be opened | `cannot open file '…'` |
| The path does not point to a regular file | `path '…' is not a regular file` |
| Reading fails | `cannot read file '…'` |
| The file header matches a known binary format | `file '…' is binary (<kind>); convert it to text first` |
| The first 8 KiB contain a disallowed control character | `file '…' is binary` |
| More than 16,777,215 lines | `file '…' has more than 16777215 lines` |
| A file change is detected during reading or before writing back | `file '…' changed while reading; run again` |
| A NUL is encountered after the first 8 KiB during an edit | `cannot write file '…': binary data after the first 8192 bytes` |
| The file cannot be opened for writing | `cannot open file '…' for writing` |
| A temporary file cannot be created in the same directory | `cannot create temporary file beside '…'` |
| Writing back fails | `cannot write file '…'` |

## 7 MCP Server

`fingerpost-mcp` provides three tools to coding agents over standard input and output (stdio). Standard output is used only for protocol messages.

### 7.1 Tools and Their Command-Line Counterparts

| Tool | Corresponding command | Tool behavior |
|---|---|---|
| `doc_read` | `read` | The body has no line numbers by default; returns the outline when no target is given and checks the section when a fingerprint is passed |
| `doc_find` | `find -n` | Always shows line numbers; supports `section`, `regex`, and `whole` |
| `doc_edit` | `edit` | Edits in batches through the `edits` array; edit requests for the same path within one process run one after another |

### 7.2 Parameters

All tools require `path`, whose value is a non-empty absolute file path. Only the other parameters of each tool are listed below; `?` means optional.

- `doc_read`: `sections?: string[]` accepts heading keywords, heading paths, or complete fingerprints. `lines?: [int, int][]` accepts line ranges that start from 1 and include both ends. For example, reading line 265 is written as `[[265, 265]]`. An invalid range returns `@error lines … not valid`.
- `doc_find`: `patterns: string[]` gives the search patterns. `section?: string` can limit the search to a section, `regex?: bool` enables regular expressions, and `whole?: bool` requests complete sections.
- `doc_edit`: `edits` is an array of edits, each in the format `{ section?: string, old: string, new: string, all?: bool, end?: string }`.

A single tool call does not accept parameters corresponding to `--encoding`, `--format`, `-b`, `-d`, `-i`, `-w`, or `-l`.

### 7.3 Annotations and Input Validation

| Tool | `readOnlyHint` | `destructiveHint` | `idempotentHint` | `openWorldHint` |
|---|---|---|---|---|
| `doc_read`, `doc_find` | `true` | `false` | `true` | `false` |
| `doc_edit` | `false` | `true` | `false` | `false` |

The input schemas of all three tools set `additionalProperties: false`. Clients should pass arguments according to the schema. For compatibility with existing calls, the server also handles the following forms:

- The top-level `description` and `mcpDetails` added by clients are ignored.
- `doc_read.lines` also accepts a single range `[263, 280]`, the string `"265"` or `"263-280"`, and the string array `["263-280"]`.
- When `doc_read.section` is a string, it is appended to `sections`.
- When `doc_find.regex` is a string and `patterns` is empty, that string is used as the only regular expression.

If the arguments still cannot be deserialized, `rmcp` returns `isError: true`.

### 7.4 Tool Results

A result contains the text `content` and `isError`, and does not contain `structuredContent`. On a business failure, `isError` is still `false`, and the caller should check the text for `@error`. On a call error or an argument validation failure, `isError` is `true`.

- Empty path: `error: path cannot be empty`.
- Relative path: `error: path must be absolute`.
- The worker thread of `doc_edit` exits abnormally and the write result cannot be confirmed: `error: write outcome unknown; verify before retrying`. Check the file before retrying.

### 7.5 Server Process

At startup, the server's output budget can be set with `-l` or `--limit`; the default is 32,768 bytes, and `0` means unlimited. `--threads` sets the number of threads, and `-v` or `--verbose` enables diagnostics. The budget and the number of threads can also be set through `FINGERPOST_LIMIT` and `FINGERPOST_THREADS`.

The server detects the encoding automatically and selects the format by file extension. `doc_read` and `doc_find` can run concurrently, while `doc_edit` calls queue by target path. The server reports the name `fingerpost-mcp` and the same version as the Cargo package.

### 7.6 Description Principles

The handshake explains the scope of the tools, how to discover them, and the parameter names. Each tool's description explains only its own behavior and when content already read can be reused. Parameter formats are given by the description of each field.

### 7.7 The Three Descriptions

The handshake is the body of `instructions`, which is 167 tokens as counted with `o200k_base` of tiktoken 0.14.0. The three texts below are the description bodies that the server currently gives to the agent; counted the same way, `doc_find` is 34 tokens, `doc_read` 79, and `doc_edit` 131.

`doc_find`:

```
Find patterns in one document. Hits are grouped by the smallest section: N: marks a hit, N- nearby text. hits=0 means no match in scope.
```

`doc_read`:

```
Read sections by heading, line ranges, or both, all in one call; omit all targets for the outline. Put fp= values from earlier output in sections to check them: state=same, or state=moved (only its lines shifted), means the text you have is unchanged, so it is not printed and needs no reread; state=changed prints it with a new fp=.
```

`doc_edit`:

```
Replace exact passages in one document, all or none: if any old fails to match, nothing is written and the current text is shown to copy. If you already have the exact text, edit without reading; batch edits in one call. To replace a passage of many lines, give its first line in old, its last in end, and its section's fp= in section instead of copying it whole. An fp= in section needs no check first: if its section changed, nothing is written; if it only moved, the edit applies. Text after @saved is the file as saved; do not reread (@replaced: lines only).
```

### 7.8 Server Instructions

The `instructions` in the `initialize` result are given to the agent verbatim (716 bytes in total, kept in sync with the number of tools and the parameter names in `tools/list`):

```
fingerpost reads and edits long Markdown documents by section; use other tools for code or config.
If you know words of the heading, call doc_read with them directly; use doc_find only to locate a phrase.
Edit these documents only with doc_edit, not the host's edit tool. Copy fp= values exactly, and take old from the latest printed text.
Looking up this server once (no tool name) returns all 3 tool schemas; do not look up each tool.
The tools stay available for the whole session; do not look them up again in later turns or for other files.
Arguments: doc_read{path, sections[], lines[]}; doc_find{path, section, patterns[], regex, whole}; doc_edit{path, edits[{section, old, new, all, end}]}; path is absolute.
```

## 8 When to Use Fingerprints

- Preparing to edit a section already read: pass the complete fingerprint to `edit --section` or to the `section` parameter of `doc_edit`. The content is checked during the edit, so no separate check is needed first.
- Across sessions or in a task handoff: pass both the file path and the fingerprint. If the recipient does not have the original text, it should read by heading. When only a fingerprint is passed for checking, an unchanged section does not return its body.
- Continuing to edit the same section: use the new fingerprint returned by the last successful edit. If there is no new fingerprint, locate the target again.

## 9 Limitations

- Files: only one regular file is processed at a time, and `docs/en-US/*.md` is not expanded. MCP requires an absolute path and does not accept a relative path such as `handbook.en.md`.
- Formats: headings are recognized only in Markdown. Other formats are treated as plain text; a file with only CR and no LF is read as one line.
- Binary: the check at the start of the file cannot rule out binary data later in the file. When a NUL is encountered only after the first 8 KiB, reading stops at that line.
- Regular expressions: `-r` does not support backreferences or lookaround assertions, for example `(?<=foo)bar`.
- Editing: `old` is original text, not a line number. Passing `265` searches for the characters `265`. With multiple edits, `--section`, `--all`, and `--end` can each be specified only consecutively starting from the first edit; for more flexible combinations, make separate calls or use `doc_edit`.
- Fingerprints: when a section shorter than 4,096 bytes changes, the whole section is returned without a line-by-line diff. Old fingerprints may become invalid after an upgrade; in that case, read again by heading.
