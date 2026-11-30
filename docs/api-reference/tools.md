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
- `diff_notes` *(advanced)*: Unified diff between two notes, or between a note and an audited version of the same note, with each rewritten line paired with its replacement

## Batch & Git Fanout (3)
- `batch_execute`: One all-or-nothing commit with `write_backend: git`; direct stays sequential. Each operation reports its type, path, status and the note's new hash
- `fanout` *(advanced)*: `begin`, `commit` or `abandon` an isolated Git worktree for long or parallel work
- `list_orphan_fanouts` *(advanced)*: Worktrees left behind by interrupted sessions

## Links & Graph (5)
- `get_links`: A note's backlinks (`incoming`, canvases included) or outgoing links
- `get_related_notes`: Multi-hop graph traversal
- `graph_report`: One list about the graph: `hubs`, `centrality`, `dead_ends`, `isolated_clusters`, `cycles` or `broken_links`
- `vault_health`: 0-100 health score with the counts it is made of, the same score at every depth; `depth: full` adds the hub count

`centrality` ranks notes by three measures, each from 0 to 1 and each reading a link as a connection in both directions. `betweenness` is the share of shortest paths between other notes that pass through the note, so a note joining two groups scores high and a note inside a tightly linked group scores 0. `closeness` is the share of other notes it can reach over its average distance to them. `eigenvector` is how well linked its neighbors are, scaled so the vault's top note has 1. `score` averages the three, each as a share of the vault's highest. Up to 2,000 notes the figures are exact. In a larger vault betweenness and closeness are estimated from a fixed sample of notes, the same on every call, and the result carries `sampled_notes` and a warning.

The health score starts at 100 and loses up to 30 points for the share of links that are broken (broken links over broken and resolved links together), 20 for the share of notes that are orphans, 15 for isolated clusters and 10 for dead ends. [Which note a link means](ofm.md#which-note-a-link-means) says what counts as broken.
- `explain_vault`: Holistic overview of structure, health, hubs and next actions

## Search & Similarity (6)
- `search`: BM25 search by keyword, with the note named for the query first; narrowed by tags, folders and frontmatter, or `related_to` a note. Each result has the passage that matched, its line and its heading
- `find_similar`: Notes that share the most distinctive words with a topic or a given note (TF-IDF over the words as written)
- `query_metadata`: One frontmatter condition, with each match's frontmatter: equals (`status: "draft"`, `priority: 5`), contains (a list element or text inside text), and `>` or `<` over numbers and ISO dates. A second condition is an error that points at `query_frontmatter_sql`
- `find_duplicates` *(advanced)*: Every pair of notes at or above a similarity threshold, most alike first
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
- `query_base`: Run a `.base` file's filters, formulas, sort, grouping (with `groupOrder`) and limit over the vault's notes
- `query_tasks`: Find tasks by status (a custom checkbox character is `other`), due and scheduled dates, tag anywhere on the line, folder, priority and text (Tasks plugin emoji, including its alternates, and Dataview fields)
- `get_periodic_note`: Find or create the daily, weekly, monthly, quarterly or yearly note, using the vault's Daily notes or Periodic Notes settings, and filling its template the way that plugin does

## Quality & Open Knowledge Format (8)
- `validate_vault`: Problems Obsidian would trip on (pre-1.9 `tags`/`aliases`, bad frontmatter, broken links), by note and severity, for one note or the vault; a vault-wide check also lists notes that couldn't be indexed
- `note_quality` *(advanced)*: Quality score for one note, or the vault-wide report; tags count from the frontmatter and the body, and Chinese and Japanese text counts a word per character
- `find_stale_notes` *(advanced)*: Notes not modified within a threshold of days, each with its last modified time and age
- `analyze_grounding` *(advanced)*: A note's claims and citations for an external judge, or the vault's uncited notes
- `okf_validate` *(advanced)*: Check the vault against the [Open Knowledge Format](https://github.com/open-knowledge-format/open-knowledge-format) 0.3 and list its concepts; usable as a CI gate
- `generate_index` *(advanced)*: Generate or refresh `index.md` files for progressive disclosure (idempotent)
- `append_log_entry` *(advanced)*: Append a dated entry to a folder's `log.md` (OKF section 7)
- `visualize` *(advanced)*: Render the graph as a self-contained HTML file

## Templates & OFM (4)
- `list_templates`: Available templates with their fields, ordered by id, or one by `template_id`
- `create_from_template`: Render and write a templated note; a field the body has no place for (such as `due_date` or `tags`) is written as a property, and a field left out takes its default
- `find_notes_from_template` *(advanced)*: Notes created from a template, as sorted vault-relative paths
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
- `export` *(advanced)*: A `health`, `broken_links` (ordered by note, line and target), `stats` or `analysis` report as JSON or CSV

## How `search` works

**What it reads.** A note's names (its `title` property, its file name and its aliases), its text, its tags and the value of every property. Words match in any letter case and whatever their English endings, so `plans` finds `plan`, below the notes that say `plans`. Each character of Chinese, Japanese and Korean text is a word of its own, so a word inside a sentence is found, and a word is indexed whatever its length (a full commit hash, say).

**How it ranks.** By BM25. A match in a note's names counts five times a match in its text, so the note named for the query comes before the notes that mention it. When the query is several plain words, a note that has all of them scores twice over and one that has them side by side scores more again, so a phrase from a note finds that note first. Equal scores are in path order. `score` runs from 0.0 to 1.0 and only orders the results of one search.

**Query syntax.** Plain words match any of them. `"exact phrase"`, `+required`, `-excluded`, and `title:word`, `content:word` or `tags:word` to look in one place.

**Filters.** `tags` (all of them; a tag matches in any letter case, with or without `#`, in the properties or the text, and matches the tags nested under it), `paths` and `exclude_paths` (a folder, or one note's exact path) and `frontmatter_filters` (the property holds every word of the value; an empty value asks only that the property is there). Filters are part of the index query, so `meta.pagination.total` counts every match and `truncated` is false only on the last page. Filters with no query list what they match in path order, each with a `score` of 0.

**A misspelled word.** If no note has any word of a plain query, each word of five letters or more that the vault doesn't have is replaced by the vault's words one edit away, and a warning names them. Those results score half of what the same match would as written. A query that uses the query syntax is never respelled.

**Each result** has the passage that best matches (`snippet`, as written in the note), the `line` it starts on and the `heading` the match is under, which `read_note` takes as `heading_equals` to read just that section.

**Paging.** `offset` goes up to 1000. An offset past that is refused, and a list that goes on past it has `truncated: true`, no `next_offset` and a warning saying so. The same holds for `find_similar`, `suggest_links`, `find_stale_notes` and `analyze_grounding`.

`find_similar`, `find_duplicates` and `compare_notes` use one TF-IDF model over the words notes use, as written: they find the same vocabulary, not the same meaning, and a note with no text of its own (properties only) is like nothing.

## Workflows

**Start without a vault.** With no vault registered, `get_vault_context` says so; `add_vault {name: "personal", path: "~/Documents/Vault"}` registers and indexes one, and it's remembered for the next session.

**Several vaults.** Register each with `add_vault` (or list them in the config file), then either `set_active_vault` or pass `vault` on each call: `search {query: "Q4 goals", vault: "work"}`.

**Maintenance.** `vault_health` for the score and counts, `graph_report {kind: "broken_links"}` and `{kind: "dead_ends"}` for the notes behind them, `validate_vault` for notes Obsidian would trip on, then fix with `edit_note`, `move_note` or one `batch_execute` (a single commit on a Git-backed vault), and check `vault_health` again.

**Discovery.** `graph_report {kind: "hubs"}` for the notes everything links to, `search` for keywords, `find_similar {path: "AI/ML.md"}` for notes that use the same words, `get_related_notes {path: "AI/ML.md", max_hops: 2}` to follow the links, and `suggest_links` for links a note is missing.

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
