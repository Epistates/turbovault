//! `manage_tags` adapter — an in-place op (design doc §4 default: `ExpectExists`,
//! dirty-gated). Single-path → [`Op`] mold; a sibling of `edit_note` /
//! `update_frontmatter`.
//!
//! `invoke` passes the [`Precondition`] straight to the tools-layer surface, which
//! takes one since the qae.9.1 cutover. On git a dirty path refuses unless the
//! caller proves its current bytes (`Workdir`), when an unstaged outside edit is
//! committed first and the tag edit goes ahead (`dirty-tree-policy.md`).

use crate::harness::backend::{
    Backend, BatchWorld, Layer, MSG, ToolsWorld, WireWorld, observe, observe_outcome,
};
use crate::harness::op::{Case, Op, OpAdapterMeta, content_contains};
use crate::harness::outcome::{Observed, Outcome as O};
use crate::harness::precondition::{Precondition, PreconditionKind as P, sentinel};
use crate::harness::state::GitState as S;
use turbovault_tools::BatchOperation;
use turbovault_tools::MetadataTools;

const TAG: &str = "wss-tag";

#[derive(Clone, Copy)]
pub struct ManageTags;

impl OpAdapterMeta for ManageTags {
    fn name(&self) -> &'static str {
        "manage_tags"
    }

    fn cases(&self) -> &'static [Case] {
        CASES
    }

    fn ok_effect(&self, observed: &Observed) -> Result<(), String> {
        content_contains(observed, TAG)
    }
}

impl Op<ToolsWorld> for ManageTags {
    async fn invoke(&self, w: &ToolsWorld, rel: &str, pc: Precondition) -> Observed {
        let tags = [TAG.to_string()];
        let res = MetadataTools::new(w.vault().manager().clone())
            .manage_tags(rel, "add", Some(&tags[..]), pc, MSG)
            .await
            .map(|_| ());
        observe(res, w.vault().read(rel))
    }
}

// Batch-layer invoker (qae.9.3): the tag add as a ONE-op `ManageTags` batch
// (`operation: "add"`, matching the standalone arm). `blob_token` carries
// `ExpectBlob`, else a bare op. Shares `CASES`.
impl Op<BatchWorld> for ManageTags {
    async fn invoke(&self, w: &BatchWorld, rel: &str, pc: Precondition) -> Observed {
        let op = BatchOperation::ManageTags {
            path: rel.to_string(),
            operation: "add".to_string(),
            tags: vec![TAG.to_string()],
            expected_hash: BatchWorld::blob_token(&pc),
        };
        observe(w.apply_op(op).await, w.vault().read(rel))
    }
}

// Wire-layer invoker (nbl.12): the real `manage_tags` MCP handler in-process
// (`operation: "add"`). Like update_frontmatter, the handler has NO `expected_hash`
// wire param yet, so the sentinel is aspirational (ignored until the wire-decode
// commit). Shares `CASES` + `ok_check`.
impl Op<WireWorld> for ManageTags {
    async fn invoke(&self, w: &WireWorld, rel: &str, pc: Precondition) -> Observed {
        let params = serde_json::json!({
            "path": rel,
            "operation": "add",
            "tags": [TAG],
            "expected_hash": sentinel(&pc),
        });
        observe_outcome(
            w.call_tool("manage_tags", params).await,
            w.vault().read(rel),
        )
    }
}

/// The **full** `manage_tags` matrix — same in-place shape and desired outcomes as
/// `edit_note` / `update_frontmatter`. The `e---u`/Untracked cells split the two backends with
/// DIFFERENT `expected`: on git a dirty untracked tree refuses, on direct the file
/// is merely present so `ExpectExists` is satisfied. Both values come from the CSV's
/// `backend` column and `just wss-audit` enforces them.
const CASES: &[Case] = &[
    // ── ExpectExists (in-place default, dirty-gated) ─────────────────────────
    Case::new(P::Exists, S::Absent, O::NoFile),
    Case::new(P::Exists, S::CleanCommitted, O::Ok),
    Case::new(P::Exists, S::CommittedStaged, O::ConcurrencyError),
    Case::new(P::Exists, S::CommittedUnstaged, O::ConcurrencyError),
    Case::new(P::Exists, S::CommittedStagedUnstaged, O::ConcurrencyError),
    Case::new(P::Exists, S::NewStaged, O::ConcurrencyError),
    Case::new(P::Exists, S::IntentToAdd, O::ConcurrencyError),
    Case::new(P::Exists, S::NewStagedUnstaged, O::ConcurrencyError),
    // DIFFERENT `expected` per backend, straight from the CSV's `backend` column:
    // on git `e---u` is a dirty untracked tree, so the tag edit refuses; on direct it
    // is merely a present file (direct is git-blind), so `ExpectExists` is satisfied
    // and the tag edit proceeds. Not a backend lag — do not unify them.
    Case::new(P::Exists, S::Untracked, O::ConcurrencyError).on(Backend::Git),
    Case::new(P::Exists, S::Untracked, O::Ok).on(Backend::Direct),
    // ── ExpectBlob(HEAD) — defined iff committed ─────────────────────────────
    Case::new(P::Head, S::CleanCommitted, O::Ok),
    Case::new(P::Head, S::CommittedStaged, O::ConcurrencyError),
    Case::new(P::Head, S::CommittedUnstaged, O::ConcurrencyError),
    Case::new(P::Head, S::CommittedStagedUnstaged, O::ConcurrencyError),
    // ── ExpectBlob(INDEX) — defined iff staged ───────────────────────────────
    Case::new(P::Index, S::CommittedStaged, O::ConcurrencyError),
    Case::new(P::Index, S::CommittedStagedUnstaged, O::ConcurrencyError),
    Case::new(P::Index, S::NewStaged, O::ConcurrencyError),
    Case::new(P::Index, S::NewStagedUnstaged, O::ConcurrencyError),
    // ── ExpectBlob(WORKDIR) — proving on-disk bytes; SKIP where == HEAD/INDEX ─
    Case::new(P::Workdir, S::CommittedUnstaged, O::Ok),
    Case::new(P::Workdir, S::CommittedStagedUnstaged, O::ConcurrencyError),
    Case::new(P::Workdir, S::IntentToAdd, O::ConcurrencyError),
    Case::new(P::Workdir, S::NewStagedUnstaged, O::ConcurrencyError),
    Case::new(P::Workdir, S::Untracked, O::Ok).on(Backend::Git),
    Case::new(P::Workdir, S::Untracked, O::Ok).on(Backend::Direct),
    // ── ExpectBlob(WRONG) → refuse everywhere; NoFile on absent ──────────────
    Case::new(P::Wrong, S::Absent, O::NoFile),
    Case::new(P::Wrong, S::CleanCommitted, O::ConcurrencyError),
    Case::new(P::Wrong, S::CommittedStaged, O::ConcurrencyError),
    Case::new(P::Wrong, S::CommittedUnstaged, O::ConcurrencyError),
    Case::new(P::Wrong, S::CommittedStagedUnstaged, O::ConcurrencyError),
    Case::new(P::Wrong, S::NewStaged, O::ConcurrencyError),
    Case::new(P::Wrong, S::IntentToAdd, O::ConcurrencyError),
    Case::new(P::Wrong, S::NewStagedUnstaged, O::ConcurrencyError),
    Case::new(P::Wrong, S::Untracked, O::ConcurrencyError).on(Backend::Git),
    Case::new(P::Wrong, S::Untracked, O::ConcurrencyError).on(Backend::Direct),
];
