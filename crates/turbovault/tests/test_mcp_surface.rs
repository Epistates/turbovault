//! The MCP surface beyond tools: notes as resources and the notifications
//! about them, workflow prompts, completion, progress and cancellation, and
//! the confirmations destructive tools ask for. Called directly where only
//! the server's answer matters, and through an in-memory client where what
//! the client hears or is asked is the point.

mod mcp_session;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;
use turbomcp::client::{Client, ClientResult};
use turbomcp::neutral::{
    self, CallToolResult, CompleteParams, CompletionArgument, CompletionReference, Content,
    ResourceContents,
};
use turbomcp::{CallToolContext, IntoServerBuilder, WithTools};
use turbovault::ObsidianMcpServer;

use mcp_session::{Direct, RecordingSession};

const UPDATED: &str = "notifications/resources/updated";
const LIST_CHANGED: &str = "notifications/resources/list_changed";

async fn server_with_vault() -> (TempDir, ObsidianMcpServer) {
    let vault = TempDir::new().unwrap();
    std::fs::create_dir_all(vault.path().join("projects")).unwrap();
    std::fs::write(
        vault.path().join("projects/Plan.md"),
        "# Plan\n\nSee [[Notes]].\n",
    )
    .unwrap();
    std::fs::write(vault.path().join("Notes.md"), "# Notes\n").unwrap();
    std::fs::write(vault.path().join("picture.png"), [0x89, b'P', b'N', b'G']).unwrap();
    std::fs::create_dir_all(vault.path().join(".obsidian")).unwrap();
    std::fs::write(vault.path().join(".obsidian/hidden.md"), "# secret\n").unwrap();

    let server = ObsidianMcpServer::new().unwrap();
    call(
        &server,
        "add_vault",
        json!({"name": "main", "path": vault.path().to_string_lossy()}),
    )
    .await;
    (vault, server)
}

async fn call(server: &ObsidianMcpServer, name: &str, arguments: Value) -> Value {
    let result = server
        .call(name, arguments)
        .await
        .unwrap_or_else(|error| panic!("{name}: {error}"));
    assert!(
        !result.is_error,
        "{name}: {}",
        result.text_content().unwrap_or_default()
    );
    result.structured_content.unwrap()
}

/// Call `name` as `client`, the way a model's host would.
async fn call_as(client: &Client, name: &str, arguments: Value) -> ClientResult<CallToolResult> {
    client.call_tool(name).arguments(arguments).await
}

/// Whether a call was refused, as a tool error or a protocol one.
fn refused(result: &ClientResult<CallToolResult>) -> bool {
    match result {
        Ok(result) => result.is_error,
        Err(_) => true,
    }
}

/// A client of `server` as it is, on 2025-11-25, where a client subscribes
/// to a resource.
async fn subscriber(session: &Arc<RecordingSession>, server: &ObsidianMcpServer) -> Client {
    session
        .connect_stateful_to(server, server.clone().into_server())
        .await
}

/// Write `content` over the existing note at `path`.
async fn rewrite(server: &ObsidianMcpServer, path: &str, content: &str) {
    let read = call(server, "read_note", json!({"path": path})).await;
    let hash = read["data"]["hash"].as_str().unwrap().to_string();
    call(
        server,
        "write_note",
        json!({"path": path, "content": content, "expected_hash": hash}),
    )
    .await;
}

#[tokio::test]
async fn notes_are_listed_and_read_as_resources() {
    let (_vault, server) = server_with_vault().await;

    let uris: Vec<String> = server
        .resources()
        .await
        .into_iter()
        .map(|resource| resource.uri)
        .collect();
    assert!(
        uris.contains(&"obsidian://note/main/projects/Plan.md".to_string()),
        "{uris:?}"
    );
    assert!(
        uris.contains(&"obsidian://note/main/Notes.md".to_string()),
        "{uris:?}"
    );
    assert!(
        !uris
            .iter()
            .any(|uri| uri.contains("picture.png") || uri.contains(".obsidian")),
        "only notes outside protected folders are resources: {uris:?}"
    );
    // The fixed guides are still there.
    assert!(uris.contains(&"obsidian://syntax/quick-ref".to_string()));

    let templates = server.resource_templates().await;
    assert_eq!(templates[0].uri_template, "obsidian://note/{vault}/{+path}");

    let read = server
        .read("obsidian://note/main/projects/Plan.md")
        .await
        .unwrap();
    let ResourceContents::Text {
        text, mime_type, ..
    } = &read.contents[0]
    else {
        panic!("a note is text: {:?}", read.contents[0]);
    };
    assert!(text.starts_with("# Plan"), "{text}");
    assert_eq!(mime_type.as_deref(), Some("text/markdown"));
}

#[tokio::test]
async fn reading_a_note_resource_keeps_read_notes_rules() {
    let (_vault, server) = server_with_vault().await;
    for uri in [
        "obsidian://note/main/.obsidian/hidden.md",
        "obsidian://note/main/picture.png",
        "obsidian://note/main/missing.md",
        "obsidian://note/elsewhere/Notes.md",
        "obsidian://note/main/../outside.md",
    ] {
        assert!(
            server.read(uri).await.is_err(),
            "{uri} must not be readable"
        );
    }
}

#[tokio::test]
async fn a_subscriber_hears_about_writes_and_listers_about_new_notes() {
    let (_vault, server) = server_with_vault().await;
    let session = RecordingSession::plain();
    let client = subscriber(&session, &server).await;
    client.list_all_resources().await.unwrap();
    client
        .subscribe_resource("obsidian://note/main/Notes.md")
        .await
        .unwrap();

    rewrite(&server, "Notes.md", "# Notes\n\nMore.\n").await;
    assert!(
        session
            .wait_for(UPDATED, Duration::from_secs(3), |params| {
                params["uri"] == "obsidian://note/main/Notes.md"
            })
            .await,
        "the subscriber is told the note changed: {:?}",
        session.notifications.lock().unwrap()
    );

    call(
        &server,
        "write_note",
        json!({"path": "New.md", "content": "# New\n"}),
    )
    .await;
    assert!(
        session
            .wait_for(LIST_CHANGED, Duration::from_secs(3), |_| true)
            .await,
        "a lister is told a note appeared"
    );
    // Only the subscribed note's updates are sent.
    assert!(
        session
            .sent(UPDATED)
            .iter()
            .all(|params| params["uri"] == "obsidian://note/main/Notes.md")
    );

    client
        .unsubscribe_resource("obsidian://note/main/Notes.md")
        .await
        .unwrap();
    let before = session.sent(UPDATED).len();
    rewrite(&server, "Notes.md", "# Notes\n\nAgain.\n").await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(session.sent(UPDATED).len(), before, "unsubscribed");
}

#[tokio::test]
async fn a_subscriber_hears_about_edits_made_outside_turbovault() {
    let (vault, server) = server_with_vault().await;
    let session = RecordingSession::plain();
    let client = subscriber(&session, &server).await;
    client
        .subscribe_resource("obsidian://note/main/projects/Plan.md")
        .await
        .unwrap();

    // Another editor saves the note; no tool call follows.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    std::fs::write(
        vault.path().join("projects/Plan.md"),
        "# Plan\n\nEdited in Obsidian, longer than before.\n",
    )
    .unwrap();
    assert!(
        session
            .wait_for(UPDATED, Duration::from_secs(10), |params| {
                params["uri"] == "obsidian://note/main/projects/Plan.md"
            })
            .await,
        "the background sweep notices the edit"
    );
}

/// A subscription to something the server does not serve is answered as one
/// to any URI is, a plain success (so the answer says nothing about what
/// exists), and nothing is ever heard about it.
#[tokio::test]
async fn subscribing_to_something_that_is_not_a_resource_hears_nothing() {
    let (vault, server) = server_with_vault().await;
    std::fs::create_dir_all(vault.path().join("nope")).unwrap();
    let session = RecordingSession::plain();
    let client = subscriber(&session, &server).await;
    for uri in [
        "file:///etc/passwd",
        "obsidian://note/nope/a.md",
        "obsidian://note/main/.obsidian/hidden.md",
    ] {
        client.subscribe_resource(uri).await.unwrap();
    }

    std::fs::write(vault.path().join(".obsidian/hidden.md"), "# changed\n").unwrap();
    rewrite(&server, "Notes.md", "# Notes\n\nChanged.\n").await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        session.sent(UPDATED).is_empty(),
        "{:?}",
        session.sent(UPDATED)
    );
}

#[tokio::test]
async fn search_results_link_each_note_as_a_resource() {
    let (_vault, server) = server_with_vault().await;
    let result = server
        .call("search", json!({"query": "plan"}))
        .await
        .unwrap();
    let links: Vec<&str> = result
        .content
        .iter()
        .filter_map(|content| match content {
            Content::ResourceLink(resource) => Some(resource.uri.as_str()),
            _ => None,
        })
        .collect();
    assert!(!links.is_empty(), "{:?}", result.content);
    assert_eq!(links[0], "obsidian://note/main/projects/Plan.md");
    // The JSON text still comes first.
    assert!(
        matches!(result.content[0], Content::Text { .. }),
        "{:?}",
        result.content[0]
    );
}

#[tokio::test]
async fn workflow_prompts_list_and_build() {
    let (_vault, server) = server_with_vault().await;
    let names: Vec<String> = server.prompts().await.into_iter().map(|p| p.name).collect();
    for name in [
        "triage_vault",
        "repair_broken_links",
        "review_period",
        "summarize_note",
        "ground_draft",
        "ingest_source",
        "ask_vault",
        "lint_vault",
        "start_knowledge_base",
    ] {
        assert!(names.contains(&name.to_string()), "{name}: {names:?}");
    }

    let prompt = server
        .prompt("summarize_note", json!({"path": "projects/Plan.md"}))
        .await
        .unwrap();
    let Content::Text { text, .. } = &prompt.messages[0].content else {
        panic!("{:?}", prompt.messages[0].content);
    };
    assert!(
        text.contains("projects/Plan.md") && text.contains("get_links"),
        "{text}"
    );

    assert!(
        server.prompt("summarize_note", json!({})).await.is_err(),
        "a required argument is missing"
    );
}

#[tokio::test]
async fn prompt_arguments_and_note_template_variables_complete() {
    let (_vault, server) = server_with_vault().await;
    let complete =
        |reference: CompletionReference, name: &str, value: &str, context: &[(&str, &str)]| {
            let mut params = CompleteParams::new(reference, CompletionArgument::new(name, value));
            params.context_arguments = context
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect::<BTreeMap<_, _>>();
            let server = server.clone();
            async move { server.completions(params).await.unwrap().values }
        };
    let template = "obsidian://note/{vault}/{+path}";

    assert_eq!(
        complete(
            CompletionReference::prompt("review_period"),
            "period",
            "w",
            &[]
        )
        .await,
        ["weekly"]
    );
    assert_eq!(
        complete(
            CompletionReference::prompt("summarize_note"),
            "path",
            "proj",
            &[]
        )
        .await,
        ["projects/Plan.md"]
    );
    assert_eq!(
        complete(
            CompletionReference::prompt("review_period"),
            "folder",
            "",
            &[]
        )
        .await,
        ["projects"]
    );
    assert_eq!(
        complete(
            CompletionReference::resource_template(template),
            "vault",
            "m",
            &[]
        )
        .await,
        ["main"]
    );
    assert_eq!(
        complete(
            CompletionReference::resource_template(template),
            "path",
            "N",
            &[("vault", "main")]
        )
        .await,
        ["Notes.md"]
    );
}

#[tokio::test]
async fn slow_tools_report_progress_to_a_client_that_asks() {
    let (_vault, server) = server_with_vault().await;
    let client = RecordingSession::plain().connect(&server).await;
    for (tool, arguments) in [
        ("explain_vault", json!({})),
        ("vault_health", json!({"depth": "full"})),
        ("note_quality", json!({})),
    ] {
        let progress: Arc<Mutex<Vec<neutral::Progress>>> = Arc::default();
        let heard = Arc::clone(&progress);
        let result = client
            .call_tool(tool)
            .arguments(arguments)
            .on_progress(move |update| heard.lock().unwrap().push(update))
            .await
            .unwrap();
        assert!(!result.is_error, "{tool}");

        let progress = progress.lock().unwrap();
        assert!(progress.len() >= 2, "{tool}: {progress:?}");
        let values: Vec<f64> = progress.iter().map(|update| update.progress).collect();
        assert!(
            values.windows(2).all(|pair| pair[0] < pair[1]),
            "{tool}: progress only increases: {values:?}"
        );
        let last = progress.last().unwrap();
        assert_eq!(
            Some(last.progress),
            last.total,
            "{tool}: the last update completes"
        );
    }

    // A call that does not ask for progress hears none.
    let session = RecordingSession::plain();
    let client = session.connect(&server).await;
    call_as(&client, "explain_vault", json!({})).await.unwrap();
    assert!(session.sent("notifications/progress").is_empty());
}

#[tokio::test]
async fn a_cancelled_call_stops_before_it_changes_anything() {
    let (vault, server) = server_with_vault().await;
    // A call whose client already sent its cancellation.
    let cancelled_call = |name: &'static str, arguments: Value| {
        let server = server.clone();
        async move {
            let ctx = mcp_session::context();
            ctx.cancellation.cancel();
            WithTools::call_tool(
                &server,
                &CallToolContext::new(ctx),
                neutral::CallToolParams::new(name, mcp_session::object(arguments)),
            )
            .await
        }
    };
    let cancelled = |result: turbomcp::McpResult<CallToolResult>| match result {
        Ok(result) => {
            result.is_error
                && result
                    .text_content()
                    .unwrap_or_default()
                    .to_lowercase()
                    .contains("cancel")
        }
        Err(error) => error.to_string().to_lowercase().contains("cancel"),
    };

    assert!(cancelled(cancelled_call("explain_vault", json!({})).await));

    let batch = cancelled_call(
        "batch_execute",
        json!({"operations": [{"type": "CreateNote", "path": "Batch.md", "content": "# B\n"}]}),
    )
    .await;
    assert!(cancelled(batch));
    assert!(
        !vault.path().join("Batch.md").exists(),
        "a cancelled batch writes nothing"
    );
}

/// `Notes.md` has a link to it from `projects/Plan.md`, so these deletes say
/// what to do about it.
fn delete_args(path: &str) -> Value {
    json!({"path": path, "confirm_path": path, "on_backlinks": "rewrite-stale-callout"})
}

#[tokio::test]
async fn a_client_without_elicitation_deletes_as_before() {
    let (vault, server) = server_with_vault().await;
    let session = RecordingSession::plain();
    let result = call_as(
        &session.connect(&server).await,
        "delete_note",
        delete_args("Notes.md"),
    )
    .await
    .unwrap();
    assert!(
        !result.is_error,
        "{}",
        result.text_content().unwrap_or_default()
    );
    assert!(!vault.path().join("Notes.md").exists());
    assert!(
        session.requests.lock().unwrap().is_empty(),
        "nobody is asked"
    );
}

#[tokio::test]
async fn the_user_confirms_a_delete_through_the_client() {
    let (vault, server) = server_with_vault().await;
    let session =
        RecordingSession::eliciting(json!({"action": "accept", "content": {"confirm": true}}));
    let result = call_as(
        &session.connect(&server).await,
        "delete_note",
        delete_args("Notes.md"),
    )
    .await
    .unwrap();
    assert!(
        !result.is_error,
        "{}",
        result.text_content().unwrap_or_default()
    );
    assert!(!vault.path().join("Notes.md").exists());
    let requests = session.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0, "elicitation/create");
    let question = requests[0].1["message"].as_str().unwrap();
    assert!(question.contains("Notes.md"), "{question}");
    assert!(
        question.contains("1 note links to it, and the links in notes will be struck through"),
        "{question}"
    );
}

#[tokio::test]
async fn a_declined_or_unconfirmed_delete_changes_nothing() {
    for reply in [
        json!({"action": "decline"}),
        json!({"action": "cancel"}),
        json!({"action": "accept", "content": {"confirm": false}}),
    ] {
        let (vault, server) = server_with_vault().await;
        let session = RecordingSession::eliciting(reply.clone());
        let result = call_as(
            &session.connect(&server).await,
            "delete_note",
            delete_args("Notes.md"),
        )
        .await;
        let was_refused = refused(&result);
        assert!(was_refused, "{reply}");
        assert!(vault.path().join("Notes.md").exists(), "{reply}");
    }
}

#[tokio::test]
async fn read_only_tools_never_ask() {
    let (_vault, server) = server_with_vault().await;
    let session =
        RecordingSession::eliciting(json!({"action": "accept", "content": {"confirm": true}}));
    let client = session.connect(&server).await;
    for (tool, arguments) in [
        ("read_note", json!({"path": "Notes.md"})),
        ("search", json!({"query": "plan"})),
        ("explain_vault", json!({})),
    ] {
        let result = call_as(&client, tool, arguments).await.unwrap();
        assert!(!result.is_error, "{tool}");
    }
    assert!(session.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_replacing_move_asks_and_a_plain_one_does_not() {
    let (vault, server) = server_with_vault().await;
    let session =
        RecordingSession::eliciting(json!({"action": "accept", "content": {"confirm": true}}));
    let client = session.connect(&server).await;

    let result = call_as(
        &client,
        "move_note",
        json!({"from": "projects/Plan.md", "to": "projects/Moved.md"}),
    )
    .await
    .unwrap();
    assert!(
        !result.is_error,
        "{}",
        result.text_content().unwrap_or_default()
    );
    assert!(
        session.requests.lock().unwrap().is_empty(),
        "nothing replaced"
    );

    let result = call_as(
        &client,
        "move_note",
        json!({"from": "projects/Moved.md", "to": "Notes.md", "dest_expected_hash": "blind"}),
    )
    .await
    .unwrap();
    assert!(
        !result.is_error,
        "{}",
        result.text_content().unwrap_or_default()
    );
    assert_eq!(session.requests.lock().unwrap().len(), 1, "replacing asks");
    assert!(
        std::fs::read_to_string(vault.path().join("Notes.md"))
            .unwrap()
            .starts_with("# Plan")
    );
}

fn move_file_args(from: &str, to: &str) -> Value {
    json!({"from": from, "to": to, "confirm_from": from, "confirm_to": to})
}

/// move_file used to replace whatever was at the destination without a word.
/// It keeps move_note's guard: a taken destination is refused unless
/// dest_expected_hash allows it, and then the user is asked.
#[tokio::test]
async fn move_file_never_replaces_a_file_unless_asked_to_and_confirmed() {
    let (vault, server) = server_with_vault().await;
    std::fs::write(vault.path().join("other.png"), b"other").unwrap();
    let session = RecordingSession::eliciting(json!({"action": "decline"}));
    let client = session.connect(&server).await;

    let taken = call_as(
        &client,
        "move_file",
        move_file_args("picture.png", "other.png"),
    )
    .await;
    let was_refused = refused(&taken);
    assert!(was_refused, "a taken destination is refused by default");
    assert!(session.requests.lock().unwrap().is_empty(), "nobody asked");
    assert_eq!(
        std::fs::read(vault.path().join("other.png")).unwrap(),
        b"other"
    );

    let mut replacing = move_file_args("picture.png", "other.png");
    replacing["dest_expected_hash"] = json!("blind");
    let declined = call_as(&client, "move_file", replacing.clone()).await;
    let declined = refused(&declined);
    assert!(declined);
    {
        let requests = session.requests.lock().unwrap();
        assert_eq!(requests.len(), 1, "replacing asks");
        assert!(
            requests[0].1["message"]
                .as_str()
                .unwrap()
                .contains("replacing the file already at `other.png`")
        );
    }
    assert!(vault.path().join("picture.png").exists(), "nothing changed");
    assert_eq!(
        std::fs::read(vault.path().join("other.png")).unwrap(),
        b"other"
    );

    let accepted =
        RecordingSession::eliciting(json!({"action": "accept", "content": {"confirm": true}}));
    let result = call_as(&accepted.connect(&server).await, "move_file", replacing)
        .await
        .unwrap();
    assert!(
        !result.is_error,
        "{}",
        result.text_content().unwrap_or_default()
    );
    assert!(!vault.path().join("picture.png").exists());
    assert_eq!(
        std::fs::read(vault.path().join("other.png")).unwrap(),
        [0x89, b'P', b'N', b'G']
    );
}

/// move_note is for notes. On an image it used to try to read the file as
/// one; it now says which tool moves it.
#[tokio::test]
async fn move_note_points_a_file_that_is_not_a_note_at_move_file() {
    let (vault, server) = server_with_vault().await;
    let result = server
        .call(
            "move_note",
            json!({"from": "picture.png", "to": "img/picture.png"}),
        )
        .await;
    let message = match result {
        Ok(result) => {
            assert!(result.is_error);
            result.text_content().unwrap_or_default()
        }
        Err(error) => error.to_string(),
    };
    assert!(message.contains("move_file"), "{message}");
    assert!(vault.path().join("picture.png").exists());
    assert!(!vault.path().join("img/picture.png").exists());
}

#[tokio::test]
async fn a_batch_asks_before_it_deletes_and_a_declined_one_changes_nothing() {
    let (vault, server) = server_with_vault().await;
    let session = RecordingSession::eliciting(json!({"action": "decline"}));
    let client = session.connect(&server).await;
    let batch = json!({"operations": [
        {"type": "CreateNote", "path": "New.md", "content": "# New\n"},
        {"type": "DeleteNote", "path": "Notes.md", "on_backlinks": "force"},
    ]});
    let result = call_as(&client, "batch_execute", batch).await;
    let was_refused = refused(&result);
    assert!(was_refused);
    assert!(vault.path().join("Notes.md").exists());
    assert!(!vault.path().join("New.md").exists(), "nothing applied");
    let requests = session.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].1["message"]
            .as_str()
            .unwrap()
            .contains("`Notes.md`")
    );
}

#[tokio::test]
async fn a_batch_that_only_creates_does_not_ask() {
    let (vault, server) = server_with_vault().await;
    let session = RecordingSession::eliciting(json!({"action": "decline"}));
    let batch = json!({"operations": [
        {"type": "CreateNote", "path": "New.md", "content": "# New\n"},
    ]});
    let result = call_as(&session.connect(&server).await, "batch_execute", batch)
        .await
        .unwrap();
    assert!(
        !result.is_error,
        "{}",
        result.text_content().unwrap_or_default()
    );
    assert!(vault.path().join("New.md").exists());
    assert!(session.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn add_vault_asks_before_it_gives_access_to_a_folder() {
    let (_vault, server) = server_with_vault().await;
    let other = TempDir::new().unwrap();
    let arguments = json!({"name": "other", "path": other.path().to_string_lossy()});

    let declined = RecordingSession::eliciting(json!({"action": "decline"}));
    let result = call_as(
        &declined.connect(&server).await,
        "add_vault",
        arguments.clone(),
    )
    .await;
    let was_refused = refused(&result);
    assert!(was_refused);
    let listed = call(&server, "list_vaults", json!({})).await;
    assert!(
        !listed.to_string().contains("\"other\""),
        "a declined vault isn't registered: {listed}"
    );

    let accepted =
        RecordingSession::eliciting(json!({"action": "accept", "content": {"confirm": true}}));
    let result = call_as(&accepted.connect(&server).await, "add_vault", arguments)
        .await
        .unwrap();
    assert!(
        !result.is_error,
        "{}",
        result.text_content().unwrap_or_default()
    );
    let requests = accepted.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].1["message"]
            .as_str()
            .unwrap()
            .contains(&*dunce::canonicalize(other.path()).unwrap().to_string_lossy())
    );
}

#[tokio::test]
async fn confirmation_can_be_turned_off() {
    let (vault, server) = server_with_vault().await;
    server.set_confirm_destructive(false);
    let session = RecordingSession::eliciting(json!({"action": "decline"}));
    let result = call_as(
        &session.connect(&server).await,
        "delete_note",
        delete_args("Notes.md"),
    )
    .await
    .unwrap();
    assert!(!result.is_error);
    assert!(!vault.path().join("Notes.md").exists());
    assert!(session.requests.lock().unwrap().is_empty());
}
