//! Retrieval quality: known-item queries over a small vault.
//!
//! Each query has one note a person would call the obvious answer. The test
//! reports how often search puts that note first (hit-at-1) and in the first
//! three (hit-at-3), and fails when any of them drops out of the first three,
//! so a change to ranking, tokenizing or filtering can't make search worse
//! without someone seeing it here.
//!
//! Run with `--nocapture` to see where each query's note ranked.

use std::sync::Arc;
use tempfile::TempDir;
use turbovault_core::{ConfigProfile, VaultConfig};
use turbovault_tools::{SearchEngine, SearchQuery};
use turbovault_vault::VaultManager;

/// A work vault: people, meetings, projects, reference notes and a few
/// personal ones, with the overlap real vaults have. Several notes mention
/// the same people and topics, so matching a word is not enough to rank.
const NOTES: &[(&str, &str)] = &[
    // People.
    (
        "people/Ada Okoye.md",
        "---\naliases: [A. Okoye]\nrole: Grid engineer\ncity: Lagos\ntags: [person]\n---\nLeads the storage team and signs off every forecast before it ships.\n",
    ),
    (
        "people/Ben Tanaka.md",
        "---\nrole: Analyst\ncity: Osaka\ntags: [person]\n---\nWorks with Ada on the forecasts. Ada reviews his pull requests, and Ada pairs with him on Fridays.\n",
    ),
    (
        "people/Chidi Mensah.md",
        "---\nrole: Product manager\ncity: Accra\ntags: [person]\n---\nOwns the roadmap. Meets Ada and Ben every Monday, and trusts Ada with the estimates.\n",
    ),
    // Meetings, which mention the same few people over and over.
    (
        "meetings/2024-03-04 Storage sync.md",
        "# Storage sync\n\nAda presented the forecast. Ada asked for two more weeks. Ada will send the numbers to Chidi. We must settle the budget first.\n",
    ),
    (
        "meetings/2024-03-11 Storage sync.md",
        "# Storage sync\n\nAda shared the revised forecast. Ben and Ada disagreed about the reserve margin. Ada to write it up. The battery vendor must reply by Friday.\n",
    ),
    (
        "meetings/2024-03-18 Storage sync.md",
        "# Storage sync\n\nShort one. Ada is out next week, so Ada handed the model review to Ben. Just one open question on the dispatch schedule.\n",
    ),
    (
        "meetings/2024-03-25 Planning.md",
        "# Planning\n\nChidi walked through the quarter. Ada joined late. Ada wants the battery work first, and the website relaunch after it.\n",
    ),
    (
        "meetings/2024-04-01 Retro.md",
        "# Retro\n\nWhat went well: the migration. What did not: Ada and Ben were both blocked on data access. Ada raised it twice. Trust between the teams must improve.\n",
    ),
    (
        "meetings/2024-04-08 Budget check.md",
        "---\ntags: [meeting]\n---\n# Budget check\n\nThe travel budget is spent. The tooling budget has room. Ada asked to move budget from travel to tooling.\n",
    ),
    (
        "meetings/2024-04-15 Vendor call.md",
        "# Vendor call\n\nThe vendor demoed an AI assistant for dispatch. An hour in, it was still slides. We said we would add it to the list and in the end did not.\n",
    ),
    // Projects.
    (
        "projects/Battery dispatch model.md",
        "---\ntags: [project/energy]\nstatus: active\n---\n# Battery dispatch model\n\nDecides when the battery charges and discharges. Each block is one megawatt-hour, priced a day ahead.\n",
    ),
    (
        "projects/Harbor migration.md",
        "---\naliases: [Project Lighthouse]\ntags: [project/infra]\nstatus: done\n---\n# Harbor migration\n\nMoving the billing service to the new cluster, one tenant at a time.\n",
    ),
    (
        "projects/Website relaunch.md",
        "---\ntags: [project/web]\nstatus: planned\n---\n# Website relaunch\n\nNew pricing page, new docs, and a relaunch date in June.\n",
    ),
    (
        "projects/Proof of concept.md",
        "---\ntags: [project/energy]\nstatus: paused\n---\n# Proof of concept\n\nA small model of the reserve market, as proof that the dispatch idea holds. It ran overnight on one laptop.\n",
    ),
    (
        "projects/Ideas.md",
        "# Ideas\n\n- A relaunch of the newsletter\n- A model for cold storage\n- Rename the harbor cluster\n- An airline for parcels, an island for servers, an inbox for alerts\n",
    ),
    // Infrastructure and development.
    (
        "infra/Kubernetes upgrade.md",
        "---\naliases: [K8s]\ntags: [infra]\n---\n# Kubernetes upgrade\n\nUpgrade the control plane first, then each node pool. Kubernetes drops the old ingress API in this release.\n",
    ),
    (
        "infra/On-call notes.md",
        "---\ntags: [infra]\n---\n# On-call notes\n\nThe batch job ran overnight and filled the disk. Dust off the runbook before the next rotation. The cluster must not page twice for one fault.\n",
    ),
    (
        "infra/Backups.md",
        "---\ntags: [infra]\n---\n# Backups\n\nNightly snapshots, kept thirty days. A restore is the only proof a backup works. Cold storage after ninety days.\n",
    ),
    (
        "dev/Rust ownership.md",
        "---\ntags: [dev]\n---\n# Rust ownership\n\nRust has ownership and borrowing rules that keep memory safe without a garbage collector. The borrow checker enforces them. Rust rejects a data race at compile time.\n",
    ),
    (
        "dev/Code review habits.md",
        "---\ntags: [dev]\n---\n# Code review habits\n\nYou must read the tests first. Trust the author, and just ask when something looks odd. I had to borrow the spell checker config from Ben.\n",
    ),
    (
        "dev/AI roadmap.md",
        "---\ntags: [dev]\n---\n# AI roadmap\n\nWhere AI helps us this year: AI for triage, AI for search, and nothing customer-facing until the evals pass.\n",
    ),
    (
        "dev/Editor setup.md",
        "---\ntags: [dev]\n---\n# Editor setup\n\nAn inline spell checker, a formatter on save, and an alias for the test runner. It is all in the dotfiles.\n",
    ),
    // Reference.
    (
        "reference/Deploy log.md",
        "# Deploy log\n\n- Deployed commit 3f786850e387550fdab836ed7e6dc881de23001b to prod.\n- Rolled back commit 9c1185a5c5e9fc54612808977ee8f548b2258d31 after the billing alert.\n",
    ),
    (
        "reference/Glossary.md",
        "# Glossary\n\n- Dispatch: deciding which plant runs when.\n- Reserve margin: spare capacity over the forecast peak.\n- Tenant: one customer of the billing service.\n",
    ),
    (
        "reading/Storage costs.md",
        "---\npublication: Northlight Research\nyear: 2023\ntags: [reading]\n---\n# Storage costs\n\nPack prices fell again, and the installed cost of a four-hour system fell with them.\n",
    ),
    (
        "reading/Grid stability.md",
        "---\npublication: Journal of Power Systems\nyear: 2021\ntags: [reading]\n---\n# Grid stability\n\nInverters must hold frequency when the big machines trip. The paper tests three control schemes.\n",
    ),
    // Finance.
    (
        "finance/Q3 budget review.md",
        "---\ntags: [finance, review]\n---\n# Q3 budget review\n\nSpend is four percent over budget, nearly all of it cloud. Next review in October.\n",
    ),
    (
        "finance/Vendor contracts.md",
        "---\ntags: [finance]\n---\n# Vendor contracts\n\nThree renewals this quarter. The monitoring contract is the one to renegotiate.\n",
    ),
    // Home and kitchen, which share words with work.
    (
        "kitchen/Sourdough starter.md",
        "---\ntags: [home]\n---\n# Sourdough starter\n\nFeed it daily. The dough wants a long cold proof overnight, and a hot oven for a good crust.\n",
    ),
    (
        "kitchen/Grocery budget.md",
        "---\ntags: [home]\n---\n# Grocery budget\n\nThe weekly budget is tight. The budget for coffee is not. Check the budget again after the holidays.\n",
    ),
    (
        "kitchen/Meal plan.md",
        "---\ntags: [home]\n---\n# Meal plan\n\nSoup on Monday. Leftovers must go by Wednesday. Stay inside the grocery budget.\n",
    ),
    (
        "home/Holiday budget.md",
        "---\ntags: [home]\n---\n# Holiday budget\n\nFlights take half the budget. The rest of the budget is food and one good dinner.\n",
    ),
    (
        "home/Renovation budget.md",
        "---\ntags: [home]\n---\n# Renovation budget\n\nThe kitchen is over budget. The bathroom is under budget. Ask for a second quote.\n",
    ),
    (
        "home/Car budget.md",
        "---\ntags: [home]\n---\n# Car budget\n\nInsurance, fuel and one service a year. The budget assumes no repairs.\n",
    ),
    (
        "travel/Cornwall trip.md",
        "---\ntags: [travel]\n---\n# Cornwall trip\n\nWe walked out to the lighthouse at Godrevy, then back along the harbor. The lighthouse keeper's cottage is a cafe now. Cold, bright, perfect.\n",
    ),
    (
        "travel/Packing list.md",
        "---\ntags: [travel]\n---\n# Packing list\n\nAdapter, a data SIM, and an address card. Add sunscreen.\n",
    ),
    // Japanese and Chinese notes.
    (
        "journal/東京日記.md",
        "# 東京日記\n\n今日は東京都の図書館で日本語の本を読みました。\n",
    ),
    (
        "journal/京都日記.md",
        "# 京都日記\n\n明日は京都の美術館に行きます。友達と一緒に昼ご飯を食べます。\n",
    ),
    (
        "notes/学习笔记.md",
        "# 学习笔记\n\n我今天在图书馆学习中文和数学，然后去公园。\n",
    ),
    (
        "notes/购物清单.md",
        "# 购物清单\n\n明天去超市买牛奶、鸡蛋和面包。\n",
    ),
];

struct KnownItem {
    /// What kind of query this is, for the report.
    kind: &'static str,
    query: &'static str,
    tags: &'static [&'static str],
    /// The note a person would expect first.
    expect: &'static str,
}

const fn item(kind: &'static str, query: &'static str, expect: &'static str) -> KnownItem {
    KnownItem {
        kind,
        query,
        tags: &[],
        expect,
    }
}

const fn tagged(
    kind: &'static str,
    query: &'static str,
    tags: &'static [&'static str],
    expect: &'static str,
) -> KnownItem {
    KnownItem {
        kind,
        query,
        tags,
        expect,
    }
}

const QUERIES: &[KnownItem] = &[
    item("title", "Ada Okoye", "people/Ada Okoye.md"),
    item("title, one common word", "Ada", "people/Ada Okoye.md"),
    item(
        "title",
        "battery dispatch model",
        "projects/Battery dispatch model.md",
    ),
    item("title", "harbor migration", "projects/Harbor migration.md"),
    item(
        "body phrase",
        "cold proof overnight",
        "kitchen/Sourdough starter.md",
    ),
    item(
        "quoted body phrase",
        "\"borrow checker\"",
        "dev/Rust ownership.md",
    ),
    item("alias", "Lighthouse", "projects/Harbor migration.md"),
    item("alias", "K8s", "infra/Kubernetes upgrade.md"),
    item("property value", "Northlight", "reading/Storage costs.md"),
    item("property value", "Lagos", "people/Ada Okoye.md"),
    tagged(
        "tag with a keyword",
        "budget",
        &["finance"],
        "finance/Q3 budget review.md",
    ),
    tagged(
        "nested tag with a keyword",
        "relaunch",
        &["project"],
        "projects/Website relaunch.md",
    ),
    item("Japanese word", "図書館", "journal/東京日記.md"),
    item("Chinese word", "中文", "notes/学习笔记.md"),
    item("misspelling", "kuberntes", "infra/Kubernetes upgrade.md"),
    item(
        "another word form",
        "megawatt-hours",
        "projects/Battery dispatch model.md",
    ),
    item(
        "long identifier",
        "3f786850e387550fdab836ed7e6dc881de23001b",
        "reference/Deploy log.md",
    ),
    item("frequent word", "rust", "dev/Rust ownership.md"),
    item("two-letter word", "AI", "dev/AI roadmap.md"),
];

async fn vault() -> (TempDir, Arc<VaultManager>) {
    let temp = TempDir::new().unwrap();
    for (path, content) in NOTES {
        let full = temp.path().join(path);
        tokio::fs::create_dir_all(full.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(full, content).await.unwrap();
    }
    let mut config = ConfigProfile::Development.create_config();
    config.vaults.push(
        VaultConfig::builder("retrieval", temp.path())
            .build()
            .unwrap(),
    );
    let manager = VaultManager::new(config).unwrap();
    manager.initialize().await.unwrap();
    (temp, Arc::new(manager))
}

/// Where `item.expect` ranks for `item.query`, counting from 1, if it is in
/// the first three results.
async fn rank(engine: &SearchEngine, item: &KnownItem) -> Option<usize> {
    let mut query = SearchQuery::new(item.query).limit(3);
    if !item.tags.is_empty() {
        query = query.with_tags(item.tags.iter().map(|tag| tag.to_string()).collect());
    }
    let results = engine.advanced_search(query).await.ok()?;
    results
        .iter()
        .position(|result| result.path == item.expect)
        .map(|index| index + 1)
}

#[tokio::test]
async fn the_expected_note_is_in_the_first_three_for_every_known_item_query() {
    let (_temp, manager) = vault().await;
    let engine = SearchEngine::new(manager).await.unwrap();

    let mut ranks = Vec::new();
    for item in QUERIES {
        let found = rank(&engine, item).await;
        println!(
            "{:<28} {:<45} {}",
            item.kind,
            item.query,
            found.map_or("not in the first three".to_string(), |rank| format!(
                "rank {rank}"
            ))
        );
        ranks.push((item, found));
    }
    let hit_at = |cutoff: usize| {
        ranks
            .iter()
            .filter(|(_, found)| found.is_some_and(|rank| rank <= cutoff))
            .count()
    };
    let (first, top_three, total) = (hit_at(1), hit_at(3), QUERIES.len());
    println!("hit-at-1: {first}/{total}, hit-at-3: {top_three}/{total}");

    let missed: Vec<&str> = ranks
        .iter()
        .filter(|(_, found)| found.is_none())
        .map(|(item, _)| item.query)
        .collect();
    assert!(
        missed.is_empty(),
        "the expected note is not in the first three for: {missed:?}"
    );
    // Every one of these has an obvious first answer, so nearly all of them
    // should rank first too. The floor leaves room for one close call.
    assert!(
        first + 1 >= total,
        "hit-at-1 fell to {first}/{total}; the report above says which queries moved"
    );
}
