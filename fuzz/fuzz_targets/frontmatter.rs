//! Front matter from a note: arbitrary input must give a value or an error,
//! never a panic, a hang or unbounded memory (the parsers cap size and depth,
//! MAX_FRONTMATTER_BYTES and MAX_FRONTMATTER_DEPTH), and a block that is
//! found must be a span of the note.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    if let Ok(value) = turbovault_parser::parse_frontmatter_yaml::<serde_json::Value>(text) {
        let source = format!("---\n{text}\n---\nBody");
        if let Some(spans) = turbovault_parser::yaml_scalars(&source) {
            for scalar in spans {
                assert!(source.get(scalar.range).is_some());
            }
            if let Some(result) = turbovault_parser::rewrite_yaml_scalars(&source, &value) {
                assert_eq!(source, result);
            }
        }
    }
    let _ = turbovault_parser::parse_frontmatter_toml(text);
    if let Some(block) = turbovault_parser::frontmatter_block(text) {
        let _ = &text[block.range.clone()];
        let _ = &text[block.content.clone()];
        let _ = &text[block.body_start..];
        assert!(block.content.end <= block.range.end && block.range.end <= block.body_start);
    }
});
