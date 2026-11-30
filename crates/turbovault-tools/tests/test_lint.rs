//! Vault lint: one pass that finds what in a vault needs upkeep.

use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;
use turbovault_core::{ConfigProfile, Severity, VaultConfig};
use turbovault_tools::{LintCheck, LintIssue, LintTools};
use turbovault_vault::VaultManager;

/// A vault holding `files` (vault-relative path, content).
async fn vault(files: &[(&str, &str)]) -> (TempDir, Arc<VaultManager>) {
    let dir = TempDir::new().unwrap();
    for (path, content) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    let mut config = ConfigProfile::Development.create_config();
    config
        .vaults
        .push(VaultConfig::builder("test", dir.path()).build().unwrap());
    let manager = VaultManager::new(config).unwrap();
    manager.initialize().await.unwrap();
    (dir, Arc::new(manager))
}

async fn lint(manager: &Arc<VaultManager>, check: LintCheck) -> Vec<LintIssue> {
    LintTools::new(manager.clone())
        .lint(&[check], None)
        .await
        .unwrap()
}

/// `(path, message)` of each issue, for comparing.
fn shown(issues: &[LintIssue]) -> Vec<(Option<&str>, &str)> {
    issues
        .iter()
        .map(|issue| (issue.path.as_deref(), issue.message.as_str()))
        .collect()
}

#[tokio::test]
async fn missing_pages_are_listed_once_each_with_the_notes_that_want_them() {
    let (_dir, manager) = vault(&[
        ("a.md", "[[Sodium plating]] and [[Ghost]] and [[b]]"),
        ("b.md", "[[sodium plating#Causes]] again"),
        ("c.md", "[[Sodium plating|plating]]"),
    ])
    .await;

    let issues = lint(&manager, LintCheck::Links).await;
    assert_eq!(
        shown(&issues),
        [
            (
                None,
                "`Sodium plating` doesn't exist, and 3 notes link to it"
            ),
            (None, "`Ghost` doesn't exist, and 1 note links to it"),
        ]
    );
    assert_eq!(issues[0].related, ["a.md", "b.md", "c.md"]);
    assert_eq!(issues[0].severity, Severity::Warning);
    assert_eq!(issues[1].related, ["a.md"]);
}

#[tokio::test]
async fn one_notes_broken_links_come_with_their_lines() {
    let (_dir, manager) = vault(&[
        ("a.md", "# A\n\n[[Ghost]]\n\ntext [[Other ghost]]\n[[b]]\n"),
        ("b.md", "[[Ghost]] and [[a]]"),
    ])
    .await;

    let issues = LintTools::new(manager.clone())
        .lint(&LintCheck::ALL, Some("a.md"))
        .await
        .unwrap();
    let found: Vec<_> = issues
        .iter()
        .map(|issue| (issue.line, issue.message.as_str()))
        .collect();
    assert_eq!(
        found,
        [
            (Some(3), "Links to `Ghost`, which doesn't exist"),
            (Some(5), "Links to `Other ghost`, which doesn't exist"),
        ]
    );
    assert!(
        issues
            .iter()
            .all(|issue| issue.path.as_deref() == Some("a.md"))
    );

    // A note that isn't there is an error, not an empty report.
    assert!(
        LintTools::new(manager)
            .lint(&LintCheck::ALL, Some("nope.md"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_link_to_a_heading_or_block_that_is_not_there_is_reported() {
    let (_dir, manager) = vault(&[
        (
            "people/Tomas.md",
            "# Tomas\n\n## Role at the plant\n\nChief engineer. ^role\n",
        ),
        (
            "a.md",
            "[[Tomas#Role at the plant]] [[Tomas#role AT the plant]] [[Tomas#^role]]\n[[Tomas#Salary]]\n[[Tomas#^nosuch]]\n[up](people/Tomas.md#Missing)\n",
        ),
        ("b.md", "# B\n\n## Here\n\n[[#Here]] and [[#Gone]]\n"),
    ])
    .await;

    let issues = lint(&manager, LintCheck::Links).await;
    let found: Vec<_> = issues
        .iter()
        .map(|issue| {
            (
                issue.path.as_deref().unwrap(),
                issue.line,
                issue.message.as_str(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            (
                "a.md",
                Some(2),
                "Links to the heading `Salary` of `people/Tomas.md`, which has no such heading"
            ),
            (
                "a.md",
                Some(3),
                "Links to the block `^nosuch` of `people/Tomas.md`, which has no such block"
            ),
            (
                "a.md",
                Some(4),
                "Links to the heading `Missing` of `people/Tomas.md`, which has no such heading"
            ),
            (
                "b.md",
                Some(5),
                "Links to the heading `Gone` of `b.md`, which has no such heading"
            ),
        ]
    );
}

#[tokio::test]
async fn orphans_are_notes_nothing_links_to_except_the_ones_a_vault_starts_from() {
    let (_dir, manager) = vault(&[
        (
            ".turbovault.yaml",
            "immutable: raw\nconventions: Guide.md\n",
        ),
        ("index.md", "[[linked]]"),
        ("log.md", "# Log\n"),
        ("AGENTS.md", "How this vault works."),
        ("Guide.md", "Conventions."),
        ("raw/source.md", "A source nobody cites."),
        ("linked.md", "Links to nothing."),
        (
            "lonely.md",
            "Nobody links here, though it links to [[linked]].",
        ),
        ("deep/index.md", "A folder index nothing links to."),
    ])
    .await;

    let issues = lint(&manager, LintCheck::Orphans).await;
    assert_eq!(
        shown(&issues),
        [
            (Some("deep/index.md"), "No other note links here"),
            (Some("lonely.md"), "No other note links here"),
        ]
    );
    assert!(issues.iter().all(|issue| issue.severity == Severity::Info));
}

#[tokio::test]
async fn a_note_named_in_plain_text_is_an_unlinked_mention() {
    let (_dir, manager) = vault(&[
        (
            "entities/Brightwater Energy.md",
            "---\naliases: [Brightwater]\n---\n# Brightwater Energy\n",
        ),
        ("entities/Tomas Okafor.md", "---\ntitle: Dr. Okafor\n---\nEngineer.\n"),
        ("Plan.md", "# Plan\n"),
        (
            "concepts/Storage.md",
            "---\ntags: [Tomas Okafor]\n---\nBuilt by brightwater energy in 2024, says Dr. Okafor.\n\n\
             Not these: `Tomas Okafor` in code, [[Plan]] linked, planning and Plans, the plan,\n\
             https://example.com/Tomas-Okafor/Plan and\n\n```\nBrightwater Energy\n```\n",
        ),
        (
            "concepts/Linked.md",
            "[[Brightwater Energy]] is linked, so Brightwater alone is fine. A Plan though.\n",
        ),
    ])
    .await;

    let issues = lint(&manager, LintCheck::Mentions).await;
    let found: Vec<_> = issues
        .iter()
        .map(|issue| {
            (
                issue.path.as_deref().unwrap(),
                issue.related[0].as_str(),
                issue.suggestion.as_deref().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            ("concepts/Linked.md", "Plan.md", "Make it a link: [[Plan]]"),
            (
                "concepts/Storage.md",
                "entities/Brightwater Energy.md",
                "Make it a link: [[entities/Brightwater Energy]]"
            ),
            (
                "concepts/Storage.md",
                "entities/Tomas Okafor.md",
                "Make it a link: [[entities/Tomas Okafor]]"
            ),
        ]
    );
    assert_eq!(
        issues[1].message,
        "Names `brightwater energy` without linking to `entities/Brightwater Energy.md`: \"Built by brightwater energy in 2024, says Dr. Okafor.\""
    );
}

#[tokio::test]
async fn a_page_is_stale_past_its_date_or_when_a_source_it_cites_changed_later() {
    let (dir, manager) = vault(&[
        (".turbovault.yaml", "immutable: raw\n"),
        ("raw/old.md", "Unchanged source."),
        ("raw/new.md", "Source that changes later."),
        ("refs/data.csv", "a,b\n"),
        ("past.md", "---\nstale_after: 2020-01-01\n---\nOld.\n"),
        ("future.md", "---\nstale_after: \"2999-01-01T00:00:00Z\"\n---\nFresh.\n"),
        ("odd.md", "---\nstale_after: next spring\n---\nWhen?\n"),
        ("cites-link.md", "From [[raw/new]] and [[raw/old]].\n"),
        (
            "cites-field.md",
            "---\nsources:\n  - resource: /refs/data.csv\n  - resource: https://example.com/x\n---\nNumbers.\n",
        ),
    ])
    .await;

    // Nothing has changed since the pages were written.
    let before = lint(&manager, LintCheck::Stale).await;
    assert_eq!(
        shown(&before),
        [
            (
                Some("odd.md"),
                "`stale_after: next spring` isn't a date, so the page can't be shown to be fresh"
            ),
            (
                Some("past.md"),
                "Stale since 2020-01-01: its `stale_after` has passed"
            ),
        ]
    );

    // Two sources change an hour from now.
    let later = SystemTime::now() + Duration::from_secs(3600);
    for path in ["raw/new.md", "refs/data.csv"] {
        std::fs::File::options()
            .write(true)
            .open(dir.path().join(path))
            .unwrap()
            .set_modified(later)
            .unwrap();
    }
    manager.reconcile_now().await;
    let after = lint(&manager, LintCheck::Stale).await;
    let newer: Vec<_> = after
        .iter()
        .filter(|issue| issue.message.contains("changed after"))
        .map(|issue| (issue.path.as_deref().unwrap(), issue.related.clone()))
        .collect();
    assert_eq!(
        newer,
        [
            ("cites-field.md", vec!["refs/data.csv".to_string()]),
            ("cites-link.md", vec!["raw/new.md".to_string()]),
        ]
    );
}

#[tokio::test]
async fn sources_that_are_missing_or_not_yet_cited_are_reported() {
    let (_dir, manager) = vault(&[
        (".turbovault.yaml", "immutable: [raw]\n"),
        ("raw/cited-by-link.md", "One."),
        ("raw/cited-by-field.md", "Two."),
        ("raw/papers/waiting.md", "Three."),
        ("raw/papers/also-waiting.pdf", "%PDF"),
        ("raw/assets/chart.png", "png"),
        ("raw/index.md", "An index is not a source."),
        (
            "wiki/page.md",
            "---\nsources:\n  - resource: ../raw/cited-by-field.md\n  - resource: raw/gone.md\n  - resource: all tickets filed in 2025\n  - resource: https://example.com/paper\n  - resource: ../../outside.md\n---\nSee [[cited-by-link]].\n",
        ),
    ])
    .await;

    let issues = lint(&manager, LintCheck::Sources).await;
    assert_eq!(
        shown(&issues),
        [
            (
                Some("wiki/page.md"),
                "Its source `raw/gone.md` isn't in the vault (looked for `wiki/raw/gone.md`)"
            ),
            (
                Some("raw/papers/also-waiting.pdf"),
                "No page cites this source yet"
            ),
            (
                Some("raw/papers/waiting.md"),
                "No page cites this source yet"
            ),
        ]
    );
}

#[tokio::test]
async fn lifecycle_findings_follow_status_replacement_and_verification() {
    let (_dir, manager) = vault(&[
        (
            "old.md",
            "---\ntype: Metric\nstatus: deprecated\nsuperseded_by: /new.md\n---\nOld way.\n",
        ),
        ("new.md", "---\ntype: Metric\n---\nReplaces [[old]].\n"),
        ("uses-old.md", "Still computed as in [[old]].\n"),
        ("index.md", "[[old]] [[new]] [[uses-old]] [[adrift]] [[odd]] [[rewritten]] [[checked]]\n"),
        (
            "adrift.md",
            "---\ntype: Metric\nstatus: deprecated\nsuperseded_by: nowhere.md\n---\nGone.\n",
        ),
        ("odd.md", "---\nstatus: in review\n---\nHm.\n"),
        (
            "rewritten.md",
            "---\ngenerated: {by: agent/1, at: \"2026-06-20T00:00:00Z\"}\nverified:\n  - {by: \"human:ada\", at: \"2026-06-01\"}\n  - {by: \"process:nightly\", at: \"2026-06-10\"}\n---\nRewritten since.\n",
        ),
        (
            "checked.md",
            "---\ngenerated: {by: agent/1, at: \"2026-06-20T00:00:00Z\"}\nverified: {by: \"human:ada\", at: \"2026-06-21\"}\n---\nChecked since.\n",
        ),
    ])
    .await;

    let issues = lint(&manager, LintCheck::Lifecycle).await;
    assert_eq!(
        shown(&issues),
        [
            (
                Some("adrift.md"),
                "`superseded_by: nowhere.md` names a page that isn't in the vault (looked for `nowhere.md`)"
            ),
            (
                Some("odd.md"),
                "`status: in review` isn't `draft`, `stable` or `deprecated`, so readers that keep to current pages leave this one out"
            ),
            (Some("old.md"), "Deprecated, and 1 page still links to it"),
            (
                Some("rewritten.md"),
                "Changed on 2026-06-20 after it was last verified (2026-06-10 by process:nightly), so it counts as unverified"
            ),
        ]
    );
    let old = &issues[2];
    assert_eq!(old.related, ["uses-old.md"]);
    assert_eq!(
        old.suggestion.as_deref(),
        Some("Repoint the links at its replacement, `new.md`")
    );
}

#[tokio::test]
async fn a_folders_index_should_list_its_notes_and_have_something_to_say_about_them() {
    let (_dir, manager) = vault(&[
        ("index.md", "# Home\n\n* [Entities](entities/index.md)\n"),
        (
            "entities/index.md",
            "# Entities\n\n* [[Listed]] - A listed entity.\n",
        ),
        (
            "entities/Listed.md",
            "---\ntype: Entity\ndescription: A listed entity.\n---\n",
        ),
        (
            "entities/Unlisted.md",
            "---\ntype: Entity\n---\nNo description either.\n",
        ),
        ("entities/Plain.md", "A note that isn't a concept.\n"),
        ("entities/log.md", "# Log\n"),
        (
            "elsewhere/Free.md",
            "A folder with no index asks nothing.\n",
        ),
    ])
    .await;

    let issues = lint(&manager, LintCheck::Catalog).await;
    assert_eq!(
        shown(&issues),
        [
            (
                Some("entities/Unlisted.md"),
                "No `description`, so its entry in the folder's index has no summary"
            ),
            (
                Some("entities/index.md"),
                "2 notes aren't listed by the index in its folder"
            ),
        ]
    );
    assert_eq!(
        issues[1].related,
        ["entities/Plain.md", "entities/Unlisted.md"]
    );
}

#[tokio::test]
async fn a_tidy_vault_has_nothing_to_report() {
    let (_dir, manager) = vault(&[
        (
            "index.md",
            "# Home\n\n* [[A]] - First.\n* [[B]] - Second.\n",
        ),
        (
            "A.md",
            "---\ntype: Note\ndescription: First.\n---\nSee [[B]].\n",
        ),
        (
            "B.md",
            "---\ntype: Note\ndescription: Second.\n---\nSee [[A]].\n",
        ),
    ])
    .await;
    let issues = LintTools::new(manager)
        .lint(&LintCheck::ALL, None)
        .await
        .unwrap();
    assert_eq!(shown(&issues), []);
}

/// A page that cites its sources the way pages written in Obsidian do (a
/// link to the captured source, or `sources` frontmatter) is grounded.
#[tokio::test]
async fn grounding_counts_links_to_sources_and_sources_frontmatter() {
    use turbovault_tools::GroundingTools;
    let (_dir, manager) = vault(&[
        (".turbovault.yaml", "immutable: raw\n"),
        ("raw/whitlock.md", "The plant stores forty megawatt hours of energy in total.\n"),
        ("index.md", "* [[linked]] and [[fielded]] and [[bare]]\n"),
        ("log.md", "## 2026-11-29\n* **Update**: Ingested the Whitlock report into three pages.\n"),
        (
            "linked.md",
            "The pilot plant stores forty megawatt hours of energy. [[raw/whitlock|Whitlock 2024]]\n",
        ),
        (
            "fielded.md",
            "---\nsources:\n  - resource: /raw/whitlock.md\n    title: Whitlock 2024\n---\nThe pilot plant stores forty megawatt hours of energy.\n",
        ),
        ("bare.md", "The pilot plant stores forty megawatt hours of energy, people say.\n"),
    ])
    .await;
    let tools = GroundingTools::new(manager);

    let linked = tools.analyze_note("linked.md").await.unwrap();
    assert!(!linked.uncited, "{linked:?}");
    assert_eq!(linked.citations[0].url, "raw/whitlock.md");
    let fielded = tools.analyze_note("fielded.md").await.unwrap();
    assert_eq!(fielded.citations[0].text, "Whitlock 2024");

    // The index, the log and the source itself aren't asked for citations.
    let report = tools.find_ungrounded_notes(50).await.unwrap();
    let paths: Vec<&str> = report.notes.iter().map(|note| note.path.as_str()).collect();
    assert_eq!(paths, ["bare.md"]);
    assert_eq!(report.total_notes, 3);
}

/// An immutable folder that is a symlink out of the vault lists nothing:
/// the lint never names files outside the vault.
#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_source_folder_outside_the_vault_lists_nothing() {
    let outside = TempDir::new().unwrap();
    std::fs::write(outside.path().join("passwords.txt"), "secret\n").unwrap();
    let (dir, manager) = vault(&[
        (".turbovault.yaml", "immutable: raw\n"),
        ("a.md", "A note.\n"),
    ])
    .await;
    std::os::unix::fs::symlink(outside.path(), dir.path().join("raw")).unwrap();

    let issues = lint(&manager, LintCheck::Sources).await;
    assert!(
        issues
            .iter()
            .all(|issue| !issue.path.as_deref().unwrap_or("").contains("passwords")),
        "{issues:?}"
    );
}
