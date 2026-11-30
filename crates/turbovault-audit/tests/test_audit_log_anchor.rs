//! The audit log's hash chain shows an entry edited in the middle, but a log
//! cut short or replaced by another consistent chain is still a valid chain.
//! The anchor, kept outside the vault, shows both.

use std::path::{Path, PathBuf};
use turbovault_audit::{AuditEntry, AuditLog, ChainStatus, OperationType};

struct Fixture {
    _sandbox: tempfile::TempDir,
    vault: PathBuf,
    anchor: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let sandbox = tempfile::TempDir::new().unwrap();
        let vault = sandbox.path().join("vault");
        std::fs::create_dir_all(&vault).unwrap();
        // Stands in for the cache root, which the vault can't reach.
        let anchor = sandbox.path().join("cache/audit/vault.json");
        Self {
            _sandbox: sandbox,
            vault,
            anchor,
        }
    }

    async fn log(&self) -> AuditLog {
        AuditLog::new(&self.vault)
            .await
            .unwrap()
            .with_anchor(&self.anchor)
    }

    fn log_path(&self) -> PathBuf {
        self.vault.join(".turbovault/audit/operations.jsonl")
    }

    fn lines(&self) -> Vec<String> {
        std::fs::read_to_string(self.log_path())
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn rewrite(&self, lines: &[String]) {
        let body: String = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(self.log_path(), body).unwrap();
    }
}

async fn record(log: &AuditLog, path: &str) {
    log.record(&AuditEntry::new(OperationType::Update, path))
        .await
        .unwrap();
}

async fn four_entries(fixture: &Fixture) -> AuditLog {
    let log = fixture.log().await;
    for i in 0..4 {
        record(&log, &format!("note{i}.md")).await;
    }
    log
}

#[tokio::test]
async fn a_genuine_log_is_intact() {
    let fixture = Fixture::new();
    let log = four_entries(&fixture).await;
    let checked = log.verify().await.unwrap();
    assert_eq!(checked.status, ChainStatus::Intact, "{checked:?}");
    assert_eq!((checked.entries, checked.broken_at), (4, None));
    assert!(checked.is_intact());
}

#[tokio::test]
async fn an_entry_edited_in_place_breaks_the_chain() {
    let fixture = Fixture::new();
    let log = four_entries(&fixture).await;
    let mut lines = fixture.lines();
    lines[1] = lines[1].replacen("note1.md", "note9.md", 1);
    fixture.rewrite(&lines);

    let checked = log.verify().await.unwrap();
    assert_eq!(checked.status, ChainStatus::Broken, "{checked:?}");
    assert_eq!(checked.broken_at, Some(3));
}

#[tokio::test]
async fn a_log_cut_short_is_truncated() {
    let fixture = Fixture::new();
    let log = four_entries(&fixture).await;
    fixture.rewrite(&fixture.lines()[..2]);

    let checked = log.verify().await.unwrap();
    assert_eq!(checked.status, ChainStatus::Truncated, "{checked:?}");
    assert_eq!((checked.entries, checked.broken_at), (2, Some(3)));
    assert!(!checked.is_intact());

    // Recording more doesn't vouch for the cut.
    record(&log, "after.md").await;
    assert_eq!(log.verify().await.unwrap().status, ChainStatus::Truncated);
    // Nor does opening the vault again.
    let reopened = fixture.log().await;
    assert_eq!(
        reopened.verify().await.unwrap().status,
        ChainStatus::Truncated
    );
}

#[tokio::test]
async fn a_deleted_log_is_truncated() {
    let fixture = Fixture::new();
    let log = four_entries(&fixture).await;
    std::fs::remove_file(fixture.log_path()).unwrap();

    let checked = log.verify().await.unwrap();
    assert_eq!(checked.status, ChainStatus::Truncated, "{checked:?}");
    assert_eq!(checked.broken_at, Some(1));
}

/// Another log, chained correctly from its first entry, in place of the
/// real one.
#[tokio::test]
async fn a_log_replaced_by_another_chain_is_replaced() {
    let fixture = Fixture::new();
    let log = four_entries(&fixture).await;

    let elsewhere = tempfile::TempDir::new().unwrap();
    let forger = AuditLog::new(elsewhere.path()).await.unwrap();
    for i in 0..5 {
        record(&forger, &format!("invented{i}.md")).await;
    }
    std::fs::copy(
        elsewhere.path().join(".turbovault/audit/operations.jsonl"),
        fixture.log_path(),
    )
    .unwrap();
    assert_eq!(
        forger.verify().await.unwrap().status,
        ChainStatus::Intact,
        "the forgery is a valid chain"
    );

    let checked = log.verify().await.unwrap();
    assert_eq!(checked.status, ChainStatus::Replaced, "{checked:?}");
    assert_eq!(checked.broken_at, Some(4));
}

/// Entries with no `prev_hash` say nothing about who wrote them.
#[tokio::test]
async fn unchained_entries_are_not_verifiable() {
    let unchained = serde_json::json!({
        "id": "fabricated",
        "timestamp": "2026-01-01T00:00:00Z",
        "operation": "CREATE",
        "path": "invented.md",
        "metadata": {},
    })
    .to_string();

    // In place of an anchored log: replaced.
    let fixture = Fixture::new();
    let log = four_entries(&fixture).await;
    fixture.rewrite(&vec![unchained.clone(); 4]);
    assert_eq!(log.verify().await.unwrap().status, ChainStatus::Replaced);
    // A shorter one is reported as entries missing.
    fixture.rewrite(std::slice::from_ref(&unchained));
    assert_eq!(log.verify().await.unwrap().status, ChainStatus::Truncated);

    // In a vault seen for the first time: not verifiable, rather than intact.
    let fresh = Fixture::new();
    std::fs::create_dir_all(fresh.log_path().parent().unwrap()).unwrap();
    fresh.rewrite(&[unchained]);
    let checked = fresh.log().await.verify().await.unwrap();
    assert_eq!(checked.status, ChainStatus::Unverifiable, "{checked:?}");
    assert_eq!((checked.unchained, checked.broken_at), (1, None));
    assert!(!checked.is_intact());
}

/// A vault whose log predates its anchor verifies by its chain, and is
/// anchored from then on.
#[tokio::test]
async fn a_log_without_an_anchor_verifies_as_before_and_gets_one() {
    let fixture = Fixture::new();
    let unanchored = AuditLog::new(&fixture.vault).await.unwrap();
    for i in 0..3 {
        record(&unanchored, &format!("old{i}.md")).await;
    }
    assert!(!fixture.anchor.exists());

    let log = fixture.log().await;
    let checked = log.verify().await.unwrap();
    assert_eq!(checked.status, ChainStatus::Intact, "{checked:?}");
    assert!(fixture.anchor.exists());

    fixture.rewrite(&fixture.lines()[..1]);
    assert_eq!(log.verify().await.unwrap().status, ChainStatus::Truncated);
}

/// Entries appended by a writer that doesn't keep this anchor (another
/// machine syncing the vault, say) extend the log; they don't contradict it.
#[tokio::test]
async fn a_log_that_only_grew_is_intact_and_the_anchor_follows() {
    let fixture = Fixture::new();
    let log = four_entries(&fixture).await;
    let other = AuditLog::new(&fixture.vault).await.unwrap();
    record(&other, "from-elsewhere.md").await;
    assert_eq!(log.verify().await.unwrap().status, ChainStatus::Intact);

    record(&log, "here-again.md").await;
    fixture.rewrite(&fixture.lines()[..5]);
    let checked = log.verify().await.unwrap();
    assert_eq!(checked.status, ChainStatus::Truncated, "{checked:?}");
    assert_eq!(checked.broken_at, Some(6));
}

#[cfg(unix)]
#[tokio::test]
async fn the_anchor_is_private_to_its_owner() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;

    let fixture = Fixture::new();
    four_entries(&fixture).await;
    assert_eq!(mode(&fixture.anchor), 0o600);
    assert_eq!(mode(fixture.anchor.parent().unwrap()), 0o700);
}
