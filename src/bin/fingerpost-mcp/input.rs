// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Each tool's arguments, the shapes outside the schema they also take, and the schema
//! generated from them. A field's doc comment is its parameter description: `schemars`
//! exports it, and an array field's description moves onto its items.

use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

use rmcp::model::JsonObject;
use rmcp::serde_json::{self, Value};
use schemars::generate::SchemaSettings;
use schemars::transform::{RecursiveTransform, Transform};
use schemars::{JsonSchema, Schema};
use serde::Deserialize;
use serde::de::{DeserializeOwned, Error as _};

/// Builds the JSON schema of argument type `T`: sets `additionalProperties: false`, drops
/// `title`, `$schema`, and each property's `default`, does not export optional fields as a
/// union that includes `"null"`, and moves an array field's description onto its `items`
/// object. Property cleanup also applies to nested objects, such as `EditSpec`, which is
/// inlined rather than put in `$defs`.
#[must_use]
fn input_schema<T: JsonSchema>() -> Arc<JsonObject> {
    fn normalize_properties(schema: &mut Schema) {
        let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) else {
            return;
        };
        for property in properties.values_mut().filter_map(Value::as_object_mut) {
            property.remove("default");
            if let Some(types) = property.get_mut("type").and_then(Value::as_array_mut) {
                types.retain(|kind| kind != "null");
                if types.len() == 1 {
                    let kind = types.remove(0);
                    property.insert("type".into(), kind);
                }
            }
            if property.get("items").is_some_and(Value::is_object)
                && let Some(description) = property.remove("description")
                && let Some(items) = property.get_mut("items").and_then(Value::as_object_mut)
            {
                items.insert("description".into(), description);
            }
        }
    }

    let mut schema = SchemaSettings::draft2020_12()
        .with(|settings| {
            settings.meta_schema = None;
            settings.inline_subschemas = true;
        })
        .into_generator()
        .into_root_schema_for::<T>();
    schema.remove("title");
    schema.insert("additionalProperties".into(), false.into());
    RecursiveTransform(normalize_properties).transform(&mut schema);
    Arc::new(std::mem::take(schema.ensure_object()))
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FindInput {
    /// Absolute path.
    pub path: PathBuf,
    /// Search only this section and its subsections: heading words as in `doc_read`, or an fp= from earlier output.
    #[serde(default)]
    pub section: Option<String>,
    /// Case-sensitive literal unless regex is true.
    pub patterns: Vec<String>,
    /// Treat all patterns as regular expressions.
    #[serde(default)]
    pub regex: bool,
    /// Also print the whole smallest section of each hit, as reading its heading would, within the output limit.
    #[serde(default)]
    pub whole: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadInput {
    /// Absolute path.
    pub path: PathBuf,
    /// Heading words, or an fp= from earlier output to check its section. Leading # marks pick a level; A > B selects B under A.
    #[serde(default)]
    pub sections: Vec<String>,
    // Keep lines as strings. ReadOptions reports each malformed range or fingerprint in the
    // result; rejecting it here would discard the other targets.
    /// A [start, end] pair of line numbers, both included, such as [77, 205]; one line is [77, 77].
    #[serde(default, deserialize_with = "deserialize_line_ranges")]
    #[schemars(schema_with = "line_pairs_schema")]
    pub lines: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub struct EditSpec {
    /// Edit only within this section and its subsections: heading words as in `doc_read`, or an fp= from earlier output.
    #[serde(default)]
    pub section: Option<String>,
    /// Exact text from the latest output, unique in scope; not a line number.
    pub old: String,
    /// Replacement text; empty deletes. If old kept N: or N- labels, label every line of new or none.
    pub new: String,
    /// Replace every occurrence in scope instead of requiring a unique one; old and new stay on one line.
    #[serde(default)]
    pub all: bool,
    /// Exact last line(s) of the passage that starts at old; needs section to be an fp=.
    #[serde(default)]
    pub end: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditInput {
    /// Absolute path.
    pub path: PathBuf,
    /// Matched against the original document; must not overlap.
    pub edits: Vec<EditSpec>,
}

/// The call error for a `lines` value that is not a list of `[start, end]` pairs.
const LINES_SHAPE_ERROR: &str =
    "lines takes [start, end] pairs of line numbers, such as [[77, 205], [3, 3]]";

/// The schema of `doc_read`'s `lines`: a list of `[start, end]` pairs of integers.
fn line_pairs_schema(_: &mut schemars::SchemaGenerator) -> Schema {
    schemars::json_schema!({
        "type": "array",
        "items": {"type": "array", "items": {"type": "integer"}, "minItems": 2, "maxItems": 2}
    })
}

/// Deserializes the `lines` of `doc_read`: each entry a `[start, end]` pair of JSON numbers,
/// passed on as the text `start-end`, or `start` when the two are the same, so a 0, a
/// negative number or a fraction is reported in the result as a malformed range is.
/// Anything else is a call error.
fn deserialize_line_ranges<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    let Value::Array(entries) = Value::deserialize(deserializer)? else {
        return Err(D::Error::custom(LINES_SHAPE_ERROR));
    };
    entries
        .iter()
        .map(|entry| format_line_pair(entry).ok_or_else(|| D::Error::custom(LINES_SHAPE_ERROR)))
        .collect()
}

/// The `[start, end]` pair a printed line or range names, such as `77` or `77-205`.
fn parse_printed_range(value: &Value) -> Option<Value> {
    let text = value.as_str()?;
    let (start, end) = text.split_once('-').unwrap_or((text, text));
    let parse_digits = |part: &str| {
        part.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| part.parse::<u64>().ok())
            .flatten()
    };
    Some(Value::Array(vec![
        Value::Number(parse_digits(start)?.into()),
        Value::Number(parse_digits(end)?.into()),
    ]))
}

/// The text of one `[start, end]` pair, or `None` when `entry` is not two numbers.
fn format_line_pair(entry: &Value) -> Option<String> {
    let [Value::Number(start), Value::Number(end)] = entry.as_array()?.as_slice() else {
        return None;
    };
    Some(if start == end {
        start.to_string()
    } else {
        format!("{start}-{end}")
    })
}

/// A tool's arguments as a call sends them: shapes models send outside the schema are
/// rewritten into it by `T::prepare` or refused with its text, then the object is
/// deserialized as `T`, so every other mistake fails with the text `T` gives, then
/// `T::validate` checks rules the schema types cannot. The schema stays `T`'s and does
/// not name these shapes.
#[derive(Debug)]
pub struct PreparedInput<T>(pub T);

/// Fields a host's call wrapper leaks into the arguments of any tool.
const HOST_FIELDS: [&str; 2] = ["description", "mcpDetails"];

/// The shapes outside the schema that a tool's arguments take, and the checks that wait
/// until those arguments match the schema.
pub trait PrepareInput: DeserializeOwned {
    /// Rewrites `arguments` into the schema's shape, or returns why the call fails.
    ///
    /// # Errors
    ///
    /// The text of the call error, naming the field and the shape it takes.
    fn prepare(arguments: &mut JsonObject) -> Result<(), &'static str>;

    /// Checks the typed input after it matches the schema.
    ///
    /// # Errors
    ///
    /// The text of the call error.
    fn validate(_input: &Self) -> Result<(), &'static str> {
        Ok(())
    }
}

impl<'de, T: PrepareInput> Deserialize<'de> for PreparedInput<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut arguments = JsonObject::deserialize(deserializer)?;
        for field in HOST_FIELDS {
            arguments.remove(field);
        }
        T::prepare(&mut arguments).map_err(D::Error::custom)?;
        let input: T =
            serde_json::from_value(Value::Object(arguments)).map_err(D::Error::custom)?;
        T::validate(&input).map_err(D::Error::custom)?;
        Ok(PreparedInput(input))
    }
}

/// A `regex` string is the pattern when there is none.
impl PrepareInput for FindInput {
    fn prepare(arguments: &mut JsonObject) -> Result<(), &'static str> {
        if arguments.get("regex").is_some_and(Value::is_string) {
            let no_patterns = arguments
                .get("patterns")
                .is_none_or(|patterns| patterns.as_array().is_some_and(Vec::is_empty));
            if !no_patterns {
                return Err("regex takes true or false; put the expression in patterns");
            }
            if let Some(pattern) = arguments.insert("regex".to_owned(), Value::Bool(true)) {
                arguments.insert("patterns".to_owned(), Value::Array(vec![pattern]));
            }
        }
        Ok(())
    }
}

/// A `section` string is one more section, after those in `sections`; `lines` given as two
/// numbers is that one pair. A printed range such as `77-205`, or a list of those, is the
/// same pair the schema asks for.
impl PrepareInput for ReadInput {
    fn prepare(arguments: &mut JsonObject) -> Result<(), &'static str> {
        if let Some(lines) = arguments.get_mut("lines") {
            if let Some(pair) = parse_printed_range(lines) {
                *lines = Value::Array(vec![pair]);
            } else if lines.as_array().is_some_and(|entries| {
                matches!(entries.as_slice(), [Value::Number(_), Value::Number(_)])
            }) {
                let pair = lines.take();
                *lines = Value::Array(vec![pair]);
            } else if let Some(entries) = lines.as_array_mut() {
                for entry in entries {
                    if let Some(pair) = parse_printed_range(entry) {
                        *entry = pair;
                    }
                }
            }
        }
        if arguments.get("section").is_some_and(Value::is_string)
            && arguments.get("sections").is_none_or(Value::is_array)
            && let Some(section) = arguments.remove("section")
            && let Value::Array(sections) = arguments
                .entry("sections")
                .or_insert_with(|| Value::Array(Vec::new()))
        {
            sections.push(section);
        }
        Ok(())
    }
}

/// A passage takes every line from `old` through `end`, not every place of `old`.
impl PrepareInput for EditInput {
    fn prepare(_arguments: &mut JsonObject) -> Result<(), &'static str> {
        Ok(())
    }

    fn validate(input: &Self) -> Result<(), &'static str> {
        if input
            .edits
            .iter()
            .any(|edit| edit.all && edit.end.is_some())
        {
            return Err("all does not apply with end: a passage is one place, old through end");
        }
        Ok(())
    }
}

/// The schema of `doc_find`, built on first use.
pub static FIND_SCHEMA: LazyLock<Arc<JsonObject>> = LazyLock::new(input_schema::<FindInput>);
/// The schema of `doc_read`, built on first use.
pub static READ_SCHEMA: LazyLock<Arc<JsonObject>> = LazyLock::new(input_schema::<ReadInput>);
/// The schema of `doc_edit`, built on first use.
pub static EDIT_SCHEMA: LazyLock<Arc<JsonObject>> = LazyLock::new(input_schema::<EditInput>);

#[cfg(test)]
mod tests {
    use rmcp::serde_json::{self, Value, json};

    use super::{
        EDIT_SCHEMA, EditInput, FIND_SCHEMA, FindInput, PrepareInput, PreparedInput, READ_SCHEMA,
        ReadInput,
    };

    fn prepared<T: PrepareInput>(arguments: &Value) -> Result<T, String> {
        serde_json::from_value::<PreparedInput<T>>(arguments.clone())
            .map(|PreparedInput(input)| input)
            .map_err(|error| error.to_string())
    }

    fn strict<T: PrepareInput>(arguments: &Value) -> Result<T, String> {
        serde_json::from_value::<T>(arguments.clone()).map_err(|error| error.to_string())
    }

    #[test]
    fn read_takes_a_section_string_after_its_sections() {
        let both = json!({"path": "/a.md", "sections": ["A"], "section": "B"});
        assert_eq!(prepared::<ReadInput>(&both).unwrap().sections, ["A", "B"]);
        let alone = json!({"path": "/a.md", "section": "B", "lines": [[3, 3]]});
        let input = prepared::<ReadInput>(&alone).unwrap();
        assert_eq!(input.sections, ["B"]);
        assert_eq!(input.lines, ["3"]);
        let list = json!({"path": "/a.md", "section": ["B"]});
        let error = prepared::<ReadInput>(&list).unwrap_err();
        assert!(error.starts_with("unknown field `section`"), "{error}");
    }

    /// `section` stays in the object when `sections` is not an array, so the type error
    /// still names `sections` and a later correction does not lose `section`.
    #[test]
    fn section_string_is_kept_when_sections_is_not_an_array() {
        let arguments = json!({"path": "/a.md", "sections": "A", "section": "B"});
        let error = prepared::<ReadInput>(&arguments).unwrap_err();
        assert!(
            error.contains("section"),
            "the refused call still names section: {error}"
        );
        let kept = json!({"path": "/a.md", "sections": ["A"], "section": "B"});
        assert_eq!(prepared::<ReadInput>(&kept).unwrap().sections, ["A", "B"]);
    }

    #[test]
    fn read_lines_pass_each_pair_on_as_its_range_text() {
        let pairs =
            json!({"path": "/a.md", "lines": [[1, 2], [3, 3], [0, 4], [-2, 5], [2.0, 6], [9, 7]]});
        let ranges = ["1-2", "3", "0-4", "-2-5", "2.0-6", "9-7"];
        assert_eq!(prepared::<ReadInput>(&pairs).unwrap().lines, ranges);
        assert_eq!(strict::<ReadInput>(&pairs).unwrap().lines, ranges);
    }

    #[test]
    fn read_lines_given_as_two_numbers_are_that_one_pair() {
        let flat = json!({"path": "/a.md", "lines": [527, 574]});
        assert_eq!(prepared::<ReadInput>(&flat).unwrap().lines, ["527-574"]);
        assert_eq!(
            strict::<ReadInput>(&flat).unwrap_err(),
            super::LINES_SHAPE_ERROR
        );
    }

    #[test]
    fn read_lines_take_the_printed_range_text() {
        for (lines, want) in [
            (json!("95-150"), &["95-150"][..]),
            (json!("77"), &["77"][..]),
            (json!(["77-205"]), &["77-205"][..]),
            (json!(["77", "80-81"]), &["77", "80-81"][..]),
        ] {
            assert_eq!(
                prepared::<ReadInput>(&json!({"path": "/a.md", "lines": lines}))
                    .unwrap()
                    .lines,
                want
            );
        }
        assert_eq!(
            strict::<ReadInput>(&json!({"path": "/a.md", "lines": ["77-205"]})).unwrap_err(),
            super::LINES_SHAPE_ERROR
        );
        assert!(
            prepared::<ReadInput>(&json!({"path": "/a.md", "lines": "+77"})).is_err(),
            "a leading plus is not a printed range"
        );
    }

    #[test]
    fn read_lines_refuse_anything_but_pairs() {
        for lines in [
            json!(533),
            json!([77]),
            json!([1, 2, 3]),
            json!([[1]]),
            json!([[1, 2, 3]]),
            json!([["1", "2"]]),
            json!([[1, 2], 3]),
            json!(true),
            json!({"start": 1}),
            Value::Null,
        ] {
            let error =
                prepared::<ReadInput>(&json!({"path": "/a.md", "lines": lines})).unwrap_err();
            assert_eq!(error, super::LINES_SHAPE_ERROR, "{lines}");
        }
        let error = prepared::<ReadInput>(&json!({"path": "/a.md", "sections": "A"})).unwrap_err();
        assert_eq!(error, "invalid type: string \"A\", expected a sequence");
    }

    #[test]
    fn every_tool_ignores_the_fields_of_a_host_wrapper() {
        fn same<T: PrepareInput + std::fmt::Debug>(mut arguments: Value) {
            let plain = format!("{:?}", prepared::<T>(&arguments).unwrap());
            arguments["description"] = json!("Read the intro");
            arguments["mcpDetails"] = json!({"description": "Read the intro", "server": 1});
            assert_eq!(format!("{:?}", prepared::<T>(&arguments).unwrap()), plain);
            arguments["description"] = Value::Null;
            assert_eq!(format!("{:?}", prepared::<T>(&arguments).unwrap()), plain);
        }
        same::<FindInput>(json!({"path": "/a.md", "patterns": ["x"]}));
        same::<ReadInput>(json!({"path": "/a.md", "sections": ["A"]}));
        same::<EditInput>(json!({"path": "/a.md", "edits": [{"old": "a", "new": "b"}]}));
    }

    #[test]
    fn find_regex_string_is_the_only_pattern_when_there_is_none() {
        for arguments in [
            json!({"path": "/a.md", "regex": "^## ", "whole": true}),
            json!({"path": "/a.md", "patterns": [], "regex": "^## ", "whole": true}),
        ] {
            let input = prepared::<FindInput>(&arguments).unwrap();
            assert_eq!(input.patterns, ["^## "]);
            assert!(input.regex);
            assert!(input.whole);
        }
        let both = json!({"path": "/a.md", "patterns": ["x"], "regex": "^## "});
        assert_eq!(
            prepared::<FindInput>(&both).unwrap_err(),
            "regex takes true or false; put the expression in patterns"
        );
        let number = json!({"path": "/a.md", "patterns": ["x"], "regex": 1});
        assert_eq!(
            prepared::<FindInput>(&number).unwrap_err(),
            strict::<FindInput>(&number).unwrap_err()
        );
    }

    #[test]
    fn other_wrong_fields_fail_as_the_schema_types_fail_them() {
        fn same<T: PrepareInput + std::fmt::Debug>(arguments: &Value) {
            let error = prepared::<T>(arguments).unwrap_err();
            assert_eq!(error, strict::<T>(arguments).unwrap_err());
        }
        same::<FindInput>(&json!({"path": "/a.md", "patterns": ["x"], "edges": 1}));
        same::<FindInput>(&json!({"patterns": ["x"]}));
        same::<FindInput>(&json!({"path": "/a.md", "pattern": "x"}));
        same::<FindInput>(&json!({"path": "/a.md", "patterns": ["x"], "whole": "Intro"}));
        same::<ReadInput>(&json!({"path": "/a.md", "sections": ["A"], "edges": ["B"]}));
        same::<ReadInput>(&json!({"sections": ["A"]}));
        same::<EditInput>(&json!({"path": "/a.md", "editions": []}));
        same::<EditInput>(&json!({"path": "/a.md", "edcriptions": [], "edits": []}));
        same::<EditInput>(&json!({"edits": [{"old": "a", "new": "b"}]}));
        same::<EditInput>(
            &json!({"path": "/a.md", "edits": [{"old": "a", "new": "b", "section": 1}]}),
        );
        let unknown = prepared::<EditInput>(&json!({"path": "/a.md", "editions": []})).unwrap_err();
        assert_eq!(
            unknown,
            "unknown field `editions`, expected `path` or `edits`"
        );
    }

    const ALL_WITH_END: &str =
        "all does not apply with end: a passage is one place, old through end";

    #[test]
    fn edit_with_all_and_end_is_refused_after_the_schema_types() {
        let conflict = json!({
            "path": "/a.md",
            "edits": [
                {"old": "a", "new": "b"},
                {"old": "c", "new": "d", "all": true, "end": "z"}
            ]
        });
        assert_eq!(prepared::<EditInput>(&conflict).unwrap_err(), ALL_WITH_END);

        for arguments in [
            json!({"path": "/a.md", "edits": [{"old": "a", "new": "b", "all": null, "end": "z"}]}),
            json!({"path": "/a.md", "edits": [{"old": "a", "new": "b", "all": "false", "end": "z"}]}),
            json!({"path": "/a.md", "edits": [{"old": "a", "new": "b", "all": 0, "end": "z"}]}),
            json!({"path": "/a.md", "edits": [{"old": "a", "new": "b", "all": true, "end": 123}]}),
            json!({"path": "/a.md", "edits": [{"old": "a", "new": "b", "all": true, "end": false}]}),
        ] {
            let error = prepared::<EditInput>(&arguments).unwrap_err();
            assert_eq!(
                error,
                strict::<EditInput>(&arguments).unwrap_err(),
                "{arguments}"
            );
            assert_ne!(error, ALL_WITH_END, "{arguments}");
        }
    }

    #[test]
    fn schema_error_comes_before_an_all_and_end_conflict() {
        let arguments = json!({
            "path": "/a.md",
            "edits": [{"old": 1, "new": "b", "all": true, "end": "z"}]
        });
        let error = prepared::<EditInput>(&arguments).unwrap_err();
        assert_eq!(error, strict::<EditInput>(&arguments).unwrap_err());
        assert_ne!(error, ALL_WITH_END, "{error}");
    }

    #[test]
    fn generated_schemas_inline_edit_items_and_forbid_extra_properties() {
        for schema in [&*FIND_SCHEMA, &*READ_SCHEMA, &*EDIT_SCHEMA] {
            assert!(!schema.contains_key("$schema"), "{schema:?}");
            assert!(!schema.contains_key("title"), "{schema:?}");
            assert!(!schema.contains_key("$defs"), "{schema:?}");
            assert_eq!(schema.get("additionalProperties"), Some(&json!(false)));
        }
        let edit_item = EDIT_SCHEMA["properties"]["edits"]["items"].clone();
        assert_eq!(edit_item["additionalProperties"], json!(false));
        assert!(edit_item.get("properties").is_some());
    }
}
