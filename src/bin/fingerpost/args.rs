// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The command-line arguments, derived with `clap`. Doc comments on the fields are the help.

use std::path::PathBuf;

use clap::{ArgAction, ArgMatches, FromArgMatches, Parser};

/// Look up and edit long documents by section and fingerprint.
#[derive(Debug, Parser)]
#[command(version = env!("FINGERPOST_VERSION"), propagate_version = true)]
pub struct Args {
    #[command(subcommand)]
    pub command: Subcommand,

    /// Write diagnostics to stderr. Repeat for more detail.
    #[arg(short, long, action = ArgAction::Count, global = true)]
    pub verbose: u8,
}

impl Args {
    /// Pairs the switches of `edit` into [`EditSpec`]s. Other commands are left as they are.
    /// Called once after `clap` has accepted the command line, so a pairing error is printed
    /// as the same one-line usage error as before, not wrapped by `clap` with a usage block.
    ///
    /// # Errors
    ///
    /// The usage errors of [`EditArgs::pair`].
    pub fn pair_edits(&mut self) -> Result<(), clap::Error> {
        if let Subcommand::Edit(edit) = &mut self.command {
            edit.pair()?;
        }
        Ok(())
    }
}

/// Options shared by commands that open a document.
#[derive(Debug, clap::Args)]
#[command(next_help_heading = "File options")]
pub struct FileOptions {
    /// Limit in bytes on one output. Unset by default, and 0 means unset.
    #[arg(short, long, env = "FINGERPOST_LIMIT")]
    pub limit: Option<u64>,

    /// Read in this encoding. Detect it when omitted.
    #[arg(long)]
    pub encoding: Option<String>,

    /// Recognize headings in this format ('markdown' or 'text'), ignoring the extension.
    #[arg(long)]
    pub format: Option<String>,

    /// How many threads to use. 0 or omitted follows the size of the job.
    #[arg(long, env = "FINGERPOST_THREADS")]
    pub threads: Option<usize>,
}

/// One command and its own arguments. `find`, `read` (the outline when nothing is named, a check
/// when the target is a fingerprint), and `edit` mirror the MCP tools; `prompt` prints
/// vendor-neutral agent instructions for using the CLI.
#[derive(Debug, clap::Subcommand)]
pub enum Subcommand {
    /// Find patterns in the whole document or one section
    ///
    /// With --section, exactly one section must remain after dropping nested
    /// matches. A missing or ambiguous heading stops the search (not found or
    /// not unique).
    ///
    /// Per pattern, hits= counts distinct starting lines. hits=0 means no match.
    /// Case-only suggestions never count. match=inline means within one line,
    /// not identical spacing; match=wrapped spans lines. For edit --old, copy
    /// the printed text, not the pattern.
    /// For up to 5 starts, the rest of the text unit is shown too, or one line
    /// on each side for units over 8 lines. With -n, N: marks hits and N- the
    /// rest.
    ///
    /// Lines appear once, grouped by the smallest section. Later patterns use
    /// seen= for shared lines. Past 40 hit lines per pattern, @more section
    /// summarizes up to 15 sections with headings; @more text lists the rest.
    #[command(verbatim_doc_comment)]
    Find(FindArgs),
    /// Read sections or lines and check fingerprints. Omit targets for the outline
    ///
    /// A missing heading gives @error section <heading> not found and up to 3
    /// @similar paths with line ranges and bytes. Other results are kept, a
    /// bounded outline follows, and the command exits with status 1.
    ///
    /// Large sets of matches may list headings only. Limited outlines drop deeper
    /// levels first. Oversized sections can show their own text and @more section
    /// for direct children. Outside the outline, repeated headings use the
    /// shortest unique path or path=ambiguous.
    ///
    /// Fingerprints are checked even alongside other targets. state=same may
    /// flag parent=different. state=moved and state=changed return a new fp=;
    /// only changes include @text (blocks or a whole section). Spare space adds
    /// one unchanged nonblank N- line per side of a block within the section.
    /// After an in-place miss, multiple matches for heading and parent give
    /// @error section <old range> not unique with paths and no new fp=.
    #[command(verbatim_doc_comment)]
    Read(ReadArgs),
    /// Replace exact passages in one document, all or none
    ///
    /// Edits match the original document and must not overlap. If --old matched
    /// only after stripping N: or N- labels, label every line of --new (labels
    /// removed) or none. Partial labels reject the batch. A unique match that
    /// differs only in whitespace gives kind=whitespace and the exact source to
    /// copy, without writing. To replace a passage of many lines, give its
    /// first line in --old, its last in --end, and its section's fp= in
    /// --section instead of copying it whole.
    ///
    /// Success reports shift; edits scoped by fp= end with the section's new
    /// fp=. @saved shows up to six changed lines per run as saved; no need to
    /// reread those. @more text marks omitted changed lines. @removed and
    /// @replaced confirm writes without echo. For --all, count= counts
    /// replacements, not distinct starting lines like hits=; the numbers can
    /// differ.
    ///
    /// @error means nothing was written. Only multi-edit calls use edit= for
    /// input positions and start a rejection with @write applied=0 of=N.
    /// If the file was edited and the command then fails to write its output,
    /// verify the file before retrying.
    #[command(verbatim_doc_comment)]
    Edit(EditArgs),
    /// Print vendor-neutral agent instructions for using the CLI
    Prompt(PromptArgs),
}

/// The arguments of `find`.
#[derive(Debug, clap::Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "clap derives one bool per flag; the shell turns them into FindOptions and RenderOptions before the library, which keeps no such run of bools"
)]
pub struct FindArgs {
    /// File to search.
    pub file: PathBuf,

    /// Search one section and its subsections, by heading or an fp= from earlier output. Leading # marks prefer that level; 'A > B' selects B under A.
    #[arg(long, allow_hyphen_values = true)]
    pub section: Option<String>,

    /// Case-sensitive literals by default. Each whitespace run matches spaces or tabs and up to one line break in prose.
    pub patterns: Vec<String>,

    /// Treat all patterns as regular expressions.
    #[arg(short, long)]
    pub regex: bool,

    /// Ignore case.
    #[arg(short, long)]
    pub ignore_case: bool,

    /// Match whole words only.
    #[arg(short, long)]
    pub whole_word: bool,

    /// Omit section labels and surrounding lines.
    #[arg(short, long)]
    pub brief: bool,

    /// Also print the whole smallest section of each hit, as reading its heading would, within the output limit.
    #[arg(long, conflicts_with = "brief")]
    pub whole: bool,

    /// Prefix each hit line with its line number and ': ', each line shown around a hit with its number and '- '.
    #[arg(short = 'n', long)]
    pub line_number: bool,

    #[command(flatten)]
    pub options: FileOptions,
}

/// The arguments of `read`.
#[derive(Debug, clap::Args)]
pub struct ReadArgs {
    /// File to read.
    pub file: PathBuf,

    /// Heading words, lines, or fingerprints (12 or 24 joined words).
    ///
    /// Use a one-based line number or inclusive range (77 or 77-205).
    /// Leading # marks prefer that level; 'A > B' selects B under A.
    /// Use fp= to require a fingerprint. Bare targets are tried as lines,
    /// then a fingerprint, then a heading.
    #[arg(verbatim_doc_comment)]
    pub targets: Vec<String>,

    /// Include only N levels down. 0 is only this section's own text.
    #[arg(short, long)]
    pub depth: Option<usize>,

    /// Show plain text for sections and ranges. For checks, omit changed text and the new fp= on moves.
    #[arg(short, long)]
    pub brief: bool,

    /// Prefix each line of text with its line number and ': ', as find -n marks hit lines.
    #[arg(short = 'n', long)]
    pub line_number: bool,

    #[command(flatten)]
    pub options: FileOptions,
}

/// The arguments of `edit`: the file and, once [`EditArgs::pair`] has run, the edits bound
/// from `--section`, `--all`, `--end`, `--old` and `--new`. The Nth `--old` pairs with the
/// Nth `--new`. When there is only one edit, `--section`, `--all` and `--end` apply to it
/// regardless of position. With multiple edits, each applies only to the edit of the `--old`
/// right after it, or of the `--old` right before it when that edit's `--new` comes after it.
#[derive(Debug)]
pub struct EditArgs {
    /// File to edit.
    pub file: PathBuf,
    pub options: FileOptions,
    /// The edits, one per `--old` and the `--new` in the same position. Empty until [`EditArgs::pair`].
    pub edits: Vec<EditSpec>,
    unpaired: Option<UnpairedEditSwitches>,
}

impl EditArgs {
    /// Binds the switches once into [`Self::edits`].
    ///
    /// # Errors
    ///
    /// The usage errors of [`EditArgs::pair_edits`].
    fn pair(&mut self) -> Result<(), clap::Error> {
        let Some(unpaired) = self.unpaired.take() else {
            return Ok(());
        };
        self.edits = Self::pair_edits(
            unpaired.section,
            unpaired.all,
            unpaired.end,
            unpaired.old,
            unpaired.new,
        )?;
        Ok(())
    }

    /// The edits, one per `--old` and the `--new` in the same position, each limited by the
    /// `--section`, made for every place by the `--all` and taken through the `--end` that
    /// [`EditSwitchValues::bind`] binds to it, if any.
    ///
    /// # Errors
    ///
    /// Returns a usage error when an edit has no `--old` and `--new`; for `--section`, then
    /// `--all`, then `--end`, as [`EditSwitchValues::check`] says; or when an edit takes both
    /// `--all` and `--end`.
    fn pair_edits(
        section_switches: Vec<(usize, String)>,
        all_switches: Vec<(usize, ())>,
        end_switches: Vec<(usize, String)>,
        old_switches: Vec<(usize, String)>,
        new_switches: Vec<(usize, String)>,
    ) -> Result<Vec<EditSpec>, clap::Error> {
        if old_switches.is_empty() || old_switches.len() != new_switches.len() {
            return Err(usage("edit: an edit needs --old and --new"));
        }
        let old_indices: Vec<usize> = old_switches.iter().map(|&(index, _)| index).collect();
        let new_indices: Vec<usize> = new_switches.iter().map(|&(index, _)| index).collect();
        let sections = EditSwitchValues::bind(section_switches, &old_indices, &new_indices);
        let alls = EditSwitchValues::bind(all_switches, &old_indices, &new_indices);
        let ends = EditSwitchValues::bind(end_switches, &old_indices, &new_indices);
        sections.check("--section")?;
        alls.check("--all")?;
        ends.check("--end")?;
        if alls
            .values
            .iter()
            .zip(&ends.values)
            .any(|(all, end)| all.is_some() && end.is_some())
        {
            return Err(usage("edit: --all does not apply with --end"));
        }
        Ok(old_switches
            .into_iter()
            .zip(sections.values)
            .zip(alls.values)
            .zip(ends.values)
            .zip(new_switches)
            .map(|(((((_, old), section), all), end), (_, new))| EditSpec {
                section,
                mode: if let Some(end) = end {
                    EditMode::Passage { end }
                } else if all.is_some() {
                    EditMode::All
                } else {
                    EditMode::One
                },
                old,
                new,
            })
            .collect())
    }

    /// The values of the switch `id` of `matches`, paired with the command-line index each was
    /// written at (already in ascending order).
    fn pair_with_indices<T>(
        matches: &ArgMatches,
        id: &str,
        values: impl IntoIterator<Item = T>,
    ) -> Vec<(usize, T)> {
        matches
            .indices_of(id)
            .into_iter()
            .flatten()
            .zip(values)
            .collect()
    }
}

impl FromArgMatches for EditArgs {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        let EditSwitches {
            file,
            options,
            section,
            all,
            end,
            old,
            new,
        } = EditSwitches::from_arg_matches(matches)?;
        Ok(Self {
            file,
            options,
            edits: Vec::new(),
            unpaired: Some(UnpairedEditSwitches {
                section: Self::pair_with_indices(matches, "section", section),
                all: Self::pair_with_indices(matches, "all", all.into_iter().map(|_| ())),
                end: Self::pair_with_indices(matches, "end", end),
                old: Self::pair_with_indices(matches, "old", old),
                new: Self::pair_with_indices(matches, "new", new),
            }),
        })
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

impl clap::Args for EditArgs {
    fn augment_args(command: clap::Command) -> clap::Command {
        EditSwitches::augment_args(command)
    }

    fn augment_args_for_update(command: clap::Command) -> clap::Command {
        EditSwitches::augment_args_for_update(command)
    }
}

/// Which places one edit takes: the one place the old text has to be, every place of it, or
/// the passage from the old text through `end`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditMode {
    /// The one place the old text has to be.
    One,
    /// Every place of the old text.
    All,
    /// The passage from the old text through this end.
    Passage {
        /// The last line or lines of the passage.
        end: String,
    },
}

/// One edit: an optional section, by heading words or a fingerprint, the mode that says
/// which places it takes, the old text, and the new text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditSpec {
    /// The section that limits this edit, when one was given.
    pub section: Option<String>,
    /// Which places this edit takes.
    pub mode: EditMode,
    /// The exact text to edit.
    pub old: String,
    /// The text to put in its place. Empty deletes it.
    pub new: String,
}

/// The switches of `edit` as clap reads them, each kind on its own; [`EditArgs`] adds the
/// order they were written in.
#[derive(Debug, clap::Args)]
struct EditSwitches {
    /// File to edit.
    file: PathBuf,

    /// Limit the next --old to one section and its subsections. Put scoped edits first.
    ///
    /// Leading # marks prefer that level; 'A > B' selects B under A.
    /// An fp= from earlier output gives its section and requires it unchanged since.
    #[arg(long, allow_hyphen_values = true)]
    section: Vec<String>,

    /// Replace every occurrence of the next --old in scope instead of requiring a unique one; --old and --new stay on one line. Put such edits first.
    #[arg(long, action = ArgAction::Append, num_args = 0, default_missing_value = "true")]
    all: Vec<bool>,

    /// The exact last line(s) of a passage that starts at the next --old: --old through --end is replaced without copying the lines between. Needs --section to be the fp= of the section holding both. Put such edits first.
    #[arg(long, allow_hyphen_values = true)]
    end: Vec<String>,

    /// Nonempty exact text from the latest printed body, not a pattern or line number. Must be unique in scope unless --all is set.
    #[arg(long, allow_hyphen_values = true)]
    old: Vec<String>,

    /// Text to put in place of the --old in the same position. Empty deletes it.
    #[arg(long, allow_hyphen_values = true)]
    new: Vec<String>,

    #[command(flatten)]
    options: FileOptions,
}

/// The switches of `edit` with the command-line index of each occurrence, kept until
/// [`EditArgs::pair`] binds them.
#[derive(Debug)]
struct UnpairedEditSwitches {
    section: Vec<(usize, String)>,
    all: Vec<(usize, ())>,
    end: Vec<(usize, String)>,
    old: Vec<(usize, String)>,
    new: Vec<(usize, String)>,
}

/// The values of a switch that applies to one `--old`, one slot for each `--old`, and how its
/// occurrences sit among the edits: one bound to no edit, two bound to one, or the Nth bound to
/// another than the Nth.
#[derive(Debug)]
struct EditSwitchValues<T> {
    values: Vec<Option<T>>,
    has_trailing: bool,
    has_duplicate: bool,
    has_ordinal_mismatch: bool,
}

impl<T> EditSwitchValues<T> {
    /// The occurrences of `switch`, each with its command-line index, bound to an edit: when
    /// there is only one edit, every occurrence binds to it; otherwise each binds to the edit of
    /// the last of `old_indices` before it while that edit's `--new`, at the same place in
    /// `new_indices`, comes after it, else to the edit of the first of `old_indices` after it.
    fn bind(switch: Vec<(usize, T)>, old_indices: &[usize], new_indices: &[usize]) -> Self {
        let mut values: Vec<Option<T>> = old_indices.iter().map(|_| None).collect();
        let mut has_trailing = false;
        let mut has_duplicate = false;
        let mut has_ordinal_mismatch = false;
        for (count, (index, found)) in switch.into_iter().enumerate() {
            let edit = if old_indices.len() == 1 {
                0
            } else {
                let olds_before = old_indices.partition_point(|&old| old < index);
                match olds_before.checked_sub(1) {
                    Some(prior_edit)
                        if new_indices.get(prior_edit).is_some_and(|&new| new > index) =>
                    {
                        prior_edit
                    }
                    _ => olds_before,
                }
            };
            let Some(value) = values.get_mut(edit) else {
                has_trailing = true;
                continue;
            };
            has_duplicate |= value.replace(found).is_some();
            has_ordinal_mismatch |= count != edit;
        }
        Self {
            values,
            has_trailing,
            has_duplicate,
            has_ordinal_mismatch,
        }
    }

    /// Checks the placement of the switch written `name`.
    ///
    /// The Nth occurrence must be bound to the Nth edit, so the edits it applies to go first:
    /// when where it is written and how many come before it disagree, the command means one
    /// edit read by position and another read by count.
    ///
    /// # Errors
    ///
    /// Returns a usage error when an occurrence is bound to no edit, one edit has two
    /// bound to it, or the Nth is bound to another edit, in that order.
    fn check(&self, name: &str) -> Result<(), clap::Error> {
        if self.has_trailing {
            return Err(usage(&format!("edit: {name} belongs before --old")));
        }
        if self.has_duplicate {
            return Err(usage(&format!("edit: an edit takes one {name}")));
        }
        if self.has_ordinal_mismatch {
            return Err(usage(&format!(
                "edit: the Nth {name} belongs before the Nth --old"
            )));
        }
        Ok(())
    }
}

/// A usage message, printed as clap prints one.
fn usage(message: &str) -> clap::Error {
    clap::Error::raw(clap::error::ErrorKind::InvalidValue, format!("{message}\n"))
}

/// The arguments of `prompt`.
#[derive(Debug, clap::Args)]
pub struct PromptArgs {
    /// Emit open Agent Skills SKILL.md YAML frontmatter (`name` and `description`)
    #[arg(long)]
    pub skill: bool,
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use clap::error::ErrorKind;
    use clap::{CommandFactory, FromArgMatches};

    use super::{Args, EditMode, EditSpec, FindArgs, PromptArgs, ReadArgs, Subcommand};

    fn command_without_env() -> clap::Command {
        fn strip(command: clap::Command) -> clap::Command {
            command
                .mut_args(|arg| arg.env(None::<&'static str>))
                .mut_subcommands(strip)
        }
        strip(Args::command())
    }

    fn try_parse(args: &[&str]) -> Result<Args, clap::Error> {
        let matches = command_without_env()
            .try_get_matches_from(std::iter::once("fingerpost").chain(args.iter().copied()))?;
        let mut parsed = Args::from_arg_matches(&matches)?;
        parsed.pair_edits()?;
        Ok(parsed)
    }

    #[track_caller]
    fn parse(args: &[&str]) -> Args {
        try_parse(args).unwrap_or_else(|error| panic!("{error}"))
    }

    #[track_caller]
    fn parse_error(args: &[&str]) -> clap::Error {
        try_parse(args).expect_err("usage error")
    }

    fn find(args: Args) -> FindArgs {
        match args.command {
            Subcommand::Find(find_args) => find_args,
            Subcommand::Read(_) | Subcommand::Edit(_) | Subcommand::Prompt(_) => {
                panic!("expected find")
            }
        }
    }

    fn read(args: Args) -> ReadArgs {
        match args.command {
            Subcommand::Read(read_args) => read_args,
            Subcommand::Find(_) | Subcommand::Edit(_) | Subcommand::Prompt(_) => {
                panic!("expected read")
            }
        }
    }

    fn edit(args: Args) -> Vec<EditSpec> {
        match args.command {
            Subcommand::Edit(edit_args) => {
                assert_eq!(edit_args.file, PathBuf::from("README-zh.md"));
                edit_args.edits
            }
            Subcommand::Find(_) | Subcommand::Read(_) | Subcommand::Prompt(_) => {
                panic!("expected edit")
            }
        }
    }

    #[test]
    fn prompt_parses_default_and_skill_switch() {
        let plain = parse(&["prompt"]);
        assert!(matches!(
            plain.command,
            Subcommand::Prompt(PromptArgs { skill: false })
        ));
        let skill = parse(&["prompt", "--skill"]);
        assert!(matches!(
            skill.command,
            Subcommand::Prompt(PromptArgs { skill: true })
        ));
    }

    #[test]
    fn find_parses_several_patterns_and_its_switches() {
        let find_args = find(parse(&[
            "find",
            "README-zh.md",
            "pipefail",
            "set -e",
            "alpha",
            "-b",
            "-i",
            "-r",
            "-w",
        ]));
        assert_eq!(find_args.file, PathBuf::from("README-zh.md"));
        assert_eq!(find_args.patterns, ["pipefail", "set -e", "alpha"]);
        assert_eq!(find_args.section, None);
        assert!(find_args.brief);
        assert!(find_args.ignore_case);
        assert!(find_args.regex);
        assert!(find_args.whole_word);
        assert!(!find_args.line_number);

        let find_args = find(parse(&[
            "find",
            "README-zh.md",
            "pipefail",
            "--section",
            "Tools > ## Bash",
            "--brief",
            "--ignore-case",
            "--regex",
            "--whole-word",
            "--line-number",
        ]));
        assert_eq!(find_args.patterns, ["pipefail"]);
        assert_eq!(find_args.section.as_deref(), Some("Tools > ## Bash"));
        assert!(find_args.brief);
        assert!(find_args.ignore_case);
        assert!(find_args.regex);
        assert!(find_args.whole_word);
        assert!(find_args.line_number);

        let find_args = find(parse(&["find", "README-zh.md", "pipefail", "-n"]));
        assert!(find_args.line_number);

        let find_args = find(parse(&["find", "README-zh.md", "--", "--force"]));
        assert_eq!(find_args.patterns, ["--force"]);
    }

    #[test]
    fn read_parses_targets_depth_brief_and_line_numbers() {
        let read_args = read(parse(&["read", "README-zh.md"]));
        assert_eq!(read_args.file, PathBuf::from("README-zh.md"));
        assert_eq!(read_args.targets, Vec::<String>::new());
        assert_eq!(read_args.depth, None);
        assert!(!read_args.brief);
        assert!(!read_args.line_number);

        let read_args = read(parse(&[
            "read",
            "README-zh.md",
            "77-205",
            "Notable Changes",
            "-d",
            "0",
            "-b",
            "-n",
        ]));
        assert_eq!(read_args.targets, ["77-205", "Notable Changes"]);
        assert_eq!(read_args.depth, Some(0));
        assert!(read_args.brief);
        assert!(read_args.line_number);

        let read_args = read(parse(&[
            "read",
            "README-zh.md",
            "--depth",
            "1",
            "--brief",
            "--line-number",
            "--",
            "docs",
        ]));
        assert_eq!(read_args.targets, ["docs"]);
        assert_eq!(read_args.depth, Some(1));
        assert!(read_args.brief);
        assert!(read_args.line_number);
    }

    #[test]
    fn preparing_an_edit_keeps_the_original_strings() {
        let edits = edit(parse(&[
            "edit",
            "README-zh.md",
            "--new",
            "replacement",
            "--section",
            "A",
            "--old",
            "original",
        ]));
        assert_eq!(
            edits,
            [EditSpec {
                section: Some("A".to_owned()),
                mode: EditMode::One,
                old: "original".to_owned(),
                new: "replacement".to_owned(),
            }]
        );
    }

    #[test]
    fn edit_parses_old_new_and_an_optional_section() {
        let edit_args = edit(parse(&[
            "edit",
            "README-zh.md",
            "--old",
            "old text",
            "--new",
            "new text",
        ]));
        assert_eq!(
            edit_args,
            [EditSpec {
                section: None,
                mode: EditMode::One,
                old: "old text".to_owned(),
                new: "new text".to_owned(),
            }]
        );

        let edit_args = edit(parse(&[
            "edit",
            "README-zh.md",
            "--section",
            "Daily usage",
            "--old",
            "## Daily usage",
            "--new",
            "## Daily usage (Bash)",
            "--old",
            "second",
            "--new",
            "2nd",
        ]));
        assert_eq!(
            edit_args,
            [
                EditSpec {
                    section: Some("Daily usage".to_owned()),
                    mode: EditMode::One,
                    old: "## Daily usage".to_owned(),
                    new: "## Daily usage (Bash)".to_owned(),
                },
                EditSpec {
                    section: None,
                    mode: EditMode::One,
                    old: "second".to_owned(),
                    new: "2nd".to_owned(),
                },
            ]
        );
    }

    #[track_caller]
    fn edits(args: &[&str]) -> Vec<(Option<String>, String)> {
        let mut full = vec!["edit", "README-zh.md"];
        full.extend_from_slice(args);
        edit(parse(&full))
            .into_iter()
            .map(|spec| (spec.section, spec.old))
            .collect()
    }

    #[track_caller]
    fn edits_error(args: &[&str]) -> String {
        let mut full = vec!["edit", "README-zh.md"];
        full.extend_from_slice(args);
        parse_error(&full).to_string()
    }

    #[test]
    fn edit_binds_each_section_to_the_old_after_it() {
        assert_eq!(
            edits(&[
                "--section",
                "A",
                "--old",
                "a",
                "--new",
                "1",
                "--section",
                "B",
                "--old",
                "b",
                "--new",
                "2",
            ]),
            [
                (Some("A".to_owned()), "a".to_owned()),
                (Some("B".to_owned()), "b".to_owned()),
            ]
        );
        assert_eq!(
            edits(&[
                "--section",
                "A",
                "--old",
                "a",
                "--new",
                "1",
                "--old",
                "b",
                "--new",
                "2",
            ]),
            [
                (Some("A".to_owned()), "a".to_owned()),
                (None, "b".to_owned()),
            ]
        );
        assert_eq!(
            edits(&[
                "--section=A",
                "-l",
                "3",
                "--old",
                "a",
                "--old",
                "b",
                "--new",
                "1",
                "--new",
                "2",
            ]),
            [
                (Some("A".to_owned()), "a".to_owned()),
                (None, "b".to_owned()),
            ]
        );
    }

    #[test]
    fn edit_binds_a_section_between_an_old_and_its_new_to_that_old() {
        assert_eq!(
            edits(&[
                "--old",
                "a",
                "--section",
                "A",
                "--new",
                "1",
                "--old",
                "b",
                "--new",
                "2",
            ]),
            [
                (Some("A".to_owned()), "a".to_owned()),
                (None, "b".to_owned()),
            ]
        );
        assert_eq!(
            edits(&[
                "--old",
                "a",
                "--section",
                "A",
                "--old",
                "b",
                "--new",
                "1",
                "--section",
                "B",
                "--new",
                "2",
            ]),
            [
                (Some("A".to_owned()), "a".to_owned()),
                (Some("B".to_owned()), "b".to_owned()),
            ]
        );
    }

    #[test]
    fn edit_rejects_a_section_out_of_place() {
        let out_of_place = "error: edit: the Nth --section belongs before the Nth --old\n";
        assert_eq!(
            edits_error(&[
                "--old",
                "only_b",
                "--new",
                "B1",
                "--section",
                "B",
                "--old",
                "target",
                "--new",
                "WRONG_WRITE",
            ]),
            out_of_place
        );
        assert_eq!(
            edits_error(&[
                "--section",
                "A",
                "--old",
                "a",
                "--new",
                "1",
                "--old",
                "b",
                "--new",
                "2",
                "--section",
                "C",
                "--old",
                "c",
                "--new",
                "3",
            ]),
            out_of_place
        );
        assert_eq!(
            edits_error(&[
                "--old",
                "a",
                "--new",
                "1",
                "--old",
                "b",
                "--new",
                "2",
                "--section",
                "A",
            ]),
            "error: edit: --section belongs before --old\n"
        );
        assert_eq!(
            edits_error(&[
                "--section",
                "A",
                "--old",
                "a",
                "--new",
                "1",
                "--section",
                "B",
            ]),
            "error: edit: an edit takes one --section\n"
        );
        assert_eq!(
            edits_error(&[
                "--section",
                "A",
                "--section",
                "B",
                "--old",
                "a",
                "--new",
                "1"
            ]),
            "error: edit: an edit takes one --section\n"
        );
        assert_eq!(
            edits_error(&["--section", "A", "--old", "a"]),
            "error: edit: an edit needs --old and --new\n"
        );
    }

    #[track_caller]
    fn all_edits(args: &[&str]) -> Vec<(Option<String>, bool, String)> {
        let mut full = vec!["edit", "README-zh.md"];
        full.extend_from_slice(args);
        edit(parse(&full))
            .into_iter()
            .map(|spec| (spec.section, matches!(spec.mode, EditMode::All), spec.old))
            .collect()
    }

    #[test]
    fn edit_binds_each_all_to_the_old_after_it_with_or_without_a_section() {
        assert_eq!(
            all_edits(&[
                "--all", "--old", "a", "--new", "1", "--old", "b", "--new", "2"
            ]),
            [(None, true, "a".to_owned()), (None, false, "b".to_owned())]
        );
        assert_eq!(
            all_edits(&[
                "--section",
                "A",
                "--all",
                "--old",
                "a",
                "--new",
                "1",
                "--all",
                "--section",
                "B",
                "--old",
                "b",
                "--new",
                "2",
                "--old",
                "c",
                "--new",
                "3",
            ]),
            [
                (Some("A".to_owned()), true, "a".to_owned()),
                (Some("B".to_owned()), true, "b".to_owned()),
                (None, false, "c".to_owned()),
            ]
        );
    }

    #[test]
    fn edit_rejects_an_all_out_of_place() {
        assert_eq!(
            edits_error(&[
                "--old", "a", "--new", "1", "--old", "b", "--new", "2", "--all",
            ]),
            "error: edit: --all belongs before --old\n"
        );
        assert_eq!(
            edits_error(&["--all", "--all", "--old", "a", "--new", "1"]),
            "error: edit: an edit takes one --all\n"
        );
        assert_eq!(
            edits_error(&["--all", "--old", "a", "--new", "1", "--all"]),
            "error: edit: an edit takes one --all\n"
        );
        assert_eq!(
            edits_error(&[
                "--old", "a", "--new", "1", "--all", "--old", "b", "--new", "2"
            ]),
            "error: edit: the Nth --all belongs before the Nth --old\n"
        );
        assert_eq!(
            edits_error(&[
                "--all",
                "--old",
                "a",
                "--new",
                "1",
                "--section",
                "B",
                "--old",
                "b",
                "--new",
                "2"
            ]),
            "error: edit: the Nth --section belongs before the Nth --old\n"
        );
        let error = parse_error(&[
            "edit",
            "README-zh.md",
            "--all=true",
            "--old",
            "a",
            "--new",
            "1",
        ]);
        assert_eq!(error.kind(), ErrorKind::TooManyValues, "{error}");
    }

    #[track_caller]
    fn end_edits(args: &[&str]) -> Vec<(Option<String>, Option<String>, String)> {
        let mut full = vec!["edit", "README-zh.md"];
        full.extend_from_slice(args);
        edit(parse(&full))
            .into_iter()
            .map(|spec| {
                let end = match spec.mode {
                    EditMode::Passage { end } => Some(end),
                    EditMode::One | EditMode::All => None,
                };
                (spec.section, end, spec.old)
            })
            .collect()
    }

    #[test]
    fn edit_binds_each_end_to_the_old_after_it() {
        assert_eq!(
            end_edits(&[
                "--section",
                "fp=A",
                "--end",
                "z",
                "--old",
                "a",
                "--new",
                "1",
                "--old",
                "b",
                "--new",
                "2",
            ]),
            [
                (
                    Some("fp=A".to_owned()),
                    Some("z".to_owned()),
                    "a".to_owned()
                ),
                (None, None, "b".to_owned()),
            ]
        );
        assert_eq!(
            end_edits(&["--end", "-z", "--old", "a", "--new", "1"]),
            [(None, Some("-z".to_owned()), "a".to_owned())]
        );
    }

    #[test]
    fn edit_binds_an_end_or_all_between_an_old_and_its_new_to_that_old() {
        assert_eq!(
            end_edits(&[
                "--section",
                "fp=A",
                "--old",
                "a",
                "--end",
                "z",
                "--new",
                "1",
                "--section",
                "fp=B",
                "--old",
                "b",
                "--end",
                "y",
                "--new",
                "2",
            ]),
            [
                (
                    Some("fp=A".to_owned()),
                    Some("z".to_owned()),
                    "a".to_owned()
                ),
                (
                    Some("fp=B".to_owned()),
                    Some("y".to_owned()),
                    "b".to_owned()
                ),
            ]
        );
        assert_eq!(
            all_edits(&[
                "--old", "a", "--all", "--new", "1", "--old", "b", "--new", "2"
            ]),
            [(None, true, "a".to_owned()), (None, false, "b".to_owned())]
        );
        assert_eq!(
            edits_error(&["--end", "z", "--old", "a", "--end", "y", "--new", "1"]),
            "error: edit: an edit takes one --end\n"
        );
    }

    #[test]
    fn edit_binds_trailing_switches_when_there_is_one_edit() {
        assert_eq!(
            edits(&["--old", "a", "--new", "1", "--section", "A"]),
            [(Some("A".to_owned()), "a".to_owned())]
        );
        assert_eq!(
            all_edits(&["--old", "a", "--new", "1", "--all"]),
            [(None, true, "a".to_owned())]
        );
        assert_eq!(
            all_edits(&["--old", "a", "--new", "1", "--section", "A", "--all"]),
            [(Some("A".to_owned()), true, "a".to_owned())]
        );
        assert_eq!(
            end_edits(&[
                "--old",
                "a",
                "--new",
                "1",
                "--section",
                "fp=A",
                "--end",
                "z"
            ]),
            [(
                Some("fp=A".to_owned()),
                Some("z".to_owned()),
                "a".to_owned()
            )]
        );
    }

    #[test]
    fn edit_rejects_an_end_out_of_place_or_with_all() {
        assert_eq!(
            edits_error(&[
                "--old", "a", "--new", "1", "--old", "b", "--new", "2", "--end", "z",
            ]),
            "error: edit: --end belongs before --old\n"
        );
        assert_eq!(
            edits_error(&["--old", "a", "--new", "1", "--all", "--end", "z"]),
            "error: edit: --all does not apply with --end\n"
        );
        assert_eq!(
            edits_error(&[
                "--old", "a", "--new", "1", "--end", "z", "--old", "b", "--new", "2"
            ]),
            "error: edit: the Nth --end belongs before the Nth --old\n"
        );
        assert_eq!(
            edits_error(&["--all", "--end", "z", "--old", "a", "--new", "1"]),
            "error: edit: --all does not apply with --end\n"
        );
    }

    #[test]
    fn edit_rejects_line_number() {
        for args in [
            &["edit", "README-zh.md", "--old", "old", "--new", "new", "-n"][..],
            &[
                "edit",
                "README-zh.md",
                "--old",
                "old",
                "--new",
                "new",
                "--line-number",
            ][..],
            &["edit", "-n", "README-zh.md", "--old", "old", "--new", "new"][..],
        ] {
            let error = parse_error(args);
            assert_eq!(error.kind(), ErrorKind::UnknownArgument, "{error}");
        }
    }

    #[test]
    fn fingerprint_switch_is_an_unknown_argument() {
        for args in [
            &["read", "README-zh.md", "77", "-f", "fp"][..],
            &["read", "README-zh.md", "77", "--fingerprint", "fp"][..],
            &[
                "edit",
                "README-zh.md",
                "--old",
                "77",
                "--new",
                "new",
                "-f",
                "fp",
            ][..],
            &[
                "edit",
                "README-zh.md",
                "--old",
                "77",
                "--new",
                "new",
                "--fingerprint",
                "fp",
            ][..],
            &["find", "README-zh.md", "pipefail", "-f", "fp"][..],
        ] {
            let error = parse_error(args);
            assert_eq!(
                error.kind(),
                ErrorKind::UnknownArgument,
                "{args:?}: {error}"
            );
        }
    }

    #[test]
    fn file_options_parse_after_each_document_command() {
        let commands: &[&[&str]] = &[
            &["find", "README-zh.md", "pipefail"],
            &["read", "README-zh.md"],
            &["edit", "README-zh.md", "--old", "old", "--new", "new"],
        ];
        for command in commands {
            let mut args = command.to_vec();
            args.extend([
                "-l",
                "12",
                "--encoding",
                "gbk",
                "--format",
                "markdown",
                "--threads",
                "4",
                "-vv",
            ]);
            let parsed = parse(&args);
            let options = match parsed.command {
                Subcommand::Find(find) => find.options,
                Subcommand::Read(read) => read.options,
                Subcommand::Edit(edit) => edit.options,
                Subcommand::Prompt(_) => panic!("expected a document command"),
            };
            assert_eq!(options.limit, Some(12), "{command:?}");
            assert_eq!(options.encoding.as_deref(), Some("gbk"), "{command:?}");
            assert_eq!(options.format.as_deref(), Some("markdown"), "{command:?}");
            assert_eq!(options.threads, Some(4), "{command:?}");
            assert_eq!(parsed.verbose, 2, "{command:?}");
        }

        let parsed = parse(&["--verbose", "read", "--limit", "8", "README-zh.md"]);
        assert_eq!(parsed.verbose, 1);
        let options = read(parsed).options;
        assert_eq!(options.limit, Some(8));
        assert_eq!(options.encoding, None);
        assert_eq!(options.format, None);
        assert_eq!(options.threads, None);

        assert_eq!(parse(&["-v", "read", "README-zh.md"]).verbose, 1);
        assert_eq!(parse(&["read", "README-zh.md", "-vvv"]).verbose, 3);
        assert_eq!(parse(&["prompt", "-v"]).verbose, 1);
    }

    #[test]
    fn file_options_are_rejected_before_the_command_and_on_prompt() {
        for (flag, value) in [
            ("--encoding", "utf-8"),
            ("--format", "text"),
            ("--limit", "8"),
            ("-l", "8"),
            ("--threads", "1"),
        ] {
            for args in [
                &[flag, value, "read", "note.md"][..],
                &["prompt", flag, value],
            ] {
                let error = parse_error(args);
                assert_eq!(
                    error.kind(),
                    ErrorKind::UnknownArgument,
                    "{args:?}: {error}"
                );
            }
        }
    }

    #[test]
    fn limit_and_threads_accept_zero_but_reject_empty_values() {
        let parsed = read(parse(&[
            "read",
            "README-zh.md",
            "--limit",
            "0",
            "--threads",
            "0",
        ]));
        assert_eq!(parsed.options.limit, Some(0));
        assert_eq!(parsed.options.threads, Some(0));

        let parsed = read(parse(&["read", "README-zh.md", "-l", "0"]));
        assert_eq!(parsed.options.limit, Some(0));

        for flag in ["--limit", "--threads"] {
            let error = parse_error(&["read", "README-zh.md", flag, ""]);
            assert_eq!(error.kind(), ErrorKind::ValueValidation, "{error}");
        }
    }

    #[test]
    fn non_integer_limit_and_threads_report_parse_int_error() {
        let limit = parse_error(&["read", "README-zh.md", "--limit", "12k"]);
        let limit_message = "12k".parse::<u64>().unwrap_err().to_string();
        assert!(limit.to_string().contains(&limit_message), "{limit}");

        let threads = parse_error(&["read", "README-zh.md", "--threads", "12k"]);
        let threads_message = "12k".parse::<usize>().unwrap_err().to_string();
        assert!(threads.to_string().contains(&threads_message), "{threads}");
    }

    #[test]
    fn clap_rejects_empty_file_arguments() {
        let samples: &[&[&str]] = &[
            &["find", "", "pipefail"],
            &["read", ""],
            &["edit", "", "--old", "old", "--new", "new"],
        ];
        for sample in samples {
            assert_eq!(
                parse_error(sample).kind(),
                ErrorKind::InvalidValue,
                "{sample:?}"
            );
        }
    }

    #[test]
    fn help_and_version_do_not_use_stderr() {
        for args in [
            &["--help"][..],
            &["-h"][..],
            &["--version"][..],
            &["-V"][..],
            &["help"][..],
            &["prompt", "--version"][..],
            &["find", "--help"][..],
            &["read", "-h"][..],
            &["edit", "-h"][..],
        ] {
            let error = parse_error(args);
            assert!(!error.use_stderr(), "{args:?}: {error}");
            assert!(
                matches!(
                    error.kind(),
                    ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
                ),
                "{args:?}: {:?}",
                error.kind(),
            );
        }
    }

    #[test]
    fn find_whole_conflicts_with_brief() {
        let error = parse_error(&["find", "README-zh.md", "pipefail", "--whole", "--brief"]);
        assert_eq!(error.kind(), ErrorKind::ArgumentConflict, "{error}");
    }

    #[test]
    fn help_lists_file_options_only_for_document_commands() {
        for args in [&["--help"][..], &["prompt", "--help"]] {
            let help = parse_error(args).to_string();
            for flag in ["--encoding", "--format", "--limit", "--threads"] {
                assert!(!help.contains(flag), "{help}");
            }
        }
        for name in ["read", "find", "edit"] {
            let help = parse_error(&[name, "--help"]).to_string();
            let (_, file_options) = help.split_once("File options:").unwrap();
            assert!(file_options.contains("'markdown' or 'text'"), "{help}");
            for flag in ["--encoding", "--format", "--limit", "--threads"] {
                assert!(file_options.contains(flag), "{help}");
            }
        }
    }

    #[test]
    fn edit_help_distinguishes_output_failure_from_an_unknown_write_outcome() {
        let edit = parse_error(&["edit", "--help"]).to_string();
        assert!(!edit.contains("write outcome unknown"), "{edit}");
        assert!(
            edit.contains("If the file was edited and the command then fails to write its output"),
            "{edit}"
        );
    }
}
