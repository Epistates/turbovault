//! `snapshot_retention` holds across short-lived processes: a server runs one
//! process per conversation, so a store that pruned only after its 32nd new
//! snapshot never pruned at all. A store applies the limits with its first
//! new snapshot, and then every few.

use turbovault_audit::SnapshotStore;
use turbovault_core::SnapshotRetention;

#[tokio::test]
async fn retention_limits_hold_across_short_lived_processes() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut written = 0;
    // Twenty server processes, one after another, each recording 31 edits.
    for _process in 0..20 {
        let store = SnapshotStore::new(dir.path().to_path_buf())
            .with_retention(SnapshotRetention::default().with_max_count(5));
        for _ in 0..31 {
            written += 1;
            store
                .store(&format!("note content, revision {written}\n"))
                .await
                .unwrap();
        }
    }

    let on_disk = std::fs::read_dir(dir.path()).unwrap().count();
    assert!(
        on_disk <= 5 + 31,
        "retention with max_count = 5 left {on_disk} of {written} snapshots"
    );
}
