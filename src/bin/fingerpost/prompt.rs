// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Vendor-neutral agent instructions for using the `fingerpost` CLI, printed to standard output
//! either as a plain Markdown section (for `AGENTS.md`, `CLAUDE.md`, or system prompts) or as an
//! open Agent Skills `SKILL.md` document.

use std::fmt;

/// Minimal open Agent Skills YAML frontmatter: only `name` and `description`, with no
/// client-specific fields.
const SKILL_FRONTMATTER: &str = "\
---
name: fingerpost
description: Read, search, verify, and edit long Markdown documents by section and fingerprint via the fingerpost CLI. Use when working with long Markdown documents instead of generic file-reading, grep, or line-based edit tools.
---

";

/// Core instructions shared by plain Markdown and `SKILL.md` outputs.
const PROMPT_BODY: &str = "\
Use the `fingerpost` CLI to read, search, and edit long Markdown documents by section and fingerprint. Use other tools for code, config, or creating new files.

- **Read & check** (`fingerpost read <FILE> [TARGET...]`): omit targets for the outline. If you know words of the heading, call `read` directly—pass headings (`\"## Heading\"`, `\"A > B\"`), line ranges (`77-205`), or earlier `fp=` values as positional targets (no `--section`), all in one call. Passing `fp=` checks it: `state=same` or `state=moved` means your text is unchanged—do not reread; `state=changed` prints updated blocks with a new `fp=`. Useful flags: `-d/--depth <N>`, `-n`, `-b`, `-l/--limit <BYTES>`.
- **Find** (`fingerpost find <FILE> <PATTERN>...`): use only to locate a phrase or regex (`-r`) when you do not know the heading. Hits are grouped by smallest section. Useful flags: `--section <HEADING|fp=...>`, `--whole`, `-n`, `-i`, `-w`, `-b`, `-l/--limit <BYTES>`.
- **Edit** (`fingerpost edit <FILE> --old <OLD> --new <NEW> [...]`): edit long Markdown documents only with `fingerpost edit`, all or none; batch multiple edits in one call (when batching, put `--section` / `--all` / `--end` edits first, before or between that edit's `--old` and `--new`). Copy `fp=` values exactly and take `--old` from the latest printed text. Scope with `--section <HEADING|fp=...>`, or replace every single-line occurrence with `--all`. To replace a long passage without copying it whole, pass its first line in `--old`, its last line in `--end`, and its section's `fp=` in `--section`. An `fp=` in `--section` needs no check first: if the section changed nothing is written; if it only moved the edit applies. Text after `@saved` is the file as saved—do not reread (`@replaced` confirms writes without echo); if any `--old` misses, nothing is written and current text is shown to copy.
- Run `fingerpost <COMMAND> --help` for full flag details.
";

/// Writes the CLI agent instructions into `out`.
///
/// With `skill == false`, writes a `## fingerpost` Markdown section suitable for appending to
/// `AGENTS.md` or another prompt file. With `skill == true`, prepends open Agent Skills
/// `SKILL.md` frontmatter (`name` and `description` only) and uses `# fingerpost`.
///
/// # Errors
///
/// Returns whatever [`fmt::Error`] `out` returns.
pub fn write_into<W: fmt::Write + ?Sized>(out: &mut W, skill: bool) -> fmt::Result {
    if skill {
        out.write_str(SKILL_FRONTMATTER)?;
        out.write_str("# fingerpost\n\n")?;
    } else {
        out.write_str("## fingerpost\n\n")?;
    }
    out.write_str(PROMPT_BODY)
}

#[cfg(test)]
mod tests {
    use super::{PROMPT_BODY, SKILL_FRONTMATTER, write_into};

    #[test]
    fn plain_prompt_writes_appendable_markdown_without_frontmatter() {
        let mut rendered = String::new();
        write_into(&mut rendered, false).unwrap();
        assert!(rendered.starts_with("## fingerpost\n\n"));
        assert!(!rendered.starts_with("---\n"));
        assert!(rendered.ends_with(PROMPT_BODY));
        assert!(rendered.ends_with('\n'));
    }

    #[test]
    fn skill_prompt_writes_minimal_vendor_neutral_frontmatter() {
        let mut rendered = String::new();
        write_into(&mut rendered, true).unwrap();
        assert!(rendered.starts_with(SKILL_FRONTMATTER));
        assert!(rendered.contains("\n# fingerpost\n\n"));
        assert!(rendered.ends_with(PROMPT_BODY));
        let frontmatter = rendered
            .strip_prefix("---\n")
            .and_then(|rest| rest.split_once("\n---\n"))
            .map(|(yaml, _)| yaml)
            .unwrap();
        let keys: Vec<&str> = frontmatter
            .lines()
            .filter_map(|line| line.split_once(':').map(|(key, _)| key.trim()))
            .collect();
        assert_eq!(keys, ["name", "description"]);
    }

    #[test]
    fn prompt_text_stays_vendor_neutral_and_covers_all_document_commands() {
        let mut skill_text = String::new();
        write_into(&mut skill_text, true).unwrap();
        let lower = skill_text.to_ascii_lowercase();
        for vendor in ["cursor", "claude", "codex", "copilot", "gemini", "windsurf"] {
            assert!(!lower.contains(vendor), "unexpected client name: {vendor}");
        }
        for required in [
            "fingerpost read",
            "fingerpost find",
            "fingerpost edit",
            "--section",
            "--old",
            "--new",
            "--end",
            "--all",
            "fp=",
            "@saved",
        ] {
            assert!(skill_text.contains(required), "missing {required}");
        }
    }
}
