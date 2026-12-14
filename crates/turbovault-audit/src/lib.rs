//! # TurboVault Audit
//!
//! Operation audit trail, content snapshots, and rollback for TurboVault vaults.
//!
//! Provides:
//! - **AuditLog**: Append-only JSONL operation log (CREATE, UPDATE, DELETE, MOVE, ROLLBACK)
//! - **SnapshotStore**: Content-addressed storage for note snapshots (SHA-256 dedup)
//! - **RollbackEngine**: Point-in-time rollback with dry-run preview

#![warn(missing_docs, unreachable_pub)]

pub mod log;
pub mod rollback;
pub mod snapshot;

pub use log::{
    AuditContext, AuditEntry, AuditFilter, AuditLog, AuditStats, ChainStatus, ChainVerification,
    OperationType, default_anchor_path,
};
pub use rollback::{
    RollbackEngine, RollbackPlan, RollbackPreview, RollbackResult, UndoPlan, UndoStep,
    is_replaced_by_move,
};
pub use snapshot::{DEFAULT_READ_LIMIT, SnapshotStore};
