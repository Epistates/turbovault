//! Front matter from a note: arbitrary input must give a value or an error,
//! never a panic, a hang or unbounded memory (the parsers cap size and depth,
//! MAX_FRONTMATTER_BYTES and MAX_FRONTMATTER_DEPTH), and a block that is
//! found must be a span of the note.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    let _ = turbovault_parser::parse_frontmatter_yaml::<serde_json::Value>(text);
    let _ = turbovault_parser::parse_frontmatter_toml(text);
    if let Some(block) = turbovault_parser::frontmatter_block(text) {
        let _ = &text[block.range.clone()];
        let _ = &text[block.content.clone()];
        let _ = &text[block.body_start..];
        assert!(block.content.end <= block.range.end && block.range.end <= block.body_start);
    }
});
