//! `update_frontmatter` adapter — an in-place op (design doc §4 default:
//! `ExpectExists`, dirty-gated). Single-path → [`Op`] mold.
//!
//! `invoke` passes the [`Precondition`] straight to the tools-layer surface, which
//! takes one since the qae.9.1 cutover. On git a dirty path refuses unless the
//! caller proves its current bytes (`Workdir`), when an unstaged outside edit is
//! committed first and the update goes ahead (`dirty-tree-policy.md`).

use std::collections::HashMap;

use crate::harness::backend::{
    Backend, BatchWorld, Layer, MSG, ToolsWorld, WireWorld, observe, observe_outcome,
};
use crate::harness::op::{Case, Op, OpAdapterMeta, content_contains};
use crate::harness::outcome::{Observed, Outcome as O};
use crate::harness::precondition::{Precondition, PreconditionKind as P, sentinel};
use crate::harness::state::GitState as S;
use turbovault_tools::BatchOperation;
use turbovault_tools::MetadataTools;

const KEY: &str = "wss_touched";

#[derive(Clone, Copy)]
pub struct UpdateFrontmatter;

impl OpAdapterMeta for UpdateFrontmatter {
    fn name(&self) -> &'static str {
        "update_frontmatter"
    }

    fn cases(&self) -> &'static [Case] {
        CASES
    }

    fn ok_effect(&self, observed: &Observed) -> Result<(), String> {
        content_contains(observed, KEY)
    }
}

impl Op<ToolsWorld> for UpdateFrontmatter {
    async fn invoke(&self, w: &ToolsWorld, rel: &str, pc: Precondition) -> Observed {
        let mut fm = serde_json::Map::new();
        fm.insert(KEY.to_string(), serde_json::json!(true));
        let res = MetadataTools::new(w.vault().manager().clone())
            .update_frontmatter(rel, fm, true, pc, MSG)
            .await
            .map(|_| ());
        observe(res, w.vault().read(rel))
    }
}

// Batch-layer invoker (qae.9.3): the frontmatter update as a ONE-op
// `UpdateFrontmatter` batch (`merge: true`, matching the standalone arm).
// `blob_token` carries `ExpectBlob`, else a bare update. Shares `CASES`.
impl Op<BatchWorld> for UpdateFrontmatter {
    async fn invoke(&self, w: &BatchWorld, rel: &str, pc: Precondition) -> Observed {
        let fm = HashMap::from([(KEY.to_string(), serde_json::json!(true))]);
        let op = BatchOperation::UpdateFrontmatter {
            path: rel.to_string(),
            frontmatter: fm,
            merge: Some(true),
            expected_hash: BatchWorld::blob_token(&pc),
        };
        observe(w.apply_op(op).await, w.vault().read(rel))
    }
}

// Wire-layer invoker (nbl.12): the real `update_frontmatter` MCP handler
// in-process. The handler has NO `expected_hash` wire param yet (it hardcodes
// ExpectExists — "pre-cutover parity, M5.3"), so the sentinel is passed against
// the NEEDED wire API and is currently ignored → cells fail until the wire-decode
// commit adds the param + decodes it. Shares `CASES` + `ok_check`.
impl Op<WireWorld> for UpdateFrontmatter {
    async fn invoke(&self, w: &WireWorld, rel: &str, pc: Precondition) -> Observed {
        let mut fm = serde_json::Map::new();
        fm.insert(KEY.to_string(), serde_json::json!(true));
        let params = serde_json::json!({
            "path": rel,
            "frontmatter": fm,
            "merge": true,
            "expected_hash": sentinel(&pc),
        });
        observe_outcome(
            w.call_tool("update_frontmatter", params).await,
            w.vault().read(rel),
        )
    }
}

/// The **full** `update_frontmatter` matrix. In-place op → precondition axis
/// {Exists, Head, Index, Workdir, Wrong}; desired outcomes are identical to
/// `edit_note`'s, except `Exists` on an outside edit, which refuses here: the
/// update holds its write to `ExpectExists`, not to the bytes it read. The
/// `e---u`/Untracked `Exists` cells split the two backends with DIFFERENT
/// `expected`: on git a dirty untracked tree refuses, on direct the file is merely
/// present so `ExpectExists` is satisfied. Both values come from the CSV's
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
    // on git `e---u` is a dirty untracked tree, so the update refuses; on direct it
    // is merely a present file (direct is git-blind), so `ExpectExists` is satisfied
    // and the update proceeds. Not a backend lag — do not unify them.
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
