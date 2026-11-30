//! Inline tags, read by Obsidian's tag format.
//!
//! Its help (Tags, "Tag format") allows letters, numbers, `_`, `-`, `/` for
//! nesting and "commonly accepted Unicode characters, including emojis and
//! other symbols", and says "Tags must contain at least one non-numerical
//! character. For example, #1984 isn't a valid tag, but #y1984 is."

use turbovault_parser::parse_tags;

fn tags(content: &str) -> Vec<String> {
    parse_tags(content)
        .into_iter()
        .map(|tag| tag.name)
        .collect()
}

/// The pattern used to know ASCII only, so `#café` was the tag `caf` and
/// `#日本語` was no tag at all.
#[test]
fn a_tag_in_any_script_is_read_whole() {
    assert_eq!(
        tags("#café #naïve/tëst #日本語 #привет #ascii #Straße_9 #مشروع"),
        [
            "café",
            "naïve/tëst",
            "日本語",
            "привет",
            "ascii",
            "Straße_9",
            "مشروع"
        ]
    );
}

#[test]
fn an_emoji_is_a_tag_character() {
    assert_eq!(
        tags("#🔥 #todo🔥 #🏳️‍🌈 #❤️ #mood/😀"),
        ["🔥", "todo🔥", "🏳️‍🌈", "❤️", "mood/😀"]
    );
}

/// A name written with a combining mark, as macOS file names and some
/// keyboards produce it, is the same tag to a reader and is not cut at the
/// mark.
#[test]
fn a_combining_mark_continues_a_tag() {
    assert_eq!(tags("#cafe\u{301} next"), ["cafe\u{301}"]);
    assert_eq!(tags("#हिन्दी"), ["हिन्दी"]);
}

/// Issue numbers and years are not tags.
#[test]
fn a_tag_of_digits_only_is_not_a_tag() {
    assert_eq!(
        tags("Fixed in #123 (#4567), see #1984 and #y1984 and #2024/q1"),
        ["y1984", "2024/q1"]
    );
    assert_eq!(
        tags("#٢٠٢٤ #２０２４ #2024-01 #1_000"),
        ["2024-01", "1_000"]
    );
}

/// Punctuation still ends a tag, in any script.
#[test]
fn punctuation_ends_a_tag() {
    assert_eq!(
        tags("#done. #wait, #really? #café! (#note) #a.b #quote\u{201d} #dash\u{2014}on #c++"),
        [
            "done", "wait", "really", "café", "note", "a", "quote", "dash", "c"
        ]
    );
}

/// A tag's span is the `#` and the whole name, in bytes.
#[test]
fn a_tags_position_covers_its_whole_name() {
    let content = "Trip to #日本語/東京 soon";
    let found = parse_tags(content);
    assert_eq!(found.len(), 1);
    let position = found[0].position;
    assert_eq!(
        &content[position.offset..position.offset + position.length],
        "#日本語/東京"
    );
    assert!(found[0].is_nested);
}

/// What was not a tag before is not one now: a `#` inside a word or a URL,
/// a heading marker, a lone `#`, and a name that starts with `-` or `/`.
#[test]
fn what_is_not_a_tag() {
    assert_eq!(
        tags("# Heading\n\nC# and a#b, https://x.y/#frag, # alone, #-dash, #/slash\n"),
        Vec::<String>::new()
    );
}
