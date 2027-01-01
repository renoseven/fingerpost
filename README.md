<div align="center">

<img src="docs/assets/fingerpost.svg" width="88" height="88" alt="">

# fingerpost

**Read and edit long Markdown documents by section.**<br>A CLI and MCP server for coding assistants.

[![Crates.io](https://img.shields.io/crates/v/fingerpost.svg)](https://crates.io/crates/fingerpost) [![Docs.rs](https://docs.rs/fingerpost/badge.svg)](https://docs.rs/fingerpost) [![Rust 1.89+](https://img.shields.io/badge/rustc-1.89%2B-orange.svg?logo=rust)](#installation) [![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**English** · [简体中文](docs/zh-CN/README.md)

[Install](#installation) · [CLI](#cli-setup) · [MCP](#mcp-setup) · [Examples](#command-line-examples) · [Benchmarks](#benchmark-results) · [Docs](#documentation)

</div>

Find a passage by text or read a section by heading. Each section has a **fingerprint** you can use to check it before editing.

- **If the section moves**, reuse the fingerprint without rereading the text.
- **If the contents change**, fingerpost rejects edits that use the old fingerprint.

## Installation

Installing with Cargo requires a 64-bit system and Rust 1.89 or later.

To install **from source**, run this command from the repository root:

```sh
cargo install --locked --path .
```

To install **from crates.io**, run:

```sh
cargo install fingerpost
```

Both commands install `fingerpost` and `fingerpost-mcp` by default. Run `fingerpost --version` to verify the installation.

<details>
<summary>Install only the CLI or the MCP server</summary>

Append one of these options to the install command:

- **CLI only:** `--no-default-features --features cli`
- **MCP only:** `--no-default-features --features mcp`

</details>

<details>
<summary>Install a prebuilt package · Linux, macOS, Windows · No Rust required</summary>

If available, download your platform’s installer from [Releases](https://github.com/renoseven/fingerpost/releases). Verify its checksum against `SHA256SUMS`. Each filename starts with `fingerpost-<version>-<target>`.

| Platform | Target | Installer |
|---|---|---|
| Linux x86-64 | `x86_64-unknown-linux-gnu` | `.deb` |
| Linux ARM64 | `aarch64-unknown-linux-gnu` | `.deb` |
| macOS on Apple silicon | `aarch64-apple-darwin` | `.pkg` |
| Windows x86-64 | `x86_64-pc-windows-msvc` | `.msi` |

- **Debian 12+ or Ubuntu 22.04+:** `sudo apt install ./<file>`
- **macOS:** `sudo installer -pkg <file> -target /`
- **Windows:** Double-click the `.msi` file.

The Windows installer doesn’t need administrator rights and adds the executables to your `PATH`. The macOS and Windows installers aren’t signed, so the system may warn you when you open them by double-clicking.

To install without an installer, or on another glibc-based Linux distribution, download the `.zip` for the same target, extract it, and add the directory containing the executables to `PATH`.

Reopen your terminal and run `fingerpost --version`.

</details>

## Integrating with a coding assistant

Choose [CLI setup](#cli-setup) if your assistant runs shell commands, or [MCP setup](#mcp-setup) to call the document tools directly.

### CLI setup

**1. Check the environment.** Run `fingerpost --version` where your assistant runs commands. For a container or remote host, install `fingerpost` there and add its directory to `PATH`. No background service is required.

**2. Add project instructions.** If your assistant reads `AGENTS.md`, run this once from the root of the target project:

```sh
fingerpost prompt >> AGENTS.md
```

`fingerpost prompt` generates usage instructions, and `>>` appends them to the file without overwriting existing content. If the file already has a `## fingerpost` section, replace that section with the new instructions.

- Claude Code: Use `CLAUDE.md` as the filename instead.
- Agent Skills: Save the output of `fingerpost prompt --skill` to `fingerpost/SKILL.md` under your skills directory.

**3. Verify the setup.** Start a new session and ask for a section by heading. Look for `fingerpost read` in the command history. In this repository, try:

> Read only the “Common One-Line Commands” section of `tests/fixtures/handbook.en.md`. What command does the handbook use to count the most common error codes?

### MCP setup

Configure your client to launch `fingerpost-mcp` over standard input and output. If the client can’t find the command, specify the absolute path to the executable.

<details>
<summary><strong>Cursor, Claude Code, Gemini CLI</strong> · JSON configuration</summary>

Use `.cursor/mcp.json` for Cursor, `.mcp.json` for Claude Code, and `~/.gemini/settings.json` for Gemini CLI. If `mcpServers` already exists, just add the `fingerpost` entry to it:

```json
{
  "mcpServers": {
    "fingerpost": { "command": "fingerpost-mcp" }
  }
}
```

</details>

<details>
<summary><strong>Codex</strong> · <code>~/.codex/config.toml</code></summary>

```toml
[mcp_servers.fingerpost]
command = "fingerpost-mcp"
```

</details>

<details>
<summary><strong>Codex, Claude Code</strong> · Command-line registration</summary>

Run the command for your client:

```sh
# Codex
codex mcp add fingerpost -- fingerpost-mcp
# Claude Code
claude mcp add --transport stdio --scope user fingerpost -- fingerpost-mcp
```

</details>

Once connected, you should see `doc_read`, `doc_find`, and `doc_edit`. These tools take absolute file paths. `doc_edit` writes to local files, so set your client’s permissions accordingly.

## Command-line examples

> Change the example to list only the 5 most common error codes. Update both the explanation and the command.

Run the steps in order in Bash at the repository root. Only a temporary copy of the [handbook](tests/fixtures/handbook.en.md) is edited.

### Finding a command in a 361-line handbook

Search for “error code” to get the matching line, its number, and its section:

```sh
fingerpost find -n tests/fixtures/handbook.en.md 'error code'
```

```text
@pattern hits=1 error code match=inline
@section 263-280 ## Common One-Line Commands
265: - To list the top ten error codes by frequency, filter, sort, and count on one line: `sort errors.log | uniq -c | sort -rn | head -n 10`.
```

Add `--whole` to get the entire section and its fingerprint in the same call. If you know the heading, you can go straight to `read`.

### Check a moved section

Read the section by heading and save the `fp=` value. Insert two lines at the beginning of the copy, then check the original fingerprint:

```sh
file=tests/fixtures/handbook.en.md
fingerpost read "$file" 'one-line commands'
section='fp=AclDavidSansFireNatureVectorsMeetDetailsLangMediumVoidDung'

demo=$(mktemp -d) && copy="$demo/handbook.en.md" &&
{ printf '> New handbook\n\n'; cat "$file"; } > "$copy"
fingerpost read -b "$copy" "$section"
```

The section moved from line 263 to line 265. Its contents haven’t changed, so the check returns just one line:

```text
@section 265-282 state=moved ## Common One-Line Commands
```

### Edit the explanation and command together

Use the original fingerprint for both replacements. `edit` checks it before writing, so the separate `read -b` check is optional:

```sh
fingerpost edit "$copy" \
  --section "$section" --old 'top ten error codes' --new 'top five error codes' \
  --section "$section" --old 'head -n 10' --new 'head -n 5'
```

Both replacements affect line 267. If either original string fails to match, fingerpost writes neither change.

### Try a stale fingerprint

Use the same pre-edit fingerprint to replace the log filename in that section:

```sh
fingerpost edit "$copy" --section "$section" --old 'errors.log' --new 'api-errors.log'
```

Although `errors.log` still matches, the section’s contents have changed. `edit` refuses to write, returns `state=changed` and the current section text, and exits with code `1`. Confirm that the edit still applies, then retry with the new fingerprint.

## Benchmark results

In Cursor, 6 models each completed the same 12 documentation tasks. The baseline used only the client’s built-in tools.

| Integration | Tool rounds | Total tokens |
|---|---:|---:|
| [CLI + `AGENTS.md`](#cli-setup) | **18.6% fewer** | **12.7% fewer** |
| [MCP](#mcp-setup) | **17.0% fewer** | **11.9% fewer** |

Each group totaled 372 user turns. All three groups passed all file checks. The [controlled experiment](docs/en-US/research.md) doesn’t establish which integration works better.

## Scope and limitations

- **Files:** Work on one existing file at a time, without a cross-file index. Read and edit Markdown by section. In plain text, read by line or find and replace text.
- **Matching:** Search with literal text or regular expressions. Replacements require exact text.
- **Other formats:** Use dedicated tools for code and configuration files. Convert PDF and DOCX to text first.
- **Output limits:** The CLI is unlimited by default. Set `--limit` after the command, as in `fingerpost read --limit 4096 README.md`. MCP defaults to 32 KiB and accepts `--limit` at startup. Both support `FINGERPOST_LIMIT`.

## Documentation

| Guide | What it covers |
|---|---|
| [CLI and MCP specification](docs/en-US/specification.md) | Arguments, output, exit codes, and error recovery |
| [Design](docs/en-US/design.md) | Section addressing, rereads, and unintended edits |
| [Fingerprint algorithm](docs/en-US/fingerprint.md) | How fingerpost locates moved sections and detects changes |
| [Architecture and implementation](docs/en-US/architecture.md) | From scanning a file to committing changes |
| [Experiments and evaluation](docs/en-US/research.md) | Tasks, samples, metrics, and scope |

## Building and testing

Run from the repository root:

```sh
cargo build --locked --release
cargo test --locked
```

Before submitting a patch, read the [contributing guide](CONTRIBUTING.md) ([简体中文](docs/zh-CN/CONTRIBUTING.md)) and review the [Rust checks and tests](.github/workflows/check-and-test-code.yml).

## License

Choose either [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE) · [Third-party licenses](THIRD-PARTY-LICENSES.md)
