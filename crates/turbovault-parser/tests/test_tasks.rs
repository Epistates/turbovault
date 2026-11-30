//! Tasks, as the vault reads them from a note.
//!
//! `Parser::parse_file` is what the vault runs on every note, and its
//! `tasks` are what the `query_tasks` tool answers from. A task is a list
//! item that opens with a checkbox. Obsidian's help ("Basic formatting
//! syntax", Task lists) takes any character between the brackets as its
//! status, so the checkbox is read from the item itself rather than from
//! the two forms CommonMark knows.

use std::path::{Path, PathBuf};
use turbovault_core::TaskItem;
use turbovault_parser::Parser;

fn parse(content: &str) -> Vec<TaskItem> {
    Parser::new(PathBuf::from("/vault"))
        .parse_file(Path::new("/vault/note.md"), content)
        .unwrap()
        .tasks
}

/// `(status, text)` of each task in `content`.
fn tasks(content: &str) -> Vec<(char, String)> {
    parse(content)
        .into_iter()
        .map(|task| (task.status, task.content))
        .collect()
}

fn task(status: char, text: &str) -> (char, String) {
    (status, text.to_string())
}

/// A task with a subtask is two tasks. They used to be one, with the
/// parent's text glued onto the child's: `parentchild`.
#[test]
fn a_nested_task_is_its_own_task() {
    assert_eq!(
        tasks("- [ ] parent\n  - [ ] child\n"),
        [task(' ', "parent"), task(' ', "child")]
    );
    assert_eq!(
        tasks("- [ ] a\n  - [/] b\n    - [x] c\n  - [-] d\n- [?] e\n"),
        [
            task(' ', "a"),
            task('/', "b"),
            task('x', "c"),
            task('-', "d"),
            task('?', "e")
        ]
    );
}

/// The commonest shape of all, a task with plain notes under it. The first
/// sub-bullet's text used to be part of the task: `Ship the releasetag it`.
#[test]
fn a_task_does_not_take_its_sub_bullets_text() {
    assert_eq!(
        tasks("- [ ] Ship the release\n  - tag it\n  - announce it\n"),
        [task(' ', "Ship the release")]
    );
}

/// A finished task with an open subtask used to lose its `x` and read as
/// open, carrying the subtask's text.
#[test]
fn a_done_task_with_an_open_subtask_stays_done() {
    let found = parse("- [x] shipped\n  - [ ] follow up\n");
    let shown: Vec<_> = found
        .iter()
        .map(|task| (task.status, task.is_completed, task.content.as_str()))
        .collect();
    assert_eq!(shown, [('x', true, "shipped"), (' ', false, "follow up")]);
}

/// A task's text is its item's first paragraph. A paragraph, quote or code
/// block further down the item is not part of it.
#[test]
fn a_task_is_the_first_paragraph_of_its_item() {
    assert_eq!(
        tasks("- [ ] book flights\n\n  Aisle seats if there are any.\n\n- [x] pack\n"),
        [task(' ', "book flights"), task('x', "pack")]
    );
    assert_eq!(
        tasks("- [ ] run it\n  ```sh\n  cargo test\n  ```\n"),
        [task(' ', "run it")]
    );
}

/// Obsidian's help: "You can use any character inside the brackets to mark
/// it as complete", with `- [?] Eggs` as its example. Only `/` and `-` used
/// to be read.
#[test]
fn any_character_in_the_brackets_is_a_status() {
    let found =
        tasks("- [?] question\n- [>] forwarded\n- [!] important\n- [<] scheduled\n- [é] accent\n");
    let statuses: Vec<char> = found.iter().map(|(status, _)| *status).collect();
    assert_eq!(statuses, ['?', '>', '!', '<', 'é'], "{found:?}");
}

/// What is not a checkbox: more or less than one character in the brackets,
/// or anything but whitespace after them.
#[test]
fn a_bracket_that_is_not_a_checkbox_is_not_a_task() {
    for line in [
        "- [] empty",
        "- [xx] two characters",
        "- [x]glued",
        "- [a](link.md) a link",
        "- [^1] a footnote",
        "- plain",
        "[ ] no list marker",
    ] {
        assert_eq!(tasks(line), [], "{line:?}");
    }
}

/// Every list marker opens a task, and so does a list in a quote or a
/// callout. `[/]` and `[-]` used to be found only after a bullet at the
/// start of a line, so they went missing beside their `[ ]` neighbours.
#[test]
fn a_task_is_found_in_any_list() {
    assert_eq!(
        tasks("1. [ ] one\n2. [/] two\n"),
        [task(' ', "one"), task('/', "two")]
    );
    assert_eq!(
        tasks("1) [x] one\n\n* [-] star\n\n+ [!] plus\n"),
        [task('x', "one"), task('-', "star"), task('!', "plus")]
    );
    assert_eq!(
        tasks("> [!todo] Sprint\n> - [ ] open\n> - [/] started\n> - [-] dropped\n"),
        [
            task(' ', "open"),
            task('/', "started"),
            task('-', "dropped")
        ]
    );
    assert_eq!(tasks("> > - [/] deep\n"), [task('/', "deep")]);
}

/// Inline code is part of a task's text. It used to be dropped, leaving
/// `run  before merging`.
#[test]
fn a_task_keeps_its_inline_code() {
    assert_eq!(
        tasks("- [ ] run `cargo test` before merging\n"),
        [task(' ', "run cargo test before merging")]
    );
}

/// A task wrapped over two lines keeps the space between them, whatever
/// its status.
#[test]
fn a_wrapped_task_keeps_the_space_at_its_line_break() {
    assert_eq!(
        tasks("- [ ] call the\n  plumber\n"),
        [task(' ', "call the plumber")]
    );
    assert_eq!(
        tasks("- [/] call the\n  plumber\n"),
        [task('/', "call the plumber")]
    );
    assert_eq!(
        tasks("> - [x] call the\n>   plumber\n"),
        [task('x', "call the plumber")]
    );
}

/// Tasks come back in the order they are written, each with its own line.
/// The `[/]` and `[-]` ones used to follow all the others.
#[test]
fn tasks_are_in_document_order() {
    let content = "- [ ] a\n- [/] b\n  - [x] c\n- [-] d\n";
    let found = parse(content);
    let lines: Vec<usize> = found.iter().map(|task| task.position.line).collect();
    assert_eq!(lines, [1, 2, 3, 4]);
    let spans: Vec<&str> = found
        .iter()
        .map(|task| &content[task.position.offset..task.position.offset + task.position.length])
        .collect();
    assert_eq!(spans, ["- [ ] a", "- [/] b", "- [x] c", "- [-] d"]);
}

/// Code is code: a line that looks like a task in an indented or fenced
/// block is not one.
#[test]
fn a_task_in_a_code_block_is_code() {
    assert_eq!(tasks("Example:\n\n    - [ ] sample\n"), []);
    assert_eq!(tasks("Example:\n\n    - [/] sample\n"), []);
    assert_eq!(tasks("```\n- [/] sample\n```\n"), []);
}

/// A checkbox is a checkbox even when the note defines a reference with its
/// character as the label, which makes CommonMark read `[a]` as a link.
#[test]
fn a_checkbox_is_not_a_reference_link() {
    let file = Parser::new(PathBuf::from("/vault"))
        .parse_file(
            Path::new("/vault/note.md"),
            "- [a] archived\n\n[a]: other.md\n",
        )
        .unwrap();
    assert_eq!(file.tasks.len(), 1);
    assert_eq!(
        (file.tasks[0].status, file.tasks[0].content.as_str()),
        ('a', "archived")
    );
    assert!(file.links.is_empty(), "{:?}", file.links);
}

/// Trailing Obsidian Tasks metadata is still read from the task's text.
#[test]
fn a_nested_task_keeps_its_metadata() {
    let found = parse("- [ ] parent 📅 2026-01-02\n  - [/] child #work\n");
    assert_eq!(found[0].content, "parent");
    assert_eq!(
        found[0].due_date.map(|date| date.to_string()).as_deref(),
        Some("2026-01-02")
    );
    assert_eq!(found[1].content, "child");
    assert_eq!(found[1].tags, ["work"]);
}
