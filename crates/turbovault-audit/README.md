# turbovault-audit

[![Crates.io](https://img.shields.io/crates/v/turbovault-audit.svg)](https://crates.io/crates/turbovault-audit)
[![Docs.rs](https://docs.rs/turbovault-audit/badge.svg)](https://docs.rs/turbovault-audit)
[![License](https://img.shields.io/crates/l/turbovault-audit.svg)](https://github.com/epistates/turbovault/blob/main/LICENSE)

Operation audit trail, snapshot storage, and rollback for TurboVault.

Records what changed a vault, keeps enough of the prior content to undo it, and
performs the undo. State lives under the vault's `.turbovault/` directory, which
the note APIs refuse to read or write, so an audit trail cannot be edited
through the same surface that produced it.

## What it provides

- **`AuditLog`** appends an `AuditEntry` per changed path: the operation type,
  the path, a timestamp, content hashes, an optional `context` (the tool,
  request, client, user and session that made the change) and an open `metadata`
  field. Each entry stores the hash of the one before it, appends are fsynced
  under a file lock, and `verify` checks the chain. Query it with
  `AuditFilter`, or summarise with `AuditStats`.
- **`SnapshotStore`** keeps the pre-change bytes for a path, text or not,
  content-addressed, so a rollback has something to restore. A snapshot is
  written to a temporary name, synced and renamed into place, and checked
  against its id whenever it is stored again or read, so one cut short by a
  crash is rewritten or refused, never restored. Retention by count or age is
  optional (`SnapshotRetention` in turbovault-core; the default keeps
  everything); a store applies it with its first new snapshot and then every
  32 or hourly, and `prune` applies it on demand.
- **`RollbackEngine`** turns an entry back into a write. `plan_undo` and
  `plan_entry` give an `UndoPlan` of `UndoStep`s for every operation type: a
  create is undone by removing the note, an update or delete by restoring it,
  a move by moving the note back (and restoring a note the move replaced), a
  rollback by restoring what it replaced. They refuse when the note changed
  since the operation, unless forced, so a rollback never silently discards a
  later edit; the result records the content it replaced, so a rollback can
  itself be rolled back. `RollbackPreview` answers what a rollback would do
  without doing it. `plan` is the older text-only form, without moves.
- **Transactions.** Every entry one plan records (a write, a batch, a
  rollback) carries the plan's `transaction_id`, and `AuditLog::transaction`
  returns them, so a whole batch is shown and undone at once.

## Provenance is advisory

`AuditEntry::metadata` carries whatever the writer put in a `ChangePlan`. It is
useful for attributing a change and for loop prevention in an agent that watches
the vault it writes to. It is **not** an authentication boundary: nothing
verifies the claim, and a change made outside the process carries no metadata at
all. Do not make a trust decision on it.

## Where entries come from

Callers do not usually construct entries. Every mutation in TurboVault flows
through one write chokepoint, and the direct substrate records the audit entry
there, so a new write path inherits the trail without opting in. A move that
replaces a note records the replaced note as an update of the destination, in
the move's transaction. On the Git backend the commit history is the record
instead, and the server's undo tools read it (turbovault-git's
`VaultRepo::history`).
