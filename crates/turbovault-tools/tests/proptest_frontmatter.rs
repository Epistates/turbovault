//! Property tests for the frontmatter editor behind update_frontmatter and
//! manage_tags. For frontmatter written the ways people write it and any
//! patch, the note afterwards holds exactly the merged data, and every line
//! the patch didn't name is byte for byte what it was: comments, numbers
//! written a particular way, lists in either style, and the body.

use std::sync::{Arc, OnceLock};

use proptest::prelude::*;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use turbovault_core::{ConfigProfile, VaultConfig};
use turbovault_parser::{frontmatter_block, parse_frontmatter_yaml};
use turbovault_tools::MetadataTools;
use turbovault_vault::VaultManager;

/// One vault and one runtime for every case: the editor is reached through
/// `compute_update_frontmatter`, which reads the note from disk.
struct Fixture {
    dir: TempDir,
    tools: MetadataTools,
    runtime: tokio::runtime::Runtime,
}

fn fixture() -> &'static Fixture {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let dir = TempDir::new().unwrap();
        let mut config = ConfigProfile::Development.create_config();
        config
            .vaults
            .push(VaultConfig::builder("test", dir.path()).build().unwrap());
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let manager = VaultManager::new(config).unwrap();
        runtime.block_on(manager.initialize()).unwrap();
        Fixture {
            dir,
            tools: MetadataTools::new(Arc::new(manager)),
            runtime,
        }
    })
}

/// The note `name` holding `note`, with `patch` applied by the tool.
fn update(name: &str, note: &str, patch: &Map<String, Value>, merge: bool) -> (String, Value) {
    let fixture = fixture();
    std::fs::write(fixture.dir.path().join(name), note).unwrap();
    fixture
        .runtime
        .block_on(
            fixture
                .tools
                .compute_update_frontmatter(name, patch.clone(), merge),
        )
        .expect("generated frontmatter is editable")
}

/// The data a note's frontmatter holds, empty when it has no block.
fn data_of(note: &str) -> Map<String, Value> {
    match frontmatter_block(note) {
        Some(block) => parse_frontmatter_yaml(&note[block.content]).expect("frontmatter parses"),
        None => Map::new(),
    }
}

/// JSON Merge Patch (RFC 7386), written out again here so the tool is
/// checked against the rule and not against itself.
fn merged(mut target: Map<String, Value>, patch: &Map<String, Value>) -> Map<String, Value> {
    for (key, value) in patch {
        match value {
            Value::Null => {
                target.shift_remove(key);
            }
            Value::Object(child) => {
                let existing = match target.get(key) {
                    Some(Value::Object(existing)) => existing.clone(),
                    _ => Map::new(),
                };
                target.insert(key.clone(), Value::Object(merged(existing, child)));
            }
            value => {
                target.insert(key.clone(), value.clone());
            }
        }
    }
    target
}

/// The text of one value, as a person might write it after `key:`. Each
/// starts with what follows the colon on the key's line; a multi-line value
/// carries its further lines, joined with `\n`.
fn written_value() -> impl Strategy<Value = String> {
    prop_oneof![
        // Plain and quoted text, with what YAML would otherwise read as
        // markup inside the quotes.
        "[a-zA-Z][a-zA-Z0-9 _-]{0,12}[a-zA-Z0-9]".prop_map(|text| format!(" {text}")),
        "[a-zA-Z0-9 :#,'_-]{0,12}".prop_map(|text| format!(" \"{text}\"")),
        "[a-zA-Z0-9 :#,\"_-]{0,12}".prop_map(|text| format!(" '{text}'")),
        // Numbers and dates a serializer writes back differently.
        prop::sample::select(vec![
            " 1.10",
            " 007",
            " 1e3",
            " 0x1F",
            " +15551234567",
            " 4.50",
            " 2026-01-05",
            " 12345678901234567890",
            " true",
            " ~",
            "",
            " \"02134\"",
        ])
        .prop_map(str::to_string),
        // A value with a comment after it.
        "[a-z]{1,8}".prop_map(|text| format!(" {text}   # a note about it")),
        // Lists: on one line, one item per line, and indented.
        prop::collection::vec("[a-z][a-z0-9/-]{0,6}", 0..4)
            .prop_map(|items| format!(" [{}]", items.join(", "))),
        prop::collection::vec("[a-z][a-z0-9/-]{0,6}", 1..4).prop_map(|items| {
            items
                .iter()
                .map(|item| format!("\n- {item}"))
                .collect::<String>()
        }),
        prop::collection::vec("[a-z][a-z0-9/-]{0,6}", 1..4).prop_map(|items| {
            items
                .iter()
                .map(|item| format!("\n  - \"{item}\""))
                .collect::<String>()
        }),
        // Block text, with a blank line inside it, and a nested mapping.
        (
            prop::sample::select(vec!["|", ">", "|-"]),
            "[a-z][a-z #:]{0,9}",
            "[a-z]{1,10}"
        )
            .prop_map(|(style, first, last)| format!(" {style}\n  {first}\n\n  {last}")),
        ("[a-z]{1,6}", "[a-z0-9]{1,6}")
            .prop_map(|(key, value)| format!("\n  sub_{key}: {value}\n  other: [1, 2]")),
    ]
}

/// What stands between two entries: nothing, a comment, or a blank line and
/// a comment.
fn between() -> impl Strategy<Value = String> {
    prop::sample::select(vec!["", "", "# a comment\n", "\n# after a gap\n", "\n"])
        .prop_map(str::to_string)
}

/// A value a caller might set: text of every awkward kind, numbers, flags,
/// lists, a nested object, or `null` to remove the key.
fn patch_value() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::from),
        any::<i32>().prop_map(Value::from),
        (-10_000i32..10_000).prop_map(|n| json!(f64::from(n) / 8.0)),
        "[ -~é日]{0,16}".prop_map(Value::from),
        "[a-z ]{0,8}\n[a-z #:]{0,8}".prop_map(Value::from),
        prop::sample::select(vec![
            "", "true", "null", "007", "1.10", "- x", "[x]", "a: b", " x "
        ])
        .prop_map(Value::from),
        prop::collection::vec("[ -~]{0,8}", 0..4).prop_map(Value::from),
        ("[a-z]{1,5}", "[ -~]{0,8}", any::<bool>()).prop_map(|(key, text, remove_other)| {
            let other = if remove_other { Value::Null } else { json!(1) };
            json!({ key: text, "other": other })
        }),
    ]
}

/// A note: its entries as `(key, text between it and the one before, text of
/// the entry)`, the note's text, and the line ending it uses.
#[derive(Debug, Clone)]
struct Note {
    entries: Vec<(String, String, String)>,
    text: String,
}

fn note() -> impl Strategy<Value = Note> {
    (
        prop::collection::vec((written_value(), between()), 1..7),
        prop::sample::select(vec!["\n", "\r\n"]),
        any::<bool>(),
        "[a-zA-Z0-9 #:\n-]{0,40}",
    )
        .prop_map(|(values, eol, byte_order_mark, body)| {
            let mut entries = Vec::new();
            let mut text = String::new();
            if byte_order_mark {
                text.push('\u{feff}');
            }
            text.push_str("---\n");
            for (index, (value, gap)) in values.into_iter().enumerate() {
                // A block can't open with a blank line: that is a rule.
                let gap = if index == 0 {
                    gap.trim_start_matches('\n').to_string()
                } else {
                    gap
                };
                let key = format!("k{index}");
                let entry = format!("{key}:{value}\n");
                text.push_str(&gap);
                text.push_str(&entry);
                entries.push((key, gap, entry));
            }
            text.push_str("---\n");
            text.push_str(&body);

            let in_note = |part: &str| part.replace('\n', eol);
            Note {
                entries: entries
                    .into_iter()
                    .map(|(key, gap, entry)| (key, in_note(&gap), in_note(&entry)))
                    .collect(),
                text: in_note(&text),
            }
        })
}

/// A patch over some of the note's keys (`k0`..) and some it doesn't have.
fn patch() -> impl Strategy<Value = Map<String, Value>> {
    prop::collection::btree_map(
        prop_oneof![
            (0usize..7).prop_map(|index| format!("k{index}")),
            "[a-z]{2,6}".prop_map(|name| format!("new_{name}")),
        ],
        patch_value(),
        0..5,
    )
    .prop_map(|patch| patch.into_iter().collect())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn a_merge_leaves_the_merged_data_and_every_other_line_as_it_was(
        note in note(),
        patch in patch(),
    ) {
        let before = data_of(&note.text);
        let expected = merged(before.clone(), &patch);
        let (after, info) = update("merge.md", &note.text, &patch, true);

        prop_assert_eq!(&data_of(&after), &expected, "note {:?} became {:?}", note.text, after);

        // The body is what it was. When the patch removed every key, the
        // block went with them.
        let body = &note.text[frontmatter_block(&note.text).unwrap().body_start..];
        match frontmatter_block(&after) {
            Some(block) => prop_assert_eq!(&after[block.body_start..], body),
            None => {
                prop_assert!(expected.is_empty());
                prop_assert!(after.ends_with(body));
            }
        }
        prop_assert_eq!(after.starts_with('\u{feff}'), note.text.starts_with('\u{feff}'));

        // Every entry the patch didn't change is there, with the comment
        // above it, byte for byte and in the order written. A removed entry
        // takes the blank lines straight after it along, so the gap below
        // one is looked for without them.
        if !expected.is_empty() {
            let mut from = 0;
            let mut after_removed_entry = false;
            for (key, gap, entry) in &note.entries {
                let gap = if after_removed_entry {
                    gap.trim_start_matches(['\r', '\n'])
                } else {
                    gap.as_str()
                };
                let untouched = before.get(key) == expected.get(key);
                for part in [gap].into_iter().chain(untouched.then_some(entry.as_str())) {
                    match after[from..].find(part) {
                        Some(at) => from += at + part.len(),
                        None => prop_assert!(
                            false,
                            "{:?} of {:?} is not in {:?} past byte {}",
                            part, note.text, after, from
                        ),
                    }
                }
                after_removed_entry = !expected.contains_key(key);
            }
        }

        // The report names the keys that changed, and only those.
        let changed = |key: &&String| before.get(*key) != expected.get(*key);
        let mut set: Vec<&String> = expected.keys().filter(changed).collect();
        let mut removed: Vec<&String> =
            before.keys().filter(|key| !expected.contains_key(*key)).collect();
        let mut reported_set: Vec<&str> =
            info["keys_set"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        let mut reported_removed: Vec<&str> =
            info["keys_removed"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        set.sort();
        removed.sort();
        reported_set.sort_unstable();
        reported_removed.sort_unstable();
        prop_assert_eq!(reported_set, set);
        prop_assert_eq!(reported_removed, removed);
        let status = if before == expected { "unchanged" } else { "updated" };
        prop_assert_eq!(info["status"].as_str(), Some(status));
        if before == expected {
            prop_assert_eq!(&after, &note.text);
        }
    }

    #[test]
    fn a_replace_leaves_exactly_the_keys_given(
        note in note(),
        patch in patch(),
    ) {
        let (after, _) = update("replace.md", &note.text, &patch, false);
        prop_assert_eq!(&data_of(&after), &patch, "note {:?} became {:?}", note.text, after);
        let body = &note.text[frontmatter_block(&note.text).unwrap().body_start..];
        prop_assert!(after.ends_with(body));
    }

    #[test]
    fn a_patch_to_a_note_without_frontmatter_adds_one_block_above_the_body(
        body in "[a-zA-Z0-9 #:\n]{0,40}",
        patch in patch(),
    ) {
        // A body that opens with a rule could read as an empty block.
        prop_assume!(!body.starts_with("---"));
        let expected = merged(Map::new(), &patch);
        let (after, _) = update("bare.md", &body, &patch, true);
        prop_assert_eq!(&data_of(&after), &expected);
        prop_assert!(after.ends_with(&body));
        if expected.is_empty() {
            prop_assert_eq!(after, body);
        }
    }
}
