[简体中文](../zh-CN/design.md)

# The Design of fingerpost

When coding assistants work with long documents, they often have to answer two questions: how can they get all the source text they need in one read, and after the file is updated, is what they have already read still usable?

This document explains why fingerpost uses **structural addressing** and **section fingerprints**, and how these two choices affect finding, editing, and output. Command syntax, fingerprint encoding, and the steps for writing files back are out of scope.

## Running Example

`tests/fixtures/handbook.en.md` is a 361-line terminal handbook. To change its error code statistics from the top ten to the top five, two places on line 265 need editing: "top ten error codes" in the description, and `head -n 10` at the end of the command.

The file may be updated between the read and the write. The following two changes affect this edit differently:

- Two lines are added at the start of the file. The original text moves to line 267, and the content of the target section is unchanged, so the edit can go ahead.
- The description in the same section is changed. Even if both pieces of original text still match, the assistant must first confirm that the original plan still applies.

A check that only asks whether the whole file has changed gives the same answer in both cases: "changed".

## 1 The Cost of Tool Calls

### 1.1 Why Reducing Round Trips Comes First

The session statistics in *Experiments and Evaluation* show that, over three consecutive days of mostly document work, one user spent 48% of tool rounds locating and reading documents. In session records covering a longer period for the same user, repeated reads accounted for 53.9% of the document tokens read. Some of those rereads were made to verify changes.

To read a section by line number, an assistant usually has to search for the heading first, then find the next heading at the same or a higher level, before it can work out which lines to read. Even if the search returns only a few lines, reading the body has to wait for the next round.

fingerpost therefore gives priority to reducing calls that depend on one another. If the heading is known, read the body directly. If only a phrase is known, the find returns the matching text together with the section it belongs to. When the whole section is needed, it can be requested in the same find.

### 1.2 How Much Text to Return at Once

If only the words "error code" were returned, the assistant would not see the command on the same line that also needs changing. If the whole section were returned every time, it would bring along unrelated examples of sorting, counting, and file handling.

By default, a find returns the matching lines, and adds context when there are few matches. The caller chooses the scope: look only at the matches, or read the whole section. Independent finds can be submitted together as multiple patterns, and one read can specify multiple targets.

## 2 Structural Addressing

### 2.1 Sections and Blocks

Markdown headings determine the document hierarchy. A section starts at its heading, includes its subsections, and ends before the next heading at the same or a higher level. A `#` inside a code fence does not start a new section.

Headings are good for locating text, but they do not always keep the amount of reading within a suitable range. One heading may cover dozens of independent examples. For longer bodies, fingerpost divides the text into blocks by paragraph and topic, keeping a description together with the command that follows it where possible.

Inserting a passage may change nearby block boundaries. Blocks are therefore used to select what to read, and block numbers are not used for long-term addressing. Plain text has no headings, but it can still be read by line or searched by content.

### 2.2 Line Numbers, Headings, and Body Text

Example, from this section of the running example: "Common One-Line Commands". Which addressing method to use depends on what the caller already knows.

- Line number: if line 265 is known, read that line directly. A line number only indicates a position. It cannot prove that the content at that position is unchanged.
- Heading: remembering "one-line commands" is enough to read the whole section. If headings are duplicated, add the parent heading to narrow the scope.
- Body text: if only "error code" is remembered, search by content. The result also gives the section that the text belongs to.

Heading paths are taken directly from the document. Authors do not need to add fixed IDs, and callers do not need to maintain a numbering table. The cost is that headings may be renamed or duplicated. A read can list multiple candidates, but limiting the scope of an edit requires exactly one section.

## 3 Section Fingerprints

### 3.1 How to Find a Previously Read Section Again

Once two lines are inserted at the start of the file, the original line numbers are no longer valid. Comparing digests of the whole file would also count changes in unrelated sections. If only a content digest of the target section is saved, then once the body changes, the old digest is of little use for finding that section again.

A section fingerprint records the original position, the line count, and digests of the section's heading, its parent heading, and the content of the whole section. Verification starts with the section at the original position. If the line count or content does not match, the digests of the heading and parent heading are used to look for candidates, distinguishing a section that has moved from one whose content has changed.

The caller only needs to save the fingerprint, and provides the file path and the fingerprint when verifying. Even if the command-line process exits or the MCP server restarts, the old document does not need to be restored. By the same token, a fingerprint cannot recover original text that has been deleted.

### 3.2 Why Fingerprints Cover Whole Sections

Verification presupposes that the caller has already read the content it wants to reuse. If it has read only the outline or a single matching line, then even knowing that the whole section is unchanged does not tell it what the rest of the body says.

Attaching a fingerprint to every block would increase the output and require the assistant to save and choose among more word strings. The fingerprint granularity comparison in *Experiments and Evaluation* shows that attaching fingerprints per section uses less context. A read therefore attaches a fingerprint only to sections returned in full, one per section.

When a short section changes, the whole section is returned. The fingerprint of a long section also contains segment digests, which narrow the range to reread. Segments are for verification and blocks are for reading, so their boundaries need not coincide.

### 3.3 Why English Word Strings

The model has to copy the fingerprint returned by a tool accurately into its next request. A form with fewer characters does not necessarily use fewer tokens, and rare words are also easier to miscopy.

The word list copying experiment in *Experiments and Evaluation* compared the length of different words under several tokenizers and excluded words that models tended to miscopy. The chosen English words are used only for encoding and do not express what the section means. The check can detect some copying errors, but it cannot prove that the source of the file is trustworthy.

## 4 Conditions for Writing an Edit

### 4.1 Scope, Original Text, and Version

A replacement requires the original text and the new text. It can also be limited to a section by heading or by fingerprint. The two ways of limiting it provide different guarantees:

- The original text determines what is replaced. By default, it must occur exactly once within the specified scope.
- A heading limits the search scope. It does not check whether the section has changed since it was last read.
- A fingerprint both limits the edit to a section and verifies the content. Even if the original text still matches, nothing is written when the section content is found to have changed.

If an edit depends on its context, the fingerprint can be submitted with the edit, with no need to verify beforehand. The cost of checking by section is that a change to another, unrelated command in the same section also blocks the write. Whether the two commands are related is for the caller to judge. If the edit also depends on other sections, those must be verified separately.

### 4.2 Why a Batch of Edits Must Take Effect Together

Changing "top ten" to "top five" while leaving `head -n 10` in place would make the description disagree with the command. All replacements in a batch are based on the same version of the original text. If any one of them cannot be located, does not match the original text, or overlaps another replacement, nothing in the batch is written.

When replacing a long passage, copying the whole passage uses up context and is error-prone. Giving only the original text at its start and end is enough to determine the range. However, a match at both ends does not prove that the text between them is unchanged, so a section fingerprint must also be provided.

### 4.3 Mismatches and Retries

If the tool reported only "not found", the assistant would have to read the file again. If it automatically replaced the closest text, it might change a similar example by mistake. Approximate matching is therefore used only to provide candidates for a retry.

If the only difference is whitespace, fingerpost returns the exact original text from the file. If the difference is larger, it returns similar original text and neighboring lines where possible, so that the caller can reconsider the scope of the edit.

After a successful write, the echo shows the text actually saved. When a fingerprint was used to limit the edit, a new fingerprint is also returned if the target section can still be located. Later edits should be based on the new content and the new fingerprint.

## 5 Output and Interfaces

### 5.1 Why Original Text and Records Are Output Separately

An assistant needs the original text for reading and exact replacement, and it also needs to know the position, range, and status of that text. Position and status are written separately in records, so the assistant does not have to strip tool-added notes out of the body.

The output budget is counted in UTF-8 bytes and does not depend on any particular model's tokenizer. When output is truncated, the omitted range is marked, distinguishing "not yet returned" from "not in the document". To keep the first line of the body and the necessary hints, the actual output may exceed the budget.

### 5.2 Command Line and MCP

The command line is for terminal users, scripts, and assistants that can run shell commands. It allows the encoding, format, and output budget to be specified explicitly. MCP provides three tools, for reading, finding, and editing, and clients use structured parameters to pass multiple targets or a batch of edits.

Both entry points use the same addressing and write rules, and both distinguish a business failure from a call error. When one heading is not found, the results of reading the other targets in the same batch are still usable. When the file cannot be opened, the path or access permissions must be checked first.

## 6 Limitations

- Each call handles one existing file. To find out which files mention "error code", run a cross-file search first.
- A fingerprint is not a permanent ID. After both the heading and the content change, the section may have to be located again by its new heading.
- Verification cannot replace the first read. A caller that does not have the original text should read the body directly.
- fingerpost does not parse function boundaries or the meaning of configuration fields. Code refactoring should still be done with language tools.
- Project instructions and tool descriptions also take up context. Sessions that rarely handle long documents may not save tokens.
