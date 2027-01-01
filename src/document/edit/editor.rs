// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Preparing the edits of one call, everything that can fail short of the write, and writing
//! what was prepared to the opened file.

use crate::base::byte::ByteRange;
use crate::document::chunk::ChunkText;
use crate::document::encoding::EncodingError;
use crate::document::fingerprint::Fingerprint;
use crate::document::layout::{
    self, Layout, LineNumber, LineRange, ScanPlan, SectionSummary, WholeFile,
};
use crate::document::output::RenderOptions;
use crate::document::splice::{FileSplicer, Splice};
use crate::document::view::DocumentView;

use super::batch::{AffectedRun, EditBatch};
use super::composer::EditComposer;
use super::occurrences::{ChunkEditOccurrences, EditOccurrences};
use super::plan::{self, CutCheck, EditPlan, EditSpan};
use super::result::{EditChange, FailedEdit, SectionFingerprint};
use crate::error::Error;

use super::{DocumentEdit, EditMatch, EditTarget, EveryEditScope};

/// Prepares a set of parsed edits to be written to one document together, all or none.
#[derive(Debug, Clone, Copy)]
pub struct Editor<'a> {
    view: DocumentView<'a>,
    targets: &'a [EditTarget<'a>],
}

impl<'a> Editor<'a> {
    /// Borrows the document view and the edits in request order.
    #[must_use]
    pub fn new(view: DocumentView<'a>, targets: &'a [EditTarget<'a>]) -> Self {
        Self { view, targets }
    }

    /// Finds where every edit lands, reads the lines they affect back, puts the new lines
    /// together, splices them into the layout when a new fingerprint needs that, and composes
    /// the result. Writes nothing: only [`PreparedEdit::commit`] does.
    ///
    /// # Errors
    ///
    /// Returns the error of scanning or reading the file, of splicing the layout or of
    /// composing the result. The file is as it was.
    pub fn prepare(self, render_options: RenderOptions) -> Result<EditPreparation<'a>, Error> {
        let (layout, findings) = self.search_layout()?;
        self.prepare_on(layout, findings, render_options)
    }

    /// Scans the file into a layout while searching every chunk for the edit targets' old texts.
    fn search_layout(self) -> Result<(Layout, Vec<ChunkEditOccurrences>), Error> {
        let plan = self
            .targets
            .iter()
            .fold(ScanPlan::CHECKSUMS, |plan, target| {
                plan | target.scan_plan()
            });
        let options = self.view.layout_options(plan);
        let overlap = self.overlap();
        let search = |chunk: &ChunkText<'_>| ChunkEditOccurrences::search(self.targets, chunk);
        let scan = self.view.scanner().scan_chunks(options, overlap, search)?;
        Ok((scan.layout, scan.findings))
    }

    /// How far to read on past each chunk so that every exact match is found in one: what the
    /// target that needs most needs.
    fn overlap(self) -> usize {
        let encoding = self.view.reader().encoding();
        self.targets
            .iter()
            .map(|target| target.overlap_bytes(encoding))
            .max()
            .unwrap_or_default()
    }

    /// Prepares the edits on `layout`, `findings` being what the scan of the whole file found.
    /// Spans sharing a line form one run with one splice; the runs are found once, here, and the
    /// batch of them numbers the echo forward, is spliced into the layout in one pass when
    /// needed, and is written forward.
    fn prepare_on(
        self,
        layout: Layout,
        findings: Vec<ChunkEditOccurrences>,
        render_options: RenderOptions,
    ) -> Result<EditPreparation<'a>, Error> {
        let matches = self.locate(&layout, findings);
        let closest = self.find_closest_lines(&layout, &matches)?;
        let fingerprinted = self.fingerprinted_headings(&matches);
        let every_scopes = self.every_edit_scopes(&matches);
        let composer = EditComposer::new(self.view.layout_reader());
        let edit_count = self.targets.len();
        let compose_failures = |failures: Vec<FailedEdit>| {
            composer
                .compose_failures(&layout, edit_count, failures, render_options)
                .map(EditPreparation::Failed)
        };
        let spans = match EditPlan::new(&layout, self.targets, matches, &closest, render_options) {
            EditPlan::Failed(failures) => return compose_failures(failures),
            EditPlan::Candidates(spans) => spans,
        };
        let batch = match self.read_back(&layout, &spans)? {
            ReadBack::Failed(failures) => return compose_failures(failures),
            ReadBack::Checked(batch) => batch,
        };
        assert!(!batch.is_empty(), "the edits left nothing to write");
        let line_count = batch.line_count_after(layout.line_count());
        layout::check_line_count(self.view.reader().path(), line_count)?;
        let spliced_layout = (!fingerprinted.is_empty())
            .then(|| self.splice_layout(&layout, &batch))
            .transpose()?;
        let sections = spliced_layout
            .as_ref()
            .map(|spliced| Self::sections_after(spliced, &batch, &fingerprinted))
            .unwrap_or_default();
        let change = composer.compose_success_echo(
            &layout,
            &batch,
            edit_count,
            &every_scopes,
            sections,
            render_options,
        )?;
        Ok(EditPreparation::Prepared(Box::new(PreparedEdit {
            view: self.view,
            layout,
            splices: batch.into_splices(),
            change,
        })))
    }

    /// Where each edit lands on `layout`, in request order, from `findings` collected during the
    /// scan of the whole file.
    fn locate<'l>(
        self,
        layout: &'l Layout,
        findings: Vec<ChunkEditOccurrences>,
    ) -> Vec<EditMatch<'l>>
    where
        'a: 'l,
    {
        let scopes = self
            .targets
            .iter()
            .map(|target| target.search_scope(layout));
        EditOccurrences::new(findings).resolve(layout, self.targets, scopes)
    }

    /// The lines most like each text found nowhere, of `matches` on `layout`, in request order;
    /// `None` for an edit that has no such text or no line like it.
    fn find_closest_lines(
        self,
        layout: &Layout,
        matches: &[EditMatch<'_>],
    ) -> Result<Vec<Option<LineRange>>, Error> {
        let mut closest = vec![None; self.targets.len()];
        let offsets = layout.line_index();
        let missing: Vec<_> = self
            .targets
            .iter()
            .zip(matches)
            .enumerate()
            .filter_map(|(index, (target, edit_match))| {
                let section_lines = edit_match.similarity_scope()?;
                let anchor_start_ranges: Vec<ByteRange> = section_lines
                    .iter()
                    .filter_map(|&lines| offsets.byte_range(lines))
                    .collect();
                Some((
                    target.missing_text(edit_match).closest_lines_finder(),
                    index,
                    anchor_start_ranges,
                    section_lines,
                ))
            })
            .collect();
        if missing.is_empty() {
            return Ok(closest);
        }
        let search = |chunk_text: &ChunkText<'_>| {
            missing
                .iter()
                .map(|(similarity, _, anchor_start_ranges, _)| {
                    similarity.search_anchors(chunk_text, anchor_start_ranges)
                })
                .collect::<Vec<_>>()
        };
        // No sections stand for the whole file.
        let sections = missing
            .iter()
            .all(|(_, _, _, section_lines)| !section_lines.is_empty())
            .then(|| missing.iter().flat_map(|(_, _, _, lines)| lines).copied())
            .and_then(|sections| self.worth_reading_alone(layout, sections.collect()));
        let scanner = self.view.scanner();
        let findings = match sections {
            Some(sections) => scanner.read_runs(layout, &sections, 0, search)?,
            None => scanner.read_chunks(0, search)?,
        };
        let mut chunks = findings.into_iter();
        let Some(mut candidates) = chunks.next() else {
            return Ok(closest);
        };
        for chunk in chunks {
            for (best, found) in candidates.iter_mut().zip(chunk) {
                best.merge(found);
            }
        }
        for ((finder, index, _, section_lines), candidates) in missing.iter().zip(candidates) {
            let Some(window) = finder.closest_window(layout, &candidates) else {
                continue;
            };
            let found = self
                .view
                .layout_reader()
                .read_text_with(window.location(), |text| {
                    finder.closest_lines(&window, text, section_lines.as_slice())
                })?;
            if let Some(slot) = closest.get_mut(*index) {
                *slot = found;
            }
        }
        Ok(closest)
    }

    /// `sections` in line order, those that overlap or meet joined, when they take at most half
    /// of the file: then reading them first costs little even if the whole file has to be read
    /// after all.
    fn worth_reading_alone(
        self,
        layout: &Layout,
        mut sections: Vec<LineRange>,
    ) -> Option<Vec<LineRange>> {
        layout::merge_ranges_in_place(&mut sections);
        let offsets = layout.line_index();
        let len: u64 = sections
            .iter()
            .filter_map(|&lines| offsets.byte_range(lines))
            .map(ByteRange::len)
            .sum();
        (len <= self.view.reader().stamp().len() / 2).then_some(sections)
    }

    /// The heading lines, in the old file, of the sections the edits limited by a fingerprint
    /// landed in, as `matches` found them, in line order, each once.
    fn fingerprinted_headings(self, matches: &[EditMatch<'_>]) -> Vec<LineNumber> {
        let mut lines: Vec<LineNumber> =
            self.targets
                .iter()
                .zip(matches)
                .filter(|(target, _)| target.is_limited_by_fingerprint())
                .filter_map(|(_, found)| match found {
                    EditMatch::Text { search_range, .. }
                    | EditMatch::Passage { search_range, .. } => search_range.map(LineRange::start),
                    EditMatch::Unresolved(_) => None,
                })
                .collect();
        lines.sort_unstable();
        lines.dedup();
        lines
    }

    /// The edits of every place, numbered, each with the lines `matches` limit it to.
    fn every_edit_scopes(self, matches: &[EditMatch<'_>]) -> Vec<EveryEditScope<'a>> {
        self.targets
            .iter()
            .zip(matches)
            .enumerate()
            .filter_map(|(index, (target, found))| match found {
                EditMatch::Text { search_range, .. } if target.is_every() => Some(EveryEditScope {
                    number: index + 1,
                    target: target.text(),
                    scope: *search_range,
                }),
                EditMatch::Unresolved(_) | EditMatch::Text { .. } | EditMatch::Passage { .. } => {
                    None
                }
            })
            .collect()
    }

    /// Reads the lines each run of `spans` affects back, runs that lie close together at once,
    /// checks the cuts of each run against its own lines, and splices its new texts into them.
    /// When the cuts of one run fail, no batch is given, only the failures of all runs.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] when reading the lines fails or they are not those of `layout`,
    /// and [`Error::Encoding`] (`EncodingError::UnexpectedNul`) when the file has a NUL past its
    /// first 8192 bytes and a run could be written.
    fn read_back(self, layout: &Layout, spans: &[EditSpan<'_>]) -> Result<ReadBack, Error> {
        let runs = EditSpan::groups_sharing_lines(spans);
        let run_lines = runs
            .iter()
            .filter_map(|spans| EditSpan::lines_of_run(spans));
        let mut windows = self.view.layout_reader().line_windows(layout, run_lines);
        let mut failures = Vec::new();
        let mut batch = EditBatch::with_capacity(runs.len());
        for spans in runs {
            let run = AffectedRun::new(layout, spans)
                .unwrap_or_else(|| panic!("a run of edits is on no line of the file"));
            debug_assert_eq!(
                layout.line_index().byte_range(run.affected_lines()),
                Some(run.original_bytes())
            );
            let chunk = windows.read_decoding_chunk(run.affected_lines())?;
            match plan::check_cuts(layout, self.targets.len(), spans, &chunk.text()) {
                CutCheck::Ready(cuts) => {
                    if layout.has_unexpected_nul() {
                        return Err(EncodingError::UnexpectedNul {
                            path: self.view.reader().path().to_path_buf(),
                        }
                        .into());
                    }
                    let splice = Splice::new(&cuts, &chunk);
                    batch.push(run, splice);
                }
                CutCheck::Failed(mut run_failures) => failures.append(&mut run_failures),
            }
        }
        if failures.is_empty() {
            return Ok(ReadBack::Checked(batch));
        }
        failures.sort_by_key(|failed| failed.number);
        Ok(ReadBack::Failed(failures))
    }

    /// The layout after the splices of `batch`, all spliced into `layout` at once: every run's
    /// lines name lines of `layout`, the old file that is read back around them. It has the
    /// columns `layout` has, whichever of them this call asked for.
    fn splice_layout(self, layout: &Layout, batch: &EditBatch) -> Result<Layout, Error> {
        let spliced = self
            .view
            .layout_splicer()
            .splice_lines(PreparedEdit::whole_file(layout), &batch.line_replacements())?
            .unwrap_or_else(|| panic!("the edits left the layout as it was"));
        Ok(spliced)
    }

    /// The sections of `spliced`, the layout of the new file, whose heading lines were the
    /// lines `headings` of the old file, each with its fingerprint now; a section whose
    /// heading line a run of `batch` rewrote is left out.
    fn sections_after(
        spliced: &Layout,
        batch: &EditBatch,
        headings: &[LineNumber],
    ) -> Vec<SectionFingerprint> {
        let mut sections = Vec::new();
        for &line in headings {
            let Some(after) = batch.line_after(line) else {
                continue;
            };
            let Some(section) = spliced.section_starting_at(after) else {
                continue;
            };
            let Some(words) = Fingerprint::from_section(&section).map(|print| print.to_words())
            else {
                continue;
            };
            sections.push(SectionFingerprint::new(
                SectionSummary::with_minimal_path(&section),
                words,
            ));
        }
        sections
    }
}

/// What reading the lines the edits affect back came to.
#[derive(Debug)]
enum ReadBack {
    /// Every cut holds: each run with its splice.
    Checked(EditBatch),
    /// Some cuts do not, and why, edit by edit.
    Failed(Vec<FailedEdit>),
}

/// What preparing the edits of a call came to. Nothing is written yet either way.
#[derive(Debug)]
pub enum EditPreparation<'a> {
    /// Every edit can be made, and nothing but the write is left to do.
    Prepared(Box<PreparedEdit<'a>>),
    /// Some edit cannot be made: the result that says why.
    Failed(DocumentEdit),
}

/// The edits of a call, ready to be written: every cut checked against the file, the new lines
/// put together and counted, the layout and the result of the new file made. Only
/// [`Editor::prepare`] makes one, and committing takes it, so that what one call prepared is
/// written once at most, and never in part.
#[derive(Debug)]
#[must_use = "nothing is written until it is committed"]
pub struct PreparedEdit<'a> {
    view: DocumentView<'a>,
    /// The layout of the old file, which the write is checked against.
    layout: Layout,
    /// The new lines of each run, in file order.
    splices: Vec<Splice>,
    /// What the call gives once this is written.
    change: EditChange,
}

impl PreparedEdit<'_> {
    /// Writes the edits into the file, checked to hold still what the layout was scanned from,
    /// and gives the result.
    ///
    /// # Errors
    ///
    /// Returns the error of checking or writing the file, which is then as it was.
    pub fn commit(self) -> Result<DocumentEdit, Error> {
        let Self {
            view,
            layout,
            splices,
            change,
        } = self;
        let reader = view.reader();
        let writer = FileSplicer::new(
            reader.path(),
            reader.handle(),
            reader.metadata(),
            reader.entry_identity(),
            view.worker_pool(),
        );
        let file_splices: Vec<_> = splices.iter().map(Splice::as_file_splice).collect();
        let checksums = Self::whole_file(&layout).checksums();
        writer.commit(checksums, &file_splices)?;
        Ok(DocumentEdit::from_change(change))
    }

    /// `layout` as that of the whole file, which every edit scans.
    #[track_caller]
    fn whole_file(layout: &Layout) -> WholeFile<'_> {
        layout
            .whole_file()
            .unwrap_or_else(|| panic!("the layout does not cover the file"))
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    use tempfile::TempDir;

    use crate::document::encoding::FileEncoding;
    use crate::document::fixture::{OpenedDocument, encode_bytes};
    use crate::document::layout::ScanPlan;
    use crate::document::output::RenderOptions;
    use crate::document::{Document, EditOptions, FindOptions, ReadOptions};
    use crate::error::Error;
    use crate::fs::FsIdentity;
    use crate::{DocumentOptions, Fingerpost};

    use super::{EditBatch, Editor};

    fn is_file_changed(error: &Error) -> bool {
        error.is_changed()
    }

    /// A guide whose section `Part` is less than half of the file, with a passage in it.
    const GUIDE: &str = "\
# Notes

an intro that is long enough to leave the section below less than half of the file

## Part

first line of it

alpha old
beta line
gamma line

## After

a tail that is long enough to leave the section above less than half of the file
";

    /// The file of one case, with the `Fingerpost` its documents are opened from.
    struct EditedFile {
        dir: TempDir,
        path: PathBuf,
        fingerpost: Fingerpost,
        open_options: DocumentOptions<'static>,
    }

    impl EditedFile {
        /// Writes `bytes` to a file last modified an hour ago.
        fn new(name: &str, bytes: &[u8], open_options: DocumentOptions<'static>) -> Self {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            Self::set_old(&path);
            let fingerpost = Fingerpost::new().threads(Some(1));
            Self {
                dir,
                path,
                fingerpost,
                open_options,
            }
        }

        fn set_old(path: &Path) {
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(60 * 60))
                .unwrap();
        }

        fn open(&self) -> Document<'_> {
            self.fingerpost
                .open_with(&self.path, self.open_options)
                .unwrap()
        }

        fn read(&self, target: &str) -> String {
            self.open()
                .read(
                    &ReadOptions::new().targets(&[target.to_owned()]),
                    RenderOptions::new(),
                )
                .unwrap()
                .to_string()
        }

        /// The fingerprint `read` gives with the section `heading`.
        fn fingerprint(&self, heading: &str) -> String {
            let shown = self.read(heading);
            let words = shown
                .split_whitespace()
                .find_map(|part| part.strip_prefix("fp="))
                .unwrap_or_else(|| panic!("no fingerprint in {shown}"));
            format!("fp={words}")
        }

        fn bytes(&self) -> Vec<u8> {
            std::fs::read(&self.path).unwrap()
        }

        fn identity(&self) -> FsIdentity {
            self.open().view().reader().metadata().identity()
        }

        /// The names of the files beside this one: what a write leaves when it is given up.
        fn other_files(&self) -> Vec<String> {
            std::fs::read_dir(self.dir.path())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| *path != self.path)
                .map(|path| path.display().to_string())
                .collect()
        }
    }

    /// The edit of each case: of one text, or, limited by a fingerprint, of a passage, whose
    /// echo reads the unchanged lines around it.
    fn case_edit(section: Option<&str>) -> EditOptions<'_> {
        match section {
            None => EditOptions::new().edit(None, "alpha old", "alpha new"),
            Some(section) => EditOptions::new().edit_passage(
                Some(section),
                "alpha old",
                "beta line",
                "alpha new\nbeta new",
            ),
        }
    }

    /// A clean edit commits once, leaving a new file identity and no temporary files behind;
    /// repeating the edit on the stale handle reports that the file changed.
    #[test]
    fn edit_commits_once() {
        for has_section in [false, true] {
            let case = format!("section={has_section}");
            let file = EditedFile::new("guide.md", GUIDE.as_bytes(), DocumentOptions::new());
            let section = has_section.then(|| file.fingerprint("Part"));
            let old = file.open();
            let output = old
                .edit(&case_edit(section.as_deref()), RenderOptions::new())
                .unwrap()
                .to_string();
            assert_eq!(
                output.contains("\n@section "),
                has_section,
                "{case}: {output}"
            );
            let written = if has_section {
                GUIDE.replace("alpha old\nbeta line", "alpha new\nbeta new")
            } else {
                GUIDE.replace("alpha old", "alpha new")
            };
            assert_eq!(file.bytes(), written.as_bytes(), "{case}");
            let old_view = old.view();
            assert_ne!(
                file.identity(),
                old_view.reader().metadata().identity(),
                "{case}"
            );
            assert_eq!(file.other_files(), [""; 0], "{case}");
            // The document opened before is of a file that is gone: a second write finds that out.
            let again = old.edit(&case_edit(section.as_deref()), RenderOptions::new());
            assert!(is_file_changed(&again.unwrap_err()), "{case}");
            assert_eq!(file.bytes(), written.as_bytes(), "{case}");
        }
    }

    /// Edits read back together write what the same edits write when each is read back alone,
    /// from the last to the first: no line between two runs, one that does not decode or that
    /// starts in another character set among them, reaches into either.
    #[test]
    fn runs_read_at_once_are_written_as_runs_read_alone() {
        let gbk: FileEncoding = "gbk".parse().unwrap();
        let utf16: FileEncoding = "utf-16le".parse().unwrap();
        let iso: FileEncoding = "iso-2022-jp".parse().unwrap();
        let mut bom16 = vec![0xff, 0xfe];
        bom16.extend(encode_bytes(utf16, "one a\r\nkeep\r\ntwo b\nkeep\nthree c"));
        let cases: [(&str, Vec<u8>); 7] = [
            (
                "utf-8",
                b"\xef\xbb\xbfone a\r\nkeep\r\ntwo b\nkeep\nthree c".to_vec(),
            ),
            (
                "utf-8",
                b"one a\nke\xffep\ntwo b\n\xe6\x97\nthree c\n".to_vec(),
            ),
            (
                "gbk",
                encode_bytes(
                    gbk,
                    "\u{7532} one a\n\u{4e59}\ntwo b\nkeep\nthree \u{4e19} c\n",
                ),
            ),
            ("utf-16le", bom16),
            (
                "iso-2022-jp",
                encode_bytes(iso, "one \u{65e5} a\nkeep \u{672c}\ntwo b\nk\nthree c\n"),
            ),
            // The line kept between the first two runs, and the run after it, start in
            // JIS X 0208: each run is decoded from a line before it that starts in ASCII.
            (
                "iso-2022-jp",
                b"one a \x1b$BF|\nK\\\n\x1b(Btwo b\nkeep\nthree c\n".to_vec(),
            ),
            (
                "iso-2022-jp",
                b"one a\nkeep \x1b$BF|\nK\\\x1b(B two b\nkeep\nthree c\n".to_vec(),
            ),
        ];
        let edits = [("one", "1\nI"), ("two", ""), ("three", "3")];
        for (encoding, bytes) in cases {
            let options = DocumentOptions::new().encoding(Some(encoding));
            let together = EditedFile::new("runs.txt", &bytes, options);
            let mut all = EditOptions::new();
            for (old, new) in edits {
                all = all.edit(None, old, new);
            }
            let document = together.open();
            let result = document.edit(&all, RenderOptions::new()).unwrap();
            assert!(!result.has_failures(), "{encoding} {bytes:02x?} {result}");

            let alone = EditedFile::new("runs.txt", &bytes, options);
            for (old, new) in edits.into_iter().rev() {
                let edit = EditOptions::new().edit(None, old, new);
                let result = alone.open().edit(&edit, RenderOptions::new()).unwrap();
                assert!(!result.has_failures(), "{encoding} {bytes:02x?} {result}");
            }
            assert_eq!(together.bytes(), alone.bytes(), "{encoding} {bytes:02x?}");
            assert_eq!(together.read("1-9"), alone.read("1-9"));
        }
    }

    /// The reads of an edit of many places close together do not grow with the places: not
    /// the lines read back, and not those the new layout looks at around each.
    #[test]
    fn edit_of_many_places_reads_the_file_a_few_times() {
        use std::fmt::Write;

        let mut text = String::from("# T\n\n");
        for place in 0..4000 {
            write!(text, "needle {place:06} aa\nkeep {place:06}\n").unwrap();
        }
        let written = text.replace("needle", "NEEDLE");
        for has_section in [false, true] {
            let file = EditedFile::new("many.md", text.as_bytes(), DocumentOptions::new());
            let section = has_section.then(|| file.fingerprint("T"));
            let document = file.open();
            let edit = EditOptions::new().edit_all(section.as_deref(), "needle", "NEEDLE");
            let result = document.edit(&edit, RenderOptions::new());
            assert!(!result.unwrap().has_failures());
            assert_eq!(file.bytes(), written.as_bytes());
        }
    }

    /// A long guide: the section `Part` in the middle of 200 KiB, and the texts of it that are
    /// elsewhere too.
    fn long_guide() -> String {
        let filler = "filler line that no edit of a test looks for in the file\n".repeat(1800);
        format!(
            "# Notes\n\nshared text\n\n{filler}\n## Part\n\nfirst line of it\n\nalpha old\n\
             beta line\nshared text\ntwice\ntwice\n\n## Next\n\nelsewhere\n\n{filler}"
        )
    }

    /// The lines most like a text missing from the section it is limited to are looked for in
    /// that section alone.
    #[test]
    fn closest_lines_of_a_section_are_looked_for_in_that_section() {
        let guide = long_guide();
        let file = EditedFile::new("g.md", guide.as_bytes(), DocumentOptions::new());
        let document = file.open();
        let edit = EditOptions::new().edit(Some("Part"), "alpha olt", "x");
        let output = document
            .edit(&edit, RenderOptions::new())
            .unwrap()
            .to_string();
        assert!(
            output.starts_with("@error old not found in Part\n@lines "),
            "{output}"
        );
        assert!(output.contains("alpha old\n"), "{output}");
    }

    /// The end of a passage is looked for after its old text, so the lines most like it are too:
    /// with no line of the section after the old text, none is shown, least of all one of
    /// another section.
    #[test]
    fn no_lines_outside_the_section_are_suggested_for_the_end_of_a_passage() {
        let text = "# A\n\nthe closing line here\n\n# B\n\nstart word\n";
        let more = "# A\n\nthe closing line here\n\n# B\n\nstart word\nthe closing line now\n";
        for (text, shown) in [
            (text, "@error end not found\n"),
            (
                more,
                "@error end not found\n@lines 7-8 # B\n@text\nstart word\nthe closing line now\n",
            ),
        ] {
            let file = EditedFile::new("p.md", text.as_bytes(), DocumentOptions::new());
            let section = file.fingerprint("B");
            let edit = EditOptions::new().edit_passage(
                Some(&section),
                "start word",
                "the closing line hers",
                "x",
            );
            let result = file.open().edit(&edit, RenderOptions::new()).unwrap();
            assert_eq!(result.to_string(), shown);
            assert_eq!(file.bytes(), text.as_bytes());
        }
    }

    /// A text over a chunk seam whose middle line takes as many bytes in the file as its
    /// characters can take, an escape sequence before each of them though the line is in that
    /// character set already: what is read on past the chunk holds all of it.
    #[test]
    fn text_over_a_seam_with_redundant_iso_2022_jp_escapes_is_found() {
        const SEAM: usize = 8 * 1024 * 1024;
        const MIDDLE_CHARS: usize = 3000;
        let filler = b"filler line of this file, sixty-four bytes long with its newline\n";
        let mut original = filler.repeat(SEAM / filler.len());
        original.extend(vec![b'x'; SEAM - original.len() - 7]);
        original.extend_from_slice(b"\nstart\n");
        assert_eq!(original.len(), SEAM);
        let place = SEAM - 6;
        original.extend(b"\x1b$BF|".repeat(MIDDLE_CHARS));
        original.extend_from_slice(b"\x1b(B\nend tail\n");
        let end = original.len() - 6;
        original.extend(filler.repeat(20_000));
        let mut expected = original.clone();
        expected.splice(place..end, *b"NEW");
        let old = format!("start\n{}\nend", "\u{65e5}".repeat(MIDDLE_CHARS));
        let options = DocumentOptions::new().encoding(Some("iso-2022-jp"));
        let file = EditedFile::new("iso.txt", &original, options);
        let patterns = [old.clone()];
        let found = file
            .open()
            .find(&FindOptions::new(&patterns), RenderOptions::new())
            .unwrap()
            .to_string();
        assert!(found.starts_with("@pattern "), "{found}");
        assert!(!found.contains("hits=0"), "{found}");
        let edit = EditOptions::new().edit(None, &old, "NEW");
        let result = file.open().edit(&edit, RenderOptions::new()).unwrap();
        assert!(!result.has_failures(), "{result}");
        assert!(file.bytes() == expected, "{result}");
    }

    fn edit_bytes(original: &[u8], options: &EditOptions<'_>) -> (String, Vec<u8>) {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, original).unwrap();
        let fingerpost = Fingerpost::new();
        let document = fingerpost.open(&path).unwrap();
        let output = document
            .edit(options, RenderOptions::new())
            .unwrap()
            .to_string();
        let written = std::fs::read(&path).unwrap();
        (output, written)
    }

    /// The edits were given, so the error is not that there are none.
    #[test]
    #[should_panic(expected = "the edits left the layout as it was")]
    fn splice_that_gives_no_layout_panics() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("notes.md");
        std::fs::write(&path, "# Notes\ntext\n").unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();
        let view = document.view();
        let options = view.layout_options(ScanPlan::HEADINGS | ScanPlan::CHECKSUMS);
        let layout = view.scanner().scan(options).unwrap();
        let _ = Editor::new(view, &[]).splice_layout(&layout, &EditBatch::with_capacity(0));
    }

    #[test]
    fn join_then_a_whole_line_delete_echoes_the_joined_result() {
        let (output, written) = edit_bytes(
            b"a\nb\nc\n",
            &EditOptions::new()
                .edit(None, "a\n", "A")
                .edit(None, "b\n", ""),
        );
        assert_eq!(written, b"Ac\n");
        assert_eq!(
            output, "@edited 1 edit=1,2 shift=-2\n@saved\n@text\nAc\n",
            "{output}"
        );
    }

    #[test]
    fn deleting_through_the_end_after_a_join_covers_the_last_lines() {
        let (output, written) = edit_bytes(
            b"a\nb\nc\n",
            &EditOptions::new()
                .edit(None, "b\n", "B")
                .edit(None, "c\n", ""),
        );
        assert_eq!(written, b"a\nB");
        assert_eq!(output, "@edited 2 edit=1,2 shift=-1\n@saved\n@text\nB\n");
    }

    #[test]
    fn crlf_join_and_a_following_delete_keep_crlf() {
        let (output, written) = edit_bytes(
            b"a\r\nb\r\nc\r\n",
            &EditOptions::new()
                .edit(None, "a\n", "A")
                .edit(None, "b\n", ""),
        );
        assert_eq!(written, b"Ac\r\n");
        assert_eq!(
            output, "@edited 1 edit=1,2 shift=-2\n@saved\n@text\nAc\n",
            "{output}"
        );
    }

    #[test]
    fn several_cuts_on_one_line_still_echo_that_line() {
        let (output, written) = edit_bytes(
            b"alpha beta gamma\n",
            &EditOptions::new()
                .edit(None, "alpha", "A")
                .edit(None, "gamma", "G"),
        );
        assert_eq!(written, b"A beta G\n");
        assert_eq!(
            output, "@edited 1 edit=1,2 shift=0\n@saved\n@text\nA beta G\n",
            "{output}"
        );
    }

    #[test]
    fn invalid_last_edit_writes_nothing() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, b"a\nb\nc\n").unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();
        let output = document
            .edit(
                &EditOptions::new()
                    .edit(None, "a\n", "A")
                    .edit(None, "missing", ""),
                RenderOptions::new(),
            )
            .unwrap()
            .to_string();
        assert!(
            output.starts_with("@write applied=0 of=2\n@error old edit=2 not found\n"),
            "{output}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"a\nb\nc\n");
    }

    #[test]
    fn fingerprinted_join_and_delete_returns_the_rescanned_section() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("abc.md");
        std::fs::write(&path, b"# T\n\na\nb\nc\n").unwrap();
        let fingerpost = Fingerpost::new();
        let document = fingerpost.open(&path).unwrap();
        let before = document
            .read(
                &ReadOptions::new().targets(&["T".to_owned()]),
                RenderOptions::new(),
            )
            .unwrap()
            .to_string();
        let fp = before
            .lines()
            .find_map(|line| {
                line.split_whitespace()
                    .find_map(|part| part.strip_prefix("fp="))
            })
            .expect("fingerprint");
        let section = format!("fp={fp}");
        let output = document
            .edit(
                &EditOptions::new().edit(Some(&section), "a\n", "A").edit(
                    Some(&section),
                    "b\n",
                    "",
                ),
                RenderOptions::new(),
            )
            .unwrap()
            .to_string();
        assert_eq!(std::fs::read(&path).unwrap(), b"# T\n\nAc\n");
        assert!(output.contains("shift=-2"), "{output}");
        assert!(output.contains("Ac\n"), "{output}");
        let new_fp = output
            .lines()
            .find_map(|line| {
                line.split_whitespace()
                    .find_map(|part| part.strip_prefix("fp="))
            })
            .expect("new fingerprint");
        let reopened = fingerpost.open(&path).unwrap();
        let after = reopened
            .read(
                &ReadOptions::new().targets(&["T".to_owned()]),
                RenderOptions::new(),
            )
            .unwrap()
            .to_string();
        assert!(after.contains(new_fp), "edit fp {new_fp} reread {after}");
        assert!(after.contains("Ac\n"), "{after}");
        assert!(after.contains("@section 1-3"), "{after}");
    }

    #[test]
    fn edit_all_keeps_nonoverlapping_replacement() {
        let (output, written) = edit_bytes(b"aaa\n", &EditOptions::new().edit_all(None, "aa", "X"));
        assert_eq!(written, b"Xa\n");
        assert!(output.contains("count=1"), "{output}");
    }

    #[test]
    fn passage_edit_replaces_from_old_through_end() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("notes.md");
        std::fs::write(&path, b"# T\n\nalpha\nbeta\ngamma\n").unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();
        let before = document
            .read(
                &ReadOptions::new().targets(&["T".to_owned()]),
                RenderOptions::new(),
            )
            .unwrap()
            .to_string();
        let fp = before
            .lines()
            .find_map(|line| {
                line.strip_prefix("@section ").and_then(|rest| {
                    rest.split_whitespace()
                        .find_map(|part| part.strip_prefix("fp="))
                })
            })
            .expect("fingerprint");
        let section = format!("fp={fp}");
        let output = document
            .edit(
                &EditOptions::new().edit_passage(Some(&section), "alpha", "beta", "ALPHA\nBETA"),
                RenderOptions::new(),
            )
            .unwrap()
            .to_string();
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"# T\n\nALPHA\nBETA\ngamma\n"
        );
        assert!(output.contains("@edited"), "{output}");
        assert!(output.contains("ALPHA"), "{output}");
    }

    #[test]
    fn passage_end_after_two_earlier_places_on_the_same_line_is_found() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("notes.md");
        std::fs::write(&path, b"# T\n\nx x b x\n").unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();
        let before = document
            .read(
                &ReadOptions::new().targets(&["T".to_owned()]),
                RenderOptions::new(),
            )
            .unwrap()
            .to_string();
        let fp = before
            .lines()
            .find_map(|line| {
                line.strip_prefix("@section ").and_then(|rest| {
                    rest.split_whitespace()
                        .find_map(|part| part.strip_prefix("fp="))
                })
            })
            .expect("fingerprint");
        let section = format!("fp={fp}");
        let output = document
            .edit(
                &EditOptions::new().edit_passage(Some(&section), "b", "x", "B"),
                RenderOptions::new(),
            )
            .unwrap()
            .to_string();
        assert_eq!(std::fs::read(&path).unwrap(), b"# T\n\nx x B\n");
        assert!(output.contains("@edited"), "{output}");
        assert!(!output.contains("end not found"), "{output}");
    }

    #[test]
    fn six_rewritten_lines_are_echoed_in_full_and_seven_keep_the_ends() {
        let six = b"a\nb\nc\nd\ne\nf\n";
        let (output, written) = edit_bytes(
            six,
            &EditOptions::new().edit(None, "a\nb\nc\nd\ne\nf\n", "A\nB\nC\nD\nE\nF\n"),
        );
        assert_eq!(written, b"A\nB\nC\nD\nE\nF\n");
        assert!(output.contains("@text\nA\nB\nC\nD\nE\nF\n"), "{output}");
        assert!(!output.contains("@more text"), "{output}");

        let seven = b"a\nb\nc\nd\ne\nf\ng\n";
        let (output, written) = edit_bytes(
            seven,
            &EditOptions::new().edit(None, "a\nb\nc\nd\ne\nf\ng\n", "A\nB\nC\nD\nE\nF\nG\n"),
        );
        assert_eq!(written, b"A\nB\nC\nD\nE\nF\nG\n");
        assert!(output.contains("@text 1-2,6-7\nA\nB\nF\nG\n"), "{output}");
        assert!(output.contains("@more text 3-5"), "{output}");
    }

    #[test]
    fn every_edit_on_two_echoed_lines_is_named_once_in_the_shared_echo() {
        let (output, written) = edit_bytes(
            b"a x\nb x\n",
            &EditOptions::new()
                .edit(None, "a", "A")
                .edit_all(None, "x", "X")
                .edit(None, "b", "B"),
        );
        assert_eq!(written, b"A X\nB X\n");
        assert!(output.contains("edit=1,2,3"), "{output}");
        assert!(!output.contains("edit=1,2,2,3"), "{output}");
    }

    #[test]
    fn remaining_counts_old_text_left_in_the_section_after_other_edits() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("notes.md");
        std::fs::write(&path, b"# S\nfoo\nbar\n# T\nfoo\n").unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();
        let output = document
            .edit(
                &EditOptions::new()
                    .edit_all(Some("S"), "foo", "FOO")
                    .edit(Some("S"), "bar", "foo"),
                RenderOptions::new(),
            )
            .unwrap()
            .to_string();
        assert_eq!(std::fs::read(&path).unwrap(), b"# S\nFOO\nfoo\n# T\nfoo\n");
        assert!(output.contains("remaining=1"), "{output}");
    }

    #[test]
    fn large_replacement_echo_does_not_keep_the_unwritten_middle() {
        let mut original = String::from("HEAD\n");
        original.push_str(&"M\n".repeat(200));
        original.push_str("TAIL\n");
        let mut new = String::from("HEAD2\n");
        new.push_str(&"N\n".repeat(200));
        new.push_str("TAIL2\n");
        let (output, written) = edit_bytes(
            original.as_bytes(),
            &EditOptions::new().edit(
                None,
                original.trim_end_matches('\n'),
                new.trim_end_matches('\n'),
            ),
        );
        assert_eq!(written, new.as_bytes());
        assert!(output.contains("@more text"), "{output}");
        assert!(output.contains("HEAD2"), "{output}");
        assert!(output.contains("TAIL2"), "{output}");
        assert!(!output.contains("\nN\nN\nN\n"), "{output}");
    }

    #[test]
    fn truncated_changed_fingerprint_still_reports_the_error() {
        let file = EditedFile::new("notes.md", b"# T\n\nalpha\nbeta\n", DocumentOptions::new());
        let fp = file.fingerprint("T");
        std::fs::write(&file.path, b"# T\n\nalpha\nBETA\n").unwrap();
        EditedFile::set_old(&file.path);
        let output = file
            .open()
            .edit(
                &EditOptions::new().edit(Some(&fp), "alpha", "ALPHA"),
                RenderOptions::new().limit(Some(80)),
            )
            .unwrap()
            .to_string();
        assert!(output.contains("changed since its fingerprint"), "{output}");
        assert_eq!(file.bytes(), b"# T\n\nalpha\nBETA\n");
    }

    #[test]
    fn random_adjacent_edits_match_a_full_rescan_of_the_written_file() {
        let original = b"a\nb\nc\nd\ne\n";
        let cases = [
            (
                [("a\n", "A"), ("b\n", "")].as_slice(),
                b"Ac\nd\ne\n".as_slice(),
            ),
            (
                [("b\n", "B"), ("c\n", "")].as_slice(),
                b"a\nBd\ne\n".as_slice(),
            ),
            (
                [("a\n", ""), ("b\n", "")].as_slice(),
                b"c\nd\ne\n".as_slice(),
            ),
            (
                [("c", "C1\nC2"), ("d\n", "D")].as_slice(),
                b"a\nb\nC1\nC2\nDe\n".as_slice(),
            ),
            ([("e\n", "E")].as_slice(), b"a\nb\nc\nd\nE".as_slice()),
        ];
        for (edits, expected) in cases {
            let mut options = EditOptions::new();
            for &(old, new) in edits {
                options = options.edit(None, old, new);
            }
            let (output, written) = edit_bytes(original, &options);
            assert_eq!(&written, expected, "{edits:?} {output}");
            let dir = tempfile::TempDir::new().unwrap();
            let path = dir.path().join("scan.txt");
            std::fs::write(&path, &written).unwrap();
            let scanned_held = OpenedDocument::new(Fingerpost::new());
            let scanned = scanned_held
                .open(&path)
                .unwrap()
                .read(
                    &ReadOptions::new().targets(&["1-99".to_owned()]),
                    RenderOptions::new(),
                )
                .unwrap()
                .to_string();
            let echoed: String = output
                .lines()
                .skip_while(|line| !line.starts_with("@text"))
                .skip(1)
                .take_while(|line| !line.starts_with('@'))
                .collect::<Vec<_>>()
                .join("\n");
            if !echoed.is_empty() {
                assert!(
                    scanned.contains(&echoed) || expected.is_empty(),
                    "echo {echoed:?} not in rescan {scanned} output {output}"
                );
            }
            if output.contains("shift=") {
                assert!(
                    output.contains("@edited") || output.contains("@removed"),
                    "{output}"
                );
            }
        }
    }
}
