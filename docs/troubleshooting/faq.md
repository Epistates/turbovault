# FAQ

**Do I need Obsidian installed?**
No. A vault is a folder of Markdown files; TurboVault works on the folder directly. Obsidian can stay open on it at the same time, and TurboVault picks up its edits.

**Will it change my notes without asking?**
Only through write tools, and every write that replaces a note is held to the hash from the agent's last read, so it can't overwrite an edit you made since. Deleting a note, replacing one (a move onto it, a blind write, a regenerated index), a rollback that deletes a note or discards later changes, a batch that does any of these, and adding a vault ask you to confirm when your client supports it. For no writes at all, run with `--profile read-only`, or set `allowed_operations: read` on a vault.

**Can I undo a change?**
Yes. `audit_log` lists the changes, newest first, and `rollback_note` undoes one: it puts a note back as it was before, moves a moved note back, or removes a note that was created. `rollback_preview` shows what it would do first. A batch, or a write that changed several notes (a move and the links it rewrote), is undone in one step by passing its `transaction_id` (batch_execute returns it, and every audit entry carries it). A rollback refuses when a note changed since, so it never quietly discards a later edit; pass `force` to roll back anyway. A rollback is recorded too, so it can be undone.

On a plain-folder vault the changes are TurboVault's audit trail under `.turbovault/`. On a Git-backed vault they are the commits on the vault's branch, an operation id is a commit id, and a rollback is a new commit, so the same tools work without a shell.

**Why was my write refused on a Git-backed vault?**
A note you edited, or created, and haven't committed is never written over by a write that hasn't seen your change. The refusal names the hash `read_note` returns for the note now; an agent that reads the note again (and so sees your text) can write with that hash, and then your change is committed first, on its own, as "Outside edit to <note>", before the agent's. A change you staged with `git add` refuses every write until you commit or unstage it. A vault whose `git.branch` names another branch than the one checked out refuses writes too, and says which to check out.

**Does it work with Obsidian Sync, iCloud, Dropbox or Syncthing?**
Yes. TurboVault writes ordinary files, and it notices edits arriving through a sync client the same way it notices edits made in Obsidian.

**How do I use several vaults?**
List them in `~/.turbovault/config.yaml`, or let the agent register them with `add_vault`. Each call can name its vault with the `vault` argument. See [Multiple vaults](../configuration/multi-vault.md).

**How big a vault can it handle?**
It's measured at 10,000, 50,000 and 100,000 notes; at 50,000, startup takes about 2.5 s and most reads a few milliseconds.

**Can I use it without Claude?**
Yes, with any MCP client, over stdio or (with authentication) HTTP. The crates can also be used directly from Rust.

**Does it support plugins?**
Compiled-in ones. The `vector_search` plugin ships in the prebuilt binaries and is enabled with `--plugins vector_search`. See [Plugins](../development/plugins.md).

**I upgraded from 3.x and a tool is gone.**
4.0 merged 79 tools into 52. [The migration guide](../migration/4.0.md) maps every old tool to its replacement.

**Where do I report a bug?**
<https://github.com/epistates/turbovault/issues>. Security problems go through [private reporting](../../SECURITY.md).
