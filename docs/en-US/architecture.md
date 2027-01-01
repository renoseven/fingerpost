[简体中文](../zh-CN/architecture.md)

# fingerpost Architecture and Implementation

The CLI and the MCP server share a single Rust library. Written for contributors, this document describes module responsibilities, the execution flow of a single call, and the checks performed before writing back to a file. It does not define CLI syntax or protocol fields.

## Running Example

Search for "error code" in `tests/fixtures/handbook.en.md`, read the "Common One-Line Commands" section, and use the section fingerprint to change the count from top ten to top five. Because the description and the command are on the same line, both must be replaced together.

Two checks run before writing back: has the target section changed since the last read, and has the file changed again during this edit?

## 1 Package and Entry Points

The repository contains a single Cargo package using the Rust 2024 edition with a minimum supported Rust version of 1.89. `src/lib.rs` checks at compile time that `usize` is 64-bit. Both the `cli` and `mcp` features are enabled by default, and either binary can also be built on its own.

| Location | Responsibility |
|---|---|
| `src/bin/fingerpost/` | Parses CLI arguments, writes output and diagnostics, selects exit codes, and generates `prompt` instructions |
| `src/bin/fingerpost-mcp/` | Handles stdio messages, validates arguments, dispatches tool calls, and queues writes by path |
| `src/lib.rs` | Creates shared resources, opens documents, and exports the library API |

External compatibility is governed by CLI behavior and the MCP protocol. The Rust API serves the two entry points, tests, and benchmarks.

## 2 Module Dependencies

Arrows point from callers to the modules they depend on. `fs` wraps operating-system file operations only and does not depend on the document model or `base`.

```mermaid
flowchart TB
  CLI[CLI] --> API[Fingerpost]
  MCP[MCP server] --> API
  API --> D[document]
  API --> FS[fs]
  D --> FS
  D --> B[base / error]
```

| Layer | Location | Responsibility |
|---:|---|---|
| 3 | `src/lib.rs` | Composes file operations and document processing |
| 2 | `src/document/` | Detects format, builds section structure, and matches, reads, and modifies source text |
| 1 | `src/fs/` | File identity, metadata, locks, and temporary files; returns `io::Error` |
| 0 | `src/base/`, `src/error.rs`, `src/logger.rs` | Coordinates, hashing, resource pools, errors, and logging |

Inside `src/document/`, modules are organized by responsibility:

- Heading recognition, encoding, and chunking: `format`, `encoding`, `chunk`.
- Section boundaries and heading paths: `layout`. `matcher` matches headings through `HeadingTable`, and `output` uses the same table to generate paths for subsequent queries. Both share matching rules without depending on each other.
- Verifying prior content and matching text: `fingerprint`, `matcher`.
- Finding, reading, and editing: `search`, `selection`, `edit`. `output` handles result formatting, and `splice` handles writing back.

## 3 Library API

`Fingerpost::open` automatically detects encoding and selects the format by extension. To specify an encoding or format explicitly, pass `DocumentOptions` to `open_with`. Both methods return a `Document` on success. In addition to their own options, the operations below accept `RenderOptions` to control the output budget and format.

| Operation | Options | Result Type in `Ok` |
|---|---|---|
| `Document::find` | `FindOptions` | `DocumentOccurrences` |
| `Document::read` | `ReadOptions` | `DocumentContent` |
| `Document::edit` | `EditOptions` | `DocumentEdit` |

`Ok` indicates that the call completed, not that every target matched. Business failures such as ambiguous targets are stored in the result value and can be checked with `has_failures()`. The result already contains the source text to emit, supports computing output length, and renders via `Display`.

Call errors such as failing to open a file are returned via `Err(Error)` and formatted by `error::ErrorChain`. The logging subscriber installed by `logger::install` writes diagnostics to stderr.

## 4 From Open to Write-Back

### 4.1 How a Find Call Returns Full Sections

For example, take this section from the running example: "Common One-Line Commands". The caller searches for "error code" and also requests the matched sections. To trace this call, start at `Document::find` in `src/document.rs`.

1. Both entry points open the file through `Fingerpost` and convert CLI flags or MCP arguments into `FindOptions` and `RenderOptions`.
2. `Document::find` combines the file reader, format, and resource pools into a `DocumentView`. `Searcher` finds matching positions, and `FindComposer` groups matching lines by section.
3. If the caller requests full sections, `Searcher` retains the `Layout` from this scan. `read_found_sections` determines which sections correspond to the selected hits, and `ReadComposer` reads their bodies using the remaining budget.
4. `DocumentOccurrences` contains both the search results and the read sections. The CLI writes the result to stdout, and the MCP server returns it as text.

What gets reused here is structural information from the same call. On a later edit with a section fingerprint, the library inspects the file again rather than reusing offsets from the earlier find.

### 4.2 Opening and Detection

The library validates the encoding and format names first, then opens the file, reads file identity and timestamps, and rejects non-regular files. On Unix, it uses `O_NONBLOCK` to avoid blocking on a named pipe before checking the file type.

The document layer first rules out known binary formats, then chooses a decoder based on any specified encoding, BOM, null-byte distribution, and UTF-8 validation. If the encoding is still uncertain, it samples the file with `chardetng`. After decoding, it inspects leading control characters.

### 4.3 Why Positional Reads

If an external process truncates the file during a scan, accessing an `mmap` mapping beyond the new end of file can terminate the process. With positional reads, the library can handle reading fewer bytes than expected as an error, and worker threads do not need to coordinate a shared file cursor.

`Layout` stores headings, line offsets, and line kinds rather than the full text. As a result, even if a search matches many lines, all text chunks do not have to remain in memory after the scan finishes. The trade-off is that emitting body text may require reading the matched bytes again. `ScanPlan` determines whether rolling hashes, output byte counts, or chunk checksums are also needed.

`Budget` selects the lines to return by UTF-8 output byte count, then fetches the corresponding source text positionally. When only verifying unchanged sections, there is no need to read back body text for output once their status is determined.

### 4.4 Boundaries of Parallel Scanning

When a file spans multiple chunks, more than one worker thread is available, and chunks can be decoded independently, the library splits along newline boundaries and scans chunks in parallel. Stateful encodings such as ISO-2022-JP depend on prior decoder state and cannot start independently at an arbitrary chunk.

A newline is not necessarily a Markdown structural boundary. For example, a code fence may cross two chunks, so a `#` in the later chunk is not necessarily a heading. When merging results, if the state at the end of a chunk disagrees with the starting assumption of the next chunk, the library rescans locally.

When a search hits only a few lines, `SectionScanner` can build section structure only for the relevant regions. When searching and table construction happen in two separate scans, the library reconciles the two scans so it does not use stale offsets on a modified file.

### 4.5 How Two Replacements Take Effect Together

`Document::edit` calls `edit::run`, splitting an edit into prepare and commit phases. Every check that can be completed before writing runs in the prepare phase.

- During scanning, `Editor::prepare` locates both source snippets and computes file chunk checksums. Using the same `Layout`, it verifies the section fingerprint and checks whether the two replacement ranges overlap. Even on the same line, two non-overlapping ranges can be modified together.
- The prepare phase reads back the target lines, assembles the new text, and validates encoding and line counts. When a new section fingerprint must be returned, it updates the relevant structures and computes the fingerprint first. In the running example, the two replacements merge into a single echoed line.
- On a business failure, it returns `EditPreparation::Failed`. Only when preparation succeeds does it produce a `PreparedEdit`. `commit(self)` takes ownership of it and invokes `FileSplicer` to write back, guaranteeing that a prepared edit is committed at most once.

The section fingerprint and file chunk checksums cover two different time windows:

- From the previous read to the current scan, the section fingerprint checks whether the target section's content has changed. Inserting two lines at the start of the document does not affect this replacement.
- From the current scan to commit, file chunk checksums check the original bytes used to build the new file. Even if only another section changed, the commit must be aborted so a stale copy does not overwrite newer content.

### 4.6 Locking and the Commit Point

If an exclusive lock were held from the start of scanning, other writers would have to wait until matching and encoding finished. fingerpost instead builds the temporary file outside the lock and acquires the lock only for re-verification and commit. This shortens lock hold time, though the temporary file must be discarded if re-verification detects a concurrent modification.

1. `StagedReplacement` creates a temporary file in the same directory as the target file. While copying unchanged bytes it verifies checksums, inserts the new text in the original encoding, and calls `sync_data` when finished.
2. It acquires an exclusive lock on the original file and re-verifies path identity, length, checksums, and before/after timestamps. If re-verification fails, the commit is aborted and `fs::TempFile` cleans up the temporary file.
3. Once re-verification succeeds, an atomic rename replaces the target file. A successful rename completes the commit: even if echoing the result fails afterward, the file has already been updated.

Unix uses `File::lock`; Windows locks a single byte past the end of the file to avoid blocking normal reads. The MCP server also uses `PathLocks` to serialize edits to the same path. `canonicalize` is used only to produce the queue key, falling back to the original path if it fails.

## 5 Dependency Boundaries and Exceptions

- `clap` is used only in the two entry points. `rmcp`, `tokio`, `serde`, and `schemars` are used only in the MCP server.
- The encoding module wraps `encoding_rs`, `chardetng`, and `simdutf8`. The matching module uses `aho-corasick`, `regex`, and related crates. Thread pooling and hashing wrap `rayon` and `xxhash-rust`, respectively.
- Platform calls are concentrated in `src/fs/sys.rs`. `Chunk::exact_utf8` is a local `unsafe` exception: it validates the same byte slice first, then uses `from_utf8_unchecked` to avoid scanning it twice.
- 64-bit targets allow lossless conversion between `usize` and `u64`. Two private `Engine` enums in the matching module locally relax size checks on x86-64 to avoid extra heap allocation.
- The two entry points handle worker thread failures differently. The CLI keeps Rust's standard panic behavior. In the MCP server, a failed read-only task returns `TaskJoinFailed`, whereas a failed write task returns `EditOutcomeUnknown`, and the caller should inspect the file before deciding whether to retry.

## 6 Testing and Limitations

Unit tests live in the `tests` submodule of the module they exercise. `cargo test --lib --bins` runs the unit tests for the library and both binaries.

Integration tests start at `tests/main.rs` and exercise the public library API or launch the CLI and MCP server as separate processes. `cargo test --test integration` runs only these tests. `tests/mcp_schema.rs` compares the tool manifest byte for byte against `tests/expected/mcp_tools.json`, covering tool descriptions, input schemas, and annotations.

`benches/main.rs` is the entry point for the `metrics` benchmark. It checks the latency calculations before timing whole library calls and individual operations such as opening, scanning, searching, and writing files. `cargo bench --bench metrics -- --test` checks each case without collecting timing samples.

- `Fingerpost` can reuse thread pools and buffers, but it does not retain document snapshots. A long-running MCP server still reads the current contents of each file.
- In-process queuing coordinates writes only within the same server instance. File locks cannot force all external editors to follow the same commit protocol.
- The library selects output content against the budget before returning a result. Adding a new structured output format requires adjusting both content selection and byte-counting logic.
