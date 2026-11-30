//! Frontmatter that can't be read is an error from `validate_vault`, and the
//! issue says which note and the line of it the YAML parser stopped at, so
//! the note can be found and fixed.

use serde_json::{Value, json};
use tempfile::TempDir;
use turbomcp::{McpHandler, RequestContext};
use turbovault::ObsidianMcpServer;
use turbovault_core::VaultConfig;

#[tokio::test]
async fn an_unreadable_frontmatter_names_the_note_and_the_line() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("projects")).unwrap();
    // Line 4 maps a key to a value and then to a nested mapping, which YAML
    // can't read.
    std::fs::write(
        dir.path().join("projects/plan.md"),
        "---\ntitle: Plan\nstatus: draft\nowner: Ana\n  team: core\n---\n# Plan\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("fine.md"),
        "---\ntitle: Fine\n---\n# Fine\n",
    )
    .unwrap();

    let server = ObsidianMcpServer::new().unwrap();
    server
        .multi_vault()
        .add_vault(VaultConfig::builder("vault", dir.path()).build().unwrap())
        .await
        .unwrap();
    server
        .multi_vault()
        .set_active_vault("vault")
        .await
        .unwrap();

    let result = server
        .call_tool(
            "validate_vault",
            json!({"checks": ["frontmatter"]}),
            &RequestContext::new(),
        )
        .await
        .unwrap();
    let report: Value = result.structured_content.unwrap();
    let data = &report["data"];
    assert_eq!(data["passed"], false, "{data}");

    let issues = data["issues"].as_array().unwrap();
    let issue = issues
        .iter()
        .find(|issue| issue["severity"] == "error")
        .unwrap_or_else(|| panic!("an error issue: {data}"));
    assert_eq!(issue["path"], "projects/plan.md", "{issue}");
    // The parser stops at line 5 of the note: `  team: core`.
    assert_eq!(issue["line"], 5, "{issue}");
    assert!(
        issue["message"]
            .as_str()
            .unwrap_or_default()
            .contains("can't be read"),
        "{issue}"
    );
    assert!(
        issues.iter().all(|issue| issue["path"] != "fine.md"),
        "{data}"
    );
}
