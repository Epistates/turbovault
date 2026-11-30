//! `query_tasks` read the way the Tasks plugin reads the same lines:
//! subtasks, text under a task, tags inside the sentence, custom statuses,
//! the alternate emoji and inline code.

use std::sync::Arc;

use chrono::NaiveDate;
use tempfile::TempDir;
use turbovault_core::{ConfigProfile, VaultConfig};
use turbovault_tools::task_query::{Priority, TaskMatch, TaskQuery, TaskState, query_tasks};
use turbovault_vault::VaultManager;

async fn vault(note: &str) -> (TempDir, Arc<VaultManager>) {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("T.md"), note).unwrap();
    let mut config = ConfigProfile::Development.create_config();
    config.vaults = vec![VaultConfig::builder("v", dir.path()).build().unwrap()];
    let manager = Arc::new(VaultManager::new(config).unwrap());
    manager.initialize().await.unwrap();
    (dir, manager)
}

async fn all(manager: &Arc<VaultManager>) -> Vec<TaskMatch> {
    let mut tasks = query_tasks(manager, &TaskQuery::default()).await.unwrap();
    tasks.sort_by_key(|t| t.line);
    tasks
}

async fn texts_of(manager: &Arc<VaultManager>, query: TaskQuery) -> Vec<String> {
    let mut tasks = query_tasks(manager, &query).await.unwrap();
    tasks.sort_by_key(|t| t.line);
    tasks.into_iter().map(|t| t.text).collect()
}

fn day(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
}

#[tokio::test]
async fn a_subtask_and_its_parent_are_two_tasks() {
    let (_dir, manager) =
        vault("- [ ] Parent task 📅 2026-10-20 ⏫\n  - [ ] Child task 📅 2026-10-21\n").await;
    let tasks = all(&manager).await;
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0].line, 1);
    assert_eq!(tasks[0].text, "Parent task");
    assert_eq!(tasks[0].due.as_deref(), Some("2026-10-20"));
    assert_eq!(tasks[0].priority, Priority::High);
    assert_eq!(tasks[1].line, 2);
    assert_eq!(tasks[1].text, "Child task");
    assert_eq!(tasks[1].due.as_deref(), Some("2026-10-21"));
    assert_eq!(tasks[1].priority, Priority::Normal);

    let high = TaskQuery {
        priority: vec![Priority::High],
        ..TaskQuery::default()
    };
    assert_eq!(texts_of(&manager, high).await, ["Parent task"]);
    let due_by_20th = TaskQuery {
        due_before: day("2026-10-20"),
        ..TaskQuery::default()
    };
    assert_eq!(texts_of(&manager, due_by_20th).await, ["Parent task"]);
}

#[tokio::test]
async fn text_under_a_task_keeps_its_due_date() {
    let (_dir, manager) = vault(
        "- [ ] Renew passport 📅 2026-10-22\n  - bring two photos\n- [ ] Book flights 📅 2026-10-23\n\n  Compare the two airlines first.\n",
    )
    .await;
    let tasks = all(&manager).await;
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0].text, "Renew passport");
    assert_eq!(tasks[0].due.as_deref(), Some("2026-10-22"));
    assert_eq!(tasks[1].text, "Book flights");
    assert_eq!(tasks[1].due.as_deref(), Some("2026-10-23"));

    let due = TaskQuery {
        due_before: day("2026-10-31"),
        ..TaskQuery::default()
    };
    assert_eq!(texts_of(&manager, due).await.len(), 2);
}

#[tokio::test]
async fn a_tag_inside_the_sentence_is_a_tag_of_the_task() {
    let (_dir, manager) = vault(
        "- [ ] Fix #work bug in the parser 📅 2026-10-23\n- [ ] Send invoice 📅 2026-10-24 #work\n- [ ] Read `#notatag` and [[#Heading]] ^\n",
    )
    .await;
    let tagged = TaskQuery {
        tag: Some("work".into()),
        ..TaskQuery::default()
    };
    assert_eq!(
        texts_of(&manager, tagged).await,
        ["Fix #work bug in the parser", "Send invoice"]
    );

    let tasks = all(&manager).await;
    assert_eq!(tasks[0].tags, ["work"]);
    assert_eq!(tasks[1].tags, ["work"]);
    // Code and a link to a heading hold no tag.
    assert!(tasks[2].tags.is_empty(), "{:?}", tasks[2].tags);
}

#[tokio::test]
async fn custom_status_characters_are_tasks_with_status_other() {
    let (_dir, manager) = vault(
        "- [ ] plain\n- [>] forwarded 📅 2026-10-26\n- [!] important 📅 2026-10-27\n- [?] question\n- [*] star\n1. [/] numbered, in progress 📅 2026-10-30\n\n> [!todo] Callout\n> - [ ] callout todo\n> - [/] callout in progress 📅 2026-11-02\n",
    )
    .await;
    let tasks = all(&manager).await;
    assert_eq!(tasks.len(), 8);

    let other = TaskQuery {
        status: vec![TaskState::Other],
        ..TaskQuery::default()
    };
    assert_eq!(
        texts_of(&manager, other).await,
        ["forwarded", "important", "question", "star"]
    );
    let in_progress = TaskQuery {
        status: vec![TaskState::InProgress],
        ..TaskQuery::default()
    };
    assert_eq!(
        texts_of(&manager, in_progress).await,
        ["numbered, in progress", "callout in progress"]
    );
}

#[tokio::test]
async fn the_alternate_emoji_and_a_variation_selector_are_read() {
    let (_dir, manager) = vault(
        "- [ ] vs16 due 📅\u{fe0f} 2026-10-20\n- [ ] vs16 priority ⏫\u{fe0f} 📅 2026-10-21\n- [ ] calendar emoji 📆 2026-10-22\n- [ ] spiral calendar 🗓 2026-10-23\n- [ ] hourglass ⌛ 2026-10-24\n- [x] vs16 done ✅\u{fe0f} 2026-10-26\n",
    )
    .await;
    let tasks = all(&manager).await;
    assert_eq!(tasks[0].due.as_deref(), Some("2026-10-20"));
    assert_eq!(tasks[0].text, "vs16 due");
    assert_eq!(tasks[1].priority, Priority::High);
    assert_eq!(tasks[1].due.as_deref(), Some("2026-10-21"));
    assert_eq!(tasks[2].due.as_deref(), Some("2026-10-22"));
    assert_eq!(tasks[3].due.as_deref(), Some("2026-10-23"));
    assert_eq!(tasks[4].scheduled.as_deref(), Some("2026-10-24"));
    assert_eq!(tasks[5].done.as_deref(), Some("2026-10-26"));
}

#[tokio::test]
async fn inline_code_stays_in_the_task_text() {
    let (_dir, manager) = vault("- [ ] Run `cargo test` before the release\n").await;
    let tasks = all(&manager).await;
    assert_eq!(tasks[0].text, "Run cargo test before the release");

    let found = TaskQuery {
        text: Some("cargo".into()),
        ..TaskQuery::default()
    };
    assert_eq!(texts_of(&manager, found).await.len(), 1);
}
