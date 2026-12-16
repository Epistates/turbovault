//! Integration tests for tool visibility filtering applied to ObsidianMcpServer.
//!
//! These tests exercise ToolVisibilitySettings end to end, through a client
//! connected in memory, without starting a network server.

use turbomcp::McpServerCore;
use turbomcp::client::Client;
use turbovault::ObsidianMcpServer;
use turbovault::tool_visibility::ToolVisibilitySettings;

mod mcp_session;
use mcp_session::{Direct, RecordingSession};

fn make_server() -> ObsidianMcpServer {
    ObsidianMcpServer::new().expect("server creation must not fail without a vault")
}

/// A client of a server built with `settings`.
async fn client_with(settings: ToolVisibilitySettings) -> Client {
    let server = make_server();
    let builder = settings.apply_to_server(&server);
    RecordingSession::plain().connect_to(&server, builder).await
}

async fn tool_names(client: &Client) -> Vec<String> {
    client
        .list_all_tools()
        .await
        .expect("tools/list")
        .into_iter()
        .map(|t| t.name)
        .collect()
}

/// The JSON-RPC error a call to `name` gets, with the name taken out, or
/// `None` when the call is answered with a result.
async fn refusal(
    client: &Client,
    name: &str,
    arguments: serde_json::Value,
) -> Option<(i32, String)> {
    let error = client.call_tool(name).arguments(arguments).await.err()?;
    let rpc = error.as_rpc().unwrap_or_else(|| panic!("{name}: {error}"));
    Some((rpc.code, rpc.message.replace(name, "<tool>")))
}

/// Whether a call to `name` is refused exactly as one to a tool that does
/// not exist.
async fn refused_as_unknown(client: &Client, name: &str, arguments: serde_json::Value) -> bool {
    let unknown = refusal(client, "no_such_tool", serde_json::json!({})).await;
    assert!(unknown.is_some(), "an unknown tool must be refused");
    refusal(client, name, arguments).await == unknown
}

#[test]
fn server_advertises_package_version() {
    let server = make_server();
    assert_eq!(server.server_info().version, env!("CARGO_PKG_VERSION"));
}

#[test]
fn server_advertises_its_website() {
    let server = make_server();
    assert_eq!(
        server.server_info().website_url.as_deref(),
        Some("https://github.com/epistates/turbovault")
    );
}

#[test]
fn mutating_tool_descriptions_match_current_safety_contract() {
    let server = make_server();
    let tools = server.catalog();

    let batch = tools
        .iter()
        .find(|tool| tool.name == "batch_execute")
        .expect("batch_execute descriptor");
    let batch_description = batch.description.as_deref().unwrap_or_default();
    assert!(batch_description.contains("write_backend=git"));
    assert!(batch_description.contains("atomic commit"));
    assert!(batch_description.contains("every operation applies or none do"));

    let move_note = tools
        .iter()
        .find(|tool| tool.name == "move_note")
        .expect("move_note descriptor");
    let move_description = move_note.description.as_deref().unwrap_or_default();
    assert!(move_description.contains(
        "By default the links to it in other notes and canvases (wikilinks, embeds, Markdown links and file cards) are rewritten to follow it, on every kind of vault"
    ));
    assert!(move_description.contains("update_backlinks=false"));
}

#[tokio::test]
async fn batch_response_reports_partial_failure_contract() {
    let temp = tempfile::TempDir::new().expect("temp vault");
    // A folder with a file in it, where the batch writes a note: nothing can
    // replace it, so the write fails in the apply loop, past the
    // precondition gate.
    std::fs::create_dir_all(temp.path().join("blocker.md")).expect("blocker folder");
    std::fs::write(temp.path().join("blocker.md/inside.md"), "# Inside").expect("inside");
    let server = make_server();
    let config = turbovault_core::VaultConfig::builder("test", temp.path())
        .build()
        .expect("vault config");
    server
        .multi_vault()
        .add_vault(config)
        .await
        .expect("register vault");

    let result = server
        .call("batch_execute", serde_json::json!({
                "operations": [
                    {"type": "CreateNote", "path": "created.md", "content": "# Created"},
                    {"type": "WriteNote", "path": "blocker.md", "content": "# Never lands", "expected_hash": "blind"},
                    {"type": "CreateNote", "path": "later.md", "content": "# Later"}
                ]
            }))
        .await
        .expect("batch tool returns a structured failed batch");

    let response = result
        .structured_content
        .expect("batch response should expose structured content");
    assert_eq!(response["success"], false);
    let data = &response["data"];
    assert_eq!(data["success"], false);
    // TV-016: the direct batch is best-effort, and the wire reports the
    // partial it leaves: the CreateNote landed, the WriteNote onto a folder
    // is the operation that stopped the batch, and the last never ran.
    assert_eq!(data["executed"], 1);
    assert_eq!(data["failed_at"], 1);
    assert_eq!(data["partial"], true);
    assert_eq!(response["meta"]["execution_mode"], "sequential_direct");
    assert!(
        response["warnings"][0]
            .as_str()
            .unwrap_or_default()
            .contains("not rolled back")
    );
    // Records list the operations that ran, as in 4.1: the one that landed
    // and the one that stopped the batch. The third never ran.
    let records = data["records"].as_array().expect("records");
    assert_eq!(records.len(), 2, "{data}");
    assert_eq!(data["total"], 3);
    assert_eq!(records[0]["type"], "CreateNote");
    assert_eq!(records[0]["path"], "created.md");
    assert_eq!(records[0]["status"], "applied");
    assert!(
        records[0]["hash"]
            .as_str()
            .is_some_and(|hash| hash.len() == 64)
    );
    assert_eq!(records[1]["status"], "failed");
    assert!(
        records[1]["error"]
            .as_str()
            .unwrap_or_default()
            .contains("blocker.md"),
        "{}",
        records[1]
    );
    assert!(temp.path().join("created.md").exists());
    assert!(!temp.path().join("later.md").exists());
}

/// A batch refused before it writes anything says which operation and path
/// refused it, and doesn't warn that anything was left applied.
#[tokio::test]
async fn a_batch_refused_before_it_writes_names_the_operation_and_warns_of_nothing() {
    let temp = tempfile::TempDir::new().expect("temp vault");
    std::fs::write(temp.path().join("taken.md"), "# Taken").expect("taken");
    let server = make_server();
    let config = turbovault_core::VaultConfig::builder("test", temp.path())
        .build()
        .expect("vault config");
    server
        .multi_vault()
        .add_vault(config)
        .await
        .expect("register vault");

    let result = server
        .call(
            "batch_execute",
            serde_json::json!({
                "operations": [
                    {"type": "CreateNote", "path": "fresh.md", "content": "# Fresh"},
                    {"type": "CreateNote", "path": "taken.md", "content": "# Again"}
                ]
            }),
        )
        .await
        .expect("a structured failed batch");
    let response = result.structured_content.expect("structured content");
    let data = &response["data"];
    assert_eq!(data["success"], false);
    assert_eq!(data["executed"], 0);
    assert_eq!(data["failed_at"], 1);
    assert_eq!(data["partial"], false);
    assert!(
        data["errors"][0]
            .as_str()
            .unwrap_or_default()
            .contains("taken.md"),
        "{data}"
    );
    let records = data["records"].as_array().expect("records");
    assert_eq!(records.len(), 1, "{data}");
    assert_eq!(records[0]["operation_index"], 1);
    assert_eq!(records[0]["status"], "failed");
    assert!(
        response["warnings"]
            .as_array()
            .is_none_or(|warnings| warnings.is_empty()),
        "{response}"
    );
    assert!(!temp.path().join("fresh.md").exists());
}

/// Each record is the operation's index, type, path, status and the note's
/// new hash, beside the fields records had in 4.1: never the content it
/// carried.
#[tokio::test]
async fn batch_records_are_compact_and_carry_the_new_hash() {
    let temp = tempfile::TempDir::new().expect("temp vault");
    std::fs::write(temp.path().join("old.md"), "# Old").expect("old");
    std::fs::write(temp.path().join("index.md"), "See [[old]].\n").expect("index");
    let server = make_server();
    let config = turbovault_core::VaultConfig::builder("test", temp.path())
        .build()
        .expect("vault config");
    server
        .multi_vault()
        .add_vault(config)
        .await
        .expect("register vault");
    let body = "x".repeat(4096);

    let result = server
        .call(
            "batch_execute",
            serde_json::json!({
                "operations": [
                    {"type": "CreateNote", "path": "big.md", "content": body},
                    {"type": "MoveNote", "from": "old.md", "to": "archive/new.md"}
                ]
            }),
        )
        .await
        .expect("batch runs");
    let response = result.structured_content.expect("structured content");
    let data = &response["data"];
    assert_eq!(data["success"], true, "{data}");
    assert!(
        !data.to_string().contains(&body),
        "the content written is not echoed back"
    );
    let records = data["records"].as_array().expect("records");
    let keys = |record: &serde_json::Value| {
        let mut keys: Vec<String> = record
            .as_object()
            .expect("record object")
            .keys()
            .cloned()
            .collect();
        keys.sort();
        keys
    };
    assert_eq!(
        keys(&records[0]),
        [
            "affected_files",
            "error",
            "hash",
            "operation",
            "operation_index",
            "path",
            "status",
            "success",
            "type"
        ]
    );
    assert_eq!(records[0]["operation"], "created big.md");
    // The 4.x `changes` list is gone in 5.0: each record's `operation` says
    // what landed.
    assert!(data.get("changes").is_none(), "{data}");
    assert_eq!(records[1]["operation"], "moved old.md -> archive/new.md");
    assert_eq!(records[1]["path"], "archive/new.md");
    assert_eq!(records[1]["links_updated"], serde_json::json!(["index.md"]));

    // The hash is the one read_note gives, so a later write can pass it.
    let read = server
        .call("read_note", serde_json::json!({"path": "archive/new.md"}))
        .await
        .expect("read");
    let read = read.structured_content.expect("structured content");
    assert_eq!(records[1]["hash"], read["data"]["hash"]);
}

#[tokio::test]
async fn default_settings_list_the_core_tools_and_keep_advanced_ones_callable() {
    let client = client_with(ToolVisibilitySettings::default()).await;
    let names = tool_names(&client).await;
    for expected in [
        "read_note",
        "write_note",
        "delete_note",
        "search",
        "get_links",
    ] {
        assert!(
            names.contains(&expected.to_string()),
            "expected core tool {expected:?} to be listed by default"
        );
    }
    for advanced in turbovault::tool_visibility::ADVANCED_TOOLS {
        assert!(
            !names.contains(&advanced.to_string()),
            "advanced tool {advanced:?} should not be listed by default"
        );
    }
    // Hidden, not disabled: an advanced tool is still callable by name.
    assert!(!refused_as_unknown(&client, "audit_log", serde_json::json!({})).await);
}

#[tokio::test]
async fn show_advanced_tools_lists_every_tool() {
    let settings = ToolVisibilitySettings {
        show_advanced_tools: true,
        ..Default::default()
    };
    let client = client_with(settings).await;
    assert_eq!(
        tool_names(&client).await.len(),
        make_server().catalog().len()
    );
}

#[tokio::test]
async fn an_allowed_list_lists_the_advanced_tools_it_names() {
    let settings = ToolVisibilitySettings {
        allowed: vec!["read_note".to_string(), "audit_log".to_string()],
        ..Default::default()
    };
    let client = client_with(settings).await;
    let mut names = tool_names(&client).await;
    names.sort();
    assert_eq!(names, ["audit_log", "read_note"]);
}

#[tokio::test]
async fn visibility_layer_disabled_name_blocks_tool() {
    let settings = ToolVisibilitySettings {
        disabled: vec!["delete_note".to_string()],
        ..Default::default()
    };
    let client = client_with(settings).await;

    // Not in list.
    assert!(
        !tool_names(&client)
            .await
            .contains(&"delete_note".to_string())
    );

    // A direct call is refused exactly as an unknown tool's is.
    assert!(
        refused_as_unknown(&client, "delete_note", serde_json::json!({"path": "x.md"})).await,
        "disabled tool must not be callable"
    );
}

#[tokio::test]
async fn visibility_layer_hidden_name_omits_from_list_but_allows_call() {
    let settings = ToolVisibilitySettings {
        hidden: vec!["graph_report".to_string()],
        ..Default::default()
    };
    let client = client_with(settings).await;

    // Hidden from listing.
    assert!(
        !tool_names(&client)
            .await
            .contains(&"graph_report".to_string()),
        "hidden tool must not appear in list_tools"
    );

    // But still callable: it answers that there is no vault, not that there
    // is no such tool.
    assert!(
        !refused_as_unknown(&client, "graph_report", serde_json::json!({"kind": "hubs"})).await,
        "hidden tool must stay callable"
    );
}

#[tokio::test]
async fn visibility_layer_hidden_tags_omit_from_list_but_allow_call() {
    let settings = ToolVisibilitySettings {
        hidden_tags: vec!["delete".to_string()],
        ..Default::default()
    };
    let client = client_with(settings).await;

    assert!(
        !tool_names(&client)
            .await
            .contains(&"delete_note".to_string())
    );
    assert!(
        !refused_as_unknown(&client, "delete_note", serde_json::json!({"path": "x.md"})).await,
        "a tool hidden by tag must stay callable"
    );
}

#[tokio::test]
async fn visibility_layer_disabled_tags_blocks_all_tagged_tools() {
    let settings = ToolVisibilitySettings {
        disabled_tags: vec!["delete".to_string()],
        ..Default::default()
    };
    let client = client_with(settings).await;

    // delete_note carries the "delete" tag and must be absent.
    let names = tool_names(&client).await;
    assert!(
        !names.contains(&"delete_note".to_string()),
        "delete_note must be absent when tag 'delete' is disabled"
    );
    // Non-delete tools must still be present.
    assert!(
        names.contains(&"read_note".to_string()),
        "read_note must remain visible when only 'delete' tag is disabled"
    );

    // Direct calls must be rejected.
    assert!(
        refused_as_unknown(&client, "delete_note", serde_json::json!({"path": "x.md"})).await,
        "tag-disabled tool must not be callable"
    );
}

#[tokio::test]
async fn visibility_layer_require_read_only_hides_write_tools() {
    let settings = ToolVisibilitySettings {
        require_read_only: true,
        ..Default::default()
    };
    let client = client_with(settings).await;

    let names = tool_names(&client).await;

    // Read-only tools should still appear.
    assert!(
        names.contains(&"read_note".to_string()),
        "read_only tool read_note must remain visible"
    );
    assert!(
        names.contains(&"search".to_string()),
        "read_only tool search must remain visible"
    );

    // Write tools (destructive=true / read_only not set) must be hidden.
    assert!(
        !names.contains(&"write_note".to_string()),
        "write_note must be hidden under require_read_only"
    );
    assert!(
        !names.contains(&"delete_note".to_string()),
        "delete_note must be hidden under require_read_only"
    );
}

/// `write_note` dropped `force` in 3.0, and the changelog promised a client
/// still sending it an error rather than a silent no-op. Until TurboMCP 3.5
/// refused arguments outside a tool's schema, `force` was silently ignored.
#[tokio::test]
async fn write_note_refuses_the_retired_force_argument() {
    let client = client_with(ToolVisibilitySettings::default()).await;
    let result = client
        .call_tool("write_note")
        .arguments(serde_json::json!({"path": "x.md", "content": "body", "force": true}))
        .await;
    let message = match result {
        Err(error) => error.to_string(),
        Ok(tool_result) => {
            assert!(tool_result.is_error, "{tool_result:?}");
            format!("{tool_result:?}")
        }
    };
    assert!(
        message.contains("force"),
        "the error should name `force`: {message}"
    );
}
