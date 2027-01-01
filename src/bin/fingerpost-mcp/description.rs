// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The server instructions and the three tool descriptions.

/// The `instructions` of the initialize result. The tool descriptions do not repeat them. The
/// fourth line names the tool count and the last line names every argument of the three input
/// schemas; both must change with them.
pub const SERVER_INSTRUCTIONS: &str = "\
fingerpost reads and edits long Markdown documents by section; use other tools for code or config.\n\
If you know words of the heading, call doc_read with them directly; use doc_find only to locate a phrase.\n\
Edit these documents only with doc_edit, not the host's edit tool. Copy fp= values exactly, and take old from the latest printed text.\n\
Looking up this server once (no tool name) returns all 3 tool schemas; do not look up each tool.\n\
The tools stay available for the whole session; do not look them up again in later turns or for other files.\n\
Arguments: doc_read{path, sections[], lines[]}; doc_find{path, section, patterns[], regex, whole}; doc_edit{path, edits[{section, old, new, all, end}]}; path is absolute.";

/// The description of `doc_find`. Output markers explain themselves and are not listed.
pub const FIND_DESCRIPTION: &str = "\
Find patterns in one document. Hits are grouped by the smallest section: N: marks a hit, N- nearby text. \
hits=0 means no match in scope.";

/// The description of `doc_read`.
pub const READ_DESCRIPTION: &str = "\
Read sections by heading, line ranges, or both, all in one call; omit all targets for the outline. \
Put fp= values from earlier output in sections to check them: state=same, or state=moved (only its lines shifted), \
means the text you have is unchanged, so it is not printed and needs no reread; state=changed prints it with a new fp=.";

/// The description of `doc_edit`.
pub const EDIT_DESCRIPTION: &str = "\
Replace exact passages in one document, all or none: if any old fails to match, nothing is written \
and the current text is shown to copy. If you already have the exact text, edit without reading; \
batch edits in one call. To replace a passage of many lines, give its first line in old, its last in end, \
and its section's fp= in section instead of copying it whole. An fp= in section needs no check first: \
if its section changed, nothing is written; if it only moved, the edit applies. \
Text after @saved is the file as saved; do not reread (@replaced: lines only).";
