# MCP Tools Reference

TurboVault 4.0 serves 52 tools. At runtime `tools/list` is the authoritative catalog, with each tool's input schema, output schema and behavior annotations; [`tool_catalog.json`](../../crates/turbovault/src/tools/providers/tool_catalog.json) is the same catalog checked into the repository.

`tools/list` shows the core tools by default. Tools marked *(advanced)* are callable by name all the same, and listed with `--show-advanced-tools`. Every tool that works inside a vault takes an optional `vault` argument naming the registered vault to run against; without it, the active vault.

Coming from 3.x, [the 4.0 migration guide](../migration/4.0.md) maps every old tool name to its replacement.

## Notes (9)
- `get_vault_context`: Start here: vault status, health, the markdown dialect and the tools by task
- `read_note`: Note content (whole, or by lines and sections) with the hash for conflict detection
- `write_note`: Create, overwrite, append or prepend (auto-creates directories; refuses a path with no extension); returns the note's new hash
- `edit_note`: Surgical edits via SEARCH/REPLACE blocks; the text to change has to be in the note as given (whitespace aside), and a miss shows the closest passage instead of editing it; returns a unified diff and the note's new hash
- `delete_note`: Delete a note, refusing while other notes or canvases link to it unless asked to strike their links through or leave them broken, on every kind of vault; a note that is not there answers not found, so a retried delete that answers not found means it is already gone
- `move_note`: Rename or relocate a note, rewriting the wikilinks, embeds, Markdown links and canvas references that point at it on every kind of vault (one commit on a Git-backed vault); never replaces a note unless asked to
- `get_notes_info`: Existence, size, modified time, chosen frontmatter values, tags and hash for several notes at once
- `move_file` *(advanced)*: Move or rename any file, such as an image, a PDF or a canvas, rewriting the links and embeds that point at it; never replaces a file unless asked to
- `diff_notes` *(advanced)*: Unified diff between two notes, or between a note and an audited version

## Batch & Git Fanout (3)
- `batch_execute`: One all-or-nothing commit with `write_backend: git`; direct stays sequential. Each operation reports its type, path, status and the note's new hash
- `fanout` *(advanced)*: `begin`, `commit` or `abandon` an isolated Git worktree for long or parallel work
- `list_orphan_fanouts` *(advanced)*: Worktrees left behind by interrupted sessions

## Links & Graph (5)
- `get_links`: A note's backlinks (`incoming`, canvases included) or outgoing links
- `get_related_notes`: Multi-hop graph traversal
- `graph_report`: One list about the graph: `hubs`, `centrality`, `dead_ends`, `isolated_clusters`, `cycles` or `broken_links`
- `vault_health`: 0-100 health score with counts; `depth: full` adds dead-end and hub counts

`centrality` ranks notes by three measures, each from 0 to 1 and each reading a link as a connection in both directions. `betweenness` is the share of shortest paths between other notes that pass through the note, so a note joining two groups scores high and a note inside a tightly linked group scores 0. `closeness` is the share of other notes it can reach over its average distance to them. `eigenvector` is how well linked its neighbors are, scaled so the vault's top note has 1. `score` averages the three, each as a share of the vault's highest. Up to 2,000 notes the figures are exact. In a larger vault betweenness and closeness are estimated from a fixed sample of notes, the same on every call, and the result carries `sampled_notes` and a warning.

The health score starts at 100 and loses up to 30 points for the share of links that are broken (broken links over broken and resolved links together), 20 for the share of notes that are orphans, 15 for isolated clusters and 10 for dead ends. [Which note a link means](ofm.md#which-note-a-link-means) says what counts as broken.
- `explain_vault`: Holistic overview of structure, health, hubs and next actions

## Search & Similarity (6)
- `search`: BM25 search by keyword, narrowed by tags, frontmatter and folders, or `related_to` a note
- `find_similar`: Notes about a topic or like a given note, by TF-IDF meaning rather than exact words
- `query_metadata`: One frontmatter condition (`equals`, `contains`, `>`, `<`), with each match's frontmatter
- `find_duplicates` *(advanced)*: Near-duplicate pairs across the vault
- `compare_notes` *(advanced)*: How alike two notes are and how strongly the graph links them
- `suggest_links` *(advanced)*: Notes a note could link to, with reasons

## Frontmatter & Tags (4)
- `update_frontmatter`: Set, add or remove frontmatter keys in place (merge, where `null` removes a key, or replace); every other key keeps its text and comments
- `manage_tags`: Add or remove frontmatter tags, rewriting only the `tags` entry
- `inspect_frontmatter` *(advanced)*: Frontmatter as SQL columns (feature: `sql`)
- `query_frontmatter_sql` *(advanced)*: Read-only SQL over frontmatter, tags and links via GlueSQL (feature: `sql`)

## Canvases, Bases, Tasks & Periodic Notes (5)
- `read_canvas`: Read a `.canvas` (JSON Canvas 1.0): nodes, edges and the notes it points at
- `write_canvas`: Create or replace a canvas, validated against the spec and written the way Obsidian writes it
- `query_base`: Run a `.base` file's filters, formulas, sort, grouping and limit over the vault's notes
- `query_tasks`: Find tasks by status, due and scheduled dates, tag, folder, priority and text (Tasks plugin emoji and Dataview fields)
- `get_periodic_note`: Find or create the daily, weekly, monthly, quarterly or yearly note, using the vault's Daily notes or Periodic Notes settings

## Quality & Open Knowledge Format (8)
- `validate_vault`: Problems Obsidian would trip on (pre-1.9 `tags`/`aliases`, bad frontmatter, broken links), by note and severity, for one note or the vault; a vault-wide check also lists notes that couldn't be indexed
- `note_quality` *(advanced)*: Quality score for one note, or the vault-wide report
- `find_stale_notes` *(advanced)*: Notes not modified within a threshold of days
- `analyze_grounding` *(advanced)*: A note's claims and citations for an external judge, or the vault's uncited notes
- `okf_validate` *(advanced)*: Validate the vault as an [OKF](https://github.com/GoogleCloudPlatform/knowledge-catalog) v0.1 bundle; usable as a CI gate
- `generate_index` *(advanced)*: Generate or refresh `index.md` files for progressive disclosure (idempotent)
- `append_log_entry` *(advanced)*: Append a dated entry to a folder's `log.md` (OKF section 7)
- `visualize` *(advanced)*: Render the graph as a self-contained HTML file

## Templates & OFM (4)
- `list_templates`: Available templates with their fields, or one by `template_id`
- `create_from_template`: Render and write a templated note
- `find_notes_from_template` *(advanced)*: Notes created from a template
- `get_ofm_guide`: The Obsidian Flavored Markdown `quick_ref`, full `syntax` guide or an `example` note

## Vaults (4)
- `list_vaults`: Registered vaults and the active one; with `name`, that vault's full configuration
- `add_vault`: Register a vault folder at runtime, or `create: true` to create it first
- `set_active_vault`: The vault tools use when a call names none
- `remove_vault` *(advanced)*: Unregister a vault (its files are untouched)

## Audit & Export (4)
- `audit_log` *(advanced)*: Change log with operation ids, or `summary: true` for statistics and the hash-chain check
- `rollback_preview` *(advanced)*: What a rollback would change (read-only)
- `rollback_note` *(advanced)*: Undo a change by operation id (audited, itself undoable)
- `export` *(advanced)*: A `health`, `broken_links`, `stats` or `analysis` report as JSON or CSV

## Workflows

**Start without a vault.** With no vault registered, `get_vault_context` says so; `add_vault {name: "personal", path: "~/Documents/Vault"}` registers and indexes one, and it's remembered for the next session.

**Several vaults.** Register each with `add_vault` (or list them in the config file), then either `set_active_vault` or pass `vault` on each call: `search {query: "Q4 goals", vault: "work"}`.

**Maintenance.** `vault_health` for the score and counts, `graph_report {kind: "broken_links"}` and `{kind: "dead_ends"}` for the notes behind them, `validate_vault` for notes Obsidian would trip on, then fix with `edit_note`, `move_note` or one `batch_execute` (a single commit on a Git-backed vault), and check `vault_health` again.

**Discovery.** `graph_report {kind: "hubs"}` for the notes everything links to, `search` for keywords, `find_similar {path: "AI/ML.md"}` for notes about the same thing, `get_related_notes {path: "AI/ML.md", max_hops: 2}` to follow the links, and `suggest_links` for links a note is missing.

**Daily notes and tasks.** `get_periodic_note {period: "daily", create: true}` opens today's note where the vault's settings put it; `query_tasks {status: ["todo"], due_before: "2026-11-01"}` lists what's due.

## Performance

Measured with a release build over MCP stdio:

| Operation | 10k notes | 50k notes |
|---|---|---|
| `read_note` | 0.5 ms | 0.9 ms |
| `search` (warm) | 3.5-8 ms | 3.5 ms |
| `get_links` on a hub | 4 ms | 10 ms |
| `vault_health` | 1 ms | 16 ms |
| `explain_vault` | 30 ms | 179 ms |
| `write_note` | 14-31 ms | |
| `find_duplicates` | 4 ms | 88 ms |

The search index persists across restarts, so a new process re-indexes only notes that changed (258 ms at 50k notes).
