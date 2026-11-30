//! What `search` finds, in what order, and what it says about each hit.
//!
//! Each test here pins down one way search used to go wrong: ranking that
//! was a constant score, filters that ran after the hit list was cut, tags
//! and paths that matched something other than what they said, text the
//! index never held, snippets that fell back to the title, and pages that
//! moved when a note was re-indexed.

use std::sync::Arc;
use tempfile::TempDir;
use turbovault_core::{ConfigProfile, Error, VaultConfig};
use turbovault_tools::{SearchEngine, SearchMatch, SearchPage, SearchQuery, SearchResultInfo};
use turbovault_vault::VaultManager;

async fn vault(notes: &[(String, String)]) -> (TempDir, Arc<VaultManager>) {
    let temp = TempDir::new().unwrap();
    for (path, content) in notes {
        let full = temp.path().join(path);
        tokio::fs::create_dir_all(full.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(full, content).await.unwrap();
    }
    let mut config = ConfigProfile::Development.create_config();
    config
        .vaults
        .push(VaultConfig::builder("search", temp.path()).build().unwrap());
    let manager = VaultManager::new(config).unwrap();
    manager.initialize().await.unwrap();
    (temp, Arc::new(manager))
}

async fn engine(notes: &[(String, String)]) -> (TempDir, SearchEngine) {
    let (temp, manager) = vault(notes).await;
    (temp, SearchEngine::new(manager).await.unwrap())
}

fn note(path: &str, content: &str) -> (String, String) {
    (path.to_string(), content.to_string())
}

fn paths(results: &[SearchResultInfo]) -> Vec<&str> {
    results.iter().map(|r| r.path.as_str()).collect()
}

fn sorted_paths(results: &[SearchResultInfo]) -> Vec<&str> {
    let mut paths = paths(results);
    paths.sort();
    paths
}

fn page_paths(page: &SearchPage) -> Vec<&str> {
    page.matches
        .iter()
        .map(|found| found.result.path.as_str())
        .collect()
}

async fn all(engine: &SearchEngine, query: SearchQuery) -> Vec<SearchResultInfo> {
    engine.advanced_search(query.limit(1000)).await.unwrap()
}

// ---------------------------------------------------------------------------
// Ranking. Every word used to be a fuzzy prefix query with one constant
// score, so "rust" matched "must", "customer" and "frustration" and tied
// with them.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_word_finds_the_notes_that_say_it_and_no_others() {
    let mut notes: Vec<(String, String)> = (0..30)
        .map(|i| {
            note(
                &format!("filler-{i:02}.md"),
                &format!("# Filler {i}\n\nYou must water the plants on day {i}.\n"),
            )
        })
        .collect();
    notes.push(note(
        "systems-language.md",
        "# Systems language\n\nRust is a systems language. Rust has ownership. I write Rust daily. \
         Rust Rust Rust Rust Rust Rust Rust.\n",
    ));
    notes.push(note(
        "support.md",
        "# Support\n\nA customer at the restaurant voiced frustration.\n",
    ));
    let (_temp, engine) = engine(&notes).await;

    let results = all(&engine, SearchQuery::new("rust")).await;
    assert_eq!(paths(&results), ["systems-language.md"]);
}

#[tokio::test]
async fn a_note_that_says_a_word_more_ranks_higher() {
    let (_temp, engine) = engine(&[
        note(
            "once.md",
            "# Notes\n\nKiwi is a fruit. The rest of this note is about other things entirely.\n",
        ),
        note(
            "often.md",
            "# Notes\n\nKiwi, kiwi and more kiwi. The rest of this note is about one thing only.\n",
        ),
        note("never.md", "# Notes\n\nNothing about fruit here.\n"),
    ])
    .await;

    let results = all(&engine, SearchQuery::new("kiwi")).await;
    assert_eq!(paths(&results), ["often.md", "once.md"]);
    assert!(results[0].score > results[1].score);
    assert!(results.iter().all(|r| r.score > 0.0 && r.score < 1.0));
}

#[tokio::test]
async fn a_short_word_matches_itself_and_nothing_near_it() {
    let (_temp, engine) = engine(&[
        note(
            "ai.md",
            "# Strategy\n\nAI will change every product. AI AI AI.\n",
        ),
        note(
            "apple.md",
            "# Fruit\n\nAn apple each day. Pick ripe pears in the air.\n",
        ),
        note(
            "garden.md",
            "# Garden\n\nTomatoes need sun and it rains often.\n",
        ),
        note("cpp.md", "# Languages\n\nWe use C++ for the engine.\n"),
        note("bread.md", "# Bread\n\nSourdough wants long proof.\n"),
    ])
    .await;

    assert_eq!(
        paths(&all(&engine, SearchQuery::new("AI")).await),
        ["ai.md"]
    );
    assert_eq!(
        paths(&all(&engine, SearchQuery::new("C++")).await),
        ["cpp.md"]
    );
}

/// The note named for the query comes before the notes that mention it,
/// however often they do, and so does one that has it as an alias.
#[tokio::test]
async fn a_note_named_for_the_query_comes_first() {
    let mut notes: Vec<(String, String)> = (0..60)
        .map(|i| {
            note(
                &format!("meetings/sync-{i:02}.md"),
                &format!(
                    "# Sync {i}\n\nAda opened. Ada presented item {i}. Ada asked for more time, and \
                     Ada will write it up. Next week Ada is out.\n"
                ),
            )
        })
        .collect();
    notes.push(note(
        "people/Ada Okoye.md",
        "---\nrole: Grid engineer\n---\nLeads the storage team.\n",
    ));
    notes.push(note(
        "people/Grace Hopper.md",
        "---\naliases: [Amazing Grace, The Admiral]\n---\nWrote the first compiler.\n",
    ));
    notes.push(note(
        "history.md",
        "# History\n\nThe admiral spoke. The admiral left. Everyone remembered the admiral.\n",
    ));
    let (_temp, engine) = engine(&notes).await;

    let results = all(&engine, SearchQuery::new("Ada")).await;
    assert_eq!(results.len(), 61);
    assert_eq!(results[0].path, "people/Ada Okoye.md");
    assert!(results[0].score > results[1].score);

    let results = all(&engine, SearchQuery::new("admiral")).await;
    assert_eq!(paths(&results), ["people/Grace Hopper.md", "history.md"]);
}

/// Several words ask for any of them, but the note that has them all, and
/// has them in a row, is the one the query is quoting.
#[tokio::test]
async fn a_phrase_from_a_note_finds_that_note_first() {
    let (_temp, engine) = engine(&[
        note(
            "kitchen/Sourdough.md",
            "# Sourdough\n\nFeed it daily. The dough wants a long cold proof overnight.\n",
        ),
        note(
            "projects/Proof of concept.md",
            "# Proof of concept\n\nA small model, as proof the idea holds. It ran overnight.\n",
        ),
        note(
            "infra/Backups.md",
            "# Backups\n\nA restore is the only proof a backup works. Cold storage after ninety days.\n",
        ),
    ])
    .await;

    let results = all(&engine, SearchQuery::new("cold proof overnight")).await;
    assert_eq!(
        paths(&results),
        [
            "kitchen/Sourdough.md",
            "projects/Proof of concept.md",
            "infra/Backups.md"
        ]
    );
}

/// Another form of a word finds the note, below the notes that say the word
/// as the query wrote it.
#[tokio::test]
async fn another_form_of_a_word_is_found_below_the_word_itself() {
    let (_temp, engine) = engine(&[
        note(
            "singular.md",
            "# Dispatch\n\nEach block is one megawatt-hour, priced a day ahead.\n",
        ),
        note(
            "plural.md",
            "# Dispatch\n\nThe plant sold forty megawatt-hours, priced a day ahead.\n",
        ),
        note("other.md", "# Other\n\nNothing about power here.\n"),
    ])
    .await;

    let results = all(&engine, SearchQuery::new("megawatt-hours")).await;
    assert_eq!(paths(&results), ["plural.md", "singular.md"]);
    assert!(results[0].score > results[1].score);
    let results = all(&engine, SearchQuery::new("megawatt-hour")).await;
    assert_eq!(paths(&results), ["singular.md", "plural.md"]);

    // The stemmer is English. A word it has no rule for is found as written.
    let (_temp, engine) = self::engine(&[
        note(
            "de.md",
            "# Notiz\n\nDie Größe der Häuser ist erstaunlich.\n",
        ),
        note(
            "fr.md",
            "# Note\n\nLes élèves étudient à la bibliothèque.\n",
        ),
    ])
    .await;
    assert_eq!(
        paths(&all(&engine, SearchQuery::new("Häuser")).await),
        ["de.md"]
    );
    assert_eq!(
        paths(&all(&engine, SearchQuery::new("größe")).await),
        ["de.md"]
    );
    assert_eq!(
        paths(&all(&engine, SearchQuery::new("bibliothèque")).await),
        ["fr.md"]
    );
}

#[tokio::test]
async fn the_query_syntax_still_says_what_it_wants() {
    let (_temp, engine) = engine(&[
        note("plan.md", "# Plan\n\nThe borrow checker is strict.\n"),
        note(
            "Spell checker.md",
            "# Setup\n\nI had to borrow the spell checker config.\n",
        ),
        note("borrow.md", "# Borrow\n\nNothing else here.\n"),
    ])
    .await;

    let phrase = all(&engine, SearchQuery::new("\"borrow checker\"")).await;
    assert_eq!(paths(&phrase), ["plan.md"]);
    let required = all(&engine, SearchQuery::new("+borrow +checker")).await;
    assert_eq!(sorted_paths(&required), ["Spell checker.md", "plan.md"]);
    let excluded = all(&engine, SearchQuery::new("borrow -spell")).await;
    assert_eq!(sorted_paths(&excluded), ["borrow.md", "plan.md"]);
    let in_title = all(&engine, SearchQuery::new("title:checker")).await;
    assert_eq!(paths(&in_title), ["Spell checker.md"]);

    let error = engine
        .advanced_search(SearchQuery::new("\"unclosed"))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::ValidationError { .. }), "{error}");
}

/// Punctuation that is not query syntax is not an error, whatever the extra
/// clauses for several words make of it.
#[tokio::test]
async fn punctuation_in_plain_words_is_only_punctuation() {
    let (_temp, engine) = engine(&[
        note(
            "langs.md",
            "# Languages\n\nRust and Go, 100% sure. C++ for the engine.\n",
        ),
        note("other.md", "# Other\n\nNothing to do with programming.\n"),
    ])
    .await;

    for query in [
        "rust & go",
        "rust, go; zig.",
        "what is this?",
        "100% sure",
        "rust / go",
        "x = rust",
        "rust... go!",
        "& %",
        "!!!",
        "C++ go",
    ] {
        let results = engine
            .advanced_search(SearchQuery::new(query))
            .await
            .unwrap_or_else(|e| panic!("{query}: {e}"));
        if query.contains("rust") || query.contains("sure") || query.contains("go") {
            assert_eq!(results[0].path, "langs.md", "{query}");
        }
    }
    assert!(all(&engine, SearchQuery::new("!!!")).await.is_empty());
}

// ---------------------------------------------------------------------------
// A misspelled word. Typo tolerance is a fallback: only when no note has a
// word of the query, only for words long enough, and scored below the same
// match as written.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_misspelled_word_falls_back_to_the_words_one_edit_away() {
    let (_temp, engine) = engine(&[
        note(
            "infra/Kubernetes upgrade.md",
            "# Kubernetes upgrade\n\nUpgrade the control plane first. Kubernetes drops the old API.\n",
        ),
        note("garden.md", "# Garden\n\nWe must water the plants. Dust the shelves.\n"),
        note("tokyo.md", "# Tokyo\n\nA week in Tokyo in spring.\n"),
    ])
    .await;

    let exact = engine
        .search_page(SearchQuery::new("kubernetes"))
        .await
        .unwrap();
    assert!(exact.corrections.is_empty());

    // One letter dropped, and two swapped.
    for typo in ["kuberntes", "kubernetse"] {
        let page = engine.search_page(SearchQuery::new(typo)).await.unwrap();
        assert_eq!(page_paths(&page), ["infra/Kubernetes upgrade.md"], "{typo}");
        assert_eq!(page.total, 1);
        assert_eq!(page.corrections.len(), 1);
        assert_eq!(page.corrections[0].written, typo);
        assert_eq!(page.corrections[0].used, ["kubernetes"]);
        assert!(
            page.matches[0].result.score < exact.matches[0].result.score,
            "a respelled match scores below the same match as written"
        );
        assert!(page.matches[0].result.snippet.contains("Kubernetes"));
    }

    // Too short to respell: one edit from "rist" is "dust" and "must".
    let short = engine.search_page(SearchQuery::new("rist")).await.unwrap();
    assert_eq!((short.total, short.corrections.len()), (0, 0));

    // A word the vault has is never respelled, though "tokio" is one edit
    // from "tokyo": the query found something as written.
    let found = engine
        .search_page(SearchQuery::new("tokio kubernetes"))
        .await
        .unwrap();
    assert_eq!(page_paths(&found), ["infra/Kubernetes upgrade.md"]);
    assert!(found.corrections.is_empty());

    // Nor is a query that uses the query syntax, which says what it wants.
    for exacting in ["+kuberntes", "\"kuberntes\"", "title:kuberntes"] {
        let page = engine
            .search_page(SearchQuery::new(exacting))
            .await
            .unwrap();
        assert_eq!((page.total, page.corrections.len()), (0, 0), "{exacting}");
    }

    // And a word the vault has, that a filter hid, is not a typo.
    let hidden = engine
        .search_page(SearchQuery::new("kubernetes").exclude(vec!["infra".to_string()]))
        .await
        .unwrap();
    assert_eq!((hidden.total, hidden.corrections.len()), (0, 0));
}

// ---------------------------------------------------------------------------
// Filters. They used to run on the first 2 x limit hits, so a filtered
// search dropped matches and said nothing was cut.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_filter_sees_every_match_and_the_total_counts_them() {
    // 600 notes say "kiwi"; 12 of them (every 50th) are tagged `rare` and
    // have `status: draft`.
    let notes: Vec<(String, String)> = (0..600)
        .map(|i| {
            let (tag, status) = if i % 50 == 49 {
                ("rare", "draft")
            } else {
                ("common", "done")
            };
            note(
                &format!("n{i:04}.md"),
                &format!(
                    "---\ntags: [{tag}]\nstatus: {status}\n---\n# Note {i}\n\nkiwi fruit number {i}\n"
                ),
            )
        })
        .collect();
    let (_temp, engine) = engine(&notes).await;
    let rare: Vec<String> = (0..12).map(|i| format!("n{:04}.md", i * 50 + 49)).collect();

    // A page of ten of the twelve, and the count of all twelve.
    let tagged = engine
        .search_page(
            SearchQuery::new("kiwi")
                .with_tags(vec!["rare".to_string()])
                .limit(10),
        )
        .await
        .unwrap();
    assert_eq!(tagged.matches.len(), 10);
    assert_eq!(tagged.total, 12);
    assert!(tagged.ranked);
    assert!(
        page_paths(&tagged)
            .iter()
            .all(|p| rare.iter().any(|r| r == p))
    );

    // "Give only filters to list every note that matches them": all twelve,
    // in path order, with no score to pretend they are ranked.
    let listed = engine
        .search_page(
            SearchQuery::new("*")
                .with_frontmatter("status".to_string(), "draft".to_string())
                .limit(100),
        )
        .await
        .unwrap();
    assert_eq!(page_paths(&listed), rare);
    assert_eq!(listed.total, 12);
    assert!(!listed.ranked);
    assert!(listed.matches.iter().all(|found| found.result.score == 0.0));

    // No query and no filter lists the vault.
    let everything = engine
        .search_page(SearchQuery::new("").limit(5))
        .await
        .unwrap();
    assert_eq!(everything.total, 600);
    assert_eq!(
        page_paths(&everything),
        ["n0000.md", "n0001.md", "n0002.md", "n0003.md", "n0004.md"]
    );
}

/// `tags` is every one of the tags, as the tool says, and a tag matches the
/// way Obsidian's does: in any letter case, with the tags nested under it,
/// in the properties or the text.
#[tokio::test]
async fn tags_are_all_of_and_match_as_obsidian_matches_them() {
    let (_temp, engine) = engine(&[
        note("alpha.md", "---\ntags: [project]\n---\n# Alpha\n\nkiwi\n"),
        note("beta.md", "---\ntags: [active]\n---\n# Beta\n\nkiwi\n"),
        note(
            "gamma.md",
            "---\ntags: [project, active]\n---\n# Gamma\n\nkiwi\n",
        ),
        note(
            "delta.md",
            "---\ntags: [project/web]\n---\n# Delta\n\nkiwi\n",
        ),
        note(
            "epsilon.md",
            "---\ntags: [Project]\n---\n# Epsilon\n\nkiwi\n",
        ),
        note("zeta.md", "# Zeta\n\nkiwi with an inline #project tag\n"),
        note("eta.md", "---\ntags: [projector]\n---\n# Eta\n\nkiwi\n"),
    ])
    .await;
    let tagged = |tags: &[&str]| {
        SearchQuery::new("kiwi").with_tags(tags.iter().map(|tag| tag.to_string()).collect())
    };

    let both = all(&engine, tagged(&["project", "active"])).await;
    assert_eq!(sorted_paths(&both), ["gamma.md"]);

    let none = all(&engine, tagged(&[])).await;
    assert_eq!(none.len(), 7, "an empty tag list filters nothing");

    for written in ["project", "#project", "Project", "project/"] {
        let project = all(&engine, tagged(&[written])).await;
        assert_eq!(
            sorted_paths(&project),
            ["alpha.md", "delta.md", "epsilon.md", "gamma.md", "zeta.md"],
            "{written}"
        );
    }
    // A nested tag is its own tag, and not its parent's other children.
    let web = all(&engine, tagged(&["project/web"])).await;
    assert_eq!(sorted_paths(&web), ["delta.md"]);

    // A result lists the note's tags wherever they were written.
    let zeta = all(&engine, tagged(&["project"]))
        .await
        .into_iter()
        .find(|r| r.path == "zeta.md")
        .unwrap();
    assert_eq!(zeta.tags, ["project"]);
}

/// A path filter is a folder, or one note's exact path. It used to be a test
/// of how the path's text ends, so a folder excluded nothing and `b.md`
/// took `tab.md` with it.
#[tokio::test]
async fn paths_are_folders_or_exact_notes() {
    let (_temp, engine) = engine(&[
        note("archive/old.md", "# Old\n\nkiwi\n"),
        note("archive/2023/older.md", "# Older\n\nkiwi\n"),
        note("projects/b.md", "# B\n\nkiwi\n"),
        note("projects/tab.md", "# Tab\n\nkiwi\n"),
        note("projects/live.md", "# Live\n\nkiwi\n"),
        note("b.md", "# Root B\n\nkiwi\n"),
    ])
    .await;
    let without = |paths: &[&str]| {
        SearchQuery::new("kiwi").exclude(paths.iter().map(|path| path.to_string()).collect())
    };
    let within = |paths: &[&str]| {
        SearchQuery::new("kiwi").in_paths(paths.iter().map(|path| path.to_string()).collect())
    };

    for folder in ["archive/", "archive", "./archive", "Archive"] {
        let results = all(&engine, without(&[folder])).await;
        assert_eq!(
            sorted_paths(&results),
            [
                "b.md",
                "projects/b.md",
                "projects/live.md",
                "projects/tab.md"
            ],
            "{folder}"
        );
    }
    // One note, by its whole path: not the notes whose paths end the same.
    let results = all(&engine, without(&["b.md"])).await;
    assert_eq!(results.len(), 5);
    assert!(!paths(&results).contains(&"b.md"));
    assert!(paths(&results).contains(&"projects/b.md"));
    assert!(paths(&results).contains(&"projects/tab.md"));
    // A folder's name is not a prefix of other names.
    let results = all(&engine, without(&["arch", "project"])).await;
    assert_eq!(results.len(), 6);

    for folder in ["projects", "projects/"] {
        let results = all(&engine, within(&[folder])).await;
        assert_eq!(
            sorted_paths(&results),
            ["projects/b.md", "projects/live.md", "projects/tab.md"],
            "{folder}"
        );
    }
    let results = all(&engine, within(&["archive/2023", "b.md"])).await;
    assert_eq!(sorted_paths(&results), ["archive/2023/older.md", "b.md"]);
    // No paths, or the vault root, filters nothing.
    assert_eq!(all(&engine, within(&[])).await.len(), 6);
    assert_eq!(all(&engine, within(&["/"])).await.len(), 6);

    // Both at once, and with no query: a folder's notes, less a subfolder.
    let listed = engine
        .search_page(
            SearchQuery::new("")
                .in_paths(vec!["archive".to_string()])
                .exclude(vec!["archive/2023".to_string()]),
        )
        .await
        .unwrap();
    assert_eq!(page_paths(&listed), ["archive/old.md"]);
    assert_eq!(listed.total, 1);
}

/// A frontmatter filter matches the words of a property's value.
#[tokio::test]
async fn a_frontmatter_filter_matches_the_words_of_a_value() {
    let (_temp, engine) = engine(&[
        note("a.md", "---\nstatus: Draft\npriority: 3\n---\nkiwi\n"),
        note("b.md", "---\nstatus: first draft, in review\n---\nkiwi\n"),
        note(
            "c.md",
            "---\nstatus: done\nreviewers: [Ada Okoye, Ben]\n---\nkiwi\n",
        ),
        note("d.md", "---\ntitle: draft\npublished: true\n---\nkiwi\n"),
        note("e.md", "status: draft is only text here\n\nkiwi\n"),
    ])
    .await;
    let with = |key: &str, value: &str| {
        SearchQuery::new("kiwi").with_frontmatter(key.to_string(), value.to_string())
    };

    // Whole words, in any letter case, anywhere in the value.
    assert_eq!(
        sorted_paths(&all(&engine, with("status", "draft")).await),
        ["a.md", "b.md"]
    );
    assert_eq!(
        sorted_paths(&all(&engine, with("status", "review draft")).await),
        ["b.md"]
    );
    assert!(all(&engine, with("status", "dra")).await.is_empty());
    // Lists, numbers and booleans.
    assert_eq!(
        sorted_paths(&all(&engine, with("reviewers", "ada")).await),
        ["c.md"]
    );
    assert_eq!(
        sorted_paths(&all(&engine, with("priority", "3")).await),
        ["a.md"]
    );
    assert_eq!(
        sorted_paths(&all(&engine, with("published", "true")).await),
        ["d.md"]
    );
    // An empty value asks only that the property is there.
    assert_eq!(
        sorted_paths(&all(&engine, with("status", "")).await),
        ["a.md", "b.md", "c.md"]
    );
    // Every filter has to match.
    let both = SearchQuery::new("kiwi")
        .with_frontmatter("status".to_string(), "draft".to_string())
        .with_frontmatter("priority".to_string(), "3".to_string());
    assert_eq!(sorted_paths(&all(&engine, both).await), ["a.md"]);
    assert_eq!(
        sorted_paths(
            &engine
                .search_by_frontmatter("status", "done")
                .await
                .unwrap()
        ),
        ["c.md"]
    );
}

#[tokio::test]
async fn backlinks_from_keeps_the_notes_a_note_links_to() {
    let (_temp, engine) = engine(&[
        note("hub.md", "# Hub\n\nkiwi [[one]] and [[sub/two]]\n"),
        note("one.md", "# One\n\nkiwi\n"),
        note("sub/two.md", "# Two\n\nkiwi\n"),
        note("three.md", "# Three\n\nkiwi\n"),
    ])
    .await;

    let linked = all(
        &engine,
        SearchQuery::new("kiwi").with_backlinks_from(vec!["hub.md".to_string()]),
    )
    .await;
    assert_eq!(sorted_paths(&linked), ["one.md", "sub/two.md"]);
    let nothing = all(
        &engine,
        SearchQuery::new("kiwi").with_backlinks_from(vec!["three.md".to_string()]),
    )
    .await;
    assert!(nothing.is_empty());
}

// ---------------------------------------------------------------------------
// Text the index never held: a word of 40 bytes or more, a word inside a
// Chinese or Japanese clause, and every property value but the title and
// the tags.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn long_words_unspaced_scripts_and_property_values_are_found() {
    let (_temp, engine) = engine(&[
        note(
            "deploy.md",
            "# Deploy log\n\nDeployed commit 3f786850e387550fdab836ed7e6dc881de23001b to prod.\n",
        ),
        note(
            "jp.md",
            "# 日記\n\n今日は東京都の図書館で日本語の本を読みました。\n",
        ),
        note(
            "zh.md",
            "# 笔记\n\n我今天在图书馆学习中文和数学，然后去公园。\n",
        ),
        note("ko.md", "# 일기\n\n오늘은 도서관에서 책을 읽었습니다.\n"),
        note(
            "people/alice.md",
            "---\ntype: person\nemail: alice@example.com\naliases: [Wonderland]\n---\n",
        ),
    ])
    .await;
    let found = |query: &'static str| {
        let engine = &engine;
        async move {
            let results = all(engine, SearchQuery::new(query)).await;
            results.into_iter().map(|r| r.path).collect::<Vec<_>>()
        }
    };

    // A full 40-character Git hash: tantivy's default tokenizer drops a
    // word that long.
    assert_eq!(
        found("3f786850e387550fdab836ed7e6dc881de23001b").await,
        ["deploy.md"]
    );

    // A word inside a clause, and the clause itself.
    for japanese in [
        "図書館",
        "日本語",
        "今日は東京都の図書館で日本語の本を読みました",
    ] {
        assert_eq!(found(japanese).await, ["jp.md"], "{japanese}");
    }
    for chinese in ["中文", "图书馆"] {
        assert_eq!(found(chinese).await, ["zh.md"], "{chinese}");
    }
    assert_eq!(found("도서관").await, ["ko.md"]);
    // The characters have to stand together, in order.
    assert!(found("館書図").await.is_empty());
    assert!(found("图馆").await.is_empty());

    // Property values and aliases.
    for property in ["example", "person", "Wonderland", "alice@example.com"] {
        assert_eq!(found(property).await, ["people/alice.md"], "{property}");
    }
}

// ---------------------------------------------------------------------------
// Snippets. The whole query was looked for verbatim, so any query of two
// words got the note's first line, and no hit said where in the note it was.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_hit_quotes_the_passage_that_matched_and_says_where_it_is() {
    let filler = "Nothing in this paragraph is worth finding, it only takes up room. ".repeat(6);
    let (_temp, engine) = engine(&[
        note(
            "log.md",
            &format!(
                "---\npublication: Northlight Research\ntags: [log]\n---\n# Deploy log\n\n{filler}\n\n\
                 ## March\n\n{filler}\n\n### Harbor\n\nThe billing service moved to the harbor \
                 cluster on Monday.\n\n## April\n\nNothing shipped.\n"
            ),
        ),
        note("people/Ada Okoye.md", "---\nrole: Engineer\n---\n\nLeads the storage team.\n"),
    ])
    .await;
    let first = |query: &'static str| {
        let engine = &engine;
        async move {
            let page = engine.search_page(SearchQuery::new(query)).await.unwrap();
            page.matches.into_iter().next().expect(query)
        }
    };

    // Two words, not adjacent in the note: the old code looked for the
    // query as one string and fell back to the note's first line.
    let SearchMatch {
        result,
        line,
        heading,
        ..
    } = first("billing cluster").await;
    assert_eq!(
        result.snippet,
        "The billing service moved to the harbor cluster on Monday."
    );
    assert_eq!(line, Some(15));
    assert_eq!(heading.as_deref(), Some("Harbor"));

    // A property value is quoted from the properties, on its own line.
    let property = first("Northlight").await;
    assert_eq!(property.result.snippet, "publication: Northlight Research");
    assert_eq!(property.line, Some(2));
    assert_eq!(property.heading, None);

    // A note found by its name has no such word in its text: its opening
    // line, past the properties.
    let named = first("Okoye").await;
    assert_eq!(named.result.path, "people/Ada Okoye.md");
    assert_eq!(named.result.snippet, "Leads the storage team.");
    assert_eq!(named.line, Some(5));
    assert_eq!(named.heading, None);

    // Listing by filter quotes each note's opening line too.
    let listed = engine
        .search_page(SearchQuery::new("").with_tags(vec!["log".to_string()]))
        .await
        .unwrap();
    assert_eq!(listed.matches[0].result.snippet, "# Deploy log");
    assert_eq!(listed.matches[0].line, Some(5));
    assert_eq!(listed.matches[0].heading.as_deref(), Some("Deploy log"));
}

// ---------------------------------------------------------------------------
// `related_to`. The note's first ten words were handed to the query parser
// as written, so ordinary punctuation in them failed the call, and the rest
// of the note played no part.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn related_notes_come_from_the_whole_note_whatever_it_opens_with() {
    let (temp, engine) = engine(&[
        note(
            "status.md",
            "Status: draft notes here.\n\nTomatoes need full sun and regular watering.\n",
        ),
        note(
            "apostrophe.md",
            "# Shopping\n\nDon't forget the milk and the tomatoes for dinner.\n",
        ),
        note(
            "meeting.md",
            "# Weekly sync\n\nStarts at 10:30 sharp every Monday morning.\n",
        ),
        note(
            "long.md",
            "# Quarterly planning review summary\n\nAttendees were present. Agenda covered several \
             items thoroughly. Everything after this opening is about sourdough starters, \
             hydration ratios, bulk fermentation and cold proofing overnight.\n",
        ),
        note(
            "sourdough.md",
            "# Baking\n\nSourdough starters, hydration ratios, bulk fermentation and cold proofing.\n",
        ),
        note("alone.md", "# Zebra\n\nQuagga okapi.\n"),
    ])
    .await;

    for path in ["status.md", "apostrophe.md", "meeting.md"] {
        engine
            .find_related(path, 6)
            .await
            .unwrap_or_else(|e| panic!("related_to {path}: {e}"));
    }
    let related = engine.find_related("status.md", 6).await.unwrap();
    assert_eq!(related[0].path, "apostrophe.md", "both are about tomatoes");
    assert!(!paths(&related).contains(&"status.md"));

    let related = engine.find_related("long.md", 6).await.unwrap();
    assert_eq!(related[0].path, "sourdough.md");
    assert!(related[0].snippet.contains("hydration ratios"));

    // A note that shares no word with another is like nothing.
    assert!(engine.find_related("alone.md", 6).await.unwrap().is_empty());

    // The path is resolved as reading the note resolves it.
    let dotted = engine.find_related("./long.md", 6).await.unwrap();
    assert_eq!(dotted[0].path, "sourdough.md");
    assert!(!paths(&dotted).contains(&"long.md"));
    if temp.path().join("LONG.md").exists() {
        let cased = engine.find_related("LONG.md", 6).await.unwrap();
        assert_eq!(cased[0].path, "sourdough.md");
    }
    let missing = engine.find_related("no-such-note.md", 6).await.unwrap_err();
    assert!(matches!(missing, Error::FileNotFound { .. }), "{missing}");
}

// ---------------------------------------------------------------------------
// Paging. Equal scores fell in the index's own order, which moves when a
// note is re-indexed, so paging through results while editing them showed
// some twice and missed others.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn equal_scores_are_in_path_order_whatever_is_reindexed() {
    let notes: Vec<(String, String)> = (0..12)
        .map(|i| {
            note(
                &format!("k{i:02}.md"),
                &format!("# K {i}\n\nkiwi fruit number {i}\n"),
            )
        })
        .collect();
    let (_temp, engine) = engine(&notes).await;
    let by_path: Vec<String> = (0..12).map(|i| format!("k{i:02}.md")).collect();
    let ranked = || async {
        all(&engine, SearchQuery::new("kiwi"))
            .await
            .into_iter()
            .map(|r| r.path)
            .collect::<Vec<_>>()
    };
    assert_eq!(ranked().await, by_path);

    // Re-index one hit after another with its content unchanged, as a write
    // to it would, paging through the list three at a time meanwhile.
    let mut seen = Vec::new();
    for offset in (0..12).step_by(3) {
        let page = engine
            .search_page(SearchQuery::new("kiwi").offset(offset).limit(3))
            .await
            .unwrap();
        assert_eq!(page.total, 12);
        for found in page.matches {
            engine
                .apply_changes(vec![(found.result.path.clone(), true)])
                .await
                .unwrap();
            seen.push(found.result.path);
        }
        assert_eq!(ranked().await, by_path, "after the page at {offset}");
    }
    assert_eq!(seen, by_path, "every note once, in order");

    // Past the end there is nothing, and the total still says how many.
    let beyond = engine
        .search_page(SearchQuery::new("kiwi").offset(12).limit(3))
        .await
        .unwrap();
    assert!(beyond.matches.is_empty());
    assert_eq!(beyond.total, 12);
    let none = engine
        .search_page(SearchQuery::new("kiwi").limit(0))
        .await
        .unwrap();
    assert!(none.matches.is_empty());
    assert_eq!(none.total, 12);
}

/// Matching a phrase reads word positions, so it reorders only the best
/// notes by their words (`PHRASE_RESCORE_WINDOW`), not every note that has
/// them. With far more matches than that, the note with the phrase still
/// comes first, the total is still every match, and the pages agree.
#[tokio::test]
async fn a_phrase_lifts_its_note_among_many_matches_and_pages_agree() {
    let mut notes: Vec<(String, String)> = (0..400)
        .map(|i| {
            note(
                &format!("log/n{i:03}.md"),
                &format!("# Entry {i}\n\nThe roadmap moved, and the decision about it waits.\n"),
            )
        })
        .collect();
    notes.push(note(
        "plans/Plan.md",
        "# Plan\n\nThe roadmap decision is made.\n",
    ));
    let (_temp, engine) = engine(&notes).await;

    let first = engine
        .search_page(SearchQuery::new("roadmap decision").limit(10))
        .await
        .unwrap();
    assert_eq!(first.total, 401);
    assert_eq!(first.matches[0].result.path, "plans/Plan.md");

    let mut seen = Vec::new();
    for offset in (0..401).step_by(25) {
        let page = engine
            .search_page(
                SearchQuery::new("roadmap decision")
                    .limit(25)
                    .offset(offset),
            )
            .await
            .unwrap();
        assert_eq!(page.total, 401);
        seen.extend(page.matches.into_iter().map(|m| m.result.path));
    }
    let mut unique = seen.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(seen.len(), 401, "every match once across the pages");
    assert_eq!(unique.len(), 401, "no match on two pages");
    assert_eq!(seen[0], "plans/Plan.md");
}
