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

fn paths(response: &Value) -> Vec<&str> {
    response["data"]
        .as_array()
        .expect("a list of results")
        .iter()
        .map(|hit| hit["path"].as_str().expect("a path"))
        .collect()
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

#[tokio::test]
async fn a_result_says_where_the_match_is_and_the_page_counts_every_match() {
    let (_temp, server) = vault(&work_vault()).await;

    let found = call(&server, "search", json!({"query": "tenant billing"})).await;
    assert_eq!(
        paths(&found),
        ["projects/Harbor migration.md", "archive/Old cluster.md"]
    );
    let hit = &found["data"][0];
    assert_eq!(
        hit["snippet"],
        "Move the billing service to the new cluster, one tenant at a time."
    );
    assert_eq!(hit["line"], 10);
    assert_eq!(hit["heading"], "Plan");
    assert_eq!(hit["title"], "Harbor migration");
    assert_eq!(hit["tags"], json!(["project/infra"]));
    let score = hit["score"].as_f64().expect("a score");
    assert!(score > found["data"][1]["score"].as_f64().unwrap());
    assert!(score > 0.0 && score < 1.0);

    let page = &found["meta"]["pagination"];
    assert_eq!(page["total"], 2);
    assert_eq!(page["returned"], 2);
    assert_eq!(page["truncated"], false);
    assert!(page.get("next_offset").is_none());

    // A page that is cut says how many there are and where the rest start.
    let first = call(
        &server,
        "search",
        json!({"query": "tenant billing", "limit": 1}),
    )
    .await;
    let page = &first["meta"]["pagination"];
    assert_eq!(
        (&page["total"], &page["returned"], &page["truncated"]),
        (&json!(2), &json!(1), &json!(true))
    );
    assert_eq!(page["next_offset"], 1);
    let second = call(
        &server,
        "search",
        json!({"query": "tenant billing", "limit": 1, "offset": 1}),
    )
    .await;
    assert_eq!(paths(&second), ["archive/Old cluster.md"]);
    assert_eq!(second["meta"]["pagination"]["truncated"], false);

    // Concise keeps the place and drops the detail.
    let concise = call(
        &server,
        "search",
        json!({"query": "tenant billing", "response_format": "concise"}),
    )
    .await;
    let hit = &concise["data"][0];
    assert_eq!(
        (&hit["line"], &hit["heading"]),
        (&json!(10), &json!("Plan"))
    );
    assert!(hit.get("preview").is_none() && hit.get("word_count").is_none());
}

/// An alias outranks two mentions in another note's text.
#[tokio::test]
async fn a_note_named_for_the_query_is_first() {
    let (_temp, server) = vault(&work_vault()).await;
    let found = call(&server, "search", json!({"query": "lighthouse"})).await;
    assert_eq!(
        paths(&found),
        ["projects/Harbor migration.md", "travel/Cornwall.md"]
    );
    assert_eq!(found["data"][0]["snippet"], "aliases: [Project Lighthouse]");
    assert_eq!(found["data"][0]["line"], 2);
    assert!(found["data"][0].get("heading").is_none());
}

#[tokio::test]
async fn filters_narrow_the_search_and_alone_list_what_they_match() {
    let (_temp, server) = vault(&work_vault()).await;

    // A tag matches the tags nested under it, and every tag has to match.
    let tagged = call(
        &server,
        "search",
        json!({"query": "cluster", "tags": ["#Project"]}),
    )
    .await;
    assert_eq!(tagged["meta"]["pagination"]["total"], 2);
    let both = call(
        &server,
        "search",
        json!({"query": "cluster", "tags": ["project", "archived"]}),
    )
    .await;
    assert_eq!(paths(&both), ["archive/Old cluster.md"]);

    // A folder is left out, or is all that is looked in.
    let live = call(
        &server,
        "search",
        json!({"query": "cluster", "exclude_paths": ["archive/"]}),
    )
    .await;
    assert_eq!(paths(&live), ["projects/Harbor migration.md"]);
    let inside = call(
        &server,
        "search",
        json!({"query": "cluster", "paths": ["archive"]}),
    )
    .await;
    assert_eq!(paths(&inside), ["archive/Old cluster.md"]);

    // Filters alone list their matches in path order, with no score: there
    // was nothing to rank by.
    let listed = call(&server, "search", json!({"paths": ["projects/"]})).await;
    assert_eq!(
        paths(&listed),
        [
            "projects/Harbor migration.md",
            "projects/Website relaunch.md"
        ]
    );
    assert_eq!(listed["meta"]["pagination"]["total"], 2);
    for hit in listed["data"].as_array().unwrap() {
        assert_eq!(hit["score"], 0.0, "listed in path order, not ranked: {hit}");
    }
    assert_eq!(listed["data"][0]["snippet"], "# Harbor migration");

    let planned = call(
        &server,
        "search",
        json!({"frontmatter_filters": [{"key": "status", "value": "Planned"}]}),
    )
    .await;
    assert_eq!(paths(&planned), ["projects/Website relaunch.md"]);
    let inline = call(&server, "search", json!({"tags": ["travel"]})).await;
    assert_eq!(paths(&inline), ["travel/Cornwall.md"]);
    assert_eq!(inline["data"][0]["tags"], json!(["travel"]));
}

#[tokio::test]
async fn a_misspelled_query_says_what_it_searched_for_instead() {
    let (_temp, server) = vault(&work_vault()).await;

    let found = call(&server, "search", json!({"query": "lighthuose"})).await;
    assert_eq!(found["data"][0]["path"], "projects/Harbor migration.md");
    let warnings = found["warnings"].as_array().expect("a warning");
    assert_eq!(
        warnings[0],
        "No note has \"lighthuose\". Searched for \"lighthouse\" instead"
    );

    // As written, no warning.
    let exact = call(&server, "search", json!({"query": "lighthouse"})).await;
    assert!(exact.get("warnings").is_none(), "{exact}");
    assert!(
        exact["data"][0]["score"].as_f64().unwrap() > found["data"][0]["score"].as_f64().unwrap()
    );

    // Nothing near it either: an empty result, and nothing to warn about.
    let nothing = call(&server, "search", json!({"query": "zzyzxqq"})).await;
    assert_eq!(nothing["count"], 0);
    assert_eq!(nothing["meta"]["pagination"]["total"], 0);
    assert!(nothing.get("warnings").is_none(), "{nothing}");
}

#[tokio::test]
async fn related_to_takes_a_note_and_nothing_else() {
    let (_temp, server) = vault(&work_vault()).await;

    let related = call(
        &server,
        "search",
        json!({"related_to": "./projects/Harbor migration.md"}),
    )
    .await;
    assert_eq!(related["data"][0]["path"], "archive/Old cluster.md");
    assert!(
        !paths(&related).contains(&"projects/Harbor migration.md"),
        "a note is not related to itself"
    );
    assert!(related["data"][0]["score"].as_f64().unwrap() > 0.0);

    let (kind, text) = failure(
        &server,
        "search",
        json!({"related_to": "projects/Harbor migration.md", "paths": ["projects"]}),
    )
    .await;
    assert_eq!(kind, "invalid_params");
    assert!(text.contains("takes no query or filters"), "{text}");

    let (kind, _) = failure(&server, "search", json!({"related_to": "no-such-note.md"})).await;
    assert_eq!(kind, "resource_not_found");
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
        ("search", json!({"related_to": note})),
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

/// A list longer than can be paged stops offering a next page, and says the
/// list is cut and why.
#[tokio::test]
async fn a_list_longer_than_can_be_paged_says_it_is_cut() {
    let notes: Vec<(String, String)> = (0..1105)
        .map(|i| {
            note(
                &format!("n{i:04}.md"),
                &format!("# Note {i}\n\nkiwi fruit number {i}\n"),
            )
        })
        .collect();
    let (_temp, server) = vault(&notes).await;

    // Pages follow one another up to the edge, each note once. A caller
    // that follows next_offset stops at the edge and is never refused.
    let mut seen = Vec::new();
    let mut offset = 0;
    let last = loop {
        let page = call(
            &server,
            "search",
            json!({"query": "kiwi", "limit": 100, "offset": offset, "response_format": "concise"}),
        )
        .await;
        seen.extend(paths(&page).into_iter().map(str::to_string));
        assert_eq!(page["meta"]["pagination"]["total"], 1105);
        match page["meta"]["pagination"]["next_offset"].as_u64() {
            Some(next) => offset = next,
            None => break page,
        }
    };
    let expected: Vec<String> = (0..1100).map(|i| format!("n{i:04}.md")).collect();
    assert_eq!(seen, expected);

    let page = &last["meta"]["pagination"];
    assert_eq!(page["offset"], 1000);
    assert_eq!(page["returned"], 100);
    assert_eq!(page["truncated"], true, "five notes were not reached");
    let warning = last["warnings"][0].as_str().expect("a warning");
    assert!(
        warning.contains("Showing 100 of 1105") && warning.contains("can't be paged past"),
        "{warning}"
    );

    // A page that would start past the edge is not offered either.
    let near = call(
        &server,
        "search",
        json!({"query": "kiwi", "limit": 100, "offset": 950, "response_format": "concise"}),
    )
    .await;
    assert_eq!(near["meta"]["pagination"]["truncated"], true);
    assert!(near["meta"]["pagination"].get("next_offset").is_none());
}

const RUST: &str = "# Rust ownership\n\nOwnership and borrowing rules keep memory safe without a \
                    garbage collector. The borrow checker enforces them at compile time.\n";

fn similarity_vault() -> Vec<(String, String)> {
    let mut notes = vec![
        note("rust.md", RUST),
        note("copies/rust-copy.md", RUST),
        note(
            "garden.md",
            "# Garden\n\nTomatoes need full sun, regular watering and a stake.\n",
        ),
        note(
            "ai.md",
            "# AI strategy\n\nAI will change every product. Our AI roadmap covers ML and UX.\n",
        ),
    ];
    for i in 0..6 {
        notes.push(note(
            &format!("people/person-{i}.md"),
            &format!("---\ntype: person\nname: Person {i}\n---\n"),
        ));
    }
    notes
}

#[tokio::test]
async fn find_similar_resolves_its_path_and_says_when_there_is_no_note() {
    let (_temp, server) = vault(&similarity_vault()).await;

    for path in ["rust.md", "./rust.md", "copies/../rust.md"] {
        let similar = call(&server, "find_similar", json!({"path": path})).await;
        assert_eq!(paths(&similar), ["copies/rust-copy.md"], "{path}");
        assert_eq!(similar["data"][0]["score"], 1.0);
    }
    let short = call(&server, "find_similar", json!({"query": "AI"})).await;
    assert_eq!(paths(&short), ["ai.md"]);

    let (kind, text) = failure(&server, "find_similar", json!({"path": "no-such-note.md"})).await;
    assert_eq!(kind, "resource_not_found", "{text}");
    assert!(text.contains("no-such-note.md"), "{text}");
}

#[tokio::test]
async fn find_duplicates_lists_the_copies_and_not_the_notes_without_text() {
    let (_temp, server) = vault(&similarity_vault()).await;

    let duplicates = call(&server, "find_duplicates", json!({})).await;
    assert_eq!(duplicates["count"], 1, "{duplicates}");
    let pair = &duplicates["data"][0];
    assert_eq!(pair["similarity"], 1.0);
    assert_eq!(pair["notes"][0]["path"], "copies/rust-copy.md");
    assert_eq!(pair["notes"][1]["path"], "rust.md");
}

#[tokio::test]
async fn compare_notes_resolves_its_paths_and_says_when_a_note_is_missing() {
    let (_temp, server) = vault(&similarity_vault()).await;

    let same_text = call(
        &server,
        "compare_notes",
        json!({"left": "./rust.md", "right": "copies/../copies/rust-copy.md"}),
    )
    .await;
    assert_eq!(same_text["data"]["similarity_score"], 1.0);
    assert_eq!(same_text["data"]["left_path"], "rust.md");
    assert_eq!(same_text["data"]["right_path"], "copies/rust-copy.md");
    assert!(
        same_text["data"]["recommendation"]
            .as_str()
            .unwrap()
            .starts_with("Likely duplicate")
    );

    let unrelated = call(
        &server,
        "compare_notes",
        json!({"left": "rust.md", "right": "garden.md"}),
    )
    .await;
    assert_eq!(unrelated["data"]["similarity_score"], 0.0);

    let (kind, _) = failure(
        &server,
        "compare_notes",
        json!({"left": "rust.md", "right": "no-such-note.md"}),
    )
    .await;
    assert_eq!(kind, "resource_not_found");
}
