//! `query_base` against Obsidian Bases as documented at
//! <https://help.obsidian.md/bases/syntax> and
//! <https://help.obsidian.md/bases/functions>: property ids, dates,
//! `groupOrder`, `replace`, `linksTo`, durations, list literals and text
//! sorting.

use std::path::Path;
use std::sync::Arc;

use chrono::NaiveDateTime;
use serde_json::{Value as Json, json};
use tempfile::TempDir;
use turbovault_core::{ConfigProfile, VaultConfig};
use turbovault_tools::bases::{BaseResult, query_base};
use turbovault_vault::VaultManager;

fn write(root: &Path, path: &str, content: &str) {
    let full = root.join(path);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(full, content).unwrap();
}

fn project(
    status: &str,
    due: &str,
    due_date: &str,
    created: &str,
    owner: &str,
    code: &str,
) -> String {
    format!(
        "---\nstatus: {status}\ndue: {due}\ndue-date: {due_date}\ndate created: {created}\nowner: \"[[{owner}]]\"\ncode: \"{code}\"\n---\n# Project\n"
    )
}

async fn vault() -> (TempDir, Arc<VaultManager>) {
    vault_with(&[]).await
}

async fn vault_with(extra: &[(&str, &str)]) -> (TempDir, Arc<VaultManager>) {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    write(
        root,
        "Projects/Alpha.md",
        &project(
            "Planned",
            "2026-10-20",
            "2026-10-20",
            "2026-01-05",
            "Ann",
            "a:b:c:d",
        ),
    );
    write(
        root,
        "Projects/Beta.md",
        &project(
            "Done",
            "2026-11-02",
            "2026-09-01",
            "2026-02-01",
            "Bob",
            "x:y:z",
        ),
    );
    write(
        root,
        "Projects/Gamma.md",
        &project(
            "Archived",
            "2026-12-25",
            "2026-12-01",
            "2026-03-01",
            "Ann",
            "q",
        ),
    );
    write(
        root,
        "Projects/Delta.md",
        &project(
            "In progress",
            "2026-10-01",
            "2026-08-01",
            "2026-04-01",
            "Bob",
            "r:s",
        ),
    );
    write(root, "People/Ann.md", "# Ann\nWorks on [[Gamma]].\n");
    write(root, "People/Bob.md", "# Bob\n");
    for (path, content) in extra {
        write(root, path, content);
    }
    let mut config = ConfigProfile::Development.create_config();
    config.vaults = vec![VaultConfig::builder("v", root).build().unwrap()];
    let manager = Arc::new(VaultManager::new(config).unwrap());
    manager.initialize().await.unwrap();
    (dir, manager)
}

fn now() -> NaiveDateTime {
    chrono::NaiveDate::from_ymd_opt(2026, 10, 13)
        .unwrap()
        .and_hms_opt(12, 0, 0)
        .unwrap()
}

async fn run(
    manager: &Arc<VaultManager>,
    root: &Path,
    yaml: &str,
) -> turbovault_core::Result<BaseResult> {
    write(root, "Query.base", yaml);
    query_base(manager, "Query.base", None, now()).await
}

fn names(result: &BaseResult) -> Vec<&str> {
    result
        .rows
        .iter()
        .map(|row| row.path.rsplit('/').next().unwrap())
        .collect()
}

fn column<'a>(result: &'a BaseResult, id: &str) -> Vec<&'a Json> {
    result.rows.iter().map(|row| &row.values[id]).collect()
}

#[tokio::test]
async fn a_hyphenated_property_id_names_the_property() {
    let (dir, manager) = vault().await;
    let result = run(
        &manager,
        dir.path(),
        "filters: file.inFolder(\"Projects\")\nviews:\n  - type: table\n    name: T\n    order:\n      - file.name\n      - note.due-date\n    sort:\n      - property: note.due-date\n        direction: ASC\n",
    )
    .await
    .unwrap();
    assert_eq!(
        names(&result),
        ["Delta.md", "Beta.md", "Alpha.md", "Gamma.md"]
    );
    assert_eq!(
        column(&result, "note.due-date"),
        [
            &json!("2026-08-01"),
            &json!("2026-09-01"),
            &json!("2026-10-20"),
            &json!("2026-12-01")
        ]
    );
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
}

#[tokio::test]
async fn a_property_id_with_a_space_is_a_column() {
    let (dir, manager) = vault().await;
    let result = run(
        &manager,
        dir.path(),
        "filters: file.inFolder(\"Projects\")\nproperties:\n  note.date created:\n    displayName: Created\nviews:\n  - type: table\n    name: T\n    order:\n      - file.name\n      - note.date created\n    groupBy:\n      property: date created\n      direction: DESC\n",
    )
    .await
    .unwrap();
    assert_eq!(result.columns[1].id, "note.date created");
    assert_eq!(result.columns[1].name, "Created");
    assert_eq!(
        names(&result),
        ["Delta.md", "Gamma.md", "Beta.md", "Alpha.md"]
    );
    assert_eq!(
        column(&result, "note.date created")[0],
        &json!("2026-04-01")
    );
}

#[tokio::test]
async fn group_order_shows_the_listed_groups_in_its_order() {
    let (dir, manager) = vault().await;
    let result = run(
        &manager,
        dir.path(),
        "filters: file.inFolder(\"Projects\")\nviews:\n  - type: kanban\n    name: Board\n    groupBy:\n      property: note.status\n      direction: ASC\n    groupOrder:\n      - Planned\n      - In progress\n      - Done\n    order:\n      - file.name\n",
    )
    .await
    .unwrap();
    let groups: Vec<&Json> = result
        .rows
        .iter()
        .map(|r| r.group.as_ref().unwrap())
        .collect();
    assert_eq!(
        groups,
        [&json!("Planned"), &json!("In progress"), &json!("Done")]
    );
    assert!(result.warnings.is_empty());

    // An empty list hides every group, and `null` stands for no value.
    let hidden = run(
        &manager,
        dir.path(),
        "filters: file.inFolder(\"Projects\")\nviews:\n  - type: table\n    groupBy:\n      property: status\n    groupOrder: []\n",
    )
    .await
    .unwrap();
    assert!(hidden.rows.is_empty());
    let empty = run(
        &manager,
        dir.path(),
        "views:\n  - type: table\n    groupBy:\n      property: status\n    groupOrder: [null, Done]\n",
    )
    .await
    .unwrap();
    assert_eq!(names(&empty), ["Ann.md", "Bob.md", "Beta.md"]);
}

#[tokio::test]
async fn string_replace_replaces_every_occurrence() {
    let (dir, manager) = vault().await;
    let result = run(
        &manager,
        dir.path(),
        "filters: 'file.name == \"Alpha.md\"'\nformulas:\n  rep: 'code.replace(\":\", \"-\")'\nviews:\n  - type: table\n    name: T\n    order: [formula.rep]\n",
    )
    .await
    .unwrap();
    assert_eq!(column(&result, "formula.rep"), [&json!("a-b-c-d")]);
}

#[tokio::test]
async fn links_to_asks_whether_the_linked_note_links_to_the_file() {
    let (dir, manager) = vault().await;
    let result = run(
        &manager,
        dir.path(),
        "filters: file.inFolder(\"Projects\")\nformulas:\n  ownerLinksToGamma: 'owner.linksTo(file(\"Projects/Gamma\"))'\n  ownerLinksToAnn: 'owner.linksTo(file(\"People/Ann\"))'\nviews:\n  - type: table\n    name: T\n    order: [file.name, formula.ownerLinksToGamma, formula.ownerLinksToAnn]\n",
    )
    .await
    .unwrap();
    assert_eq!(
        names(&result),
        ["Alpha.md", "Beta.md", "Delta.md", "Gamma.md"]
    );
    // Ann's note links to Gamma; Bob's links to nothing.
    assert_eq!(
        column(&result, "formula.ownerLinksToGamma"),
        [&json!(true), &json!(false), &json!(false), &json!(true)]
    );
    assert_eq!(
        column(&result, "formula.ownerLinksToAnn"),
        [&json!(false), &json!(false), &json!(false), &json!(false)]
    );
}

#[tokio::test]
async fn a_date_property_is_a_date() {
    let (dir, manager) = vault().await;
    let overdue = run(
        &manager,
        dir.path(),
        "filters:\n  and:\n    - file.inFolder(\"Projects\")\n    - 'due + \"7d\" < date(\"2026-11-01\")'\n",
    )
    .await
    .unwrap();
    assert_eq!(names(&overdue), ["Alpha.md", "Delta.md"]);
    assert!(overdue.warnings.is_empty());

    let formulas = run(
        &manager,
        dir.path(),
        "filters: 'file.name == \"Alpha.md\"'\nformulas:\n  plus: 'due + \"7d\"'\n  month: 'due.format(\"YYYY-MM\")'\n  year: 'due.year'\n  left: 'due - today()'\nviews:\n  - type: table\n    name: T\n    order: [formula.plus, formula.month, formula.year, formula.left]\n",
    )
    .await
    .unwrap();
    assert_eq!(column(&formulas, "formula.plus"), [&json!("2026-10-27")]);
    assert_eq!(column(&formulas, "formula.month"), [&json!("2026-10")]);
    assert_eq!(column(&formulas, "formula.year"), [&json!(2026)]);
    assert_eq!(column(&formulas, "formula.left"), [&json!("7 days")]);
    assert!(formulas.warnings.is_empty(), "{:?}", formulas.warnings);
}

#[tokio::test]
async fn types_json_decides_whether_a_property_is_a_date() {
    let (dir, manager) = vault_with(&[(
        ".obsidian/types.json",
        r#"{"types": {"due": "text", "stamp": "datetime"}}"#,
    )])
    .await;
    write(
        dir.path(),
        "Projects/Epsilon.md",
        "---\ndue: 2026-10-20\nstamp: 2026-10-20 09:30\n---\n",
    );
    manager.reconcile_now().await;
    let result = run(
        &manager,
        dir.path(),
        "filters: 'file.name == \"Epsilon.md\"'\nformulas:\n  due: 'due.isType(\"string\")'\n  hour: 'stamp.hour'\nviews:\n  - type: table\n    order: [formula.due, formula.hour]\n",
    )
    .await
    .unwrap();
    assert_eq!(column(&result, "formula.due"), [&json!(true)]);
    assert_eq!(column(&result, "formula.hour"), [&json!(9)]);
}

#[tokio::test]
async fn subtracting_dates_gives_a_duration_and_durations_scale() {
    let (dir, manager) = vault().await;
    let result = run(
        &manager,
        dir.path(),
        "filters: 'file.name == \"Alpha.md\"'\nformulas:\n  gap: 'date(\"2026-10-14\") - date(\"2026-10-13\")'\n  twice: 'duration(\"1d\") * 2'\n  soon: 'due - today() < duration(\"8d\")'\nviews:\n  - type: table\n    name: T\n    order: [formula.gap, formula.twice, formula.soon]\n",
    )
    .await
    .unwrap();
    assert_eq!(column(&result, "formula.gap"), [&json!("1 day")]);
    assert_eq!(column(&result, "formula.twice"), [&json!("2 days")]);
    assert_eq!(column(&result, "formula.soon"), [&json!(true)]);
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
}

#[tokio::test]
async fn a_list_literal_is_a_list() {
    let (dir, manager) = vault().await;
    let result = run(
        &manager,
        dir.path(),
        "filters: '[\"Planned\", \"Done\"].contains(status)'\n",
    )
    .await
    .unwrap();
    assert_eq!(names(&result), ["Alpha.md", "Beta.md"]);
}

#[tokio::test]
async fn an_unsupported_function_is_still_refused_by_name() {
    let (dir, manager) = vault().await;
    let error = run(
        &manager,
        dir.path(),
        "filters: '[file.name.matches(\"x\")].isEmpty()'\n",
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("matches()"), "{error}");
}

#[tokio::test]
async fn text_sorts_alphabetically_whatever_its_case() {
    let (dir, manager) = vault_with(&[
        ("Words/one.md", "---\nword: banana\n---\n"),
        ("Words/two.md", "---\nword: Apple\n---\n"),
        ("Words/three.md", "---\nword: cherry\n---\n"),
    ])
    .await;
    let result = run(
        &manager,
        dir.path(),
        "filters: file.inFolder(\"Words\")\nviews:\n  - type: table\n    order: [word]\n    sort:\n      - property: word\n",
    )
    .await
    .unwrap();
    assert_eq!(
        column(&result, "word"),
        [&json!("Apple"), &json!("banana"), &json!("cherry")]
    );
}
