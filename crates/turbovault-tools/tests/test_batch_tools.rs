//! Unit tests for BatchTools

use std::collections::HashMap;
use std::sync::Arc;
use tempfile::TempDir;
use turbovault_core::{Change, ConfigProfile, Precondition, VaultConfig};
use turbovault_tools::{BatchOperation, BatchTools, MetadataTools};
use turbovault_vault::VaultManager;

async fn setup_test_vault() -> (TempDir, Arc<VaultManager>) {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let vault_path = temp_dir.path();

    tokio::fs::write(
        vault_path.join("existing.md"),
        "# Existing\nOriginal content",
    )
    .await
    .unwrap();

    let mut config = ConfigProfile::Development.create_config();
    let vault_config = VaultConfig::builder("test", vault_path).build().unwrap();
    config.vaults.push(vault_config);

    let manager = VaultManager::new(config).unwrap();
    manager.initialize().await.unwrap();

    (temp_dir, Arc::new(manager))
}

/// Like [`setup_test_vault`], but takes the seed files directly and
/// initializes AFTER writing them, so the link graph resolves backlinks
/// among them (write-substrate-layering M4a link-aware plan tests).
async fn setup_vault_with_files(files: &[(&str, &str)]) -> (TempDir, Arc<VaultManager>) {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let vault_path = temp_dir.path();

    for (path, content) in files {
        let full = vault_path.join(path);
        if let Some(parent) = full.parent() {
            tokio::fs::create_dir_all(parent).await.unwrap();
        }
        tokio::fs::write(full, content).await.unwrap();
    }

    let mut config = ConfigProfile::Development.create_config();
    let vault_config = VaultConfig::builder("test", vault_path).build().unwrap();
    config.vaults.push(vault_config);

    let manager = VaultManager::new(config).unwrap();
    manager.initialize().await.unwrap();

    (temp_dir, Arc::new(manager))
}

#[tokio::test]
async fn test_batch_execute_single_write() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = BatchTools::new(manager.clone());

    let ops = vec![BatchOperation::WriteNote {
        path: "new.md".to_string(),
        content: "# New Note\nContent".to_string(),
        expected_hash: None,
    }];

    let result = tools.batch_execute(ops, "test batch").await;
    assert!(result.is_ok());
    let batch_result = result.unwrap();
    assert!(batch_result.success);
    assert_eq!(batch_result.executed, 1);

    // Verify file was created
    let vault_path = manager.vault_path();
    assert!(vault_path.join("new.md").exists());
}

#[tokio::test]
async fn test_batch_execute_multiple_writes() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = BatchTools::new(manager.clone());

    let ops = vec![
        BatchOperation::WriteNote {
            path: "note1.md".to_string(),
            content: "# Note 1".to_string(),
            expected_hash: None,
        },
        BatchOperation::WriteNote {
            path: "note2.md".to_string(),
            content: "# Note 2".to_string(),
            expected_hash: None,
        },
        BatchOperation::WriteNote {
            path: "note3.md".to_string(),
            content: "# Note 3".to_string(),
            expected_hash: None,
        },
    ];

    let result = tools.batch_execute(ops, "test batch").await;
    assert!(result.is_ok());
    let batch_result = result.unwrap();
    assert!(batch_result.success);
    assert_eq!(batch_result.executed, 3);
}

#[tokio::test]
async fn test_batch_execute_delete() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = BatchTools::new(manager.clone());

    let ops = vec![BatchOperation::DeleteNote {
        path: "existing.md".to_string(),
        expected_hash: None,
        on_backlinks: None,
    }];

    let result = tools.batch_execute(ops, "test batch").await;
    assert!(result.is_ok());
    let batch_result = result.unwrap();
    assert!(batch_result.success);

    // Verify file was deleted
    let vault_path = manager.vault_path();
    assert!(!vault_path.join("existing.md").exists());
}

/// A batch that deletes a note that isn't there is refused whole: its gate
/// checks every precondition before anything is applied, so the operations
/// before the delete do not land either.
#[tokio::test]
async fn test_batch_execute_refuses_the_whole_batch_for_a_missing_delete() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = BatchTools::new(manager.clone());

    let ops = vec![
        BatchOperation::WriteNote {
            path: "first.md".to_string(),
            content: "# First".to_string(),
            expected_hash: None,
        },
        BatchOperation::DeleteNote {
            path: "ghost.md".to_string(),
            expected_hash: None,
            on_backlinks: None,
        },
    ];

    let result = tools.batch_execute(ops, "test batch").await.unwrap();

    assert!(!result.success);
    assert_eq!(result.executed, 0, "nothing was applied");
    assert!(!manager.vault_path().join("first.md").exists());
}

/// Every in-place batch operation answers a note that isn't there the same way:
/// not found, before the plan is built. Deletes are held to it whatever their
/// `on_backlinks` mode or `expected_hash`.
#[tokio::test]
async fn test_in_place_batch_ops_on_a_missing_note_are_not_found() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = BatchTools::new(manager.clone());

    let mut ops: Vec<BatchOperation> = Vec::new();
    for on_backlinks in [None, Some("force"), Some("rewrite-stale-callout")] {
        for expected_hash in [None, Some("0".repeat(64))] {
            ops.push(BatchOperation::DeleteNote {
                path: "ghost.md".to_string(),
                expected_hash,
                on_backlinks: on_backlinks.map(str::to_string),
            });
        }
    }
    for update_backlinks in [Some(true), Some(false)] {
        ops.push(BatchOperation::MoveNote {
            from: "ghost.md".to_string(),
            to: "moved.md".to_string(),
            expected_hash: Some("0".repeat(64)),
            dest_expected_hash: None,
            update_backlinks,
        });
    }
    ops.push(BatchOperation::EditNote {
        path: "ghost.md".to_string(),
        edits: "<<<<<<< SEARCH\na\n=======\nb\n>>>>>>> REPLACE".to_string(),
        expected_hash: None,
    });
    ops.push(BatchOperation::UpdateFrontmatter {
        path: "ghost.md".to_string(),
        frontmatter: HashMap::from([("k".to_string(), serde_json::json!("v"))]),
        merge: None,
        expected_hash: None,
    });
    ops.push(BatchOperation::ManageTags {
        path: "ghost.md".to_string(),
        operation: "add".to_string(),
        tags: vec!["t".to_string()],
        expected_hash: None,
    });

    for op in ops {
        let err = tools.plan(std::slice::from_ref(&op)).await.unwrap_err();
        assert!(
            matches!(err, turbovault_core::Error::FileNotFound { .. }),
            "{op:?} on a missing note must be FileNotFound, got {err:?}"
        );
    }
}

/// The standalone link-aware delete is held to the same rule.
#[tokio::test]
async fn test_delete_with_stale_links_of_a_missing_note_is_not_found() {
    let (_temp_dir, manager) = setup_test_vault().await;

    let err = BatchTools::new(manager)
        .delete_file_with_link_rewrite_to_stale("ghost.md", None, "delete")
        .await
        .unwrap_err();

    assert!(
        matches!(err, turbovault_core::Error::FileNotFound { .. }),
        "got {err:?}"
    );
}

#[tokio::test]
async fn test_batch_execute_move() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = BatchTools::new(manager.clone());

    let ops = vec![BatchOperation::MoveNote {
        from: "existing.md".to_string(),
        to: "moved.md".to_string(),
        expected_hash: None,
        dest_expected_hash: None,
        update_backlinks: None,
    }];

    let result = tools.batch_execute(ops, "test batch").await;
    assert!(result.is_ok());
    let batch_result = result.unwrap();
    assert!(batch_result.success);

    // Verify file was moved
    let vault_path = manager.vault_path();
    assert!(!vault_path.join("existing.md").exists());
    assert!(vault_path.join("moved.md").exists());
}

#[tokio::test]
async fn test_batch_execute_mixed_operations() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = BatchTools::new(manager.clone());

    let ops = vec![
        BatchOperation::WriteNote {
            path: "new1.md".to_string(),
            content: "# New 1".to_string(),
            expected_hash: None,
        },
        BatchOperation::WriteNote {
            path: "new2.md".to_string(),
            content: "# New 2".to_string(),
            expected_hash: None,
        },
        BatchOperation::MoveNote {
            from: "existing.md".to_string(),
            to: "renamed.md".to_string(),
            expected_hash: None,
            dest_expected_hash: None,
            update_backlinks: None,
        },
    ];

    let result = tools.batch_execute(ops, "test batch").await;
    assert!(result.is_ok());
    let batch_result = result.unwrap();
    assert!(batch_result.success);
    assert_eq!(batch_result.executed, 3);
}

#[tokio::test]
async fn test_batch_execute_rollback_on_error() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = BatchTools::new(manager.clone());
    // A regular FILE, so nothing can be created under it: the write below fails
    // in the apply loop, past the precondition gate, as a missing note's delete
    // no longer does.
    tokio::fs::write(manager.vault_path().join("blocker.md"), "# Blocker\n")
        .await
        .unwrap();

    let ops = vec![
        BatchOperation::WriteNote {
            path: "success1.md".to_string(),
            content: "# Success 1".to_string(),
            expected_hash: None,
        },
        BatchOperation::WriteNote {
            path: "blocker.md/child.md".to_string(), // This will fail
            content: "# Never lands".to_string(),
            // `blind`: no precondition, so the gate passes and the write
            // itself is what fails.
            expected_hash: Some("blind".to_string()),
        },
        BatchOperation::WriteNote {
            path: "success2.md".to_string(),
            content: "# Success 2".to_string(),
            expected_hash: None,
        },
    ];

    let result = tools.batch_execute(ops, "test batch").await;
    // Implementation returns Ok(BatchResult { success: false }), not Err
    assert!(result.is_ok());
    let batch_result = result.unwrap();
    assert!(!batch_result.success);
    // TV-016: the direct backend's apply loop is sequential with no rollback,
    // so operation 0 landed. `executed` counts what landed, `failed_at` names
    // the operation that stopped the batch.
    assert_eq!(batch_result.executed, 1);
    assert_eq!(batch_result.failed_at, Some(1));

    // Note: the direct backend's apply loop is sequential with no rollback
    // (only the precondition GATE is atomic) — operation 0 (success1.md) was
    // written before the write under a regular file failed mid-loop.
    let vault_path = manager.vault_path();
    assert!(vault_path.join("success1.md").exists()); // Written before failure
    assert!(!vault_path.join("success2.md").exists()); // Not executed after failure
}

#[tokio::test]
async fn test_batch_execute_empty_operations() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = BatchTools::new(manager);

    let ops: Vec<BatchOperation> = vec![];

    let result = tools.batch_execute(ops, "test batch").await;
    // Should handle empty operations gracefully
    assert!(result.is_err() || result.unwrap().executed == 0);
}

#[tokio::test]
async fn test_batch_execute_creates_directories() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = BatchTools::new(manager.clone());

    let ops = vec![BatchOperation::WriteNote {
        path: "nested/deep/folder/note.md".to_string(),
        content: "# Nested Note".to_string(),
        expected_hash: None,
    }];

    let result = tools.batch_execute(ops, "test batch").await;
    assert!(result.is_ok());

    // Verify nested directories were created
    let vault_path = manager.vault_path();
    assert!(vault_path.join("nested/deep/folder/note.md").exists());
}

#[tokio::test]
async fn test_batch_execute_atomic_guarantees() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = BatchTools::new(manager.clone());
    // A regular FILE, so the second batch's write fails in the apply loop.
    tokio::fs::write(manager.vault_path().join("blocker.md"), "# Blocker\n")
        .await
        .unwrap();

    // First batch should succeed
    let ops1 = vec![
        BatchOperation::WriteNote {
            path: "atomic1.md".to_string(),
            content: "# Atomic 1".to_string(),
            expected_hash: None,
        },
        BatchOperation::WriteNote {
            path: "atomic2.md".to_string(),
            content: "# Atomic 2".to_string(),
            expected_hash: None,
        },
    ];

    let result1 = tools.batch_execute(ops1, "test batch 1").await;
    assert!(result1.is_ok());

    // Second batch with error should not affect first batch
    let ops2 = vec![
        BatchOperation::WriteNote {
            path: "atomic3.md".to_string(),
            content: "# Atomic 3".to_string(),
            expected_hash: None,
        },
        BatchOperation::WriteNote {
            path: "blocker.md/child.md".to_string(),
            content: "# Never lands".to_string(),
            // `blind`: no precondition, so the gate passes and the write
            // itself is what fails.
            expected_hash: Some("blind".to_string()),
        },
    ];

    let result2 = tools.batch_execute(ops2, "test batch 2").await;
    // Implementation returns Ok(BatchResult { success: false }), not Err
    assert!(result2.is_ok());
    let batch_result2 = result2.unwrap();
    assert!(!batch_result2.success);
    // See test_batch_execute_rollback_on_error: atomic3.md landed (asserted
    // below) since the direct backend's apply loop is sequential with no
    // rollback, and TV-016 makes the report say so.
    assert_eq!(batch_result2.executed, 1);
    assert_eq!(batch_result2.failed_at, Some(1));

    // Verify first batch files still exist (different batch, unaffected)
    let vault_path = manager.vault_path();
    assert!(vault_path.join("atomic1.md").exists());
    assert!(vault_path.join("atomic2.md").exists());

    // Second batch: operation 0 executed before failure at operation 1
    assert!(vault_path.join("atomic3.md").exists()); // Written before failure in batch 2
}

#[tokio::test]
async fn test_async_error_path_concurrent_batch_operations() {
    let (_temp_dir, manager) = setup_test_vault().await;

    // Spawn multiple concurrent batch operations
    let handles: Vec<_> = (0..5)
        .map(|i| {
            let tools = BatchTools::new(manager.clone());
            tokio::spawn(async move {
                let ops = vec![BatchOperation::WriteNote {
                    path: format!("concurrent_{}.md", i),
                    content: format!("# Concurrent {}", i),
                    expected_hash: None,
                }];
                tools.batch_execute(ops, "test batch").await
            })
        })
        .collect();

    // All batches should complete successfully
    for handle in handles {
        let result = handle.await.expect("Task panicked");
        assert!(result.is_ok());
    }
}

// ==================== write-substrate-layering M4a: ChangePlan translation ====================
//
// `BatchTools::plan`/`plan_move_with_links`/`plan_delete_with_stale_links` are pure builders —
// additive and dormant (no production caller yet). These assert PLAN STRUCTURE, not disk
// effects: nothing here applies the plan.

#[tokio::test]
async fn test_plan_mixed_ops_builds_expected_changes_and_preconditions() {
    let (temp_dir, manager) = setup_test_vault().await;
    tokio::fs::write(temp_dir.path().join("tagged.md"), "# Tagged\n")
        .await
        .unwrap();
    let tools = BatchTools::new(manager.clone());

    let mut frontmatter = HashMap::new();
    frontmatter.insert("status".to_string(), serde_json::json!("done"));
    let existing_hash = manager.hash_bytes(b"# Existing\nOriginal content").unwrap();

    let ops = vec![
        BatchOperation::CreateNote {
            path: "new.md".to_string(),
            content: "# New\n".to_string(),
            force: None,
        },
        BatchOperation::UpdateFrontmatter {
            path: "existing.md".to_string(),
            frontmatter: frontmatter.clone(),
            merge: Some(true),
            expected_hash: Some(existing_hash.clone()),
        },
        BatchOperation::ManageTags {
            path: "tagged.md".to_string(),
            operation: "add".to_string(),
            tags: vec!["foo".to_string()],
            expected_hash: None,
        },
    ];

    // Ground truth for the two compute_*-backed arms — the translation must
    // reuse these helpers verbatim, not reimplement them.
    let mt = MetadataTools::new(manager.clone());
    let (expected_fm_content, _) = mt
        .compute_update_frontmatter("existing.md", frontmatter.into_iter().collect(), true)
        .await
        .unwrap();
    let (expected_tags_content, _) = mt
        .compute_manage_tags("tagged.md", "add", Some(&["foo".to_string()]))
        .await
        .unwrap();
    let expected_tags_content = expected_tags_content.expect("'add' produces a write");

    let plan = tools.plan(&ops).await.unwrap();

    assert_eq!(
        plan.changes,
        vec![
            Change::Upsert {
                path: "new.md".to_string(),
                content: b"# New\n".to_vec(),
            },
            Change::Upsert {
                path: "existing.md".to_string(),
                content: expected_fm_content.into_bytes(),
            },
            Change::Upsert {
                path: "tagged.md".to_string(),
                content: expected_tags_content.into_bytes(),
            },
        ]
    );
    assert_eq!(
        plan.preconditions,
        vec![
            ("new.md".to_string(), Precondition::ExpectAbsent),
            (
                "existing.md".to_string(),
                Precondition::ExpectBlob(existing_hash)
            ),
            (
                "tagged.md".to_string(),
                Precondition::ExpectBlob(manager.hash_bytes(b"# Tagged\n").unwrap())
            ),
        ],
        "tagged.md passed no expected_hash, so it is held to the content its change was made from"
    );
}

#[tokio::test]
async fn test_plan_move_with_links_rewrites_backlink_and_carries_precondition() {
    let (_temp_dir, manager) =
        setup_vault_with_files(&[("old.md", "# Old\n"), ("linker.md", "see [[old]] here\n")]).await;
    let tools = BatchTools::new(manager.clone());

    let plan = tools
        .plan_move_with_links("old.md", "new.md", None, "move old.md to new.md")
        .await
        .unwrap();

    let rewritten_linker = turbovault_tools::wikilink_rewriter::rewrite_wikilinks(
        "see [[old]] here\n",
        "old.md",
        "new.md",
    );
    // The source goes last: a best-effort direct apply that stops partway
    // leaves a copy behind, never a note with no copy at all.
    assert_eq!(
        plan.changes,
        vec![
            Change::Upsert {
                path: "new.md".to_string(),
                content: b"# Old\n".to_vec(),
            },
            Change::Upsert {
                path: "linker.md".to_string(),
                content: rewritten_linker.clone().into_bytes(),
            },
            Change::Remove {
                path: "old.md".to_string(),
            },
        ]
    );
    assert_eq!(
        plan.preconditions,
        vec![
            (
                "old.md".to_string(),
                Precondition::ExpectBlob(turbovault_vault::compute_hash("# Old\n"))
            ),
            ("new.md".to_string(), Precondition::ExpectAbsent),
            (
                "linker.md".to_string(),
                Precondition::ExpectBlob(turbovault_vault::compute_hash("see [[old]] here\n"))
            ),
        ],
        "with no expected_hash, old.md is held to the content the move read"
    );
}

#[tokio::test]
async fn test_plan_delete_with_stale_links_rewrites_backlink_and_carries_precondition() {
    let (_temp_dir, manager) = setup_vault_with_files(&[
        ("doomed.md", "# Doomed\n"),
        ("linker.md", "see [[doomed]] here\n"),
    ])
    .await;
    let tools = BatchTools::new(manager.clone());

    let plan = tools
        .plan_delete_with_stale_links("doomed.md", None, "delete doomed.md")
        .await
        .unwrap();

    let rewritten_linker = turbovault_tools::wikilink_rewriter::wrap_wikilinks_as_stale(
        "see [[doomed]] here\n",
        "doomed.md",
    );
    assert_eq!(
        plan.changes,
        vec![
            Change::Upsert {
                path: "linker.md".to_string(),
                content: rewritten_linker.clone().into_bytes(),
            },
            Change::Remove {
                path: "doomed.md".to_string(),
            },
        ]
    );
    assert_eq!(
        plan.preconditions,
        vec![
            ("doomed.md".to_string(), Precondition::ExpectExists),
            (
                "linker.md".to_string(),
                Precondition::ExpectBlob(turbovault_vault::compute_hash("see [[doomed]] here\n"))
            ),
        ],
        "with no expected_hash, doomed.md is held to the in-place default: it must exist"
    );
}

#[tokio::test]
async fn test_plan_rejects_intra_batch_same_path_collision() {
    let (_temp_dir, manager) = setup_test_vault().await;
    let tools = BatchTools::new(manager.clone());

    let ops = vec![
        BatchOperation::WriteNote {
            path: "a.md".to_string(),
            content: "v1".to_string(),
            expected_hash: None,
        },
        BatchOperation::WriteNote {
            path: "a.md".to_string(),
            content: "v2".to_string(),
            expected_hash: None,
        },
    ];

    let err = tools.plan(&ops).await.unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("intra-batch path collision") && msg.contains("a.md"),
        "got: {msg}"
    );
}

// ---------------------------------------------------------------------------
// TV-016 (turbovault-qim): the direct batch must REPORT what it mutated
// ---------------------------------------------------------------------------

/// (A) The ticket's repro. A direct batch is best-effort: op 0 lands, op 1
/// fails, op 2 is never attempted. The response must say exactly that —
/// `executed: 1`, `failed_at: Some(1)`, op 0 in `changes`, on disk AND in the
/// link graph, and a record per attempted op — instead of the pre-fix
/// `executed: 0` / `failed_at: null` / empty `changes` + `records`, which
/// claimed nothing happened while va.md sat on disk.
///
/// THE FAILING OP MUST FAIL IN THE APPLY LOOP, NOT AT THE PRECONDITION GATE.
/// `DirectSubstrate::apply` checks every precondition before applying any
/// change and aborts the whole plan with nothing written, so a precondition
/// failure can never leave the partial this test exists to pin — a scenario
/// built on one would silently stop testing anything. Hence a `WriteNote`
/// with `expected_hash: None`, which contributes NO precondition (the gate
/// never even reads the path), targeting a path whose parent component is an
/// existing regular FILE: the apply loop's `create_dir_all` cannot turn a
/// regular file into a directory. That refusal comes from the kernel, so it
/// is deterministic, holds when the process runs as root, and is not a
/// semantic the write-safety matrix can ever redefine.
///
/// It replaces the ticket's original failing op — a `DeleteNote` of an ABSENT
/// file. The write-safety spec now answers that with `NoFile`
/// (`docs/write-safety-suite/wss-precondition-matrix.csv`, row
/// `delete_note,Exists`, all-absent (`-----`) column), and a batch delete holds
/// its note to `ExpectExists`, so it is refused at the precondition gate with
/// nothing written and can no longer leave the partial this test pins.
#[tokio::test]
async fn test_batch_partial_failure_reports_the_op_that_landed() {
    let (temp_dir, manager) = setup_vault_with_files(&[
        ("existing.md", "# Existing\n"),
        // A regular FILE, not a directory — nothing can be created under it.
        ("blocker.md", "# Blocker\n"),
    ])
    .await;
    let tools = BatchTools::new(manager.clone());

    let ops = vec![
        BatchOperation::CreateNote {
            path: "va.md".to_string(),
            content: "# VA\n\nSee [[existing]].\n".to_string(),
            force: None,
        },
        BatchOperation::WriteNote {
            // Fails in the apply loop: create_dir_all("blocker.md") hits the
            // existing regular file. `blind` => no precondition, so the gate
            // never touches this path.
            path: "blocker.md/child.md".to_string(),
            content: "# never lands".to_string(),
            expected_hash: Some("blind".to_string()),
        },
        BatchOperation::CreateNote {
            path: "vc.md".to_string(),
            content: "# VC".to_string(),
            force: None,
        },
    ];

    let result = tools.batch_execute(ops, "tv-016 partial").await.unwrap();

    assert!(
        !result.success,
        "a batch that stopped mid-plan is not a success"
    );
    assert_eq!(result.executed, 1, "op 0 genuinely landed");
    assert_eq!(result.failed_at, Some(1), "op 1 is the op that failed");
    assert_eq!(result.total, 3);
    assert_eq!(
        result.changes,
        vec!["created va.md".to_string()],
        "changes lists the ops that applied, not the whole batch"
    );

    assert_eq!(
        result.records.len(),
        2,
        "one record per ATTEMPTED op — op 2 was never reached"
    );
    assert_eq!(result.records[0].operation_index, 0);
    assert!(result.records[0].success);
    assert!(result.records[0].error.is_none());
    assert_eq!(result.records[0].affected_files, vec!["va.md".to_string()]);
    assert_eq!(result.records[1].operation_index, 1);
    assert!(!result.records[1].success);
    let failure = result.records[1]
        .error
        .as_deref()
        .expect("the failing op carries its error");
    // The error names the operation and its path, then says what failed.
    assert!(
        failure.starts_with("operation 1 (WriteNote blocker.md/child.md): I/O error:"),
        "the apply loop must have stopped on a filesystem failure — a \
         precondition rejection would have aborted at the gate with nothing \
         written, and this test would be pinning nothing. Got: {failure}"
    );
    assert!(
        !result.errors.is_empty(),
        "the batch still surfaces the error"
    );

    // The report has to match the disk, which is the whole point.
    assert!(temp_dir.path().join("va.md").exists());
    assert!(!temp_dir.path().join("vc.md").exists());
    assert!(
        temp_dir.path().join("blocker.md").is_file(),
        "the failing write must not have clobbered the blocker"
    );

    // ...and the manager indexed what landed, so the op that survived the
    // partial is visible to every read path, not just to `ls`.
    let linkers = {
        let lg = manager.link_graph_flushed().await;
        let graph = lg.read().await;
        graph
            .backlinks(&temp_dir.path().join("existing.md"))
            .unwrap()
            .into_iter()
            .map(|(path, _links)| path)
            .collect::<Vec<_>>()
    };
    assert!(
        linkers.contains(&temp_dir.path().join("va.md")),
        "the landed op must be in the link graph, not only on disk: {linkers:?}"
    );
}

/// (B) A SUCCESSFUL batch `MoveNote` rewrites every inbound wikilink in the
/// same plan, so the linker it rewrote is a file this operation mutated —
/// `affected_files` must name it. Pre-fix it was built from the operation's
/// DECLARED paths (`BatchOperation::affected_files`), which cannot know about
/// a linker the plan discovered from the link graph.
#[tokio::test]
async fn test_batch_move_reports_backlink_rewritten_linker_in_affected_files() {
    let (temp_dir, manager) =
        setup_vault_with_files(&[("bt.md", "# Target\n"), ("bl.md", "See [[bt]] here.\n")]).await;
    let tools = BatchTools::new(manager.clone());

    let ops = vec![BatchOperation::MoveNote {
        from: "bt.md".to_string(),
        to: "bt-renamed.md".to_string(),
        expected_hash: None,
        dest_expected_hash: None,
        update_backlinks: None,
    }];

    let result = tools.batch_execute(ops, "tv-016 move").await.unwrap();

    assert!(result.success, "errors: {:?}", result.errors);
    assert_eq!(result.executed, 1);
    let affected = &result.records[0].affected_files;
    assert!(
        affected.contains(&"bl.md".to_string()),
        "the rewritten linker is a file this op mutated: {affected:?}"
    );
    assert!(affected.contains(&"bt.md".to_string()), "{affected:?}");
    assert!(
        affected.contains(&"bt-renamed.md".to_string()),
        "{affected:?}"
    );

    // The linker really was rewritten on disk — affected_files is not a lie
    // in the other direction either.
    assert_eq!(
        tokio::fs::read_to_string(temp_dir.path().join("bl.md"))
            .await
            .unwrap(),
        "See [[bt-renamed]] here.\n"
    );
}

/// The content a plan upserts for `path`, if it rewrites it.
fn planned_content(plan: &turbovault_core::ChangePlan, path: &str) -> Option<String> {
    plan.changes.iter().find_map(|change| match change {
        Change::Upsert { path: p, content } if p == path => {
            Some(String::from_utf8(content.clone()).unwrap())
        }
        _ => None,
    })
}

/// #88: the link graph resolves `[[Old Note]]` to `old note.md`
/// case-insensitively, so it lists the linker as a backlink. The rewrite has
/// to agree, or the move reports the linker and then leaves it broken.
#[tokio::test]
async fn test_plan_move_rewrites_links_that_differ_only_in_case() {
    let linker = "See [[Old Note]], [[OLD NOTE#Heading|shown]] and ![[old note]].\n";
    let (_temp_dir, manager) =
        setup_vault_with_files(&[("old note.md", "# Old\n"), ("linker.md", linker)]).await;
    let tools = BatchTools::new(manager.clone());

    let plan = tools
        .plan_move_with_links("old note.md", "new note.md", None, "rename")
        .await
        .unwrap();

    assert_eq!(
        planned_content(&plan, "linker.md").as_deref(),
        Some("See [[new note]], [[new note#Heading|shown]] and ![[new note]].\n")
    );
}

/// A link that reaches the note through a frontmatter alias still resolves
/// after the move (the alias moves with the note), so it is left as written.
#[tokio::test]
async fn test_plan_move_leaves_alias_links_alone() {
    let (_temp_dir, manager) = setup_vault_with_files(&[
        ("old.md", "---\naliases: [Legacy Name]\n---\n# Old\n"),
        ("linker.md", "[[Legacy Name]] and [[old]]\n"),
    ])
    .await;
    let tools = BatchTools::new(manager.clone());

    let plan = tools
        .plan_move_with_links("old.md", "fresh.md", None, "rename")
        .await
        .unwrap();

    assert_eq!(
        planned_content(&plan, "linker.md").as_deref(),
        Some("[[Legacy Name]] and [[fresh]]\n")
    );
}

/// Make `dir` read-only, returning `false` when that doesn't stop a write
/// (running as root), so a test that relies on it can skip.
#[cfg(unix)]
fn lock_dir(dir: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let probe = dir.join(".probe");
    if std::fs::write(&probe, b"").is_ok() {
        std::fs::remove_file(probe).unwrap();
        return false;
    }
    true
}

#[cfg(unix)]
fn unlock_dir(dir: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// On a direct vault a move is sequential with no rollback. When the
/// destination can't be written, the source must still be there.
#[cfg(unix)]
#[tokio::test]
async fn test_move_that_cannot_write_its_destination_keeps_the_source() {
    let (temp_dir, manager) =
        setup_vault_with_files(&[("old.md", "# Old\n"), ("locked/keep.md", "# Keep\n")]).await;
    let locked = temp_dir.path().join("locked");
    if !lock_dir(&locked) {
        return;
    }

    let result = BatchTools::new(manager.clone())
        .move_file_with_link_updates("old.md", "locked/new.md", None, None, "move")
        .await;
    unlock_dir(&locked);

    assert!(result.is_err());
    assert_eq!(
        std::fs::read_to_string(temp_dir.path().join("old.md")).unwrap(),
        "# Old\n"
    );
}

/// A move that stops partway says what already landed, rather than
/// reporting a bare I/O error for a half-applied move.
#[cfg(unix)]
#[tokio::test]
async fn test_move_that_stops_partway_says_what_landed() {
    let (temp_dir, manager) = setup_vault_with_files(&[
        ("old.md", "# Old\n"),
        ("locked/linker.md", "See [[old]].\n"),
    ])
    .await;
    let locked = temp_dir.path().join("locked");
    if !lock_dir(&locked) {
        return;
    }

    let error = BatchTools::new(manager.clone())
        .move_file_with_link_updates("old.md", "new.md", None, None, "move")
        .await
        .unwrap_err()
        .to_string();
    unlock_dir(&locked);

    assert!(error.contains("new.md"), "{error}");
    assert!(error.contains("old.md"), "{error}");
    assert!(temp_dir.path().join("old.md").exists());
    assert!(temp_dir.path().join("new.md").exists());
}

/// A note that started linking to the moved one a moment ago, outside
/// TurboVault (Obsidian, a sync client), is rewritten too. The freshness gate
/// is debounced, so a move that trusted the last scheduled pass would leave
/// that link broken.
#[tokio::test]
async fn test_move_rewrites_a_link_added_outside_moments_ago() {
    let (temp_dir, manager) = setup_vault_with_files(&[("old.md", "# Old\n")]).await;
    // A read starts the debounce window.
    manager.ensure_fresh().await;
    tokio::fs::write(temp_dir.path().join("fresh.md"), "See [[old]].\n")
        .await
        .unwrap();

    let updated = BatchTools::new(manager.clone())
        .move_file_with_link_updates("old.md", "new.md", None, None, "move")
        .await
        .unwrap();

    assert_eq!(updated, ["fresh.md"]);
    assert_eq!(
        tokio::fs::read_to_string(temp_dir.path().join("fresh.md"))
            .await
            .unwrap(),
        "See [[new]].\n"
    );
}

/// The same for the stale-wrap on delete.
#[tokio::test]
async fn test_delete_wraps_a_link_added_outside_moments_ago() {
    let (temp_dir, manager) = setup_vault_with_files(&[("old.md", "# Old\n")]).await;
    manager.ensure_fresh().await;
    tokio::fs::write(temp_dir.path().join("fresh.md"), "See [[old]].\n")
        .await
        .unwrap();

    let updated = BatchTools::new(manager.clone())
        .delete_file_with_link_rewrite_to_stale("old.md", None, "delete")
        .await
        .unwrap();

    assert_eq!(updated, ["fresh.md"]);
}

/// Markdown links follow a move the way wikilinks do, in the body and in
/// properties, each kept in the form it was written in. A relative one is
/// re-pointed from its own note's folder.
#[tokio::test]
async fn test_plan_move_rewrites_markdown_links() {
    let linker = "---\nsource: \"[Paper](../wiki/My%20Old.md)\"\n---\n\
                  See [here](../wiki/My%20Old.md#Part), [there](<My Old.md>) \
                  and [elsewhere](https://example.com/My%20Old.md).\n";
    let (_temp_dir, manager) =
        setup_vault_with_files(&[("wiki/My Old.md", "# Old\n"), ("notes/linker.md", linker)]).await;
    let tools = BatchTools::new(manager.clone());

    let plan = tools
        .plan_move_with_links("wiki/My Old.md", "archive/My New.md", None, "move")
        .await
        .unwrap();

    assert_eq!(
        planned_content(&plan, "notes/linker.md").as_deref(),
        Some(
            "---\nsource: \"[Paper](../archive/My%20New.md)\"\n---\n\
             See [here](../archive/My%20New.md#Part), [there](<My New.md>) \
             and [elsewhere](https://example.com/My%20Old.md).\n"
        )
    );
}

/// A relative link names the note at that path from its own folder, so a
/// move rewrites the links to the moved note and leaves a same-named note's
/// links alone.
#[tokio::test]
async fn test_plan_move_rewrites_only_the_relative_links_that_name_the_note() {
    let (_temp_dir, manager) = setup_vault_with_files(&[
        ("archive/x/notes.md", "# Archived\n"),
        ("projects/x/notes.md", "# Current\n"),
        ("projects/y/src.md", "See [notes](../x/notes.md).\n"),
        ("archive/y/old.md", "See [notes](../x/notes.md).\n"),
    ])
    .await;

    let forward = manager
        .get_forward_links(std::path::Path::new("projects/y/src.md"))
        .await
        .unwrap();
    let forward: Vec<String> = forward.iter().map(|p| manager.relative_path(p)).collect();
    assert_eq!(forward, ["projects/x/notes.md"]);

    let plan = BatchTools::new(manager.clone())
        .plan_move_with_links("projects/x/notes.md", "projects/z/notes.md", None, "move")
        .await
        .unwrap();
    assert_eq!(
        planned_content(&plan, "projects/y/src.md").as_deref(),
        Some("See [notes](../z/notes.md).\n")
    );
    assert_eq!(planned_content(&plan, "archive/y/old.md"), None);
}

/// A canvas pointing at the moved note follows it in the same plan: its
/// file node and the links in its text nodes.
#[tokio::test]
async fn test_plan_move_rewrites_canvas_references() {
    let board = r#"{"nodes":[{"id":"f","type":"file","file":"wiki/Old.md","x":0,"y":0,"width":10,"height":10},{"id":"t","type":"text","text":"See [[Old]]","x":0,"y":20,"width":10,"height":10}],"edges":[]}"#;
    let (_temp_dir, manager) =
        setup_vault_with_files(&[("wiki/Old.md", "# Old\n"), ("boards/Board.canvas", board)]).await;
    let tools = BatchTools::new(manager.clone());

    let plan = tools
        .plan_move_with_links("wiki/Old.md", "archive/New.md", None, "move")
        .await
        .unwrap();

    let moved = planned_content(&plan, "boards/Board.canvas").expect("the canvas is rewritten");
    let canvas = turbovault_parser::parse_canvas(&moved).unwrap();
    assert_eq!(canvas.nodes[0].file.as_deref(), Some("archive/New.md"));
    assert_eq!(canvas.nodes[1].text.as_deref(), Some("See [[New]]"));
}

/// A reference link moves with the definition it goes through; a wikilink
/// whose text happens to match a definition's label is still one wikilink.
#[tokio::test]
async fn test_plan_move_rewrites_reference_links() {
    let linker = "See [the paper][p], [p][] and [P]. Also [[Paper]].\n\n\
                  [p]: ../wiki/My%20Paper.md#Results \"Paper\"\n\
                  [paper]: https://example.com\n";
    let (_temp_dir, manager) = setup_vault_with_files(&[
        ("wiki/My Paper.md", "# Paper\n"),
        ("wiki/Paper.md", "# Other\n"),
        ("notes/linker.md", linker),
    ])
    .await;
    let tools = BatchTools::new(manager.clone());

    let plan = tools
        .plan_move_with_links("wiki/My Paper.md", "archive/My Study.md", None, "move")
        .await
        .unwrap();

    assert_eq!(
        planned_content(&plan, "notes/linker.md").as_deref(),
        Some(
            "See [the paper][p], [p][] and [P]. Also [[Paper]].\n\n\
             [p]: ../archive/My%20Study.md#Results \"Paper\"\n\
             [paper]: https://example.com\n"
        )
    );
}

/// Two notes share a basename. Moving one rewrites only the links the graph
/// resolves to it, never a link that names the other one.
#[tokio::test]
async fn test_plan_move_does_not_touch_links_to_a_same_named_note() {
    let (_temp_dir, manager) = setup_vault_with_files(&[
        ("a/Note.md", "# A\n"),
        ("b/Note.md", "# B\n"),
        ("linker.md", "[[a/Note]] and [[b/Note]]\n"),
    ])
    .await;
    let tools = BatchTools::new(manager.clone());

    let plan = tools
        .plan_move_with_links("b/Note.md", "c/Other.md", None, "move")
        .await
        .unwrap();

    assert_eq!(
        planned_content(&plan, "linker.md").as_deref(),
        Some("[[a/Note]] and [[c/Other]]\n")
    );
}

/// Byte offsets from the parser stay correct after multi-byte text, and a
/// wikilink inside code is not a link at all.
#[tokio::test]
async fn test_plan_move_rewrites_after_multibyte_text_and_skips_code() {
    let linker = "Café · 日本語 [[old]] `[[old]]`\n```\n[[old]]\n```\n";
    let (_temp_dir, manager) =
        setup_vault_with_files(&[("old.md", "# Old\n"), ("linker.md", linker)]).await;
    let tools = BatchTools::new(manager.clone());

    let plan = tools
        .plan_move_with_links("old.md", "new.md", None, "rename")
        .await
        .unwrap();

    assert_eq!(
        planned_content(&plan, "linker.md").as_deref(),
        Some("Café · 日本語 [[new]] `[[old]]`\n```\n[[old]]\n```\n")
    );
}

/// The stale-link wrap on delete follows the same resolution: case-folded
/// links are wrapped, and so are alias links, which die with the note.
#[tokio::test]
async fn test_plan_delete_wraps_case_folded_and_alias_links() {
    let (_temp_dir, manager) = setup_vault_with_files(&[
        ("Doomed.md", "---\naliases: [Gone]\n---\n# Doomed\n"),
        ("linker.md", "see [[doomed]], [[Gone]] and [[other]]\n"),
        ("other.md", "# Other\n"),
    ])
    .await;
    let tools = BatchTools::new(manager.clone());

    let plan = tools
        .plan_delete_with_stale_links("Doomed.md", None, "delete")
        .await
        .unwrap();

    assert_eq!(
        planned_content(&plan, "linker.md").as_deref(),
        Some("see ~~[[doomed]]~~, ~~[[Gone]]~~ and [[other]]\n")
    );
}

/// A batch path through a symlinked folder stays in the vault: `linked/..`
/// is the vault root, never the folder the link points into.
#[cfg(unix)]
#[tokio::test]
async fn batch_paths_through_a_symlinked_folder_stay_in_the_vault() {
    let outside = TempDir::new().unwrap();
    std::fs::create_dir_all(outside.path().join("deep/nested")).unwrap();
    let (temp_dir, manager) = setup_test_vault().await;
    std::os::unix::fs::symlink(outside.path().join("deep"), temp_dir.path().join("linked"))
        .unwrap();
    let tools = BatchTools::new(manager.clone());

    for path in ["linked/../escaped.md", "linked/nested/../../climbed.md"] {
        let ops = vec![BatchOperation::WriteNote {
            path: path.to_string(),
            content: "pwned".to_string(),
            expected_hash: None,
        }];
        let _ = tools.batch_execute(ops, "escape").await;
    }

    for name in ["escaped.md", "climbed.md"] {
        assert!(!outside.path().join(name).exists(), "{name} escaped");
        assert!(
            !outside.path().join("deep").join(name).exists(),
            "{name} escaped"
        );
    }
    assert!(temp_dir.path().join("escaped.md").is_file());
    assert!(temp_dir.path().join("climbed.md").is_file());
}

// ==================== A note named another way ====================

/// Whether the filesystem under `dir` finds a name whatever its case, as the
/// default macOS and Windows ones do.
fn folds_case(dir: &std::path::Path) -> bool {
    std::fs::write(dir.join("CaseProbe.tmp"), b"x").unwrap();
    let folds = dir.join("caseprobe.tmp").exists();
    std::fs::remove_file(dir.join("CaseProbe.tmp")).unwrap();
    folds
}

fn edit_note(path: &str, search: &str, replace: &str) -> BatchOperation {
    BatchOperation::EditNote {
        path: path.into(),
        edits: format!("<<<<<<< SEARCH\n{search}\n=======\n{replace}\n>>>>>>> REPLACE"),
        expected_hash: None,
    }
}

/// Each operation is planned from the note as it is before the batch, so two
/// on one note must be refused. The check compared the paths as written, and
/// `n.md` and `./n.md` both ran: the second replaced the first's edit and the
/// batch reported both applied.
#[tokio::test]
async fn test_two_operations_on_one_note_under_two_spellings_collide() {
    const TASKS: &str = "- [ ] first\n- [ ] second\n";
    let (temp_dir, manager) = setup_vault_with_files(&[("sub/n.md", TASKS)]).await;
    let mut second_spellings = vec!["./sub/n.md", "sub/../sub/n.md"];
    if folds_case(temp_dir.path()) {
        second_spellings.push("Sub/N.md");
    }

    for spelling in second_spellings {
        let result = BatchTools::new(manager.clone())
            .batch_execute(
                vec![
                    edit_note("sub/n.md", "- [ ] first", "- [x] first"),
                    edit_note(spelling, "- [ ] second", "- [x] second"),
                ],
                "batch",
            )
            .await
            .unwrap();

        assert!(!result.success, "{spelling} was not seen as sub/n.md");
        assert!(
            result.errors[0].contains("intra-batch path collision"),
            "{:?}",
            result.errors
        );
        assert_eq!(
            std::fs::read_to_string(temp_dir.path().join("sub/n.md")).unwrap(),
            TASKS
        );
    }
}

/// Two notes that don't exist yet and differ only by case are one file on a
/// filesystem that folds names: the second create would replace the first.
#[tokio::test]
async fn test_two_creates_that_would_be_one_file_collide() {
    let (temp_dir, manager) = setup_test_vault().await;
    if !folds_case(temp_dir.path()) {
        return;
    }
    let create = |path: &str, content: &str| BatchOperation::CreateNote {
        path: path.into(),
        content: content.into(),
        force: None,
    };

    let result = BatchTools::new(manager)
        .batch_execute(
            vec![create("Topic.md", "first"), create("topic.md", "second")],
            "batch",
        )
        .await
        .unwrap();

    assert!(!result.success);
    assert!(!temp_dir.path().join("Topic.md").exists());
}

/// A batch delete refuses by default when other notes link to the note. Named
/// in another case, the note's backlinks were not found and it was deleted.
#[tokio::test]
async fn test_batch_delete_by_another_case_is_refused_over_backlinks() {
    let (temp_dir, manager) =
        setup_vault_with_files(&[("notes/old.md", "# Old\n"), ("index.md", "See [[old]].\n")])
            .await;
    if !folds_case(temp_dir.path()) {
        return;
    }

    let result = BatchTools::new(manager)
        .batch_execute(
            vec![BatchOperation::DeleteNote {
                path: "Notes/Old.md".into(),
                expected_hash: None,
                on_backlinks: None,
            }],
            "batch",
        )
        .await
        .unwrap();

    assert!(!result.success);
    assert!(result.errors[0].contains("index.md"), "{:?}", result.errors);
    assert!(temp_dir.path().join("notes/old.md").exists());
}

/// A delete that strikes the links through, by a `..` path and by another
/// case: the links are marked either way.
#[tokio::test]
async fn test_delete_with_stale_links_by_another_spelling_marks_the_links() {
    let files = [("notes/old.md", "# Old\n"), ("index.md", "See [[old]].\n")];
    let mut spellings = vec!["notes/../notes/old.md"];
    if folds_case(TempDir::new().unwrap().path()) {
        spellings.push("Notes/Old.md");
    }

    for spelling in spellings {
        let (temp_dir, manager) = setup_vault_with_files(&files).await;
        let updated = BatchTools::new(manager)
            .delete_file_with_link_rewrite_to_stale(spelling, None, "delete")
            .await
            .unwrap();

        assert_eq!(updated, ["index.md"], "{spelling}");
        assert_eq!(
            std::fs::read_to_string(temp_dir.path().join("index.md")).unwrap(),
            "See ~~[[old]]~~.\n"
        );
        assert!(!temp_dir.path().join("notes/old.md").exists());
    }
}

// ==================== A batch holds each note to what it read ====================

/// One of each operation that changes a note in place, on `n.md`, with no
/// `expected_hash`.
fn in_place_operations() -> Vec<BatchOperation> {
    let mut frontmatter = HashMap::new();
    frontmatter.insert("status".to_string(), serde_json::json!("done"));
    vec![
        edit_note("n.md", "status: draft", "status: done"),
        BatchOperation::UpdateFrontmatter {
            path: "n.md".into(),
            frontmatter,
            merge: None,
            expected_hash: None,
        },
        BatchOperation::ManageTags {
            path: "n.md".into(),
            operation: "add".into(),
            tags: vec!["reviewed".into()],
            expected_hash: None,
        },
        BatchOperation::UpdateLinks {
            file: "n.md".into(),
            old_target: "Plan".into(),
            new_target: "Roadmap".into(),
            expected_hash: None,
        },
    ]
}

const DRAFT: &str = "---\nstatus: draft\n---\n\nSee [[Plan]].\n";

/// A batch plans every operation, then applies the plan. A change saved to a
/// note in between (in Obsidian, by another tool call) used to be overwritten
/// by content computed from the older text, because an operation without an
/// `expected_hash` put no guard on its note. Each one now holds the note to
/// the content it read, as `edit_note` does on its own.
#[tokio::test]
async fn test_batch_in_place_operations_do_not_overwrite_a_later_save() {
    for operation in in_place_operations() {
        let (temp_dir, manager) = setup_vault_with_files(&[("n.md", DRAFT)]).await;
        let note = temp_dir.path().join("n.md");
        let tools = BatchTools::new(manager.clone());

        let plan = tools.plan(std::slice::from_ref(&operation)).await.unwrap();
        assert_eq!(
            plan.preconditions,
            [(
                "n.md".to_string(),
                Precondition::ExpectBlob(manager.hash_bytes(DRAFT.as_bytes()).unwrap())
            )],
            "{operation:?}"
        );

        let saved = format!("{DRAFT}\nSaved from Obsidian.\n");
        std::fs::write(&note, &saved).unwrap();
        let refused = manager.apply_changes(&plan).await.unwrap_err();

        assert!(
            matches!(refused, turbovault_core::Error::ConcurrencyError { .. }),
            "{operation:?}: {refused}"
        );
        assert_eq!(std::fs::read_to_string(&note).unwrap(), saved);
    }
}

/// An `expected_hash` that isn't the hash of the note as the batch finds it
/// is refused while the batch is planned, naming the note.
#[tokio::test]
async fn test_batch_in_place_operation_with_a_stale_hash_is_refused() {
    let (temp_dir, manager) = setup_vault_with_files(&[("n.md", DRAFT)]).await;
    let stale = manager.hash_bytes(b"an older version").unwrap();

    let result = BatchTools::new(manager)
        .batch_execute(
            vec![BatchOperation::EditNote {
                path: "n.md".into(),
                edits: "<<<<<<< SEARCH\nstatus: draft\n=======\nstatus: done\n>>>>>>> REPLACE"
                    .into(),
                expected_hash: Some(stale),
            }],
            "batch",
        )
        .await
        .unwrap();

    assert!(!result.success);
    assert!(result.errors[0].contains("n.md"), "{:?}", result.errors);
    assert_eq!(
        std::fs::read_to_string(temp_dir.path().join("n.md")).unwrap(),
        DRAFT
    );
}

fn rename_only(from: &str, to: &str) -> BatchOperation {
    BatchOperation::MoveNote {
        from: from.into(),
        to: to.into(),
        expected_hash: None,
        dest_expected_hash: None,
        update_backlinks: Some(false),
    }
}

/// A batch move without link updates was planned as "remove the source, then
/// write the destination", from content read while planning and with no
/// guard on the source. It is one rename, held to the content read.
#[tokio::test]
async fn test_batch_rename_only_move_is_one_guarded_rename() {
    let (temp_dir, manager) = setup_vault_with_files(&[("a.md", "v1\n")]).await;
    let tools = BatchTools::new(manager.clone());

    let plan = tools.plan(&[rename_only("a.md", "b.md")]).await.unwrap();
    assert_eq!(
        plan.changes,
        [Change::Rename {
            from: "a.md".into(),
            to: "b.md".into()
        }]
    );
    assert_eq!(
        plan.preconditions,
        [
            (
                "a.md".to_string(),
                Precondition::ExpectBlob(manager.hash_bytes(b"v1\n").unwrap())
            ),
            ("b.md".to_string(), Precondition::ExpectAbsent),
        ]
    );

    // Saved after the plan was built: the move is refused, not applied with
    // the older text.
    std::fs::write(temp_dir.path().join("a.md"), "v1\n\nSaved from Obsidian.\n").unwrap();
    assert!(manager.apply_changes(&plan).await.is_err());
    assert_eq!(
        std::fs::read_to_string(temp_dir.path().join("a.md")).unwrap(),
        "v1\n\nSaved from Obsidian.\n"
    );
    assert!(!temp_dir.path().join("b.md").exists());
}

/// A rename-only batch move into a folder that can't be written used to
/// remove the source and then fail to write the destination, leaving the
/// note at neither path.
#[cfg(unix)]
#[tokio::test]
async fn test_failed_batch_rename_only_move_keeps_the_note() {
    let (temp_dir, manager) =
        setup_vault_with_files(&[("a.md", "the only copy\n"), ("archive/keep.md", "")]).await;
    let locked = temp_dir.path().join("archive");
    if !lock_dir(&locked) {
        return;
    }

    let result = BatchTools::new(manager)
        .batch_execute(vec![rename_only("a.md", "archive/a.md")], "batch")
        .await
        .unwrap();
    unlock_dir(&locked);

    assert!(!result.success);
    assert_eq!(
        std::fs::read_to_string(temp_dir.path().join("a.md")).unwrap(),
        "the only copy\n"
    );
}

/// `WriteNote` follows `write_note`: with no `expected_hash` it only creates,
/// and replacing a note takes the note's hash, or `blind`.
#[tokio::test]
async fn test_batch_write_note_needs_a_hash_to_replace_a_note() {
    let (temp_dir, manager) = setup_test_vault().await;
    let tools = BatchTools::new(manager.clone());
    let existing = temp_dir.path().join("existing.md");
    let original = std::fs::read_to_string(&existing).unwrap();
    let write = |path: &str, content: &str, expected_hash: Option<String>| {
        tools.batch_execute(
            vec![BatchOperation::WriteNote {
                path: path.into(),
                content: content.into(),
                expected_hash,
            }],
            "batch",
        )
    };

    let refused = write("existing.md", "replaced", None).await.unwrap();
    assert!(!refused.success);
    assert!(
        refused.errors[0].contains("expected_hash"),
        "{:?}",
        refused.errors
    );
    assert_eq!(std::fs::read_to_string(&existing).unwrap(), original);

    let created = write("fresh.md", "new", None).await.unwrap();
    assert!(created.success, "{:?}", created.errors);

    let hash = manager.hash_bytes(original.as_bytes()).unwrap();
    let replaced = write("existing.md", "second", Some(hash)).await.unwrap();
    assert!(replaced.success, "{:?}", replaced.errors);
    let blind = write("existing.md", "third", Some("blind".into()))
        .await
        .unwrap();
    assert!(blind.success, "{:?}", blind.errors);
    assert_eq!(std::fs::read_to_string(&existing).unwrap(), "third");
}

/// `CreateNote` creates. `force: true` used to make it a blind write over
/// whatever was there; replacing a note is `WriteNote`'s, with a hash.
#[tokio::test]
async fn test_batch_create_note_never_replaces_a_note() {
    let (temp_dir, manager) = setup_test_vault().await;
    let existing = temp_dir.path().join("existing.md");
    let original = std::fs::read_to_string(&existing).unwrap();

    for force in [None, Some(true)] {
        let result = BatchTools::new(manager.clone())
            .batch_execute(
                vec![BatchOperation::CreateNote {
                    path: "existing.md".into(),
                    content: "replaced".into(),
                    force,
                }],
                "batch",
            )
            .await
            .unwrap();

        assert!(!result.success, "force: {force:?}");
        assert!(
            result.errors[0].contains("WriteNote"),
            "{:?}",
            result.errors
        );
        assert_eq!(std::fs::read_to_string(&existing).unwrap(), original);
    }
}

// ==================== UpdateLinks ====================

/// `UpdateLinks` re-points the links to one target at another. It was a text
/// replace over the whole note, so re-pointing `Plan` at `Roadmap` also
/// rewrote the title, a heading, the prose, a code block and the link to
/// `Planning Poker`.
#[tokio::test]
async fn test_batch_update_links_changes_links_only() {
    let note = "\
---
title: Planning notes
---
# Planning

See [[Plan]], [[Plan|the plan]] and [the plan](Plan.md#Goals). The Plan is due Friday.
A different note: [[Planning Poker]].

```sh
cp Plan.md backup/
```
";
    let (temp_dir, manager) = setup_vault_with_files(&[
        ("n.md", note),
        ("Plan.md", "# Plan\n"),
        ("Planning Poker.md", "# Poker\n"),
    ])
    .await;

    let result = BatchTools::new(manager)
        .batch_execute(
            vec![BatchOperation::UpdateLinks {
                file: "n.md".into(),
                old_target: "Plan".into(),
                new_target: "Roadmap".into(),
                expected_hash: None,
            }],
            "batch",
        )
        .await
        .unwrap();

    assert!(result.success, "{:?}", result.errors);
    let expected = note
        .replace("[[Plan]]", "[[Roadmap]]")
        .replace("[[Plan|the plan]]", "[[Roadmap|the plan]]")
        .replace("(Plan.md#Goals)", "(Roadmap.md#Goals)");
    assert_eq!(
        std::fs::read_to_string(temp_dir.path().join("n.md")).unwrap(),
        expected
    );
}

/// A vault holding `files` on the Git backend, with one commit of them.
async fn setup_git_vault_with_files(files: &[(&str, &str)]) -> (TempDir, Arc<VaultManager>) {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let root = temp_dir.path();
    for (path, content) in files {
        std::fs::write(root.join(path), content).unwrap();
    }
    let mut options = git2::RepositoryInitOptions::new();
    options.initial_head("main").unwrap();
    let repo = git2::Repository::init_opts(root, &options).unwrap();
    let mut index = repo.index().unwrap();
    index
        .add_all(["*"], git2::IndexAddOption::DEFAULT, None)
        .unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let author = git2::Signature::now("Test", "test@example.com").unwrap();
    repo.commit(Some("HEAD"), &author, &author, "seed", &tree, &[])
        .unwrap();

    let mut config = ConfigProfile::Development.create_config();
    config.vaults.push(
        VaultConfig::builder("test", root)
            .write_backend(turbovault_core::config::WriteBackend::Git)
            .build()
            .unwrap(),
    );
    let manager = VaultManager::new(config).unwrap();
    manager.initialize().await.unwrap();
    (temp_dir, Arc::new(manager))
}

/// A batch whose plan is refused when it applies, with nothing written,
/// says which operation stopped it and names the path. It used to report
/// `failed_at: None` and an error with no path in it.
#[tokio::test]
async fn test_a_batch_refused_at_apply_names_the_operation_and_path() {
    for git in [false, true] {
        let files = [("keep.md", "# Keep\n")];
        let (temp_dir, manager) = if git {
            setup_git_vault_with_files(&files).await
        } else {
            setup_vault_with_files(&files).await
        };
        // A well-formed hash of other content: the delete's guard fails when
        // the plan applies, not while it is built.
        let stale = if git { "0".repeat(40) } else { "0".repeat(64) };
        let report = BatchTools::new(manager)
            .batch_execute_report(
                &[
                    BatchOperation::CreateNote {
                        path: "new.md".into(),
                        content: "# New\n".into(),
                        force: None,
                    },
                    BatchOperation::DeleteNote {
                        path: "keep.md".into(),
                        expected_hash: Some(stale),
                        on_backlinks: Some("force".into()),
                    },
                ],
                "batch",
            )
            .await
            .unwrap();

        assert!(!report.success, "git={git}");
        assert_eq!(report.executed, 0, "git={git}");
        assert_eq!(report.failed_at, Some(1), "git={git}: {:?}", report.errors);
        assert!(!report.partial, "git={git}");
        assert!(
            report.errors[0].contains("keep.md"),
            "git={git}: {:?}",
            report.errors
        );
        // Only the operation that ran is recorded: the create never landed.
        assert_eq!(report.records.len(), 1, "git={git}");
        assert_eq!(report.records[0].operation_index, 1, "git={git}");
        assert_eq!(
            report.records[0].status,
            turbovault_tools::OperationStatus::Failed
        );
        assert!(!temp_dir.path().join("new.md").exists(), "git={git}");
        assert!(temp_dir.path().join("keep.md").exists(), "git={git}");
    }
}
