//! Front matter from a note (YAML `---`, TOML `+++`, JSON `;;;`):
//! arbitrary input must give a value or an error, never a panic, a hang or
//! unbounded memory, and a block that is found must be a valid span.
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
    let _ = turbovault_parser::parse_frontmatter_json(text);
    let _ = turbovault_parser::toml_string_ranges(text);
    let _ = turbovault_parser::json_string_ranges(text);

    for framed in [
        text.to_string(),
        format!("---\n{text}\n---\nBody"),
        format!("+++\n{text}\n+++\nBody"),
        format!(";;;\n{text}\n;;;\nBody"),
    ] {
        if let Some(block) = turbovault_parser::frontmatter_block(&framed) {
            let _ = &framed[block.range.clone()];
            let _ = &framed[block.content.clone()];
            let _ = &framed[block.body_start..];
            assert!(block.content.end <= block.range.end && block.range.end <= block.body_start);
        }
    }
});
