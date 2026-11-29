//! A quote's text is rebuilt as markdown and parsed again, so text that
//! decodes to markup could open a new quote on every parse, one level of
//! recursion each. A stack overflow is not a panic: it ends the process, and
//! the note would end it again on every start. These tests hold the parse to
//! one level for decoded text and to `MAX_QUOTE_DEPTH` levels for anything
//! else.
//!
//! The deep cases run in a child process, on the 2 MiB stack the server's
//! worker threads have, so a regression fails the test instead of aborting
//! the test run.

use std::process::Command;

use turbovault_core::ContentBlock;
use turbovault_parser::{MAX_QUOTE_DEPTH, parse_blocks, to_plain_text};

/// `> &gt; &amp;gt; &amp;amp;gt; … x`: `depth` markers, each needing one more
/// decode than the last before it reads as `>`.
fn entity_chain(depth: usize) -> String {
    let mut note = String::from("> ");
    for level in 0..depth {
        note.push('&');
        for _ in 0..level {
            note.push_str("amp;");
        }
        note.push_str("gt; ");
    }
    note.push_str("x\n");
    note
}

/// `> \> \\\> …`: the same chain written with backslash escapes.
fn backslash_chain(depth: usize) -> String {
    let mut note = String::from("> ");
    for level in 0..depth {
        note.push_str(&"\\".repeat((1 << level) - 1));
        note.push_str("> ");
        if note.len() > 1 << 20 {
            break;
        }
    }
    note.push_str("x\n");
    note
}

/// A quote holding a fenced block whose text holds a shorter fence and then
/// a quote of the next level: rebuilt with a three-backtick fence, the inner
/// fence closes the block early and the quote after it is a quote again.
fn fence_chain(depth: usize) -> String {
    let mut inner = String::from("x");
    for _ in 0..depth {
        let quoted: String = inner.lines().map(|line| format!("> {line}\n")).collect();
        inner = format!("````\n```\n{quoted}````");
    }
    inner.lines().map(|line| format!("> {line}\n")).collect()
}

/// How many quotes deep `blocks` go.
fn quote_depth(blocks: &[ContentBlock]) -> usize {
    blocks
        .iter()
        .map(|block| match block {
            ContentBlock::Blockquote { blocks, .. } => 1 + quote_depth(blocks),
            ContentBlock::Details { blocks, .. } => quote_depth(blocks),
            ContentBlock::List { items, .. } => items
                .iter()
                .map(|item| quote_depth(&item.blocks))
                .max()
                .unwrap_or(0),
            _ => 0,
        })
        .max()
        .unwrap_or(0)
}

/// Runs in the child only: parse the note named by the environment on a
/// 2 MiB stack, and print how deep its quotes went.
#[test]
fn child() {
    let (Ok(shape), Ok(depth)) = (
        std::env::var("QUOTE_NESTING_SHAPE"),
        std::env::var("QUOTE_NESTING_DEPTH"),
    ) else {
        return;
    };
    let depth: usize = depth.parse().unwrap();
    let note = match shape.as_str() {
        "entity" => entity_chain(depth),
        "backslash" => backslash_chain(depth),
        _ => fence_chain(depth),
    };
    let nested = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(move || {
            let _ = to_plain_text(&note);
            quote_depth(&parse_blocks(&note))
        })
        .unwrap()
        .join()
        .unwrap();
    println!("QUOTE_DEPTH={nested}");
}

/// Parse in a child process and return how deep the quotes went.
fn nested_depth_in_child(shape: &str, depth: usize) -> usize {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child", "--nocapture", "--test-threads=1"])
        .env("QUOTE_NESTING_SHAPE", shape)
        .env("QUOTE_NESTING_DEPTH", depth.to_string())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{shape} x {depth}: the child died ({:?}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
        .split("QUOTE_DEPTH=")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|number| number.parse().ok())
        .expect("the child reported a depth")
}

#[test]
fn an_entity_chain_in_a_quote_is_one_quote() {
    assert_eq!(nested_depth_in_child("entity", 1024), 1);
}

#[test]
fn a_backslash_chain_in_a_quote_is_one_quote() {
    assert_eq!(nested_depth_in_child("backslash", 20), 1);
}

#[test]
fn quotes_rebuilt_inside_quotes_stop_at_the_limit() {
    // Each level nests while it can, and the outermost quote is one more.
    assert_eq!(nested_depth_in_child("fence", 5), 6);
    assert_eq!(nested_depth_in_child("fence", 64), MAX_QUOTE_DEPTH + 1);
}

#[test]
fn decoded_text_reads_as_it_was_written() {
    let blocks = parse_blocks("> &gt; not a quote &amp;gt; \\\\> \\* C:\\Users\n");
    let ContentBlock::Blockquote { blocks: inner, .. } = &blocks[0] else {
        panic!("expected a quote, got {blocks:?}");
    };
    let ContentBlock::Paragraph { inline, .. } = &inner[0] else {
        panic!("expected a paragraph, got {inner:?}");
    };
    let text: String = inline
        .iter()
        .map(|element| element.to_plain_text())
        .collect();
    assert_eq!(text, "> not a quote &gt; \\> * C:\\Users");
}

#[test]
fn an_ordinary_quote_keeps_its_content() {
    let blocks = parse_blocks("> Tom & Jerry -> a < b\n> - item\n");
    let ContentBlock::Blockquote { content, .. } = &blocks[0] else {
        panic!("expected a quote, got {blocks:?}");
    };
    assert!(content.starts_with("Tom & Jerry -> a < b"), "{content}");
}
