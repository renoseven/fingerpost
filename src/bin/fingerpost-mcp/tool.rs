// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! How the three tools run: the tool functions, each opening its document through the shared
//! `Fingerpost`, and the text a result is written into.

use std::fmt;
use std::path::Path;

use fingerpost::error::{ChecksumError, Error};
use fingerpost::{
    Document, DocumentEdit, EditOptions, FindOptions, Fingerpost, ReadOptions, RenderOptions,
};

use crate::error::ToolError;
use crate::input::{EditSpec, FindInput, ReadInput};
use crate::locks::LockedTarget;

/// How `doc_find` runs: build the options, open the document, call the library, and
/// write the result in the default style, with line numbers as `find -n` writes them.
///
/// # Errors
///
/// A failure to open the document, parse the arguments, or run the library
/// method returns a `ToolError` around the library error.
pub fn doc_find(
    path: &Path,
    input: &FindInput,
    fingerpost: &Fingerpost,
    render_options: RenderOptions,
) -> Result<String, ToolError> {
    let find_options = FindOptions::new(&input.patterns)
        .section(input.section.as_deref())
        .regex(input.regex)
        .whole(input.whole);
    let render_options = render_options.line_number(true);
    let document = fingerpost.open(path)?;
    let occurrences = document.find(&find_options, render_options)?;
    let text = write_to_string(occurrences.output_len(), |text| {
        occurrences.write_into(text)
    })?;
    Ok(text)
}

/// How `doc_read` runs: build the options, open the document, call the library, and
/// write the result in the default style.
///
/// # Errors
///
/// A failure to open the document, parse the arguments, or run the library
/// method returns a `ToolError` around the library error.
pub fn doc_read(
    path: &Path,
    input: &ReadInput,
    fingerpost: &Fingerpost,
    render_options: RenderOptions,
) -> Result<String, ToolError> {
    let read_options = ReadOptions::new()
        .sections(&input.sections)
        .lines(&input.lines);
    let document = fingerpost.open(path)?;
    let read_content = document.read(&read_options, render_options)?;
    let text = write_to_string(read_content.output_len(), |text| {
        read_content.write_into(text)
    })?;
    Ok(text)
}

/// How `doc_edit` runs: open the file `target` holds locked, edit it, and write the result
/// in the default style. The lock is held until the caller drops `target`.
///
/// # Errors
///
/// A failure to open the document, parse the arguments, or run the library
/// method returns a `ToolError` around the library error, and the file is as it was. A result
/// that cannot be written returns `ToolError::FormatAfterEdit` when the file was edited.
pub fn doc_edit(
    target: &LockedTarget,
    edits: &[EditSpec],
    fingerpost: &Fingerpost,
    render_options: RenderOptions,
) -> Result<String, ToolError> {
    let mut edit_options = EditOptions::new();
    for edit in edits {
        let section = edit.section.as_deref();
        edit_options = match &edit.end {
            Some(end) => edit_options.edit_passage(section, &edit.old, end, &edit.new),
            None if edit.all => edit_options.edit_all(section, &edit.old, &edit.new),
            None => edit_options.edit(section, &edit.old, &edit.new),
        };
    }
    let document = open_locked_document(fingerpost, target)?;
    let edited = document.edit(&edit_options, render_options)?;
    write_to_string(edited.output_len(), |text| edited.write_into(text))
        .map_err(|source| edit_format_error(&edited, document.path(), source))
}

/// Opens the file `target` holds locked, confirming before and after opening that
/// `target.path()` still resolves to `target.lock_key()`.
fn open_locked_document<'a>(
    fingerpost: &'a Fingerpost,
    target: &LockedTarget,
) -> Result<Document<'a>, ToolError> {
    let confirm_target = || -> Result<(), ToolError> {
        if let Ok(current) = std::fs::canonicalize(target.path())
            && current != target.lock_key()
        {
            return Err(Error::Checksum(ChecksumError::Changed {
                path: target.path().to_path_buf(),
            })
            .into());
        }
        Ok(())
    };
    confirm_target()?;
    let document = fingerpost.open(target.path())?;
    confirm_target()?;
    Ok(document)
}

/// The error of failing to write `edited`, the result of an edit of the file at `path`. The
/// edits are made all or none: without a failure in the result, the file is edited.
fn edit_format_error(edited: &DocumentEdit, path: &Path, source: fmt::Error) -> ToolError {
    if edited.has_failures() {
        ToolError::Format(source)
    } else {
        ToolError::FormatAfterEdit {
            path: path.to_path_buf(),
            source,
        }
    }
}

/// The text `write` writes, part by part through the result's `write_into`, without a
/// formatter, in a `String` allocated for `output_bytes` regardless of the limit's unit.
/// A result that fails to write itself is an error here, not a panic inside `Display`: a
/// panic in the worker of an edit would leave it unknown whether the file was edited.
fn write_to_string(
    output_bytes: usize,
    write: impl FnOnce(&mut String) -> fmt::Result,
) -> Result<String, fmt::Error> {
    let mut text = String::with_capacity(output_bytes);
    write(&mut text)?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use std::fmt;

    use fingerpost::error::ErrorChain;
    use fingerpost::{EditOptions, Fingerpost, RenderOptions};

    use super::{edit_format_error, write_to_string};

    struct Fragments(&'static [&'static str]);

    const FRAGMENTS: Fragments =
        Fragments(&["@file name=a.md\n", "first line\n", "", "last\n", "42\n"]);

    impl Fragments {
        fn write_into(&self, out: &mut impl fmt::Write) -> fmt::Result {
            for part in self.0 {
                out.write_str(part)?;
            }
            Ok(())
        }
    }

    impl fmt::Display for Fragments {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            self.write_into(f)
        }
    }

    #[test]
    fn text_is_allocated_once_at_its_length() {
        let expected = FRAGMENTS.to_string();
        let text = write_to_string(expected.len(), |text| FRAGMENTS.write_into(text)).unwrap();
        assert_eq!(text, expected);
        assert_eq!(text.capacity(), text.len());
    }

    #[test]
    fn result_that_fails_to_write_itself_is_an_error() {
        assert_eq!(write_to_string(0, |_| Err(fmt::Error)), Err(fmt::Error));
    }

    /// The caller has to learn that the file was edited, or it makes the call again.
    #[test]
    fn edit_whose_result_cannot_be_written_says_whether_the_file_was_edited() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.md");
        std::fs::write(&path, "old\n").unwrap();
        let fingerpost = Fingerpost::new();
        let edit_error = |old: &str| {
            let document = fingerpost.open(&path).unwrap();
            let options = EditOptions::new().edit(None, old, "new");
            let edited = document.edit(&options, RenderOptions::new()).unwrap();
            let error = edit_format_error(&edited, document.path(), fmt::Error);
            ErrorChain::new(&error).to_string()
        };
        let cause = fmt::Error;
        assert_eq!(
            edit_error("none"),
            format!("error: tool call failed: cannot format result\n\nCaused by:\n    {cause}")
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"old\n");
        assert_eq!(
            edit_error("old"),
            format!(
                "error: file '{}' was edited, but output may be incomplete\n\n\
                 Caused by:\n    {cause}",
                path.display().to_string().replace('\\', "/")
            )
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"new\n");
    }
}
