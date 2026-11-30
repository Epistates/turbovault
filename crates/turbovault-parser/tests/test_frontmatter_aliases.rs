//! YAML aliases can't expand a small frontmatter block into a large one.
//!
//! Each `*name` repeats the value its anchor names, so anchors that alias
//! one another multiply: the block below is a few kilobytes and stands for
//! millions of values. It is refused, quickly and with a reason, and a note
//! that carries it parses without its frontmatter.

use std::path::Path;
use std::time::{Duration, Instant};

use turbovault_parser::{
    MAX_FRONTMATTER_BYTES, MAX_FRONTMATTER_VALUES, Parser, parse_frontmatter_yaml,
};

/// `a` is a list of `leaf` numbers, `b` is `mid` aliases of `a`, and `c` is
/// `top` aliases of `b`, so `c` stands for `leaf * mid * top` numbers.
fn multiplying_aliases(leaf: usize, mid: usize, top: usize) -> String {
    let list = |item: &str, n: usize| vec![item; n].join(",");
    format!(
        "a: &a [{}]\nb: &b [{}]\nc: [{}]\n",
        list("1", leaf),
        list("*a", mid),
        list("*b", top)
    )
}

#[test]
fn aliases_that_multiply_are_refused_with_a_reason() {
    let yaml = multiplying_aliases(1000, 128, 128);
    assert!(yaml.len() < MAX_FRONTMATTER_BYTES);

    let started = Instant::now();
    let error = parse_frontmatter_yaml::<serde_json::Value>(&yaml).unwrap_err();
    assert!(error.contains("aliases expand"), "{error}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "refusing took {:?}",
        started.elapsed()
    );
}

#[test]
fn a_note_with_multiplying_aliases_parses_without_its_frontmatter() {
    let parser = Parser::new("/vault".into());
    let note = format!(
        "---\n{}---\nbody with [[Link]]\n",
        multiplying_aliases(1000, 64, 64)
    );
    let file = parser
        .parse_file(Path::new("/vault/bomb.md"), &note)
        .expect("the note parses");
    assert!(file.frontmatter.is_none());
    assert_eq!(file.links.len(), 1);
}

#[test]
fn ordinary_anchors_and_aliases_still_parse() {
    let yaml = "defaults: &defaults\n  status: draft\n  tags: [a, b]\n\
                post:\n  <<: *defaults\n  title: Plan\nsame: *defaults\n";
    let value: serde_json::Value = parse_frontmatter_yaml(yaml).unwrap();
    assert_eq!(value["same"]["status"], "draft");
    assert_eq!(value["post"]["title"], "Plan");
}

#[test]
fn expansion_up_to_the_limit_parses() {
    // 91,000 numbers in all, and the lists that hold them: under the limit.
    const { assert!(91_000 + 20 < MAX_FRONTMATTER_VALUES) };
    let yaml = multiplying_aliases(1000, 10, 8);
    assert!(parse_frontmatter_yaml::<serde_json::Value>(&yaml).is_ok());
    // A star that is no alias costs a count and changes nothing.
    let value: serde_json::Value = parse_frontmatter_yaml("title: \"**bold**\"\n").unwrap();
    assert_eq!(value["title"], "**bold**");
}
