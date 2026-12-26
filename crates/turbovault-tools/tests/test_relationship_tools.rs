//! Public contract tests for relationship scoring and graph recommendations.

use std::sync::Arc;

use tempfile::TempDir;
use turbovault_core::{ConfigProfile, VaultConfig};
use turbovault_tools::RelationshipTools;
use turbovault_vault::VaultManager;

async fn setup_vault(files: &[(&str, &str)]) -> (TempDir, Arc<VaultManager>) {
    let temp = TempDir::new().expect("temporary vault");
    for (path, content) in files {
        let full_path = temp.path().join(path);
        if let Some(parent) = full_path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .expect("create note parent");
        }
        tokio::fs::write(full_path, content)
            .await
            .expect("write note fixture");
    }

    let mut config = ConfigProfile::Development.create_config();
    config.vaults.push(
        VaultConfig::builder("relationships", temp.path())
            .build()
            .expect("vault config"),
    );
    let manager = Arc::new(VaultManager::new(config).expect("vault manager"));
    manager.initialize().await.expect("initialize vault");

    (temp, manager)
}

async fn relationship_fixture() -> (TempDir, Arc<VaultManager>) {
    setup_vault(&[
        ("source.md", "# Source\n\n[[target]]\n"),
        ("target.md", "# Target\n\n[[source]]\n"),
        ("candidate-high.md", "# High candidate\n"),
        ("candidate-low.md", "# Low candidate\n"),
        (
            "references/ref-a.md",
            "# Reference A\n\n[[source]] [[target]] [[candidate-high]] [[candidate-low]]\n",
        ),
        (
            "references/ref-b.md",
            "# Reference B\n\n[[source]] [[candidate-high]]\n",
        ),
        ("orphan.md", "# Orphan\n"),
    ])
    .await
}

#[tokio::test]
async fn link_strength_uses_resolved_graph_paths_and_reports_components() {
    let (_temp, manager) = relationship_fixture().await;
    let tools = RelationshipTools::new(manager);

    let strength = tools
        .get_link_strength("source.md", "target.md")
        .await
        .expect("link strength");
    assert_eq!(strength["source"], "source.md");
    assert_eq!(strength["target"], "target.md");
    assert_eq!(strength["strength"], 1.0);
    assert_eq!(strength["components"]["direct_links"], 1);
    assert_eq!(strength["components"]["backlinks"], 1);
    assert_eq!(strength["components"]["shared_references"], 1);
    assert!(
        strength["interpretation"]
            .as_str()
            .expect("strength interpretation")
            .starts_with("Very strong")
    );

    let none = tools
        .get_link_strength("source.md", "orphan.md")
        .await
        .expect("unconnected strength");
    assert_eq!(none["strength"], 0.0);
    assert_eq!(none["interpretation"], "No connection");

    assert!(
        tools
            .get_link_strength("../outside.md", "target.md")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn suggestions_are_ranked_limited_relative_and_exclude_existing_links() {
    let (temp, manager) = relationship_fixture().await;
    let tools = RelationshipTools::new(manager);

    let suggestions = tools
        .suggest_links("source.md", 10)
        .await
        .expect("link suggestions");
    assert_eq!(suggestions["file"], "source.md");
    let candidates = suggestions["suggestions"]
        .as_array()
        .expect("suggestion array");
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0]["target"], "candidate-high.md");
    assert_eq!(candidates[0]["strength"], 0.6);
    assert_eq!(
        candidates[0]["reasons"],
        serde_json::json!(["2 shared backlinks"])
    );
    assert_eq!(candidates[1]["target"], "candidate-low.md");
    assert_eq!(candidates[1]["strength"], 0.3);
    assert!(candidates.iter().all(|candidate| {
        let path = candidate["target"].as_str().expect("suggestion path");
        path != "source.md"
            && path != "target.md"
            && !path.starts_with(temp.path().to_str().expect("temporary vault path"))
    }));

    let limited = tools
        .suggest_links("source.md", 1)
        .await
        .expect("limited suggestions");
    assert_eq!(limited["suggestions"].as_array().unwrap().len(), 1);

    let empty = tools
        .suggest_links("source.md", 0)
        .await
        .expect("zero-limit suggestions");
    assert!(empty["suggestions"].as_array().unwrap().is_empty());

    assert!(tools.suggest_links("../outside.md", 5).await.is_err());
}

/// The value of `name` for `file` in a centrality ranking.
fn metric(ranking: &serde_json::Value, file: &str, name: &str) -> f64 {
    ranked(ranking, file)[name].as_f64().expect("a number")
}

fn ranked<'a>(ranking: &'a serde_json::Value, file: &str) -> &'a serde_json::Value {
    ranking["rankings"]
        .as_array()
        .expect("rankings")
        .iter()
        .find(|entry| entry["file"] == file)
        .unwrap_or_else(|| panic!("{file} is not ranked"))
}

/// Two groups of four notes, every note in a group linking the other three,
/// joined only through `bridge.md` (a1 - bridge - b1). `near.md` is linked
/// from the bridge and from a1, and `far.md` from a2.
fn two_groups_and_a_bridge() -> Vec<(String, String)> {
    let mut files: Vec<(String, String)> = Vec::new();
    for group in ["a", "b"] {
        for i in 1..=4 {
            let mut body: String = (1..=4)
                .filter(|&j| j != i)
                .map(|j| format!("[[{group}{j}]] "))
                .collect();
            if i == 1 {
                body.push_str("[[bridge]] ");
            }
            match (group, i) {
                ("a", 1) => body.push_str("[[near]]"),
                ("a", 2) => body.push_str("[[far]]"),
                _ => {}
            }
            files.push((format!("{group}{i}.md"), format!("{body}\n")));
        }
    }
    files.push(("bridge.md".into(), "[[a1]] [[b1]] [[near]]\n".into()));
    files.push(("near.md".into(), "# Near\n".into()));
    files.push(("far.md".into(), "# Far\n".into()));
    files
}

/// `a -> b -> c`. Betweenness is the share of shortest paths between other
/// notes that pass through a note: `b` is on the one such path, `a` and `c`
/// are on none. It is not a count of a note's links.
#[tokio::test]
async fn betweenness_is_zero_off_every_shortest_path() {
    let (_temp, manager) =
        setup_vault(&[("a.md", "[[b]]\n"), ("b.md", "[[c]]\n"), ("c.md", "end\n")]).await;
    let ranking = RelationshipTools::new(manager)
        .get_centrality_ranking()
        .await
        .expect("centrality ranking");

    assert_eq!(metric(&ranking, "b.md", "betweenness"), 1.0);
    assert_eq!(metric(&ranking, "a.md", "betweenness"), 0.0);
    assert_eq!(metric(&ranking, "c.md", "betweenness"), 0.0);
    // The middle is one link from both ends; an end is two from the other.
    assert_eq!(metric(&ranking, "b.md", "closeness"), 1.0);
    assert!((metric(&ranking, "a.md", "closeness") - 2.0 / 3.0).abs() < 1e-9);
    assert_eq!(ranked(&ranking, "b.md")["rank"], 1);
    assert!(
        ranking.get("sampled_notes").is_none(),
        "a small vault is exact"
    );
}

/// Every path from one group to the other crosses the bridge, and a note
/// inside a group is on no shortest path between two others, however many
/// links it has.
#[tokio::test]
async fn a_bridge_between_two_groups_outranks_their_members() {
    let files = two_groups_and_a_bridge();
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, content)| (path.as_str(), content.as_str()))
        .collect();
    let (temp, manager) = setup_vault(&files).await;
    let ranking = RelationshipTools::new(manager)
        .get_centrality_ranking()
        .await
        .expect("centrality ranking");

    assert_eq!(ranking["total_files"], 11);
    let rankings = ranking["rankings"].as_array().expect("rankings");
    assert!(rankings.iter().enumerate().all(|(index, entry)| {
        entry["rank"] == index + 1
            && ["score", "betweenness", "closeness", "eigenvector"]
                .iter()
                .all(|measure| {
                    entry[measure]
                        .as_f64()
                        .is_some_and(|value| (0.0..=1.0).contains(&value))
                })
            && !entry["file"]
                .as_str()
                .expect("ranked path")
                .starts_with(temp.path().to_str().expect("temporary vault path"))
    }));

    // A group member is between no two other notes, and neither is a note
    // at the edge. The bridge and the note that leads to it are between the
    // most; a2 is the only way to `far.md`.
    let between = |file: &str| metric(&ranking, file, "betweenness");
    assert_eq!(between("a3.md"), 0.0);
    assert_eq!(between("b2.md"), 0.0);
    assert_eq!(between("near.md"), 0.0);
    assert!(between("bridge.md") >= between("a1.md"));
    assert!(between("a1.md") > between("b1.md"));
    assert!(between("b1.md") > between("a2.md"));
    assert!(between("a2.md") > 0.0);
    // No note is fewer links from everything than the bridge.
    assert!(rankings.iter().all(|entry| {
        entry["closeness"].as_f64().unwrap() <= metric(&ranking, "bridge.md", "closeness")
    }));
    // The note joining its group to the bridge is linked with the best
    // linked notes; the bridge itself has only three links.
    assert_eq!(metric(&ranking, "a1.md", "eigenvector"), 1.0);
    assert!(
        metric(&ranking, "bridge.md", "eigenvector") < metric(&ranking, "a3.md", "eigenvector")
    );

    // Each note is read by the first measure it stands out on.
    let interpretation = |file: &str| ranked(&ranking, file)["interpretation"].clone();
    assert_eq!(interpretation("bridge.md"), "Central hub");
    assert_eq!(interpretation("a1.md"), "Central hub");
    assert_eq!(interpretation("a3.md"), "Authority file");
    assert_eq!(interpretation("near.md"), "Highly connected");
    assert_eq!(interpretation("far.md"), "Peripheral");
}

/// The direction of a link doesn't change how central its notes are: a note
/// everything links to and a note that links to everything are placed alike.
#[tokio::test]
async fn centrality_reads_links_in_both_directions_and_handles_an_empty_vault() {
    let (_temp, manager) = setup_vault(&[
        (
            "connector.md",
            "# Connector\n\n[[authority]] [[leaf-1]] [[leaf-2]] [[leaf-3]]\n",
        ),
        ("authority.md", "# Authority\n"),
        ("leaf-1.md", "# Leaf 1\n\n[[authority]]\n"),
        ("leaf-2.md", "# Leaf 2\n\n[[authority]]\n"),
        ("leaf-3.md", "# Leaf 3\n\n[[authority]]\n"),
    ])
    .await;
    let ranking = RelationshipTools::new(manager)
        .get_centrality_ranking()
        .await
        .expect("centrality ranking");
    for measure in ["score", "betweenness", "closeness", "eigenvector"] {
        let connector = metric(&ranking, "connector.md", measure);
        let authority = metric(&ranking, "authority.md", measure);
        assert!(
            (connector - authority).abs() < 1e-12,
            "{measure}: connector={connector}, authority={authority}"
        );
        assert!(
            connector > metric(&ranking, "leaf-1.md", measure),
            "{measure}"
        );
    }
    assert_eq!(metric(&ranking, "authority.md", "closeness"), 1.0);

    let (_empty, manager) = setup_vault(&[]).await;
    let empty = RelationshipTools::new(manager)
        .get_centrality_ranking()
        .await
        .expect("empty centrality ranking");
    assert_eq!(empty["total_files"], 0);
    assert!(empty["rankings"].as_array().unwrap().is_empty());

    // Notes with no links between them: nothing is central.
    let (_unlinked, manager) = setup_vault(&[("one.md", "# One\n"), ("two.md", "# Two\n")]).await;
    let unlinked = RelationshipTools::new(manager)
        .get_centrality_ranking()
        .await
        .expect("unlinked centrality ranking");
    for entry in unlinked["rankings"].as_array().unwrap() {
        assert_eq!(entry["score"], 0.0);
        assert_eq!(entry["interpretation"], "Peripheral");
    }
}

/// Above `EXACT_CENTRALITY_LIMIT` notes, betweenness and closeness are
/// estimated from a sample, the result says how large, and it is the same
/// on every call.
#[tokio::test]
async fn a_large_vault_gets_estimates_and_says_so() {
    let count = turbovault_graph::EXACT_CENTRALITY_LIMIT + 1;
    let temp = TempDir::new().expect("temporary vault");
    for i in 0..count {
        // A ring, with every note also linking a hub.
        let content = format!("[[n{}]] [[n0]]\n", (i + 1) % count);
        std::fs::write(temp.path().join(format!("n{i}.md")), content).expect("write note");
    }
    let mut config = ConfigProfile::Development.create_config();
    config.vaults.push(
        VaultConfig::builder("large", temp.path())
            .build()
            .expect("vault config"),
    );
    let manager = Arc::new(VaultManager::new(config).expect("vault manager"));
    manager.initialize().await.expect("initialize vault");
    let tools = RelationshipTools::new(manager);

    let ranking = tools.get_centrality_ranking().await.expect("ranking");
    let sampled = ranking["sampled_notes"].as_u64().expect("sampled_notes");
    assert!(sampled > 0 && (sampled as usize) < count);
    assert_eq!(ranked(&ranking, "n0.md")["rank"], 1);
    assert_eq!(ranked(&ranking, "n0.md")["interpretation"], "Central hub");

    let again = tools.get_centrality_ranking().await.expect("ranking");
    assert_eq!(ranking, again);
}
