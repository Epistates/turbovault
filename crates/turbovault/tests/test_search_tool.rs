//! The `search`, `find_similar`, `find_duplicates` and `compare_notes` tools
//! as an MCP client sees them: what a result holds, what the page says, and
//! what a call that can't be answered returns.

use serde_json::{Value, json};
use tempfile::TempDir;
use turbomcp::{McpHandler, RequestContext};
use turbovault::ObsidianMcpServer;

async fn call(server: &ObsidianMcpServer, name: &str, arguments: Value) -> Value {
    let result = server
        .call_tool(name, arguments.clone(), &RequestContext::new())
        .await
        .unwrap_or_else(|error| panic!("{name} {arguments}: {error}"));
    assert!(
        !result.is_error(),
        "{name} {arguments} returned an error: {}",
        result.first_text().unwrap_or_default()
    );
    result.structured_content.expect("structured content")
}

/// A failed call's error kind and text.
async fn failure(server: &ObsidianMcpServer, name: &str, arguments: Value) -> (Value, String) {
    let result = server
        .call_tool(name, arguments.clone(), &RequestContext::new())
        .await
        .unwrap_or_else(|error| panic!("{name} should fail inside its result, got {error}"));
    assert!(
        result.is_error(),
        "{name} {arguments} unexpectedly succeeded"
    );
    let kind = result
        .meta
        .clone()
        .unwrap_or_default()
        .get("io.turbomcp/errorKind")
        .cloned()
        .unwrap_or(Value::Null);
    (kind, result.first_text().unwrap_or_default().to_string())
}

async fn vault(notes: &[(String, String)]) -> (TempDir, ObsidianMcpServer) {
    let temp = TempDir::new().unwrap();
    for (path, content) in notes {
        let full = temp.path().join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, content).unwrap();
    }
    let server = ObsidianMcpServer::new().unwrap();
    call(
        &server,
        "add_vault",
        json!({"name": "search", "path": temp.path().to_string_lossy()}),
    )
    .await;
    (temp, server)
}

fn note(path: &str, content: &str) -> (String, String) {
    (path.to_string(), content.to_string())
}

fn work_vault() -> Vec<(String, String)> {
    vec![
        note(
            "projects/Harbor migration.md",
            "---\naliases: [Project Lighthouse]\ntags: [project/infra]\nstatus: active\n---\n# Harbor migration\n\n## Plan\n\nMove the billing service to the new cluster, one tenant at a time.\n",
        ),
        note(
            "projects/Website relaunch.md",
            "---\ntags: [project/web]\nstatus: planned\n---\n# Website relaunch\n\nNew pricing page and a relaunch date in June.\n",
        ),
        note(
            "archive/Old cluster.md",
            "---\ntags: [project/infra, archived]\nstatus: done\n---\n# Old cluster\n\nThe cluster we moved the billing service away from.\n",
        ),
        note(
            "travel/Cornwall.md",
            "# Cornwall\n\nWe walked to the lighthouse, then to the lighthouse cafe. #travel\n",
        ),
    ]
}

/// Past the furthest a ranked list can be paged, the offset is refused. It
/// used to be lowered to the maximum without a word, and the page for 1000
/// came back with `next_offset: 1050` for ever.
#[tokio::test]
async fn an_offset_past_the_furthest_page_is_refused_by_every_ranked_tool() {
    let (_temp, server) = vault(&work_vault()).await;
    let note = "projects/Harbor migration.md";

    for (tool, arguments) in [
        ("search", json!({"query": "cluster"})),
        ("find_similar", json!({"query": "cluster"})),
        ("find_similar", json!({"path": note})),
        ("suggest_links", json!({"file": note})),
        ("find_stale_notes", json!({"threshold_days": 0})),
        ("analyze_grounding", json!({})),
    ] {
        let mut at_the_edge = arguments.clone();
        at_the_edge["offset"] = json!(1000);
        let page = call(&server, tool, at_the_edge).await;
        assert_eq!(page["meta"]["pagination"]["offset"], 1000, "{tool}");
        assert_eq!(page["meta"]["pagination"]["returned"], 0, "{tool}");
        assert!(
            page["meta"]["pagination"].get("next_offset").is_none(),
            "{tool}"
        );

        let mut past_it = arguments.clone();
        past_it["offset"] = json!(1050);
        let (kind, text) = failure(&server, tool, past_it).await;
        assert_eq!(kind, "invalid_params", "{tool}: {text}");
        assert!(
            text.contains("offset 1050") && text.contains("1000"),
            "{tool}: {text}"
        );
    }
}
