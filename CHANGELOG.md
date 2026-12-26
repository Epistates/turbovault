# Changelog

All notable changes to TurboVault will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [6.0.0] - 2026-12-26

6.0 moves TurboVault to stable TurboMCP 4.0.0 (serving stateless MCP 2026-07-28 alongside 2025-11-25 and 2025-06-18), delivers a first-class multi-flavor Markdown AST with `MarkdownDialect`, hardens all 14 workspace crates from an end-to-end audit, upgrades dependencies (`git2 0.22`, `tokio 1.55`, `uuid 1.30`, `thiserror 2.0.24`, `toml_edit 0.25.22`, `jsonschema 0.67`), and removes the legacy TCP/Unix transports and Prometheus metrics port in favor of authenticated HTTP/WebSocket and OTLP. Every main workspace crate moves to `6.0.0`, `turbovault-plugin-api` moves to `0.2.0`, and `turbovault-vector` and `turbovault-plugin-vector` move to `0.3.0`. See [docs/migration/6.0.md](docs/migration/6.0.md) for the upgrade guide.

### Added

- **MCP 2026-07-28.** A client can call the server statelessly, one request per call, with no session to set up. When a call asks the user to confirm on this revision, it runs again from the top with the answer, and it stays on the vault it started on even if the active vault changed while the user was deciding.
- **WebSocket authentication.** `--transport websocket` adds a `/ws` route to the HTTP endpoint, which still serves `/mcp`. Both take `--auth-mode`, rate limiting and the origin rules, so WebSocket can now listen beyond loopback with authentication.
- **JWT audiences.** With `--auth-mode jwt`, a token issued for `--auth-audience` is accepted as well as one issued for `--auth-resource`.
- **Multi-flavor Markdown AST & `MarkdownDialect`.** `turbovault-parser` adds `MarkdownDialect` (`CommonMark`, `Gfm`, `Obsidian`, `Pandoc`, `Extended`, `Custom(DialectFeatures)`) and `DialectFeatures`, JSON (`;;;`) frontmatter alongside YAML and TOML, HTML `<img>` parsing with dimensions, and first-class AST nodes for inline/display math, highlights (`==...==`), footnotes and inline footnotes (`[^id]`, `^[note]`), definition lists, superscript/subscript, callouts, and hard breaks.
- **Fuzz targets.** Added `bases_expr` and `sql_guard` fuzz targets with seed corpora and extended `parse_note` and `frontmatter`, wired into `.github/workflows/scheduled.yml`.
- **Typed `Unavailable` and `Timeout` errors.** `turbovault_core::Error` adds `Unavailable` and `Timeout` variants (categorized as `ErrorCategory::Unavailable` and mapped to `McpError::unavailable` / `McpError::timeout` for SQL worker capacity and timeout errors).

### Changed

- **Browser origins on HTTP.** Any HTTP or WebSocket request that carries an `Origin` header is refused with 403 unless that origin is in `--allowed-origins`, a page served from localhost included. On 2026-07-28 a single POST is a whole call, so a page's `fetch` could otherwise reach a tool. Clients that send no `Origin` (every non-browser client) are unaffected.
- **Rate limiting** is a token bucket: a client may use its whole limit at once, and its allowance then refills evenly across the window.
- **JWT signatures** must be ES256, RS256 or PS256, checked against the issuer's JWKS, which is refetched hourly. A token signed with a shared secret (HS256 and the like) is refused.
- **Host header on loopback.** A server listening on loopback answers only requests whose `Host` is a loopback name, so a page can't reach it by DNS rebinding.
- **Subscribing to a resource the server doesn't serve,** or that the client may not read, is accepted and never hears anything, where it used to be refused. The answer no longer says what exists.
- **`hidden_tags` works.** Tools with a hidden tag are left out of `tools/list` and stay callable, as documented. It used to have no effect.
- **Tool metadata.** A tool's tags are in `_meta["io.turbomcp/tags"]` (was `_meta.tags`). The duplicate `annotations.title` is gone; read the tool's `title`. Input schemas put enum types under `$defs` and refer to them, and drop the empty `allOf: [true]`.
- **Plugin failures are tool results.** A plugin tool that fails, panics or is called with a bad `vault` returns a tool error result with `errorKind` in `_meta`, where some of those were protocol errors, so the model sees what went wrong.
- **End-to-end audit hardening.** Hardened atomic writes, symlink rejection, bounded reads (including `MAX_PLUGIN_VALUE_BYTES` and `MAX_REPORT_ITEMS` on `get_notes_info`), build-slot drop guards on cancelled engine builds, plugin storage key validation (trailing-slash prefixes and Windows-reserved characters), `turbovault-plugin-vector` (`PROJECTION_VERSION = b"3"`, `note_path_digest` keys, `reconcile_lock`, stale-model snapshot discard), `SEARCH_INDEX_VERSION = 5`, SQL worker error mapping, and `git2 0.22` (`RUSTSEC-2026-0706`). Existing search and vector caches rebuild automatically.
- **Rust API (breaking).** `turbovault` builds on stable TurboMCP 4.0.0: `ObsidianMcpServer::runtime` and `into_runtime` return a `turbomcp::Server` to serve, `ToolVisibilitySettings::apply_to_server` takes `&ObsidianMcpServer` and returns its `ServerBuilder`, and `resolve` and `ResolvedToolVisibility::install` replace `apply_to_layer` and `into_visibility_config`. `security::http_config` replaces `http_server_config` and `websocket_server_config`, and returns a `turbomcp::http::HttpConfig`. The minimum Rust version is 1.95.0. `turbovault-plugin-api` re-exports TurboMCP 4's neutral types (`Tool`, `CallToolResult`, `ReadResourceResult`, `GetPromptResult` and the rest) in place of `turbomcp_types`: build a tool with `Tool::new(name, input_schema)` and a JSON result with the new `json_result`. Markdown AST enums and structs in `turbovault-core` / `turbovault-parser` are `#[non_exhaustive]`.

### Removed

- **The TCP and Unix socket transports**, with the `tcp`, `unix` and `all-transports-unix` features, `--socket-path` and `TURBOVAULT_SOCKET_PATH`. `--transport tcp` or `unix` now stops with a message saying so. Use stdio for a local client, or HTTP for a network one. `full` and `all-transports` are now `http` and `websocket`, and the prebuilt binaries and the Docker image are built with `release` alone.
- **`--metrics-port` and `TURBOVAULT_METRICS_PORT`**, removing the standalone Prometheus listener. Export traces and metrics over OTLP with `--otlp-endpoint` instead.
- **`security::default_socket_path` and `warn_if_socket_dir_is_shared`.**

## [5.0.0] - 2026-12-14

5.0 makes every write say what it did and refuse what it can't do safely: each tool result lists the writes it landed, plain-folder writes keep their undo data before they change a file, a Git commit that landed is reported as landed, and moves and batches check links before they write. Some refusals are new, and each is under Changed with what to do instead. The fields 4.2 deprecated are removed, and the Rust types these changes extend are marked `#[non_exhaustive]` so later additions don't break callers again; Removed and Changed list each break with how to update. Every crate moves to 5.0.0 with the workspace, turbovault-vector and turbovault-plugin-vector move to 0.2.1, and turbovault-plugin-api moves to 0.1.1.

### Added

- **Write receipts.** Every manager write in a tool call is reported under `meta.writes`: transaction ID, Git commit, number of changed paths, whether it was partial, whether recovery is pending, direct audit durability and whether undo data was kept. An error result whose request still landed a change carries them in `_meta["io.turbovault/writes"]` and says so in its text. Batch reports gain `commit` and `recovery_pending`. In Rust, `ApplyOutcome` gains `transaction_id`, `audit_durable`, `undo_available` and `recovery_pending`, and `turbovault_git::Error` gains `Committed`.
- **Parser views.** `turbovault-parser` exposes versioned `ParseReport` and `DestinationMap` views with source revisions, sections, block IDs, link destinations, editor positions, diagnostics, Dataview fields with typed literals (`FieldValue`), and image and PDF parameters. `EditorDocument` takes versioned UTF-16 edits and `visit_plain_text` renders block by block. See the [parser guide](crates/turbovault-parser/README.md).
- **`NoteListing::revision`** in turbovault-plugin-api: the note's content revision when the host index already has it. `looks_unchanged_from` compares it too, so a plugin notices an edit that kept the size and modification time.
- **Quote-preserving property edits.** Changing an existing YAML property keeps its quoting and comments where the edit is supported. New top-level keys are written as before.

### Changed

- **Direct writes keep undo data first.** On a plain-folder vault the server writes a file's before-image and a pending audit record before changing it, and refuses direct writes when the audit folder can't be opened. A write whose audit record wasn't finished leaves `.turbovault/audit/pending-audit.json`, and later direct writes are refused until it is reviewed and archived. Reads keep working. Embedded Rust users opt in with `VaultManager::require_direct_audit`. A create no longer replaces a file that appears at the last moment, and a move no longer replaces a destination that appears at the last moment. Both need hard links and exclusive renames, which macOS, Linux, Android and Windows provide.
- **Git reports a landed commit as landed.** When a commit lands but writing it to the working tree fails (a held index lock, say), the call reports the commit with `recovery_pending` instead of an error that read as "nothing happened". Don't replay it.
- **Link checks before moves and batches.** A batch is refused before anything is written when one operation links to a note another removes or moves; split it, or use force or rename-only to keep the old behavior. Link-sensitive writes re-read note contents first, so an edit that kept a file's size and modification time is still seen, and they stop when a note has unreadable, oversized or invalid properties until it is repaired. Moves check every rewritten link, including nested Markdown images, reference definitions, property values and canvas group backgrounds.
- **Canvas links resolve one way.** Backlinks, `read_canvas` and moves resolve a text link from the canvas's folder and a file card by its full vault path. A file card that names no existing file is shown unresolved, where `read_canvas` used to guess a note with the same name.
- **Size limits.** Edits, previews, copies and planned writes respect `max_file_size`, and one plan writes at most 128 MiB or one maximum file, whichever is larger.
- **Comments stay out of search.** Paired Obsidian comments are left out of metadata, search and embedding text. The search index (version 4) and vector projections (version 2) rebuild once on first use, which re-embeds notes. Grounding counts parsed Markdown citations and ignores fenced examples.
- **SQL.** CLI queries run one `SELECT` or `SHOW COLUMNS` statement in a separate worker process, at most two at a time, with the 10 second deadline covering table building. `SHOW COLUMNS` returns its columns. Explicit nulls count toward nullability. Neither SQL text nor Git commit messages are recorded in traces.
- **Faster reads.** Canvas backlinks are cached, search rebuilds only changed notes, task and Base results are paged before formatting, and audit history is read newest first.
- **Readers hear when a scan came up short.** When the last look at the vault failed or didn't finish, `search`, `get_links`, `get_related_notes`, `graph_report`, `vault_health`, `explain_vault` and `read_canvas` add a warning that the answer may be incomplete. Incoming `get_links` also names canvases it couldn't read. `VaultManager::observation_problem` exposes the same state to Rust callers.
- **Symlinked notes.** A note that is a symbolic link reads, copies and parses as in 4.2.1 when it leads to a regular file inside the vault and outside `.git`, `.obsidian`, `.turbovault` and `node_modules`. Any other link is refused with a message naming the note. Writes, deletes and moves act on the link, never on the file it points to. Writing onto a link to nothing replaces the link.
- **Bounded undo reads.** Rollback previews and rollbacks refuse a note or snapshot over the read budget (128 MiB, or `max_file_size` if larger) with `FileTooLarge`, and change nothing. Plugin configuration files are read up to 1 MiB.
- **SQL workers are always reaped.** A worker that times out or whose caller goes away is killed and waited for in the background.
- **Rust API (breaking).** `turbovault_git::Error`, `ApplyOutcome`, `ScannedNote`, `BatchReport` and `Callout` are `#[non_exhaustive]`: match `Error` with a wildcard arm, and build a `BatchReport` or `Callout` with the new `BatchReport::new` or `Callout::new` and set its fields. Code matching `CanvasReference` exhaustively must handle the new `Background` variant, declared last so `File` and `Text` keep their discriminants. Older serialized callouts and batch reports load with defaults.
- **Serde floors.** The workspace requires serde 1.0.230 and serde_json 1.0.157, and both lockfiles are refreshed.
- **Dependencies are current.** `query_frontmatter_sql` and `inspect_frontmatter` run on GlueSQL 0.21 (was 0.20), and the vector plugin on model2vec-rs 0.6. Every other dependency takes its latest compatible release, and the Docker image builds with Rust 1.100.1. `sqlparser` stays at 0.52, the version GlueSQL parses with, because the SQL limits rewrite the statements GlueSQL parses.
- **The TCP transport is TurboMCP's own server again.** TurboVault served TCP with its own accept loop, because TurboMCP's ran each line of a web page's request body as a message; TurboMCP 3.7.2 makes the same check. A connection whose first line isn't valid JSON is closed unanswered (TurboVault's loop looked only at the first character), a client turned away at the connection limit gets a JSON-RPC error instead of a closed socket, and Ctrl-C stops the server cleanly.
- **Search no longer reads a path for every hit it ranks.** Hits with equal scores are ordered by path, and tantivy looked up the path of each segment's best hits one by one before merging them, a cost that grew with the number of index segments (2-12 ms a search on a 10,000-note index with many segments). A path is now read only when two hits from different segments tie. The order is unchanged.

### Removed

The items 4.2 marked for removal in this major release:

- **`batch_execute`'s top-level `changes` list.** Read `records`: each record's `operation` holds the same line, and its `status` says whether it landed. `BatchTools::batch_execute`'s `BatchResult` still has `changes`.
- **`find_stale_notes`' quality score fields** (`overall_score`, `readability`, `structure`, `completeness`, `staleness`, `recommendations`). Call `note_quality` on the paths it returns. Each note carries its path, modified time and ages, and `compact` is still accepted but changes nothing, so a 4.x call keeps working.
- **`turbovault::tcp`** (`serve` and `opens_with_json`). Serve TCP with `ObsidianMcpServer::builder()` and `turbomcp::Transport::tcp`, as the CLI does. The `tcp` feature stays for that.
- **`turbovault_tools::QueryFilter`**, which `query_metadata` stopped using in 4.2.

## [4.2.1] - 2026-12-07

A client message or a crafted note could crash the server. This release fixes that, and changes nothing else.

### Security

- **`serde_json` 1.0.157**, for [RUSTSEC-2026-0650](https://rustsec.org/advisories/RUSTSEC-2026-0650) and [RUSTSEC-2026-0649](https://rustsec.org/advisories/RUSTSEC-2026-0649). serde_json holds parsing to 128 levels of nesting, but JSON nested inside `$serde_json::private::RawValue` strings passed that limit, and the stack overflow aborted the server. TurboMCP turns on the `raw_value` feature that reads those strings, so TurboVault 4.0.0 to 4.2.0 are all affected, in three ways:
  - **A client message.** Any client that can send the server a message can stop it, on every transport. Over stdio that's the client that started it; over HTTP, WebSocket, TCP or a Unix socket it's anyone who can connect (and, on HTTP with auth, authenticate).
  - **A note's frontmatter.** `Value` follows the same key from YAML, and the frontmatter depth check counts only brackets written as brackets, so a note whose frontmatter writes them as YAML escapes crashed the server whenever it read the note, including at startup. While such a note was in the vault the server couldn't start. Anyone who can put a note in the vault (a shared or synced folder, a cloned repository) could do this.
  - **A canvas or the periodic notes settings.** Both are JSON files in the vault, read into JSON values (a canvas keeps the fields it doesn't know that way), so a crafted `.canvas` file or `.obsidian` settings file crashed the server when a tool read it.

  The crash can't read or change a note. Tests now send the payload to the real server as a message and as a note, and parse it as a canvas and as frontmatter. Each crashed before this release. The second advisory (a `RawValue` read from a `Map` could hold more than one JSON value) isn't known to reach TurboVault: neither TurboVault nor TurboMCP reads a `RawValue` from a `Map`.
- **`pin-project-lite` 0.2.19.** 4.2.0 locked 0.2.18, which is now yanked along with every earlier release, because they accepted code that broke Rust's drop guarantee. Everything TurboVault builds with compiles under 0.2.19, which refuses that code, so nothing changes at run time; the yanked crate is just gone from the lockfile.

Every crate moves to 4.2.1 with the workspace; turbovault-vector, turbovault-plugin-vector and turbovault-plugin-api are unchanged. A Rust project that depends on the TurboVault crates picks up serde_json 1.0.157 with `cargo update -p serde_json`, without this release.

## [4.2.0] - 2026-11-30

Writes hold to the text they read, deletes and moves keep links intact by default, search ranks by relevance, a Git-backed vault honors its settings and can undo, and a vault can be kept as a knowledge base: `.turbovault.yaml` with immutable source folders and a conventions note, a lint in `validate_vault`, four prompts, and OKF 0.3. The server is also harder to misuse: reads and writes stay inside the vault, its audit trail and credentials are private to their owner, any vault content or query gets an answer within set limits, a browser page reaches it only from an origin you list, and more calls ask before they replace or remove a note. Some of these change what existing callers see. Each is under Changed with the way to get the old behavior back, and two output fields are deprecated for 5.0. A vault with a note the Markdown parser fails on now opens without that note and reports it, and the Docker image moves to Debian 13. Every crate moves to 4.2.0 with the workspace, turbovault-vector and turbovault-plugin-vector move to 0.2.0, and turbovault-plugin-api is unchanged.

### Security

- **`url` 2.5.9**, for [RUSTSEC-2026-0592](https://rustsec.org/advisories/RUSTSEC-2026-0592): `Url::origin()` overflowed the stack on a URL with deeply nested `blob:` prefixes. TurboVault's server never takes that path. `url` comes in through turbomcp, `reqwest` and `oauth2`, and the only calls are in turbomcp's HTTP client, which the server doesn't run.
- **`find_notes_from_template` no longer returns absolute host paths.** It listed each note by its full path on the server's disk, which told a client where the vault lives. It returns vault-relative paths, sorted.
- **A fanout follows its base vault's settings.** Its vault takes the base vault's `allowed_operations`, `excluded_paths`, `allowed_extensions` and `max_file_size`, and its merge back is held to the base vault's `allowed_operations` as well as its rules.
- **A Git-backed vault must be its repository's own working tree.** A repository whose working tree is set elsewhere (`core.worktree`), or whose `.git` names another repository, is refused when the vault opens. A fanout's linked worktree still opens.
- **Finishing an interrupted Git write writes only inside the working tree.** A path that isn't plain and relative, or lies under a symlinked folder, is refused.
- **Snapshots and the audit log are read and written only inside the vault.** A snapshot id has to be a SHA-256 digest before it names a file, and an audit folder, log or snapshot that is a symbolic link is refused.
- **The audit log is anchored outside the vault.** The server keeps each log's entry count and last hash under its cache folder, so `audit_log` with `summary: true` reports a log cut short as `truncated`, one rewritten as `replaced`, and entries with no chain as `unverifiable`, in a new `status` field and in `broken_at`.
- **Token files, the vault registry and audit state are private to their owner.** A bearer token file other users can open is refused, with a note to `chmod 600` it. The registry folders are created 0700 and its files 0600, and the audit folders 0700 with the log and snapshots 0600; older ones are tightened when the vault opens.
- **`add_vault` refuses a folder that overlaps a registered vault**, compared by real path: the same folder, one inside it, or one holding it. It also refuses a `.git`, `.obsidian`, `.turbovault` or `node_modules` folder and anything inside one.
- **`add_vault` with `create` makes a vault only in a new or empty folder**, and its starter files are created new.
- **Protected and excluded names are compared the way the filesystem compares them**: in Unicode NFC, case-folded, with trailing dots and spaces dropped. The note tools and the vault scan share the one test.
- **Periodic-note and Bases settings are read only from regular files inside the vault**, up to the size limit.
- **`write_note` resolves its path before checking whether a note is there**, so its answer is never about a file outside the vault or under a protected folder.
- **A path that leaves the vault is refused without naming the server's folders.** The traversal error named the absolute path the request resolved to, and a `resources/read` error could name paths on the server's disk. The traversal error now repeats the path as the caller gave it, and resource errors write paths relative to the vault, as tool errors do.
- **Notes are served as resources only to a client that may call `read_note`.** Disabling or hiding `read_note` now turns note resources off too.
- **The SQL `path` column always holds the note's real path.** A `path` key in a note's frontmatter replaced it in query results and in the inspected schema.
- **`visualize` fills its page's placeholders in one pass**, so a note name that spells a placeholder stays text. By default it writes the page under TurboVault's cache folder, outside the vault, and it never writes over a file that isn't a page it wrote.
- **Parsing and queries are bounded on any input.** Frontmatter whose aliases expand past 100,000 values is refused. A quote is parsed again at most 16 levels deep, and its decoded text is written back escaped. A task line is read in time proportional to its length. The link graph indexes a bounded number of trailing paths per note, and link suggestions stop at five. A Bases expression nests at most 64 levels and a query spends at most 20 million steps. SQL refuses expressions more than 128 deep, holds `SERIES` to 1000 rows and `REPEAT`, `LPAD` and `RPAD` to 10,000 characters, and stops a result at its 1000-row cap inside the query. Computed arguments are held to the same limits as literal ones. A query GlueSQL fails on partway is answered with an error. One `edit_note` call spends at most `max_fuzzy_budget` comparisons across every matching strategy. `find_duplicates` keeps only the closest 20,000 candidate pairs while it searches.
- **The WebSocket transport admits a browser page only from `--allowed-origins`.** It admitted any page served from localhost. The TCP transport refuses a connection that doesn't open with a JSON-RPC message.
- **More calls that replace or remove a note ask the user first**, when the client supports elicitation: a blind `write_note` over an existing note, a `generate_index` with `replace` over a hand-written index, and a `rollback_note` that deletes the note an operation created. Every question names each note involved, and a call that would replace or remove more than 50 notes is refused instead, so it can be split.

### Added

- **Writes return the note's new hash.** A caller that changed a note had to read it again before the next change, because no write said what it left. `write_note`, `edit_note`, `update_frontmatter` and `manage_tags` now return `hash`, the value `read_note` reports for that vault, ready to pass back as `expected_hash`. `get_notes_info` with `include_hash` returns it for several notes at once. `FileTools::write_note` and `FileTools::note_hash` are new.
- **`turbovault_parser::frontmatter_block`** finds the front matter block at the start of a document and reports its format, its range, the range of the text between the fences and where the body starts. The parser and the write tools both use it, so they can't disagree about which bytes are frontmatter. `FrontmatterBlock`, `FrontmatterFormat` and `parse_frontmatter_toml` come with it.
- **`turbovault_core::is_external_target`** says whether a link target is a URL rather than a file. Link classification and OKF link resolution share it.
- **`LinkGraph::with_root`** makes a link graph for a vault at a known folder: notes are added by full path and named by their path inside it. `LinkGraph::new` is unchanged.
- **`LinkGraph::set_attachments`, `attachment_changed` and `attachments_differing`** tell the graph which files the vault holds besides its notes, so a link to one is judged by whether the file exists. The graph reads no files itself.
- **`LinkGraph::centrality`** returns betweenness, closeness and eigenvector centrality for every note, with `Centrality`, `NoteCentrality` and `EXACT_CENTRALITY_LIMIT`.
- **`turbovault_core::fold_link_name`** gives a name in the form link resolution compares names in: lowercased and in Unicode NFC. `okf::normalize_link_target` uses it.
- **`CalloutType::Abstract`**, for `[!abstract]` and its aliases `[!summary]` and `[!tldr]`, which used to be `Note`.
- **`turbovault_parser::MAX_DETAILS_DEPTH`** (16) is the deepest a `<details>` block nests in another in the blocks `parse_blocks` returns. A block nested deeper is left as HTML, and its text is still read.
- **`move_file` takes `dest_expected_hash` and `update_backlinks`.** The first says what may be replaced at the destination, as on `move_note`. The second, true by default, rewrites the links and embeds to the moved file.
- **`BatchTools::batch_execute_report`** returns the new `BatchReport`, with `OperationReport` and `OperationStatus` in `turbovault-batch`. `VaultManager::apply_changes_with_moves` lets a caller name the source and destination of a move built as a write and a remove.
- **`search` takes `paths`**, keeping only notes under the given folders. Each result now carries the passage that best matches the query, its line in the file and the heading above it.
- **`SimilarityEngine::similar_to`** answers `FileNotFound` for a path with no note behind it. `find_similar_notes` keeps its shape and answers an empty list.
- **`get_vault_context` returns `vault`**, the vault its counts and health describe: the one the call named, or else the active vault.
- **`VaultConfig`, `VaultGitConfig` and `GitAuthor` implement `PartialEq` and `Eq`.**
- **Undo on a Git-backed vault.** `audit_log`, `rollback_preview`, `rollback_note` and `diff_notes` with an `operation_id` answered "use git log / git revert", which an agent without a shell can't follow. They now read the branch's history: `audit_log` lists its commits, newest first, with the files each changed; an operation id is a commit id; and `rollback_note` undoes a commit as a new commit, refusing unless forced when a later commit changed one of its files.
- **Undo moves and whole batches.** On a plain-folder vault `rollback_note` of a MOVE answered "not supported", and `batch_execute` returned a `transaction_id` no tool accepted, so undoing a 14-page ingest took 14 calls. A move is now undone by moving the note back, and `audit_log` and `rollback_note` take `transaction_id` to show or undo a whole write, batch or rollback in one step. On a Git vault the id is in the commit's trailer.
- **`QualityTools::stale_notes` and `StaleNote`** return each stale note's path, last modified time and its ages. `find_stale_notes` keeps returning scores for library callers.
- **`find_stale_notes` reports each note's ages**: `modified` (RFC 3339), `days_since_modified` and `days_since_created`, beside the quality score fields it returned. `compact: true` returns only the ages, four short fields per note where the score sheet was 13.6 KB for 20 notes. `QualityTools::stale_notes`, `stale_note_records`, `StaleNote` and `StaleNoteRecord` are new; `find_stale_notes` keeps returning scores for library callers.
- **Keep a vault as a knowledge base.** A vault can carry its own rules in `.turbovault.yaml` at its root. `immutable` lists folders where a file can be added and nothing else: a write that would change, move or delete one is refused on both backends, through symlinks and either Unicode form of a name, and a fanout's merge is held to the same rules. `conventions` names the note that says how the vault is organized and written (`AGENTS.md`, then `CLAUDE.md`, by default); once a vault has a `.turbovault.yaml`, `get_vault_context` returns that note and no agent can write, move or delete it. The rules file is protected like `.turbovault/`, and a folder inside a vault with rules can't be registered as a vault of its own. `VAULT_POLICY_FILE`, `VaultPolicy` and `CONVENTIONS_NOTES` are new in `turbovault-vault`. See the [knowledge base guide](docs/guides/knowledge-base.md).
- **Four prompts for a vault an agent maintains.** `ingest_source` works a source into the pages it touches as one batch and records it in the index and the log, `ask_vault` answers from the vault's pages with citations and can file the answer back, `lint_vault` runs the lint and fixes what is mechanical, and `start_knowledge_base` sets the layout up.
- **`validate_vault` lints the vault.** Besides what is broken, it reports what needs upkeep: missing pages with the notes that want them, broken heading and block links, stale pages, missing and uncited sources, deprecated pages still linked to, notes missing from their folder's index, orphans and unlinked mentions. A new `checks` parameter runs only some, each issue names the other notes involved (`related`), and `by_check` counts what each check found. `LintTools` is new in `turbovault-tools`.
- **The server sends instructions in its handshake**, a short guide to what it is for and how its tools fit together, naming only tools every client is shown. `get_vault_context` returns the vault's conventions note (up to 8,000 bytes), its immutable folders, and `rules_error` when the rules file can't be used.
- **OKF 0.3 provenance, trust and lifecycle.** Frontmatter accessors read `sources`, `generated`, `verified`, `status`, `superseded_by` and `stale_after`, and the trust tier the spec derives from them. `generated.at` replaces 0.1's timestamp field, which is still read when `generated` is absent. `OkfTools::refresh_indexes` is new.

### Fixed

- **On Windows, a note being replaced by another write is no longer refused as outside the vault.** Parallel writes to one note could fail with a path traversal error, most often when the vault's path used a short 8.3 name such as `RUNNER~1`. A note is now placed by its folder when the note itself can't be resolved for a moment, and a note that is a link is still followed and refused if it leads out.
- **A write never recreates a vault folder that went away.** When a removable drive or network share was gone, the first write built a new folder at the vault's path, and the next freshness pass dropped every other note from the index. The write now fails with "the vault folder is missing" and creates nothing. `turbovault_core::write_atomic_under` and `create_dir_all_under` are new.
- **Appending to a note that can't be read no longer replaces it.** A note that wasn't UTF-8 or was over the size limit counted as empty, so `write_note` append or prepend overwrote it and reported success. The read error is now returned and the note is left alone.
- **Parallel changes to one note all land.** Six appends in one turn all answered written, and only one entry was in the note. Appends, prepends, frontmatter changes, tag changes and log entries made without a hash are now held to the text they read, and are worked out again when another change lands first. A stale hash on `manage_tags` is a conflict even when the call would change nothing.
- **`update_frontmatter` and `manage_tags` edit the frontmatter in place.** Setting one key rewrote the whole block: comments were dropped, `1.10` became `1.1`, `007` became `'007'` and flow lists became block lists. Now only the changed keys' lines change, and every other byte stays as written, line endings and byte order mark included. A call that changes nothing writes nothing. Only the changed keys are reported. In merge mode a `null` removes its key. `manage_tags` refuses a tag with spaces or digits only, and accepts a leading `#`.
- **A list set in a one-line `[a, b]` keeps the comments around it.** An item starting with a character that means something inside brackets, such as `?A`, was written bare, which YAML reads as another value; the check that follows caught it and the whole block was rewritten, losing its comments. Such an item is now quoted.
- **`edit_note` refuses an empty SEARCH and keeps a note's CRLF.** An empty SEARCH spliced the text in front of the note, breaking its frontmatter. A SEARCH of several lines on a CRLF note matched only loosely, and its replacement went in with bare `\n`. A block that can't be applied is now `invalid_input`, not `internal`.
- **`edit_note` never edits text that is only similar to the SEARCH.** Edit distance rewrote the nearest passage, so a block for one date could change another date's entry, or put back a number a person had just changed. Now the edit fails and shows the closest passage, its line and how similar it is. This changes `EditEngine` for library users: `EditConfig.allow_fuzzy_match` now turns that search on or off, and `max_fuzzy_distance` (default 0.6) sets which passages are shown.
- **`edit_note` returns a real unified diff.** A dry run listed every line of the note, and a real edit returned no diff. Both now return a unified diff with three lines of context.
- **An `edit_note` dry run needs no commit message.** On a vault that requires commit messages, a preview was refused without one, though it commits nothing.
- **A stale hash is a conflict even without a commit message.** On a vault that requires commit messages, an `update_frontmatter` or `manage_tags` call that changed nothing answered `unchanged` to a stale `expected_hash`. It now answers conflict, as it does when a message is given.
- **`write_note` refuses a path with no extension.** `inbox/NoExtension` created a file that the index, search and links never see. It is now refused, and the message names the `.md` path to use. Other extensions still write.
- **Two `---` rules further down a note are no longer its frontmatter.** The parser took a frontmatter block anywhere in a note, so a rule, a line of text and another rule in the middle of one became its properties. Every tag above them was dropped, a `[[link]]` in inline code above them was counted, and the note's indexed content started after them, so search missed everything before. Only the block that opens the note is frontmatter now; a later pair is a rule and a heading, as CommonMark and Obsidian read it.
- **A heading keeps a trailing `{...}` that isn't an attribute block.** `## GET /users/{id}` came back as `GET /users/` and `## JSON {"a": 1}` as `JSON`, because any trailing braces were taken for heading attributes. A block is attributes only when everything in it is `#id`, `.class`, `key=value` or `-`, as Pandoc reads them, and its `{` isn't escaped. `## Title {#custom .cls}` still gives the heading `Title` with the anchor `custom`. This changes the text and anchor of a heading that ends in a brace block of any other kind, including `{}` and `\{#id}`.
- **Links with any URI scheme are external.** Only lower-case `http://`, `https://` and `mailto:` were, so `HTTP://example.com`, `ftp://host/file`, `tel:123`, `obsidian://open` and `//host/file` were classified as links to notes, and each one was reported as a broken link. A Windows drive path such as `C:\notes\a.md` is still a file. This changes `LinkType` for those links from `MarkdownLink` to `ExternalLink`.
- **A UTF-8 byte order mark no longer hides the start of a note.** With one, the frontmatter wasn't read and a heading or tag on the first line was missed. The mark is skipped, and every offset still indexes the note as it is on disk. A parsed note's `content` no longer starts with the mark.
- **A lone `\r` ends a line.** A file with classic Mac line endings was read as one long line, so every heading after the first was lost.
- **TOML front matter is front matter.** A `+++` block at the start of a note, as Hugo and Zola write it, was read as Markdown, so a `# comment` in it was a heading. It is now skipped like a YAML block and its values are the note's properties. Obsidian itself shows such a block as text. TurboVault reads it and doesn't rewrite it: `update_frontmatter` and `manage_tags` refuse a note that has one, and say to use `edit_note`.
- **Frontmatter writes find the block the way reads do.** `update_frontmatter`, `manage_tags` and a prepending `write_note` looked for frontmatter with their own rules. On a note with a byte order mark they added a second block above the mark, and they took a block closed by `...` or one with a blank first line differently from the parser. An empty block (`---` directly followed by `---`) is one block to both.
- **A new note takes the links that now mean it, without a restart.** The link graph resolved again only the broken links a new note could mend. With `deep/Note.md` and `x.md` holding `[[Note]]`, creating `Note.md` left the backlink on `deep/Note.md` until the server restarted, and a link-aware move of the new note left `x.md` unrewritten. The same happened when a note appeared where an alias was answering, when a note gained an alias, when a note appeared at a `./x` path, and when a note was deleted and written again. Every link that asks for a name that came or went is now resolved again, and the graph always equals one built from scratch.
- **A link means the note in its own folder first.** `[readme](README.md)` in `zeta/plan.md` went to `alpha/README.md` when both folders had one, and moving alpha's README rewrote zeta's link. A target that doesn't start with `/` is now read from the linking note's folder, then as a path from the vault root, then by name, alias and trailing path as before. A bare `[[README]]` follows the same order. This changes which note such links resolve to, including for `file.hasLink` in a base and links in a canvas's text cards.
- **`[[Node.js]]` reaches the note `Node.js.md`.** A fixed list of extensions took a target ending in `.js`, `.json`, `.css`, `.html`, `.yaml` and others for an attachment, so the link drew no edge, the note had no backlink, and a move left the link behind. Notes are now tried first.
- **A link to a file that exists is not broken, and a link to one that doesn't is.** Links to `Board.canvas`, `Tasks.base`, `memo.3gp` and `clip.ogv` were reported broken although the files were there, and a link to a missing `chart.png` was never reported. The vault scan now lists every file that isn't a note and links are resolved against it, following the files as they come and go. This changes broken link lists and counts: links to missing attachments now appear in `graph_report`, `vault_health` and the exports. A file under an excluded folder counts as missing.
- **`betweenness`, `closeness` and `eigenvector` in `graph_report` are the measures they are named for.** They were counts of a note's links. Betweenness is now the share of shortest paths between other notes that pass through a note, closeness the share of notes it reaches over its average distance to them, and eigenvector how well linked its neighbors are, each from 0 to 1 and reading links in both directions. In a vault of more than 2,000 notes the first two are estimated from a fixed sample of notes, and the result says so with a warning and `sampled_notes`. This changes every number in the report, the `score` and `interpretation` built on them, and the order of the ranking.
- **The health score's broken link penalty stays within its 30 points.** It divided broken links by resolved links, so one note with many links to unwritten notes could take the whole score. The share is now broken links over broken and resolved together. Scores of vaults with broken links change.
- **A link no longer resolves through the folders the vault sits in.** With the vault at `~/notes`, `[[notes/Todo]]` resolved to `Todo.md`. It is now a broken link unless the vault has a `notes/Todo.md`.
- **A link reaches a note however the accents in its name are encoded.** `[[Café]]` typed with one character for the é didn't reach a file macOS had stored with an e and a combining accent. Names are compared in Unicode NFC.
- **A task with a subtask is two tasks.** `- [x] shipped` over an indented `- [ ] follow up` came back as one open task reading `shippedfollow up`, and a task with plain bullets under it took the first bullet's text. Every list item that opens with a checkbox is now its own task, with its own status, and its text is the first paragraph of its item. This changes what `query_tasks` returns for any note with nested tasks or sub-bullets.
- **Any character in a checkbox is a status.** `- [?]`, `- [>]` and `- [!]` were not tasks, and `[/]` and `[-]` were found only after a bullet at the start of a line, so they went missing in numbered lists, quotes and callouts. They are all tasks now, as Obsidian reads them, and `query_tasks` reports the unknown ones as custom. Only `x` and `X` count as completed.
- **A task's text is whole, and tasks come in the order they are written.** Inline code was dropped from a task's text, a wrapped task lost the space at its line break, `[/]` and `[-]` tasks came after all the others with their Markdown as written, and a task-looking line in an indented code block was reported.
- **Tags are read in any script, and a number is not a tag.** `#café` was the tag `caf`, and `#日本語`, `#привет` and `#🔥` were not tags, because the pattern knew ASCII only. Every `#123` and `#1984` in a note was a tag. Tags now follow Obsidian's tag format, which needs at least one character that is not a digit.
- **A footnote is not a link.** A definition whose text is one word, `[^1]: Ibid.`, was read as a reference definition, so every `[^1]` was a link to a note called `Ibid.` and showed up as a broken link.
- **`[[Smith]](2020)` is the wikilink `Smith`.** It was read as a Markdown link to `2020`, so the wikilink was dropped, `2020` was a broken link, and a move left `[[Smith]]` behind.
- **An email autolink is external.** `<someone@example.com>` was a link to a file of that name, and a broken one. Its `LinkType` changes from `MarkdownLink` to `ExternalLink`.
- **A wikilink sits on one line.** A `[[` that was never closed swallowed the text up to the next `]]`, across line breaks, so `[[ and then [[Real]]` hid the link to `Real`.
- **A link in a frontmatter comment is not a link.** `# TODO link [[Later]]` in a note's properties was a link from that note. A property value still holds a link whether or not it is quoted, except that an unquoted list of numbers such as `coords: [[10, 20]]` is a list.
- **A link inside a task or a heading keeps its text.** Its `display_text` was empty. A link's text now also keeps its inline code and the space at a line break.
- **A Markdown-style embed of a file is a link to it.** `![Other](Other.md)` was no link, so the embedded note had no backlink, a missing one was not reported, and a move left the embed behind. It is now an `Embed` like `![[Other]]`, a move rewrites it in the form it was written in, and a delete can strike it through. An image at a URL is still not a link.
- **Callouts are read off the quote they open.** A custom type with a hyphen was no callout, a callout nested in a callout was not reported, a `[!note]` on a later line of a quote or in an indented code block was one, a fenced block inside a callout lost its code, and a title kept its trailing spaces. Obsidian's aliases (`hint`, `check`, `done`, `help`, `faq`, `caution`, `attention`) map to their type. A callout's content now keeps its indentation.
- **An unclosed `<details>` tag no longer makes a note slow to render.** Each opening tag searched the rest of the note for its closing tag, so the cost grew with the square of the note. It is now one pass, and a block nested in another is inside it.
- **Search finds text it used to drop or garble.** A list item with a sub-list was indexed as `Buy milkfrom the store` and then the sub-list again. A `<details>` tag in code became a placeholder. Text in an HTML block was dropped. `[[Meeting (2024)]]` lost the end of its name. A table cell's alias, `[[Note\|Alias]]`, and every link and code span in a table were indexed as Markdown. A persisted search index is rebuilt once to pick this up.
- **An image in a table cell stays in the table, and a table in a list item stays in the item.** Both were moved ahead of what held them, and the item's own text could be lost.
- **`SourcePosition::from_offset` no longer panics on an offset inside a character.**
- **`delete_note` of a note that isn't there answers "not found".** With the default check that the note exists, or with a version hash, it answered "changed since you read it" (`ConcurrencyError`); it now answers "not found" (`FileNotFound`), on a plain-folder vault and a Git-backed one. A retried delete that answers "not found" means the note is already gone, and the tool description says so.
- **`delete_note` with `expected_hash` set to `blind` on a note that isn't there answers "not found" on a Git-backed vault too.** There it answered success and did nothing; a plain-folder vault already answered "not found".
- **`move_note` of a note that isn't there answers "not found".** With the default check or a version hash for the source, it answered "changed since you read it" (`ConcurrencyError`); it now answers "not found" (`FileNotFound`). The same holds for `move_file`.
- **`batch_execute` refuses a delete of a note that isn't there.** On a Git-backed vault it answered success and did nothing. On a plain-folder vault it ran the operations before the delete, then failed. It now refuses the whole batch before applying anything, and answers "not found".
- **`write_note` appending or prepending to a note that doesn't exist answers "not found".** It answered "changed since you read it" (`ConcurrencyError`); it now answers "not found" (`FileNotFound`).
- **A note the Markdown parser fails on no longer keeps a vault from opening.** If the parser panicked on one note, the first scan failed with `vault parse task failed` and the vault stayed closed until that note was removed. The note is now skipped: the vault opens, every other note is served, and a warning in the log names the one left out. This changes what such a vault does. It used to fail to open; it now opens with that note left out of search, links, the graph and everything else built from parsed notes. The file is still in the vault, and `read_note` still returns it. The same holds for a note that starts failing while the server runs, whether it was written through TurboVault or edited outside it. Before, such a note made each freshness pass discard every other change it had found.
- **Skipped notes are reported.** `validate_vault` lists each one as an `index` error with the reason, and `vault_health` warns that its counts leave them out and names them. A note that isn't valid UTF-8 is skipped and reported the same way; it used to be dropped with only a log line and read again on every freshness pass. A skipped note is tried again when its file changes. `VaultManager::skipped_notes`, its `SkippedNote` type and `turbovault_core::panic_message` are new.
- **Search, similarity, note quality and the stats export no longer fail on a note they can't render as plain text.** They index that note by its Markdown as written, and a warning names it. The vector plugin does the same, in `turbovault-vector` 0.2.0.
- **A note renamed by case outside the server is one note.** Renaming `plan.md` to `Plan.md` in Finder or Obsidian, on a filesystem that folds case, left both names in the index and the link graph for good. A folder renamed by case doubled every note under it.
- **A rename by case is a rename.** On macOS and Windows, moving `plan.md` to `Plan.md` with link updates left the vault with no note, a plain rename changed nothing, and a Git-backed vault refused it. It's now one rename on both backends. A move onto the note itself is refused.
- **A move, delete or batch finds the note however its path is spelled.** `Notes/Old.md` for the stored `notes/old.md`, or a path through `..`, found no backlinks: a move rewrote no links, a batch deleted a note other notes link to, and `n.md` and `./n.md` in one batch both ran, the second replacing the first. Paths are now resolved to the way the vault stores them first.
- **A batch holds every note to the content it read.** An edit, frontmatter change, tag change or link update without a hash overwrote a change saved while the batch was planned, and a move without link updates could leave the note at neither path. Each operation is now held to what it read, and such a move is one rename.
- **`UpdateLinks` in a batch changes links, not every occurrence of the text.** Re-pointing `Plan` at `Roadmap` turned a title into "Roadmapning notes" and `[[Planning Poker]]` into `[[Roadmapning Poker]]`. It now rewrites only the links to `Plan`, keeping each one's alias, heading and form.
- **A move keeps the YAML valid in notes that link to it from a property.** After a move to `Parent's notes.md`, `up: '[[Parent]]'` became `up: '[[Parent's notes]]'`, and the linking note lost its properties. The new name is now escaped for the quoted string it sits in.
- **A move refuses a name no link can carry.** Moving `old.md` to `C# Notes.md` made every `[[old]]` a link to the note `C`. A name with `#`, `^`, `|`, `[`, `]` or `%%` is now refused. Separately, `[notes](C%23%20Notes.md)` is read as a link to `C# Notes.md`, and was a link to `C.md`.
- **A link by name keeps pointing at the moved note.** With `Projects/A/README.md` in the vault, moving `Projects/B/notes.md` to `Projects/B/README.md` turned `[[notes]]` into `[[README]]`, which means the other README. The link now takes the note's path where its name alone would mean another note.
- **A moved note's own links move with it.** `[[old#Part]]` inside `old.md` named nothing once it was `new.md`, and `./sib.md` or `../top.md` named other files once the note changed folder. Both are rewritten for the new path.
- **Renaming an attachment updates the links and embeds to it.** `move_file` renamed an image, a PDF or a canvas and left every `![[diagram.svg]]`, `![](diagram.svg)` and canvas file card pointing at the old name. They're now rewritten in notes and canvases, in the same change, and a batch move of such a file does the same. A canvas text card's links are read from the canvas's own folder.
- **A stale hash refused on a plain-folder vault names the file.** In a batch or a move with link rewrites, the refusal didn't say which file had changed.
- **`batch_execute` no longer echoes the content it wrote.** Each record's `operation` was a debug dump of the request, content included (12.9 KB for a 14-page ingest); it's now one line, such as `moved a.md -> b.md`. A batch refused before it wrote anything said `failed_at: null`; `failed_at` and the error now name the operation that stopped the batch and its path. Each record also gains `type`, `path` (for a move, where the note is now), `status` (`applied`, `failed` or `not_applied`), the note's new `hash` and `links_updated`, the notes and canvases whose links it rewrote. Records still list the operations that ran, and the top-level `partial` says when a plain-folder batch stopped partway.
- **Search ranks by relevance.** Every word ran as a fuzzy prefix query, which tantivy scores as a constant, so `rust` matched `must` and `restaurant` as strongly as a note about Rust, `AI` matched any word starting with a or i, and results came back tied, in index order. Words are now plain BM25 term queries over a note's names (title, file name and aliases, weighted highest), its text and property values, and English stems at low weight, plus a clause for all the words, and the phrase reorders the best 25. Only when nothing matches are longer words the vault lacks respelled to its words one edit away. On a known-item test of 19 queries, the right note ranked first for 8 before and for all 19 now.
- **A filtered search returns every match.** Filters ran after the hit list was cut to twice the page, so a search by tag or folder returned a fraction of its matches and said nothing was cut. Tags, folders and property words are now part of the query, and `total` is exact. `tags` matches nested and inline tags and ignores case and a leading `#`.
- **Search finds Chinese, Japanese and Korean words inside a sentence, a full Git SHA, property values and aliases.** The tokenizer gives each CJK, kana or hangul character a word of its own and drops no word for its length.
- **`exclude_paths` leaves out a folder or one exact note.** It was a suffix test, so `b.md` also dropped `projects/tab.md`.
- **Equal scores are ordered by path**, so re-indexing a note no longer reorders a page.
- **`find_duplicates` finds every pair above its threshold.** It cut candidates by SimHash distance, which is no bound on the score it then reported: of 32 pairs above 0.8 in a test vault it listed 16. Two notes with no body were "exact duplicates" at 1.0, and two unrelated notes could pass 0.5. Candidates now come from the TF-IDF vectors themselves, and each is scored exactly.
- **`find_similar` keeps short words and splits words as search does.** `AI`, `ML`, `UX` and `Go` were dropped, and a Chinese or Japanese clause was one word.
- **`find_similar` and `compare_notes` resolve paths as `read_note` does.** `./rust.md` or `sub/../rust.md` matched nothing. `compare_notes` on one note twice now scores 1.0.
- **Similarity scores stay between 0 and 1, and in order.** A query could read the corpus while a re-index moved documents, ranking one note by another's norm and reporting scores above 1.0.
- **Configured vaults take their configured settings on every start.** A vault from `--vault` or the config file was skipped when the saved registry already held one of that name, so a changed folder, `allowed_operations`, `write_backend` or `excluded_paths` was ignored and every session used the old folder. Only vaults added at runtime are saved now.
- **A call that names its vault follows that vault's settings.** `read_note`'s hash format, the commit message requirement, `batch_execute`'s execution mode and the fanout backend check read the active vault's settings instead.
- **A call keeps one vault from start to finish.** A confirmed `delete_note` read the vault before asking and again after, so a `set_active_vault` landing while the question was open deleted the note of the same path in the other vault.
- **A vault removed in one process stays removed.** A conversation that started earlier wrote it back on its next `add_vault` or `set_active_vault`, and every later process registered it again. A save now writes only what that process changed.
- **A vault removed while its first call was opening it leaves nothing behind.** Registering another folder under the same name served the removed one.
- **The default config file is found on Windows.** Its path came from `HOME`, which Windows usually leaves unset.
- **`add_vault` checks a registration before asking about it.** The user could be asked to confirm a registration that was then refused. The missing-folder error pointed at a `create_vault` tool that doesn't exist; it now says to pass `create: true`. A name over 64 characters is refused for an existing folder too. `remove_vault` of the active vault says which vault is active afterwards.
- **Error messages give the right next step.** Every conflict said to read the note again and retry with its hash, which is wrong for a note that already exists and for uncommitted Git changes. Internal ticket ids, Rust type names and `Some(...)` are gone from messages, and a missing template, audit entry or vault is no longer "Not found in graph". `read_note` on a folder or a file that isn't UTF-8 is bad input, not an internal error.
- **`config.example.yaml` lists `tool_visibility.hidden_tags`**, and a test starts the server from the example.
- **A Git-backed vault reads the index from disk before each write.** After an outside `git commit`, every later write was refused as "staged changes" until a restart, and a write could put back an index without a change the user had staged.
- **A fanout merge takes the same guards as a write.** It overwrote uncommitted work in the base vault, and a failure after the ref moved left every later write refused.
- **A note checked out with CRLF line endings can be written.** With `core.autocrlf=true` (the Git for Windows default) or `eol=crlf`, every write was refused as "differs from HEAD" though `git status` was clean. Notes are compared through Git's line-ending filters.
- **A write inside a submodule is refused.** The commit dropped the submodule from the vault. An executable file also keeps its mode when written.
- **A conflicted fanout merge keeps the fanout's work.** It deleted the branch holding the fanout's commits, so the retry the error suggested couldn't work.
- **The HEAD watcher no longer reports TurboVault's own commits as outside ones.** Each write fired the change listener twice, and the plugin change feed reported it as made by someone else.
- **The outside-edit refusal sends the agent to read the note.** It named the hash that would let the write go ahead, so an agent could write over a person's edit without reading it.
- **A move or an overwrite keeps a copy of what it replaces.** A rename onto an existing note recorded only the moved note, and notes saved in another encoding kept no copy. Undoing such a move brings both notes back.
- **A move that changes no bytes is recorded as a MOVE.** A default move on a plain-folder vault with nothing linking to the note wrote a create and a delete. One that rewrites links is still a write and a remove, undone together through its `transaction_id`.
- **Snapshots are written atomically and checked against their id.** A snapshot cut short by a crash was restored into a note as if it were whole.
- **`query_metadata` matches list elements, numbers and dates.** `tags: contains("work")`, the tool's own example, found nothing for `tags: [work, home]`. Equality compares against a value's text, so `priority: 5` and `published: "true"` match, and `<` and `>` compare numbers or ISO dates.
- **A task's tags include every `#tag` on its line**, as the Tasks plugin reads them, and every field emoji works with or without the variation selector, including 📆, 🗓 and ⌛. Any one status character is read, as the document parser reads it.
- **Bases read property names, dates and group order as Obsidian does.** `note.due-date` was a subtraction, an ISO date was text, and `groupOrder` was ignored. `replace()` replaces every occurrence, `link.linksTo(file)` works, dates subtract into durations, list literals parse, and text sorts ignoring case.
- **Periodic notes fill Periodic Notes templates as the plugin does.** A bare `{{date}}` is the note's own name format, offsets such as `{{date+1d:FORMAT}}` are filled, moment's long date tokens render, and `X` is no longer off by the UTC offset. Locale weeks follow the Calendar plugin's `localeOverride` and `weekStart`.
- **`query_frontmatter_sql` keeps fractions when notes mix whole and decimal numbers.** An integer ahead of `4.5` made `SUM` and `MAX` truncate and `4 = 4.5` hold.
- **`diff_notes` pairs rewritten lines in order**, so three lines rewritten in place are three changes. With `operation_id` it refuses an audit entry about another note.
- **`note_quality` counts frontmatter tags, and Chinese and Japanese words by character.** A note tagged through Obsidian's Properties editor was told to add tags, and a long Chinese note had three words.
- **Templates write every field given.** A task's `due_date` and a doc's `tags` were accepted and written nowhere. A field the body has no place for is now a property, and a field left out takes its default.
- **The broken links export is ordered**, by note, line and target, and the low link density advice goes by links per note rather than by every possible pair, which rose with the vault.
- **`validate_vault` reports broken links and frontmatter that can't be read**, which it passed, and no longer raises a correct Markdown link to a website as a URL in a wikilink.
- **`generate_index` writes links that resolve.** Entries for notes with a space in the name weren't links, a subfolder was linked as a folder Obsidian can't follow, and an index was written into a folder of sources. A refresh is one plan, so one commit on a Git-backed vault, and a folder that isn't there is an error.
- **A missing page is listed under the same spelling on every run.**
- **A refusal by an immutable folder or the conventions note says what to do instead**, and isn't told to use another vault.

4.1.0 also updates pulldown-cmark past a panic on malformed Markdown; upgrade from 4.0.x.

### Changed

- **The Docker image is based on Debian 13 (trixie).** Debian 12 left regular security support in June 2026. The image has glibc 2.41 and OpenSSL 3.5 in place of 2.36 and 3.0, and is built with Rust 1.100.0. If you build on it, packages come from trixie and `adduser` is no longer preinstalled (`useradd` is). If you copy the binary out of it, the image it goes into needs glibc 2.38 or later, which Debian 12 doesn't have. The release archives are built separately and are unaffected.
- **`turbovault-vector` and `turbovault-plugin-vector` move to 0.2.0.** With `model2vec-rs` 0.5, `Model2VecEmbedder` is no longer `UnwindSafe` or `RefUnwindSafe`, so code that relied on either, for example by holding one across `std::panic::catch_unwind`, no longer compiles. `turbovault-plugin-vector` moves with it because its API names turbovault-vector's types. Nothing else in either API changed.
- **Every crate's package carries the license text.** Each crate published to crates.io now includes the MIT `LICENSE` file, which the license asks every copy to include.
- **`--auth-mode jwt` is stricter about the tokens it accepts.** TurboVault now requires turbomcp 3.7.2, which validates tokens with `jsonwebtoken` 12: a token whose `crit` header names an extension the server doesn't understand is refused, and so is one whose `sub`, `iss` or `aud` has the wrong JSON type. Tokens from a standard OAuth authorization server are unaffected.
- **The HTTP transport no longer trusts a browser page from localhost.** With turbomcp 3.7.2 a page served from localhost, such as MCP Inspector, is refused unless its exact origin is in `--allowed-origins`, as on any other host. Clients that aren't browsers send no `Origin` and are unaffected. To admit a local page, pass its origin, as in `--allowed-origins http://localhost:6274`.
- **Dependencies refreshed.** `model2vec-rs` 0.5 for the vector plugin, in `turbovault-vector` 0.2.0: it takes an embedding's token limit from the model's `config.json` and uses 512 when the model sets none, which is what 0.4 always used. `jsonschema` 0.63 (tests). Every other package in both lockfiles is at its latest compatible version that has been out for a week; newer ones, such as `hyper` 1.13, `clap` 4.6.10 and `zstd` 0.14.5, wait until they have. The turbomcp requirement is 3.7.2. The Docker image builds on Rust 1.100.0.
- **`delete_note` refuses a note other notes link to, on a plain-folder vault too.** `force` defaulted to true there, so a linked note was deleted and its links left broken; it now defaults to false, as on a Git-backed vault and in a batch. A caller sees the delete refused with the notes that link to it. To delete it anyway, pass `force: true` (or `on_backlinks: "force"`), as the refusal says. `on_backlinks` is now honored whatever `force` is, an unknown value is refused, and the confirmation question says how many notes and canvases link to the note.
- **`move_note` rewrites the links to a note on a plain-folder vault too.** `update_backlinks` defaulted to false there, so a move left every link to the note broken; it now defaults to true, as on a Git-backed vault. A caller sees the notes that linked to it rewritten. To move it without touching them, pass `update_backlinks: false`. A move on a plain-folder vault that rewrites links is audited as a write and a remove, undone together through its `transaction_id`; one that rewrites nothing is still one MOVE.
- **`move_file` never replaces what is at its destination unless asked to.** It replaced whatever was there, a note included. A caller sees the move refused, saying a file is already there. To replace it, pass `dest_expected_hash` with its hash from `read_note`, or `"blind"`, as the refusal says; a client that supports elicitation then asks the user to confirm. `move_note` refuses a taken destination with the same message.
- **`move_note` refuses a file that isn't a note.** It tried to read an image or a canvas as a note and failed with an encoding error. A caller sees an invalid-input error that names `move_file`, which renames any file byte for byte and updates the links to it.
- **A batch `WriteNote` with no `expected_hash` only creates**, as `write_note` does, and `CreateNote` never replaces a note whatever `force` says. A caller sees the batch refused, naming the note that exists. To replace it, use `WriteNote` with the note's hash from `read_note` as `expected_hash`, or `"blind"`, as the refusal says.
- **A batch refused before it writes anything records the operation that refused it.** `records` was empty for such a batch, and `failed_at` was `null`. It now holds one record, for that operation, with its `error`, and `failed_at` is its index, as a batch that stopped partway already reported. A client that counts records sees one where it saw none.
- **Search scores and order change.** Scores are BM25 mapped to 0..1 as `s / (s + 5)`, a fixed mapping rather than one relative to the top result, so a score means the same in any result list over the same vault. Every score and most rankings differ from 4.1. `search` takes no score threshold. `find_duplicates`' `threshold` is a TF-IDF cosine, which this mapping doesn't touch, but the new word splitting (short words kept, CJK split per character) shifts cosines, so a threshold tuned on 4.1 may need retuning.
- **The persisted search index is rebuilt on the first open after the upgrade** (`SEARCH_INDEX_VERSION` 3). A 4.1 binary opening it after a downgrade finds a layout version it doesn't know and rebuilds its own index too; it never reads the new one.
- **`find_similar` and `compare_notes` answer not found for a path with no note.** They returned a successful empty answer, and `compare_notes` reported two different notes.
- **An offset past 1000 on a ranked list is refused.** `search`, `find_similar`, `suggest_links`, `find_stale_notes` and `analyze_grounding` lowered it to 1000 without a word and offered the same `next_offset` again, so a caller following it looped. The refusal names the furthest offset; narrow the request to see further. A page that ends past 1000 offers no `next_offset` and keeps `truncated: true`.
- **`find_similar` is described as matching words, not meaning.** It is TF-IDF over the words notes use; the description said "by meaning rather than exact words".
- **A missing vault folder stops startup instead of being created.** `VaultConfig::validate` made a folder that didn't exist, so a mistyped `--vault` or config path served an empty vault. The server now refuses to start, naming the folder. To make a new vault, create the folder first, or use `add_vault` with `create: true`. The error says so.
- **`VaultConfig::validate` no longer creates the vault folder.** For library callers: it checks the folder exists and returns a `ConfigError` naming it when it doesn't. Create the folder before validating a config for a new vault.
- **`get_vault_context` with a `vault` argument reports the server's active vault as `active_vault`.** It reported the named vault there, which told an agent the wrong active vault and could send its next writes, those that name no vault, into another one. `active_vault` now always holds the vault calls without a `vault` argument use, and the vault the answer describes is in the new `vault` field.
- **An unknown `vault` argument is a tool error listing the registered vaults.** It was a JSON-RPC error, so a client that showed only tool errors to the agent hid it.
- **`is_default` in the config file chooses the active vault.** It was ignored: the first vault registered became active, so a config that marks another vault starts on that one now. At startup the active vault is the `--vault` vault, else the one marked `is_default`, else the one the registry remembers, if it's still registered, else the first; what the configuration names always wins over what an earlier session left active. The key is optional, as the examples always showed. Marking two vaults stops startup, saying to remove `is_default` from all but one. The server logs which vault is active at startup and why.
- **An unknown `allowed_operations` name stops startup.** It left the server running with the vault unchecked until it was first opened, so a misspelled name meant to lock a vault down left it open. The error names the vault and the value and lists the valid names.
- **On a Git-backed vault, a write is refused while another branch than `git.branch` is checked out.** The setting was documented and never read, so commits landed on whatever branch was checked out. The error names the branch to check out. To write to whichever branch is checked out, as before, remove `git.branch`.
- **Git commits are authored as `git.author`**, fanout merges included. They were always `TurboVault <turbovault@localhost>`, which is still the default without `git.author`. To keep that identity, leave `git.author` out.
- **A write based on a person's uncommitted edit goes ahead on a Git-backed vault.** Such a note could not be written at all, and the retry the error suggested could never work. A write whose `expected_hash` is the hash `read_note` returned for the file as it is now first commits the person's edit to that one note, on its own (`Outside edit to <path>`), then lands on top of it, in one ref move. That commit is authored as the repository's own `user.name` and `user.email`, since the content is the person's, with TurboVault as committer; without an identity it falls back to `git.author`, then the default. Only the note being written is committed, never the person's other uncommitted files, and TurboVault pushes nothing. `edit_note`, `update_frontmatter` and `manage_tags` with no hash, on their own or in a batch, are held to the text they read, so they go ahead the same way. Staged changes still refuse every write. To keep 4.1's refusal, set `git.commit_outside_edits: false`; the refusal then says to commit or discard the edit. `VaultGitConfig::commit_outside_edits` is new.
- **Open fanouts survive a server shutdown.** Every shutdown, which happens whenever a client closes its connection, abandoned every open fanout and deleted its work. They now stay until their merge lands or they are abandoned, and `list_orphan_fanouts` lists them. Abandon one with `fanout` and `action: abandon`.
- **Snapshot retention applies when a vault opens and with the first new snapshot.** It applied only after a process's 32nd new snapshot, so a server running one process per conversation never pruned. This affects only a `ServerConfig` with `snapshot_retention` set, which library callers pass to `ObsidianMcpServer::with_config`; the server binary sets no limit, so it keeps every snapshot as before. **If you set a limit and want to keep your snapshots, raise or remove `snapshot_retention` before upgrading:** the first open after the upgrade deletes the snapshots past it. The pass runs in the background after the vault opens, and the log says how many it pruned.
- **`query_metadata` refuses text after one condition.** It was ignored, so a query with two conditions matched nothing without a word. The error points at `query_frontmatter_sql`, which takes any number.
- **`vault_health` gives one score and verdict at every depth.** The quick check scored broken links and orphans only, so a vault could be healthy at depth quick and unhealthy at depth full; dead ends and isolated clusters now count at every depth, so a vault's quick score can drop. `hub_notes_count` is left out below depth full, in `vault_health` and in `get_vault_context`, instead of reported as 0; run `vault_health` with `depth: full` for it.
- **A template create refuses a value that doesn't fit its field**, such as a date that isn't a real calendar date or a choice the field doesn't offer. It wrote such values as given.
- **The SQL `links` table includes broken links**, with `is_valid = FALSE`, so the crate's own broken-link query finds them. A query counting rows in `links` counts them too; add `WHERE is_valid` for the 4.1 count.
- **`generate_index` keeps a hand-written index.** It replaced any `index.md` it found, a curated catalog included, and a dry run gave no sign. An index is now replaced only when this tool wrote it (it ends with a marker, or has the shape earlier versions wrote); pass `replace: true` to replace any. Each index reports its status: `written`, `unchanged`, `would_write` or `hand_written`. `OkfTools::generate_index` keeps its signature and its replace-everything behavior for library callers.
- **`okf_validate` checks against OKF 0.3.** A document with no `type` is "not a concept" and leaves the bundle conformant, where 0.1 required a type on every document; a frontmatter block that doesn't parse as a mapping is now what makes a document non-conformant. The result reports the version it checked against. `limit` and `offset` page the documents when given; without them every document is returned, as before, and `success` is false when one doesn't conform.
- **`validate_vault` returns lint issues alongside validation ones**, so a vault that passed may now report issues. They are warnings and notes, so they don't change `passed`. Pass `checks` to run only some.
- **`validate_vault` reports frontmatter that can't be read as an error**, so a vault with such a note now has `passed: false`. The note was passed before, though Obsidian shows its properties as invalid and every tool that reads a property skips it. Each such issue gives the note's path and the line the YAML parser stopped at; `validate_vault` with `checks: ["frontmatter"]` and `min_severity: error` lists only them. Fix the YAML, or pass `checks` without `frontmatter` to leave them out.
- **`analyze_grounding` counts a link to a source, and `sources` entries, as citations.** Only a `# Citations` list counted, so a page that cited its source the Obsidian way was ungrounded; such pages now count as grounded, and the index, the log and the sources themselves aren't asked for citations. Grounding counts and scores change.
- **`next_steps` and `get_vault_context`'s tool groups name only tools the client lists.** They named advanced tools the default list leaves out, which an agent couldn't call.
- **The `vault` parameter's description is one line**, down from 192 bytes on 47 tools. What naming a vault doesn't do is in `list_vaults`' description.
- **The conventions note is served only when the vault has a `.turbovault.yaml`.** To have agents follow a vault's `AGENTS.md`, add a `.turbovault.yaml` (it can be empty, or say `conventions: AGENTS.md`).
- **`add_vault` refuses a folder that overlaps a registered vault or is protected.** Registering a vault's parent, a folder inside a vault, or a `.git` or `.obsidian` folder used to work. Register one of the two folders, not both.
- **`add_vault` with `create` refuses a folder that already holds files.** To use an existing folder as a vault, call `add_vault` without `create`.
- **A bearer token file other users can open stops startup.** Run `chmod 600` on it, as the error says.
- **The WebSocket transport refuses a browser page from localhost unless its origin is listed.** Pass `--allowed-origins` (or `TURBOVAULT_ALLOWED_ORIGINS`) with the page's origin to admit it. Clients that aren't browsers send no origin and are unaffected.
- **Note resources are off when `read_note` is disabled or hidden**, by `--disabled-tools`, an allowed-tools list that leaves it out, or a disabled tag. Allow `read_note` to serve them.
- **`find_duplicates` refuses a `threshold` outside 0 to 1** with an invalid-params error. It took any number.
- **`query_frontmatter_sql` holds `SERIES`, `REPEAT`, `LPAD` and `RPAD` to a limit.** `SERIES` makes at most 1000 rows, the result cap, and one `REPEAT`, `LPAD` or `RPAD` call builds at most 10,000 characters; a call past the limit is refused, naming it. `REPEAT` refuses a negative count, `LPAD` and `RPAD` an empty fill, and those three may nest two deep. An expression nested more than 128 deep is refused. For longer text, build it in the caller from the rows.
- **`visualize` writes its page under TurboVault's cache folder by default.** It wrote `viz.html` into the vault. Pass `output: "viz.html"` to write it there, as before; a file already there is replaced only if `visualize` wrote it.
- **A name that folds to a protected or excluded one is refused**, such as `.Obsidian/app.json` or `node_modules./x.md`. Rename the file in the vault if it was meant to be a note.
- **`edit_note` refuses an edit that runs out of its work limit**, saying so, where it used to keep searching. Give a SEARCH that matches exactly, or raise `max_fuzzy_budget` in a library `EditConfig`.
- **Three more calls can ask for confirmation**: a blind `write_note` over a note, `generate_index` with `replace` over a hand-written index, and a `rollback_note` that deletes a note. A call whose question would name more than 50 notes is refused. Run the server with `--no-confirm-destructive` to turn confirmation off.

### Deprecated

- **`batch_execute`'s top-level `changes` list.** Each record's `operation` holds the same line, so read `records` instead. `changes` keeps its 4.1 meaning through 4.x, is marked deprecated in the tool's output schema and description, and is removed in 5.0.
- **`find_stale_notes`' quality score fields** (`overall_score`, `readability`, `structure`, `completeness`, `staleness`, `recommendations`). Call `note_quality` on the paths it returns, or pass `compact: true`. They are marked deprecated in the tool's output schema and description, and are removed in 5.0.

## [4.1.0] - 2026-11-18

Security fixes in `visualize`, `batch_execute`, `add_vault` and search, two fixes to how notes and relative links are resolved, and a dependency refresh. It adds one public function, `LinkGraph::resolve_from`. Every crate moves to 4.1.0 with the workspace; turbovault-vector, turbovault-plugin-api and turbovault-plugin-vector are unchanged.

### Security

- **The `visualize` page no longer runs script from a note.** A note's `resource` was made a link whatever its scheme, so a `javascript:` one ran when clicked, and note names in the "Cited by" list went into the page as HTML, so a crafted file name could run script when its backlinks were shown. A vault someone shares with you could do either. Names and resources are now escaped, `resource` is a link only for `http` and `https`, and the three scripts the page loads from jsDelivr are pinned by hash.
- **`batch_execute` asks before it deletes or replaces notes.** `delete_note` and a `move_note` that replaces a note ask the user to confirm, but a batch could do both without asking. A batch now asks once, naming the notes it deletes and the ones its moves replace.
- **`add_vault` asks before it gives the agent a folder.** Registering or creating a vault gives the agent read and write access to it, and on stdio any folder outside the refused ones could be registered without the user knowing. `--allowed-vault-roots` still limits where vaults can go.
- **Search runs on `tantivy` 0.27.** Its query parser no longer takes exponential time on deeply nested queries, and no longer panics or loops on malformed input, which an agent's `search` call could send. It also fixes unsound unsafe code in the doc store and string columns, an out-of-bounds write on a corrupt index, and moves to `lru` 0.18.5, so the RUSTSEC-2026-0253 ignore is gone. The index on disk is a cache: one written by 0.26 is rebuilt on first use if 0.27 can't open it. `tokio` is required at 1.54 or later (RUSTSEC-2026-0386).

The two new confirmations ask through elicitation when the client supports it, and `--no-confirm-destructive` turns them off with the rest.

### Fixed

- **A note addressed in another case is the same note.** On macOS and Windows, `projects/roadmap.md` opens `Projects/Roadmap.md`, but a write through it was indexed under the name as written, so the one file became two notes in the cache, the link graph and search, with doubled backlinks and search hits, and every freshness pass reported it again. A path now takes the stored spelling of every part of it that exists, so `PROJECTS/New.md` is created as `Projects/New.md` too. On macOS the same holds for a name whose accents are written in another Unicode form. A filesystem that tells names apart by case is left alone.
- **A relative link names the note at that path from its own note's folder.** `[notes](../x/notes.md)` in `projects/y/src.md` means `projects/x/notes.md`, but every link was resolved as if it had no source, by name and path suffix, so it could land on `archive/x/notes.md` instead. Backlinks, broken links and graph tools counted the wrong note, and a move or delete rewrote links in notes that didn't point at it. A `./` or `../` target is now resolved from its note's folder first, then by the usual rules. `LinkGraph::resolve_from` is new.

### Changed

- **Dependencies refreshed.** `tantivy` 0.27, `model2vec-rs` 0.4 (the vector plugin), `jsonschema` 0.61 (tests), `uuid` 1.29, and every package in the lockfile at its latest compatible version. The workspace resolves with Cargo's resolver 3, so `cargo update` keeps to versions the 1.90 MSRV builds. `chrono` is now flagged unmaintained (RUSTSEC-2026-0543); it is ignored with the reason, since `gluesql`, `oauth2` and `turbomcp` 3 link it as well as our own crates. The Docker image builds on Rust 1.99.1, and every GitHub Action is at its latest release a week old or more.

## [4.0.2] - 2026-10-16

A security fix. Every crate moves to 4.0.2 with the workspace; turbovault-vector, turbovault-plugin-api and turbovault-plugin-vector are unchanged.

### Security

- **`batch_execute` can no longer write outside the vault through a symlinked folder** ([GHSA-vqx4-9ppx-hpcr](https://github.com/Epistates/turbovault/security/advisories/GHSA-vqx4-9ppx-hpcr), affects 2.0.0 to 4.0.1). `VaultManager::apply_changes` checked each path in a plan, then applied the plan with the paths as written. The check reads `..` lexically, and the OS reads it after following a symlink in front of it, so with `linked` a symlink to a folder outside the vault, `linked/../x.md` was written next to that folder. A plan is now applied with the paths that were checked, its precondition paths are checked too, and every write refuses a path that isn't a plain vault-relative one. The single-note tools were not affected.
- `SECURITY.md` lists 4.x as the supported version.

## [4.0.1] - 2026-10-14

Parser fixes and a rustls update. Every crate moves to 4.0.1 with the workspace; turbovault-vector, turbovault-plugin-api and turbovault-plugin-vector are unchanged.

### Fixed

- **An empty fenced code block no longer swallows the paragraph after it.** A fence with nothing in it was never closed, so the text after it was added to the next code block, and the paragraph between them was lost. This happened at the top level and inside list items.
- **A code block's language is the first word of its info string**, as CommonMark describes it. The whole string was kept, so rustdoc's `rust,no_run`, Docusaurus and mdBook's `python title="x"` and Pandoc's `{.python}` matched no language.
- **A table inside a blockquote keeps its cells.** Its text went into the quote's text, so the table came back with empty cells and the quote read `qr12` for a table of `q`, `r`, `1` and `2`. The table is rebuilt inside the quote, alignments and links in cells included.

### Security

- **rustls 0.23.46**, for four advisories published on 2026-10-14: [RUSTSEC-2026-0346](https://rustsec.org/advisories/RUSTSEC-2026-0346) (`Debug` output of a client session exposes TLS secrets), [-0347](https://rustsec.org/advisories/RUSTSEC-2026-0347), [-0348](https://rustsec.org/advisories/RUSTSEC-2026-0348) and [-0349](https://rustsec.org/advisories/RUSTSEC-2026-0349). TurboVault reaches rustls through turbomcp's HTTP transport, the JWKS fetch for `--auth-mode jwt`, and telemetry export.

## [4.0.0] - 2026-10-13

The tool surface is reworked for 4.0: 79 tools become 52, every vault-scoped tool takes an optional `vault`, and `tools/list` shows the core tools by default. [docs/migration/4.0.md](docs/migration/4.0.md) maps every old tool name to its replacement.

### Added

- **`validate_vault` is a tool.** The 3.3.0 notes said to run it after upgrading, but no MCP tool exposed it. It checks one note or the whole vault for pre-1.9 `tags`, `aliases` and `cssclasses`, frontmatter that doesn't parse, broken links and malformed content, names the note and line of each issue with a suggested fix, filters by `min_severity` and pages.
- **An optional `vault` argument on every vault-scoped tool**, naming the registered vault the call runs against. It defaults to the active vault, and naming one doesn't change the active vault, so concurrent HTTP sessions and stateless clients don't depend on one global active vault. An unknown name is refused with the names that are registered.
- **`--show-advanced-tools`** (`TURBOVAULT_SHOW_ADVANCED_TOOLS`, `tool_visibility.show_advanced_tools`) lists the advanced tools that `tools/list` leaves out by default.
- **Canvases:** `read_canvas` and `write_canvas` read and write Obsidian canvases (JSON Canvas 1.0). Writes are validated against the spec and keep Obsidian's own layout, and fields the spec doesn't define are preserved.
- **Bases:** `query_base` runs an Obsidian base's filters, formulas, sort, grouping and limit over the vault's notes. A Bases function TurboVault doesn't evaluate is refused by name rather than guessed at.
- **Tasks:** `query_tasks` finds tasks across the vault by status, due and scheduled dates, tag, folder, priority and text. It reads Tasks plugin emoji and Dataview fields.
- **Periodic notes:** `get_periodic_note` finds or creates the daily, weekly, monthly, quarterly or yearly note where the vault's Daily notes or Periodic Notes settings put it. A new note is filled from its template.
- **Audit entries say which tool call made them, chain to each other, and are synced to disk.** Each entry records the tool, request, client, user and session behind it, and the hash of the entry before it, so `audit_log` with `summary` can report whether any entry but the last was edited or removed since. Two processes writing one vault extend one chain. `snapshot_retention` in the server config bounds the snapshots rollback restores from, by count or by age; both are off by default, so nothing is deleted unless asked.
- **`rollback_note` takes `force`.**
- **Every tool advertises an `outputSchema`**, so a client can rely on the shape of `structuredContent` rather than discovering it. The schemas are derived from the types the tools return, and a test calls every tool on a real vault and checks each result against its schema, so the two can't drift apart.
- **`response_format: concise`** on `search`, `explain_vault` and `get_vault_context` leaves out what an agent rarely needs: each search result's `preview`, `outgoing_links`, `word_count` and `char_count`; `explain_vault`'s `structure` and `meta.alternatives`; `get_vault_context`'s `markdown_dialect` and `tools`. `detailed` stays the default, so a caller that doesn't ask gets what it always has.
- `turbovault-core`, `-graph`, `-audit`, `-vault` and `-tools` have an optional `schemars` feature that derives JSON Schemas for the types the tools return. A field those types skip when empty now also deserializes when it's absent.
- New in the crates: `VaultManager::ensure_fresh_now` (a freshness pass without the debounce, for an operation that rewrites notes by what links to what), `turbovault_core::is_note`, `ServerConfig::for_vault`, `VaultConfig::permits` and `validate_operations`, and `VAULT_OPERATIONS`.
- **Release archives carry signed build provenance and an SBOM attestation**, verifiable with `gh attestation verify`, and a CycloneDX SBOM is attached to each release. Every `.sha256` now covers the archive that ships, and native binaries embed their dependency list for `cargo audit bin`.
- **Multi-arch container images** (amd64, arm64) are published to `ghcr.io/epistates/turbovault` with each release. The Dockerfile builds the full release feature set with a locked, digest-pinned toolchain.
- **TurboVault can be listed in the official MCP Registry** as `io.github.epistates/turbovault`, from the new `server.json`.
- **A security policy** with private vulnerability reporting, a contributing guide, a code of conduct, and issue and pull request templates.
- **CI reports the semver bump the next release needs (and the release workflow enforces it), checks every feature on its own, advisories against a triaged ignore list, 90% coverage and the write-safety burndown**, and runs fuzzing, property tests and 10,000-note benchmarks on a schedule.
- **The search index persists between runs.** It lives under TurboVault's cache directory (`search/` there, private to the user, never inside the vault), with each note's content hash, so a new process re-indexes only the notes that changed since: 258 ms instead of a 1.5 s rebuild at 50,000 notes. An index written for another version or vault, or damaged, is rebuilt; one another process is writing is left to it, and this process indexes in memory. `TURBOVAULT_SEARCH_INDEX=memory` keeps every index in memory.
- New in the crates: `VaultManager::cached_notes`, `cached_note` and `notes_validated` (the note cache shared rather than copied), `LinkGraph::degrees`, `backlink_sources`, `backlink_source_count` and `forward_link_targets`, `HealthCounts`, `HealthReport::score` and passes on `HealthAnalyzer` for each issue alone, `SearchEngine::for_vault` and `open`, `SimilarityEngine::apply_changes` and `pair_details`, `DuplicateTools::find_duplicates_with` and `compare_notes_with`, `VaultCache::cache_root`, and `PathValidator::real_root` and `resolve_in_vault_at`.
- **Every note is an MCP resource**, `obsidian://note/{vault}/{+path}`: listed (paged at 500), read as markdown under `read_note`'s rules, and published as a resource template. A client that subscribes to a note is told when it changes, whether TurboVault or another editor changed it, and a client that lists resources is told when notes come and go. Search results add a `resource_link` to each note they return.
- **Workflow prompts and completion.** `triage_vault`, `repair_broken_links`, `review_period`, `summarize_note` and `ground_draft` steer an agent through the tools for each job, and `completion/complete` fills their arguments and the note template's vault and path.
- **Slow tools report progress and honour cancellation.** `vault_health` (`depth: full`), `explain_vault`, `note_quality`, `find_duplicates`, `export`, `batch_execute` and `add_vault` report their stages to a client that sent a progress token, and a cancelled call stops before it changes anything.
- **Destructive calls ask first, when the client can ask.** `delete_note`, a `move_note` that replaces a note, and `rollback_note` with `force` ask the user to confirm through elicitation. Declining changes nothing; a client without elicitation behaves as before, and `--no-confirm-destructive` turns asking off.
- **Traces and metrics.** `--otlp-endpoint` exports traces over OTLP and `--metrics-port` serves Prometheus metrics on loopback, both off unless set, with `--service-name` naming the service. Every tool call is a `tool_call` span carrying the tool, vault, outcome and duration, and counts toward `mcp_tool_calls_total` and `mcp_tool_duration_seconds`; no arguments or note content are recorded.

### Changed

- **`tools/list` shows the 30 core tools by default.** The 22 advanced ones (audit and rollback, fanout, exports, OKF maintenance, quality and duplicate analysis, SQL, `move_file` and the like) stay callable by name and are listed with `--show-advanced-tools`; an `allowed` list lists whatever it names.
- **No tool mixes reading and writing**, so every tool's read-only and destructive hints describe all of what it does: `manage_tags` adds or removes, and listing a note's tags is `get_notes_info` with `include_tags`.
- **Response shapes that changed with the merges:** `list_vaults` returns `{active_vault, vaults, config}`, `graph_report` returns `{kind, items}` (hubs as `{path, connections}`), `compare_notes` adds `link_strength`, and `get_notes_info` returns requested frontmatter values (`null` for a missing key, which used to be an error) and tags.
- **Dependencies refreshed.** `uuid` 1.28, and every package in the lockfile is at its latest compatible version, among them `hnsw_rs` 0.3.5, which no longer pulls in the unmaintained `bincode` 1.x, so its advisory ignore is gone. Every GitHub Action is at its latest release. The Scorecard action was pinned to a tag object, which Actions can't run, and is now pinned to its commit.
- **Errors say what kind of failure they are.** `turbovault_core::Error` is `#[non_exhaustive]`, and gains `OperationNotAllowed` (a vault's `allowed_operations` refusing a change) and `IoAt` (an I/O error that keeps its path, which `Error::io_at` now makes for every kind but a missing file). `Error::path()` returns the path any error names. Bad arguments that were reported as configuration errors, so a client was told the server was unavailable, are now validation errors: invalid vault names and templates, a bad write mode, batch refusals, tag operations and rejected SQL. Malformed frontmatter is a parse error, and search index, Git task and backlink lookup failures are internal.
- **Public types that grow are `#[non_exhaustive]`:** `ServerConfig`, `VaultConfig`, `VaultGitConfig`, `SnapshotRetention`, `TaskItem`, `ValidationIssue`, `AuditEntry`, `AuditStats` and `ChainVerification`, and the enums `ConfigProfile`, `WriteBackend`, `LinkType`, `CalloutType`, `Severity` and `TaskStatus`. Outside their crate, build them from `Default` and set fields, or use `ServerConfig::with_vaults`, `SnapshotRetention::with_max_count` / `with_max_age_days` and the `VaultGitConfig::with_*` builders. `WriteBackend::name` gives a backend's config spelling.
- **No more glob re-exports.** `turbovault-graph`, `turbovault-vault` and `turbovault-tools` no longer re-export all of `turbovault_core::prelude` from their roots, and `turbovault` no longer re-exports all of `turbovault-tools`. Import core types from `turbovault_core`; each crate's `prelude` module still gathers them.
- **Profiles set only what they change.** Each profile sets its log level, and `minimal` turns off reconciling external changes; the rest of what they used to set was never read.
- **Logging is `tracing` throughout**, at the same levels with the same messages, so log lines sit inside the spans the tool dispatcher opens.
- **`turbovault-graph`, `-vault`, `-git`, `-sql`, `-vector` and `-parser` document every public item**, and warn on undocumented or unreachable public items. `VaultManager`'s implementation is split into modules by concern, with no change to its API.
- **Canvases count as links to the notes they show.** `get_links` lists them as backlinks, `delete_note` counts them before refusing, and moving a note re-points their file cards and text links in the same change.
- **A task keeps its checkbox character,** so in-progress `[/]` and cancelled `[-]` tasks are distinguishable from open ones. `TaskItem` gains a `status` field.
- **Every tool tells an agent how to call it.** Every parameter, including each `batch_execute` operation's fields, has a description of what it takes, its default and its limits, and every tool has a title and complete read-only, destructive, idempotent and open-world hints. Tool descriptions say when to use a tool rather than its neighbor.
- **List-returning tools page their results.** They take `limit` and `offset` and report `meta.pagination` (`total` where known, `returned`, `truncated`, `next_offset`), and a cut list says which offset continues it. Lists return 50 items unless asked for more, so a large vault no longer hands back megabytes: the centrality ranking was 44 MB at 100k notes. A frontmatter search returns 50 matches by default instead of 100, and `count` on a paged tool is the number returned.
- **A tool result's text block is compact JSON.** It was the same result pretty-printed, with indentation a third or more of its tokens. `structuredContent` is unchanged, and a plugin's text is left as the plugin wrote it. `explain_vault` lists its folders in sorted order.
- **Graph tools return vault-relative paths.** Backlinks, forward links, related notes, hubs, dead ends, clusters, cycles and broken-link sources were absolute paths on the server.
- **Tool errors say what kind of failure they are.** A missing note is not found, bad input or a stale `expected_hash` is invalid params, a protected path or a write `allowed_operations` refuses is permission denied, a tool the vault can't support is unavailable, and only a fault in the server is internal. Each error says what to do next where there's something to do: up to three close matches for a missing note, "read it again" for a stale hash, what a protected folder holds. No absolute server path appears in an error. A plugin's errors keep their kind the same way.
- **`rollback_note` refuses to discard edits made after the operation it undoes**, until `force: true`. It now goes through the vault's write path, with its write lock, protected paths and a precondition, and a rollback is recorded so it can itself be rolled back.
- **Git-backend writes cost the same however large the vault is.** One single-note write went from 197 ms to 20 ms in a 2,000-note vault.
- **Which of several same-named notes a bare link means no longer depends on scan order.** It's the one in the fewest folders, then the first by path.
- `AuditEntry` gains `context` and `prev_hash`, `AuditStats` gains `chain`, and `ServerConfig` gains `snapshot_retention`. Code that builds these with a struct literal needs the new fields.
- **A vault's own settings apply.** `max_file_size`, `allowed_extensions` and `reconcile_external_changes` set on a vault were ignored in favor of the server's. They now replace them for that vault.
- **A move writes the destination and rewrites links before it removes the source**, and a delete rewrites links before it removes the note, so on a plain-folder vault a failure partway leaves a copy behind rather than none. Without `expected_hash`, a move's source is now held to the content the move read, so an edit landing while the backlinks are read is refused rather than deleted with it.
- **Running `VaultManager::initialize` again rebuilds the note cache and link graph from the vault as it is.** It used to add to them, so a note deleted since stayed.
- **Large vaults are much faster.** Measured over MCP on 10,000 and 50,000 notes:
  - Health checks count and list without running the whole analysis, and suggest fixes for broken links from an index of note names: `vault_health` 879 ms to 16 ms and `explain_vault` 2.9 s to 0.18 s at 50,000 notes.
  - The similarity engine builds from the parsed notes, keeps terms as ids instead of strings, and takes changes in place, so a write no longer makes the next semantic search rebuild it: a cold build 7.4 s to 1.1 s and a third of the memory at 10,000 notes, a write with it built 230 ms to 21 ms, and the semantic search after it 7 s to 3 ms.
  - `find_duplicates` (20.7 s to 4 ms at 10,000 notes) and `compare_notes` use that engine's fingerprints and vectors; duplicate candidates are still every pair within the SimHash bound, compared in parallel.
  - Quality scores read the link graph once and score notes in parallel: `note_quality`'s vault report 12.6 s to 0.2 s at 10,000 notes. `find_stale_notes` scores only notes old enough to be stale.
  - Startup parses notes in parallel as it reads them and holds half the memory (1.9 GB to 0.9 GB after starting on 50,000 notes), and the note cache is shared with the tools that read it rather than copied to each.
  - A batch of changed notes, such as a pull, is read with overlapping I/O, parsed in parallel and applied a chunk at a time, and adding a note re-resolves only the broken links that could name it.
  - Graph analyses run off the async workers and count a note's links without cloning them.
  - The vector plugin's dense index takes new chunks into its live graph and skips removed ones, instead of rebuilding on the next search after any edit. `turbovault-vector` 0.1.2. Its persistence (a JSON file per note) and embedding under the engine's lock are unchanged for now.
- **Similarity, `find_duplicates` and `compare_notes` cover notes only**, as search does. `.txt` and `.canvas` files were scored too.

### Removed

- **28 tools, merged into the 51 that remain**, 52 with the new `validate_vault`. The migration guide has the full mapping. `get_backlinks` and `get_forward_links` are `get_links(direction)`. `get_hub_notes`, `get_dead_end_notes`, `get_isolated_clusters`, `detect_cycles`, `get_broken_links` and `get_centrality_ranking` are `graph_report(kind)`. `quick_health_check` and `full_health_analysis` are `vault_health(depth)`. `advanced_search`, `search_by_frontmatter` and `recommend_related` are `search`, with its filters or `related_to`. `semantic_search` and `find_similar_notes` are `find_similar`. `get_link_strength` is part of `compare_notes`. The quality, grounding, export and OFM guide pairs and families are `note_quality`, `analyze_grounding`, `export(report)` and `get_ofm_guide(guide)`. `diff_note_version` is `diff_notes` with `operation_id`, `get_template` is `list_templates(template_id)`, `create_vault` is `add_vault(create)`, `get_vault_config` and `get_active_vault` are `list_vaults`, the three fanout tools are `fanout(action)`, `audit_stats` is `audit_log(summary)`, and `get_metadata_value` is `get_notes_info(frontmatter_keys)`.

The library items below were unused, or marked for removal in this major release. A config file that still sets a removed setting loads as before, and the setting is ignored.

- **`turbovault-vault`:** `AtomicFileOps`, `FileOp` and `TransactionResult` (`atomic`), and `VaultWatcher`, `WatcherConfig` and `VaultEvent` (`watcher`). Writes go through the write substrate, and the freshness gate notices outside changes. `VaultManager::link_graph()`, which skipped the freshness gate: use `link_graph_flushed()`.
- **`turbovault-parser`:** the per-element parsers deprecated since 1.2, `parsers::{callouts, embeds, headings, markdown_links, tags, tasks, wikilinks}`, and `parsers::frontmatter_parser` with `extract_frontmatter`. The `parse_*` functions and `Parser` cover them.
- **`turbovault-core`:**
  - `metrics` (`Counter`, `Histogram`, `HistogramStats`, `HistogramTimer`, `MetricsContext`)
  - `resilience` (`RetryConfig`, `CircuitState`, `CircuitBreaker`, `FallbackStrategy`, `SimpleFallback`)
  - `CSVBuilder` and `TransactionBuilder`
  - `PathValidator::validate_path_exists` and `validate_multiple`, which skip the protected-directory policy; use `VaultManager::resolve_path`
  - `Error::Wrapped`, `Error::as_operation_not_allowed` and the `OperationNotAllowed` struct
  - the `ServerConfig` settings TurboVault never read: `enable_caching`, `cache_ttl`, `template_dirs`, `default_template_variables`, `editor_backup_enabled`, `editor_atomic_writes`, `max_backup_files`, `max_edit_history`, `backup_retention_days`, `link_graph_enabled`, `link_suggestions_enabled`, `max_link_suggestions`, `link_similarity_threshold`, `full_text_search_enabled`, `index_rebuild_interval`, `multi_vault_enabled`, `metrics_enabled` and `debug_mode`
  - `VaultConfig`'s `enable_caching`, `cache_ttl` and `template_dirs`
- **`turbovault-tools`:** `response_utils`, `ResponseFormatter` (`OutputFormat` stays), `SearchEngine::search_by_tags`, and `AnalysisTools::{list_orphaned_notes, detect_cycles, get_link_density, get_connectivity_metrics}`, which duplicated `GraphTools`.
- **`turbovault`:** the `stdio` feature, which enabled nothing; STDIO is always built in.
- **Dependencies:** `notify`, `tokio-util`, `walkdir`, `dashmap`, `config`, `log` and `parking_lot`.

### Fixed

- **The broken-links, health and analysis exports report the vault.** The broken-links export was always an empty list, the health and analysis reports always counted 0 broken links and scored health with a rough formula of their own, and every report named the vault "default". They now list each broken link with its suggestions, use the same counts and score as `vault_health`, carry the vault's name, and recommend fixes for what the vault actually has.
- **`config.example.yaml` only shows settings TurboVault reads.** It had `observability`, `search`, `link_graph`, `batch` and `performance` sections and keys such as `watch_for_changes` that were never read, so a config copied from it changed nothing. It now has the `vaults`, `tool_visibility` and `security` sections with their real keys, and a test loads it. The README, `CLAUDE.md` and everything under `docs/` were rewritten against the 4.0 code.
- **A vault created with `add_vault` (`create: true`) is restored after a restart.** `create_vault` never saved the vault to the cache, so it was gone the next time the server started.
- **`remove_vault` drops everything the server held for the vault.** Its audit log and snapshot store were left behind; each vault's state now lives in one place and goes at once.
- **Semantic search finds the true nearest chunks in a small vault.** An HNSW search is approximate, and on a graph of a few dozen chunks it missed the nearest one now and then, returning a far worse match in its place. Up to 4,096 chunks the dense index now compares the query with every vector, which is exact and takes about a millisecond; past that it searches the graph as before.
- **Search results report their backlinks.** `backlink_count` was always 0: it looked the note up in the link graph by its vault-relative path, and the graph is keyed by absolute path.
- **Re-parsing a note no longer leaves stale links in the graph.** An edge the note no longer declared could survive, showing as phantom backlinks, wrong hub and orphan counts, and `delete_note` refusing over a link that no longer existed.
- **Deleting a note shows its links as broken right away**, or re-points them to another note of the same name. An alias removed from a note's frontmatter stops resolving to it.
- **A Git-backed vault no longer gets stuck after a failed write.** If a commit landed but writing it out failed (another git process holding `index.lock`, a full disk, the process stopping), every later write was refused with "Git index contains staged changes". The next write, or the next start, now finishes it, leaving alone any file edited by hand in between.
- **Notes with names near the 255-byte limit can be written.**
- **Conversations sharing a project no longer drop each other's vaults** from the saved registry, and an unreadable registry is kept as a backup instead of being overwritten.
- **Direct-backend writes from separate processes on one vault no longer race.**
- **A vault removed while it was being added could be left as the active vault.**
- **Result counts are capped at every tool.** `advanced_search` with `limit: 0` panicked, and a huge limit could abort the process. Zero still means no results.
- **`query_frontmatter_sql` is bounded.** It runs only `SELECT` statements, on a blocking thread, for at most 10 seconds, and returns at most 1000 rows, with `truncated` and `total_rows` when cut.
- **`SELECT *` from the `files` table returns its rows.** It came back as `{"type": "other"}`.
- **Moving a note rewrites reference links to it.** A reference link, `[text][ref]`, `[ref][]` or `[ref]`, takes its destination from a definition elsewhere in the note, `[ref]: old.md`, and that definition was left pointing at the old path. It's now re-pointed the way an inline Markdown link is, keeping its form, escaping, fragment and title, so every link through it follows the move. Deleting a note marks its reference links stale as well, and `[ref][]` is now struck through whole rather than as `~~[ref]~~[]`. `parse_reference_definitions` is new in `turbovault-parser`.
- **`get_ofm_guide` lists the sections its guides have.** The syntax guide and quick reference listed sections that weren't there.
- **Every provider reports the release version.** They announced 2.0.0, and the server now gives its title and website.
- **A wikilink is no longer also a Markdown link when a definition shares its name.** CommonMark reads the `[Note]` inside `[[Note]]` as a shortcut reference whenever the note defines `[note]: ...`, so the wikilink was reported a second time, as a link to that definition's destination, adding a backlink to whatever it pointed at.
- **Moving or deleting a note sees links added to it moments ago.** The freshness check is debounced, so a link added in Obsidian within the last half second (up to 30 seconds on a large vault) was missed: a move left it broken, and `delete_note` went ahead despite it. The SQL `links` table and cycle detection also read the link graph without checking freshness at all.
- **A move or delete that stops partway says what already landed**, instead of returning the bare error of the step that failed.
- **Search no longer loses its index when two changes arrive at once.** Each change opened its own tantivy writer, tantivy allows one, and the second failure evicted the engine, so the next search rebuilt the whole index. A note changed while the index was first being built kept its old text until its next edit; such a change is now applied when the build finishes. Concurrent first searches share one build, and the same holds for the similarity engine.
- **A same-size edit within a file's mtime tick is noticed.** Filesystems keep mtimes to 2 seconds (FAT, exFAT) or 1 second (HFS+, many network mounts), so a checkbox toggle in the same tick as the last read looked unchanged and the old text stayed. A note read that close to its mtime is now checked by content until the tick has passed.
- **A note that grew past `max_file_size`, or was written through a symlinked folder, no longer churns.** The scan skips both, but the note cache kept them, so every freshness pass reported them deleted again.
- **`Note.MD` is parsed like `Note.md`.** It was cached as a note, but its links and tags were never read.
- **`parse_blocks` leaves wikilinks in code as text.** A fenced `[[Note|alias]]` came back as a link, and so did inline `` `[[Code]]` ``.
- **Notes carry their real created and modified times.** Both were always 0.0, the Unix epoch, so `find_stale_notes` flagged every note, staleness scores meant nothing, and `find_duplicates` dated every copy to 1970.
- **`generate_index` no longer overwrites an `index.md` it can't read**, and its rewrite is held to the content it read, so a concurrent edit is refused rather than lost.
- **Search snippets are cut from the right place after characters like `İ`**, which change length when lower-cased.
- **Vault startup and `edit_note` no longer block the async runtime.** Startup parsed every note on an async worker with the cache and graph locked throughout; `edit_note` held the cache lock across its fuzzy match.

### Security

- **Runtime vault registration is confined.** `add_vault`, adding or creating, never accepts a filesystem root, the home directory or anything containing it, hidden directories under home (`~/.ssh`, `~/.config`), application data (`~/Library` apart from the iCloud and cloud storage folders vaults sync through, `AppData`), or system directories. `--allowed-vault-roots` (or `security.allowed_vault_roots`) limits registration to chosen directories. Without it, registration is open on stdio and off on the network transports. Vaults restored from the cache are held to the same rules, and fanout scratch vaults are no longer saved to it.
- **Tool-supplied vault paths no longer expand environment variables.** `add_vault("/x/$AWS_SECRET_ACCESS_KEY")` echoed the secret in its error. Only `~` is expanded now, in the tools and in `VaultConfig::builder`; `--vault` and config-file paths keep full expansion.
- **The HTTP transport can require authentication**, with `--auth-mode bearer` (shared tokens of at least 32 characters) or `jwt` (issuer, audience, expiry and signature checked against a JWKS, plus required scopes). It's served as an OAuth protected resource with RFC 9728 metadata, and gains a per-client rate limit, allowed origins and trusted proxies. It refuses to listen beyond loopback without authentication. WebSocket and TCP, which TurboMCP can't authenticate, listen on loopback only. `--allow-unauthenticated-network` overrides both for a deployment that authenticates in a proxy in front.
- **The unix socket defaults to a private directory** under `$XDG_RUNTIME_DIR` or `~/.turbovault/run`, instead of `/tmp/turbovault.sock`.
- **Template frontmatter is written as YAML**, so a title with a newline can no longer add keys. Placeholders are filled once, so a value can't pull in another field.
- **Fanout scratch worktrees go in a fresh private directory** with a random name, instead of a predictable path in the temp directory.
- **`SearchTools::search_files` stays inside the vault.** It no longer follows symlinks or lists protected and excluded directories.
- **`allowed_operations` is enforced.** `allowed_operations: read`, which the example config calls a read-only vault, protected nothing, and `allowed_operations: all` didn't even load. Every write, including `rollback_note`, now checks it before anything lands: `write` to create or change a note, `delete` to remove one, `move` to rename one (rewriting the links to it also needs `write`). It takes one name or a list, reading is always allowed, and an unknown name stops the server from starting rather than being ignored.
- **A vault's own `excluded_paths` are enforced, added to the server's.** They were ignored, so a directory a vault listed as off limits stayed reachable. A vault can protect more directories this way but never fewer.

## [3.3.0] - 2026-10-12

This release brings TurboVault's reading of notes in line with current Obsidian. The one behavior change: `tags`, `aliases` and `cssclasses` written the pre-1.9 way (a string, or the singular keys) no longer count, as they already don't in Obsidian. `validate_vault` lists every note still written that way.

### Changed

- **`tags`, `aliases` and `cssclasses` are read as Obsidian 1.9 and later read them: as YAML lists only.** A comma-separated string (`tags: work, personal`) and the singular `tag`, `alias` and `cssclass` no longer count, because Obsidian no longer sees them. TurboVault had been reading a string three different ways, so its tags and alias resolution could differ from Obsidian's. `validate_note` and `validate_vault` now warn about both old forms. `manage_tags` add and remove convert an old-style string to a list when they rewrite it, so its tags are kept.
- **Dependencies refreshed.** Every requirement is at its latest release, and the lockfile moved 44 packages to their latest compatible versions, among them `yoke-derive` 0.8.4 in place of the yanked 0.8.3 that `cargo audit` flagged. The test-only `serial_test` 4.0.1 needs Rust 1.93.1, so running the test suite needs a newer toolchain than the 1.90 the crates themselves build with.

### Fixed

- **Moving a note rewrites Markdown links to it.** Only wikilinks and embeds were rewritten, so `[x](old.md)`, in the body or in a property, went stale. Each Markdown link is now re-pointed in the form it was written in: a name stays a name, a vault path stays a vault path, and a relative path (`../wiki/old.md`) is recomputed from the linking note's folder, keeping `%20` or `<...>` escaping, any `#fragment` and a title. Deleting a note marks its Markdown links stale too. `rewrite_links_from` is new in `turbovault-tools`, for callers that know the linking note's path.
- **Markdown links to files with spaces resolve.** Obsidian writes them as `[x](My%20Note.md)`, and TurboVault looked for a note literally named `My%20Note`, so the link had no edge or backlink and was reported broken. Destinations are now percent-decoded.
- **`validate_vault` says which note each issue is in.** Issues from every note were merged with no path. `ValidationIssue` has a `path` now, and the validation tools report it vault-relative.
- **Links in Markdown tables.** Inside a table Obsidian writes the alias pipe escaped, `[[Note\|Shown]]` and `![[image.png\|300]]`. TurboVault kept the backslash, so these came out as links to `Note\` and `image.png\` in link listings, broken-link reports and attachment checks.
- **Markdown links in properties.** Obsidian 1.11 treats a Markdown link in a text or list property, `source: "[Paper](paper.md)"`, as a link. TurboVault only found wikilinks there, so these never showed up as links or backlinks.
- **`parse_headings` reports a heading's text without an image's alt** ([#78](https://github.com/Epistates/turbovault/issues/78)). 2.2.0 fixed this in the block parser, but the heading list, which is what an outline prints and what anchors are cut from, still appended the alt: `# Title ![a](a.png)` was `Title a` with an anchor of `title-a`, disagreeing with the block parser's `Title`. A heading that is only an image now has no text and no anchor there too, the same as in the block parser.
- **A tight list item keeps the space at its line breaks.** Its text is not in a paragraph, so the soft-break handling never saw it, and `- first line` followed by an indented `continued` came back as `first linecontinued`, in both `content` and `inline`.
- **A setext heading spanning lines reads as one spaced heading** in both parsers, `Line one line two` rather than `Line oneline two`.
- **A blockquote inside a list item stays in that item.** It went to the top-level blocks instead, so `- item` followed by an indented `> quoted` came back as the quote *ahead of* the list, and the item had no trace of it. It's now one of the item's `blocks`, in source order among the others and at any depth, and the item's `inline` collects the quote's links like any other nested block's, with a `line_offset` measured from the item as usual.
- **A quote nested in a quote no longer ends the outer one.** Closing the nested quote closed both, so whatever the outer quote said after it came back as a top-level paragraph, sometimes carrying an image from an earlier quote in its `inline`. Inside a list it was worse: `- > - > x` followed by `- next` lost `next` entirely, because the quoted item's own end was taken for the list item's. The nested quote's text still merges into the outer quote's, as before.
- **Deeply nested lists parse in linear time.** `parse_blocks` was super-linear in three ways a small note could trigger, and every consumer parses notes on read. A quote is rebuilt as markdown, which can only nest a list by indenting it, so `> - > - …` (a level per four bytes, no indentation in the source) rebuilt as text quadratic in its length: 16 KB took 4.5 s and 80 KB did not finish in 90 s. A plain `- - - …` deep-copied the nested subtree at every level (8 KB took 1.3 s, and 20 KB overflowed the stack of a test thread). And a long quote recounted its own lines for every block, so 240 KB of `> a` / `>` paragraphs took 15 s. All three now take milliseconds at 200 KB. Lists nest at most `MAX_LIST_DEPTH` (32, newly exported) levels deep, in the document and in each quote: an item deeper than that adds its text and blocks to the deepest item kept, rather than opening a level of its own. Nothing written by hand comes near it.

## [3.2.0] - 2026-10-05

3.1.0 was released on GitHub but never published to crates.io, so the crates go from 3.0.0 to 3.2.0. Coming from 3.0.0, read the [3.1.0](#310---2026-09-30) section below as well: everything in it ships in this release.

### Changed

- **TurboMCP 3.6.0** (from 3.4.0). What a client of TurboVault will notice:
  - **Arguments a tool doesn't take are refused.** They were silently ignored. This is what finally makes good on 3.0.0's note that `write_note` with the retired `force` gets an error; until now it was ignored, and a test holds it to that now.
  - **Error codes follow the MCP specification.** An unknown tool is `-32602` (was `-32001`) and a missing resource `-32002` (was `-32004`). The error kind still travels in `_meta` under `io.turbomcp/errorKind`.
  - **A missing required parameter is `-32602` naming it**, where `tools/call`, `resources/read` and `prompts/get` used to substitute an empty string and report "not found".
  - **The TCP transport works with the TurboMCP client.** `Client::connect_tcp` failed against every server in 3.4 (the fix is upstream, [turbomcp#60](https://github.com/Epistates/turbomcp/pull/60)), and the TCP transport test uses it again.

  Plugin resource URIs are unchanged: TurboMCP's composite now namespaces what a read returns, so TurboVault leaves a plugin's URIs local instead of namespacing them a second time. The tool attributes `usage`, `performance`, `related` and `examples` are gone from TurboVault's tools; TurboMCP 3.4 ignored them (their text never reached a client) and 3.5 rejects them.

## [3.1.0] - 2026-09-30

### Added

- **Tests for the network transports.** HTTP, WebSocket and TCP each serve a real MCP session in CI now: initialize, `tools/list`, and a tool call.

### Changed

- **Workspace lints.** `unsafe_code` is denied in every crate (no shipped crate uses `unsafe`; one test harness is allowed it explicitly), and clippy warns on `dbg!`, `todo!`, `unimplemented!` and printing to stdout, which is the MCP channel over STDIO.

- **Release binaries carry every feature.** The prebuilt binaries were default-features only, so none had HTTP, WebSocket, TCP, SQL or plugins. They're now built with the new `release` feature (all cross-platform transports, `sql`, `vector-search`) plus `unix` off Windows.

- **Compiled-in plugins are opt-in at runtime.** A plugin is mounted only when `--plugins` (or `TURBOVAULT_PLUGINS`) names it, e.g. `--plugins vector_search`, so a binary with every plugin compiled in behaves like the default build until asked. Naming a plugin the binary doesn't have stops startup. A build from source with `--features vector-search` used to mount it automatically and now needs the flag too.

### Deprecated

- **Public API nothing uses**, to be removed in the next major release: `turbovault_vault::{AtomicFileOps, FileOp, TransactionResult}` (every write goes through `WriteSubstrate`), `turbovault_vault::{VaultWatcher, WatcherConfig, VaultEvent}` (freshness comes from `ensure_fresh`), everything in `turbovault_core::resilience` and `turbovault_core::metrics`, `CSVBuilder` (which also doesn't escape fields), and `TransactionBuilder`. The regex parsers deprecated in 1.2 and 1.3 go at the same time.

- **18 `ServerConfig` fields nothing reads**, among them `enable_caching`, `cache_ttl`, `metrics_enabled` and `link_suggestions_enabled`. They still deserialize and profiles still set them, but they have never changed behavior. They'll be removed in the next major release.

### Removed

- **The root `tests/` directory**, which the virtual workspace manifest never compiled, so its tests had never run.

- **Dependencies nothing used**, across eleven crates, including `turbovault-batch`'s dependencies on `turbovault-core` and `turbovault-vault` (it only defines types) and the binary's `config` and `tracing-subscriber`. CI now fails on an unused dependency (`cargo machete`).

### Fixed

- **`--profile readonly` refuses writes.** The README promised a read-only profile, but `--profile` only picked a log level and accepted any string. It now parses to a real profile: `readonly` (or `read-only`) turns on the same gate as `--require-read-only-tools`, hiding and refusing every tool not annotated read-only, and an unknown name stops startup instead of quietly running with full write access. The profile's config is also the base every vault manager is built from; they all used `ServerConfig::default()` before. `development`, the default, keeps the values the vault layer reads unchanged (its 50 MB `max_file_size`, which never took effect, is back to the 10 MB default). `ObsidianMcpServer::with_config` and `with_config_and_plugins` take a base config for SDK callers.

- **Human-readable logs on network transports show everything.** `--output-format human|text` installed `simple_logger`, which only sees `log` records, so every `tracing` event was dropped, and production's filter `info,turbo_vault=debug` named no crate. Every transport and format now goes through one `tracing` subscriber at the profile's level, with `log` records bridged in. `RUST_LOG` still overrides it.

- **Moving or deleting a note rewrites the links the graph counted, and only those.** The link graph resolves `[[Old Note]]` to `old note.md` case-insensitively, but the rewriter matched text case-sensitively, so a move listed the linker as a backlink and then left the link broken. Move and delete now parse each linker and edit exactly the links the graph resolves to the note, at the spans the parser reports. That also means a link to a different note with the same name is left alone, and a link that reached the note through a frontmatter alias keeps working after a move without being rewritten. `LinkGraph::resolve` exposes the graph's resolution for callers doing the same.

- **`edit_note` refuses a SEARCH block that matches in more than one place.** It used to edit the first match without saying so. Every matching strategy now counts its matches, and an ambiguous block fails with the count and a request for more surrounding context. An empty SEARCH still means the start of the note.

- **`FileTools::copy_file` goes through the manager.** It used `tokio::fs::copy`, so a copy had no precondition, audit entry, commit on a Git vault, or index update. It's now `VaultManager::copy_file`, a one-change plan like every other write, and it refuses to overwrite an existing destination. Not an MCP tool.

- **One content hash.** Audit entries hashed raw bytes while `read_note` and write preconditions hash the NFC form, so the two disagreed on any decomposed text, and `FileMetadata::checksum` used `DefaultHasher`, which isn't stable across Rust releases. All three are now `turbovault_core::compute_hash` (re-exported as `turbovault_vault::compute_hash`). Snapshot file names still address exact bytes, so a rollback restores what was there. An audit entry written before this upgrade over non-NFC text keeps its raw-byte hash, so it won't equal the `current_hash` a `rollback_preview` reports for the same text.

### Security

- **Frontmatter is bounded before it's parsed.** The YAML parser's cost on nested `[`/`{` grows with the square of the depth (64k unclosed brackets took several seconds to reject), and frontmatter is parsed on every write and freshness pass, so one note could stall the server. `turbovault_parser::parse_frontmatter_yaml` refuses a block over 256 KiB or nested more than 64 deep before the parser sees it, and every frontmatter parse goes through it.

## [3.0.0] - 2026-09-27

### Removed

- **`write_note` no longer takes `force`. This is a breaking change to the MCP wire.** An intentional blind overwrite is now `expected_hash: "blind"`, the same sentinel every other write tool and batch operation accepts, so there is one way to say "overwrite without checking" instead of a flag that meant it on one tool. A client still sending `force: true` gets an `is_error` result telling it to pass `expected_hash` or `"blind"`, rather than a silent no-op.

### Added

- **A write-safety matrix, by [@dlobue](https://github.com/dlobue) in [#46](https://github.com/Epistates/turbovault/pull/46).** TurboVault promises to refuse a write when the file on disk is not what the caller said it was. The matrix holds every write tool to that across both backends, every precondition, and every working-tree state, at four layers (tools, manager, batch, and the MCP wire), all driven from one case table per operation with the source of truth checked in as CSV. It tests clobber-safety only, did the operation refuse or proceed without silently losing an out-of-band change, and leaves content correctness to ordinary tests. The dirty-tree policy it enforces is written up in `docs/write-safety-suite/dirty-tree-policy.md`.

- **`move_note` guards its destination.** `dest_expected_hash` takes a hash or `"absent"`/`"exists"`/`"blind"`, and defaults to `"absent"`, the existing refusal to clobber. Before this a move had no way to state a precondition on its destination, on the tool or in a batch.

### Changed

- **`turbovault-vector` 0.1.1** only moves its `turbovault-parser` requirement to 3.0, so a 3.0 build links one copy of the parser. `turbovault-plugin-vector` and `turbovault-plugin-api` are unchanged at 0.1.0.

### Fixed

- **`edit_note` on a missing file reports it as not found.** `VaultManager::edit_file` was the one read in the manager still passing the OS's own error text through, which 2.2.0 had replaced with `FileNotFound` everywhere else. On Windows that text doesn't say "No such file or directory", and the write-safety matrix caught a client seeing a missing note as some other failure.

## [2.2.0] - 2026-09-27

### Added

- **Vector search, as an optional plugin** ([#29](https://github.com/Epistates/turbovault/issues/29)). Off by default: a build without `--features vector-search` pulls none of it in and behaves exactly as before. With it, a new compiled-in `vector_search` plugin adds `vector_search_search`, `vector_search_reindex`, and `vector_search_status` alongside the existing TF-IDF `semantic_search` tool, hybrid-ranking BM25 and dense cosine similarity together with Reciprocal Rank Fusion.

  The stack is pure Rust and CPU-only: [`model2vec-rs`](https://github.com/MinishLab/model2vec-rs) for static embeddings (no transformer forward pass, and built with `local-only` so it never reaches the network; point `model_path` at a local [Potion model](https://huggingface.co/minishlab) directory), [`hnsw_rs`](https://github.com/jean-pierreBoth/hnswlib-rs) for the dense index, and the [`bm25`](https://github.com/Michael-JB/bm25) crate for lexical scoring. Indexing is incremental: a note is chunked on paragraph, then sentence, then character boundaries, each chunk carries a content hash, and only chunks whose hash actually changed are re-embedded. The index persists in the plugin's own storage, one entry per note, so a restart does not re-embed a vault that has not changed.

  New crates `turbovault-vector` (the engine, with no dependency on the rest of the workspace) and `turbovault-plugin-vector` (the compiled-in plugin), both versioned on their own at 0.1.0 while they settle, the way `turbovault-plugin-api` is. They're published because crates.io needs every dependency of `turbovault` to be, optional ones included. The chunking algorithm, its content-hash diffing, and the RRF math are close ports of ForrestThump's prototype in #29; see `crates/turbovault-vector/README.md` for what carried over and what was rebuilt against the plugin API's current `PluginStorage` and change feed.

- **A contract snapshot over the whole parser surface.** One fixture covering every construct that has broken here, with the full extracted shape checked in as JSON. The narrow tests beside it each pin one defect and were each written after that defect shipped; three shipped while the suite was green ([#55](https://github.com/Epistates/turbovault/pull/55), [#68](https://github.com/Epistates/turbovault/issues/68), [#71](https://github.com/Epistates/turbovault/issues/71)), every time because the assertion was narrower than the failure.

  A diff is reported as line multisets rather than positionally, so an inserted block is one entry instead of cascading through everything below it. Re-bless with `UPDATE_PARSER_SNAPSHOT=1`, matching the existing `UPDATE_TOOL_CATALOG` fixture. Alongside it, every reported code position is checked against the fixture itself: a line a block claims has to actually open or close a fence, which is an assertion about correctness rather than about not having changed.

### Changed

- **Dependencies brought current.** TurboMCP 3.4.0, GlueSQL 0.20, and the lockfile refreshed across the board. GlueSQL 0.20 drops rkyv 0.7, which was the one advisory `cargo audit` had to ignore (RUSTSEC-2026-0235), so the ignore list is empty again.

- **The SQL tables are filled with bound parameters.** Note paths, tags, link targets and frontmatter reached GlueSQL spliced into `INSERT` text with quotes doubled by hand. GlueSQL 0.20 binds `$1`-style parameters, so every value from the vault now goes in as a value and none of it is ever parsed as SQL.

### Performance

- **A write no longer costs the next search a full index rebuild.** Every write updated the search index in place through the manager's change-listener, and then evicted it anyway, so the next `search` rebuilt it by parsing every note in the vault. The eviction dated from before the listener ran on the direct backend. It is gone, and new tests search immediately after a write, edit, move and delete on the direct backend to hold the listener to it.

- **`find_duplicates` scores a candidate pair directly.** It ranked the entire vault from one note to read off a single other note's score, once per candidate pair, which is quadratic in the vault on top of the pairwise fingerprint pass. The similarity engine now scores one pair from the two notes' own vectors, and finds a note by path through an index rather than a scan.

- **`quick_health_check` suggests fixes once per missing target.** Every broken link re-listed and re-lowercased every note to suggest replacements, so the check meant to be quick grew with broken links times notes. Note names are prepared once per report and each missing target is looked up once.

- **Startup reads notes concurrently.** `initialize` awaited every note's read in turn. Up to 64 are now in flight, returned in scan order so the cache and graph are built exactly as before.
### Fixed

- **A nested list is nested, not flattened into the parent item's text** ([#79](https://github.com/Epistates/turbovault/issues/79)). `- [ ] outer` / `  - [x] inner` reported one item, `ListItem { checked: Some(false), content: "outer\n  [x] inner", blocks: [] }`, with no `ContentBlock::List` anywhere to hold the inner item. The parser tracked how deep inside a list it was, but every item still landed in one shared top-level buffer, so a nested item's marker and text were hand-flattened into indented text and appended to the *parent* item's own `content`. That lost the inner marker (a nested bullet and a nested ordered item both just became indentation, so they were indistinguishable), the source indent (always rewritten to two spaces a level regardless of what was written), and a nested item's own continuation paragraph, which had nowhere to go but the outer item's blocks.

  The list and item state is now a stack rather than a single level, so a nested item is its own `ListItem` inside a `ContentBlock::List` in the enclosing item's `blocks`, at whatever depth, with its own checkbox state, its own marker kind independent of its parent's, and its own continuation blocks. This reaches a blockquote for free: a quote is rebuilt as markdown and re-parsed through the same code, so a nested list inside one gets the fix through that re-parse rather than needing its own. This is a behaviour change for anything reading `ListItem.content` directly: a nested item no longer appears there as text.

- **A heading's text is its text, not its markup** ([#78](https://github.com/Epistates/turbovault/issues/78)). `# Title ![a](a.png)` reported `content: "Title ![a](a.png)"` and an anchor of `title-aapng`, so a heading carrying a badge or an icon had the whole image expression baked into its outline entry and its slug. 2.1.0 gave headings their own inline sink so an image would stop being hoisted out of one, but that sink also collects the source spelling a paragraph needs in order to be re-serialized, and a heading is never re-serialized.

  A heading's `content` is a label: it is what an outline prints and what its anchor is cut from, so an element now contributes what it renders as. An image contributes nothing and a link contributes its label, which makes the three cases `Title`, `Title a`, and for a linked image `Title`. The element itself is untouched in `inline`, so a renderer still draws the image. Two knock-on changes: a heading is emitted when it has inline content even with no text, so a banner heading that is only an image is no longer dropped, and a heading with no text reports `anchor: None` rather than an empty slug. Paragraphs are unchanged and still keep the source spelling.

- **A list item's second block inside a blockquote keeps its own line and column** ([#77](https://github.com/Epistates/turbovault/issues/77)). A quote is rebuilt by re-serializing it and parsing the result, and a block belonging to a list item was written back at column zero with no separator. So `> - step` / `>` / `>   text` came back as one item reading `steptext`, and a fence in that position ended the list and returned as its sibling. A continuation now syncs to its source line and indents to the content column of the item that encloses it, taken from the marker that was actually written rather than from the nesting depth. Every line of a quoted fence carries that indent, not only the opening one, since a fence whose body sits back at column zero closes the item at its first body line.

  Introduced in `main` by the line-accounting fix below and never released. The contract snapshot did not catch it because the fixture had no continuation block inside a quoted item; it does now, along with a fence in one and a heading that is only an image.

- **A panic in a tool fails that call instead of the whole server.** Release builds set `panic = "abort"`, so the one `catch_unwind` in the codebase, around plugin calls, could never catch anything in a shipped binary, and a panic anywhere in a tool ended the process and every client's session with it. Release now unwinds, and the server converts a panic in any tool, core or plugin, into an error for that one request.

- **Two tool inputs no longer panic.** `query_metadata` with an unterminated quote (`status: "`, or `tags: contains(")`) sliced past the end of its own input. `edit_note` quoted the first hundred bytes of an unmatched SEARCH block in its error, and cut a character in half whenever byte 100 fell inside one, so an ordinary miss in any non-English note panicked while reporting itself.

- **A fuzzy edit in a CRLF file replaces exactly what it matched.** The whitespace-tolerant and indentation-tolerant matchers rebuilt byte offsets assuming every line ends in one byte. A CRLF line ends in two, so each one above the match moved the splice point a byte early and left a fragment of the old text behind, or landed inside a character and panicked. Offsets are now measured from the text.

- **Writes are durable, and keep the file's permissions.** There were four temp-then-rename implementations (the direct backend, git materialization, rollback, plugin storage), none of which synced to disk, so a crash just after a reported write could lose it, and none of which kept the replaced file's mode. Rollback also wrote through `note.tmp` for every `note.md`, overwriting and then removing a real note of that name. All four now share one `write_atomic` that writes a unique sibling, keeps the original's permissions, syncs the file and its directory, and cleans up after any failure.

- **An unreadable file is an error, not a new one.** The direct backend read a file's previous contents for the audit log with `.ok()`, so any read failure looked like absence: an overwrite was recorded as a create and the pre-image a rollback needs was lost.

- **A block inside a blockquote reports the line it was written on.** 2.1.0 numbered a quote's blocks by re-parsing its reconstructed text from the quote's own line, which is only right when the reconstruction is the same height as the source. It was not: a paragraph followed by a list with no blank line between them, which is the ordinary callout shape, gained a separator the source never had and pushed everything below it one line down. The buffer now pads to each block's real source line instead of inserting a fixed separator, so the reconstruction matches the source line for line.

  Found by the contract snapshot on its first run, against a callout whose fence claimed line 72 while sitting on 71.

- **The release publish job skips members that are already on crates.io.** `cargo publish --workspace` refuses to run at all when any member's version is already up, aborting before it uploads anything, so publishing 2.1.0 failed on `turbovault-plugin-api@0.1.0`. That crate is versioned on its own and had not changed, which will be the normal case for it across a release. A retry after a partial run hits the same wall for the crates that already landed.

  The job now takes the list from a dry run, which reports those as warnings rather than failing, and passes each one as `--exclude`. No hand-maintained list, cargo still derives the order and waits on the index, and a partial run genuinely resumes now. The claim that it already did was checked against `--dry-run` output, where "already exists" is only a warning.

- **Vault paths render with `/` on every platform, not just the one that produced them.** Every list-position and lookup path across the tool surface (backlinks, broken links, hub/dead-end/cycle/component/isolated-cluster detection, duplicate and template lookups, the SQL engine's session and inspect paths, search and similarity indexing, batch backlink rewrites) was built by handing a `Path` straight to `to_string_lossy()`, or in a couple of places replacing `'\\'` unconditionally. On Windows that returns backslash-separated text, which does not match the `/`-separated paths a client sends over MCP; an unconditional backslash replace also corrupts a Unix filename that legitimately contains one, since `\` is a legal character there. The search index's own key was built one of those ways while `apply_changes`'s lookup used the other, so on Windows every edit reindexed the same note as a stale duplicate instead of updating it in place. `find_similar_notes`'s self-exclusion compared the two spellings directly, so on Windows a note never matched its own path and always ranked itself as its own most-similar result.

  A single `path_to_slash` helper (`turbovault-core::utils`) now handles this everywhere: it replaces `MAIN_SEPARATOR` only when that separator is not already `/`, so Unix is a true no-op and Windows gets the rewrite it always needed. `VaultManager::relative_path` is the vault-facing entry point and now delegates to it; call sites building their own relative paths route through one or the other.

- **A missing file reported the OS's own error text instead of TurboVault's "not found" message.** `read_file`, `parse_file`, both write backends' delete and rename, and rollback's undo-create path all mapped `tokio::fs`'s `io::Error` straight through `Error::io`, so a `NotFound` came back as "No such file or directory (os error 2)" on Unix, or the Windows equivalent: OS- and locale-specific text with nothing stable for a client to match against. `Error::io_at(path, err)` now translates `ErrorKind::NotFound` into the existing `Error::FileNotFound`, so callers get the same message as every other missing-file case, and passes every other error kind through unchanged.

### Security

Both entries below are [GHSA-j5fp-g36h-6547](https://github.com/Epistates/turbovault/security/advisories/GHSA-j5fp-g36h-6547). Every version through 2.1.0 is affected.

- **A note path is judged by where it lands on disk, not by its text.** The resolver behind every note API checked a path's text and then handed the text back to be opened. For a note that did not exist yet it never consulted the filesystem at all, so a symlink anywhere inside the vault turned creating a note into writing a file anywhere the server could write: `Attachments/authorized_keys` with `Attachments` linked to `~/.ssh`. Every write path shared the resolver, including edits, moves, batches, templates and exports. Paths are now resolved by following every symlink along them as far as they exist, a dangling one included, and refused unless that real location is inside the vault's real location.

- **Protected directories are protected in any spelling.** `.turbovault`, `.git`, `.obsidian` and the rest of `excluded_paths` were matched byte for byte, but the default macOS and Windows filesystems ignore case and Windows drops trailing dots and spaces. `.Git/hooks/post-commit` or `.TurboVault/audit/operations.jsonl` passed the check and reached the real directory. Components are now compared case-insensitively with trailing dots and spaces removed, and the check also runs on the path's real location, since a symlink inside the vault can reach `.git` without the path ever naming it.

  `path_trav` is replaced by `soft-canonicalize`, and the rollback path validator shares the same resolver instead of keeping its own copy.

## [2.1.0] - 2026-09-13

Every change here is in the parser, and all of it came from
[treemd](https://github.com/Epistates/treemd) building against this repository's
`main` and reporting what broke. Nothing in the MCP tool surface changed.

### Added

- **Fenced blocks report where they are.** `ContentBlock::Code` carries `start_line` and `end_line`, and both were the line the parse began at, which for `parse_blocks` meant a hard-coded 0 for every block in every document. The counter was set once at construction and never advanced, so this never worked in any released version. Positions now come from the source spans the markdown parser already produces.

  Lines are 1-based, matching `line_of_offset` and the partial-read sections elsewhere in the workspace, and a fence spans from its opening line to its closing one. `parse_blocks_from_line` offsets every block by the line the fragment starts at, which is what the blockquote re-parse now uses. A `<details>` block is padded back to its original height when it is swapped for its placeholder, so it no longer shifts everything below it.

### Fixed

- **A fenced block inside a blockquote reports its place in the document** ([#68](https://github.com/Epistates/turbovault/issues/68)): the quote is re-parsed as a detached fragment, so its blocks were numbered from zero. A consumer filtering on `start_line` saw every quoted block sitting before the document began. The fragment is now numbered from the line the quote itself starts on.

- **An image in a heading keeps its alt, and stays in the heading** ([#68](https://github.com/Epistates/turbovault/issues/68)): `# Title ![h](h.png)` reported an image with an empty `alt` and a heading reading `Title h`. The end tag routed to the inline buffer only for a paragraph or a list item, so a heading fell through to the block arm and the image was emitted as a top-level sibling ahead of its own heading, while its alt had already been appended to the heading's text. Headings now collect inline elements the way paragraphs do, links included. This one predates 2.0.0.

- **Lists inside a blockquote keep their markers, and a fence after one is still a code block** ([#71](https://github.com/Epistates/turbovault/issues/71)): a quote is rebuilt from its raw text, so everything inside one has to be written back into that buffer as markdown. Lists never were. They were flushed to the top level instead, which put an item-less list ahead of the quote and left the items' text bare in the quote's content, so `> - one` `> - two` came back as the single run `onetwo`.

  A fenced block after a list was the visible symptom, because the fence was appended straight onto the last item's line and stopped being a fence at all. That one is worse than a loss: the now-inert opening fence leaves its closing fence at the start of a line with nothing open, so the closing fence opens a block and swallows the prose until the next fence shuts it. On release-notes shaped documents this reported commentary as source code rather than leaving a gap a consumer could detect.

  Lists in quotes now round-trip with bullet and ordinal markers, task checkboxes, non-1 ordinal starts, and nesting indented to the parent's content column.

- **An empty blockquote no longer swallows the rest of the document.** The quote's open flag was only cleared when the quote had text to emit, so a `>` on a line by itself left it set and every block after it was pulled into a quote that had already closed. Found while fixing the above.

- **Images and links inside a blockquote keep their destinations** ([#68](https://github.com/Epistates/turbovault/issues/68)): a quote is rebuilt from its raw text and re-parsed, and that pass only ever saw an image's alt or a link's label, so `> ![a](a.png)` came back as the bare text `a`. Every destination inside a quote was lost, while inline code round-tripped fine because it was already re-emitted with its delimiters. Images and links now are too, titles and spaced destinations included.

  1.6.0 flattened these the same way. It also hoisted a copy of the image out of the quote as a top-level sibling, so anything scanning top-level blocks still found a source, which is why 2.0.0 looked like a regression: it correctly stopped hoisting, and that removed the thing masking the loss.

### Changed

- **`memmap2` 0.9.11 clears RUSTSEC-2026-0186.** An unchecked pointer offset, reached through
  tantivy, which is how search memory-maps its index. The fix is a patch release, so this is a
  lockfile bump with no API change. Tantivy itself moves 0.26.1 to 0.26.2 in the same update.

  Six audit warnings remain and none is fixable from here. `lru` needs 0.18.2 and tantivy 0.26.2
  still pins 0.16. `im`, `sized-chunks` and `bitmaps` arrive under GlueSQL behind the default-off
  `sql` feature, and all three advisories list no patched version at all. That is the same dead end
  as the `RUSTSEC-2026-0235` entry already in `audit.toml`, so it is worth re-checking whenever
  GlueSQL releases.

- **Off the yanked `chacha20`.** 0.10.0 and 0.10.1 are both yanked, so cargo warned on every package
  step while publishing 2.0.0. It arrives through `rand` under turbomcp's transport and protocol
  crates. `cargo audit` reports it as yanked with no advisory against it, so this is hygiene rather
  than a security fix. Now on 0.10.2, and no yanked package remains in the lock.

- **Every turbomcp crate resolves to one version.** `turbomcp-client` was still on 3.1.5 while the
  rest moved to 3.3.0, so the wire-level end-to-end test drove a 3.3.0 server with a 3.1.5 client.
  That is the shape of skew that hides a protocol regression, because both ends work on their own
  and nothing asserts they agree on the same wire. It drifted because `turbomcp-client` and
  `turbomcp-transport` were pinned inside `crates/turbovault/Cargo.toml` instead of
  `[workspace.dependencies]`; both now sit with the others, so a future bump cannot leave one
  behind.

- **Releases publish with `cargo publish --workspace`.** The workflow kept a hand-written crate list
  with its own dependency ordering, 30-second sleeps and an already-published probe. Cargo derives
  the order from the graph and waits on the index itself, so neither needs scripting, and the
  hand-written version could only drift from the real graph as crates are added. Selecting which
  members still need publishing is the one part cargo does not do; see the Unreleased entry above.

- **`.claude/` is ignored.** It holds local agent settings and session state, and was untracked but
  not ignored, so it showed as a dirty tree and sat one `git add -A` away from committing someone's
  personal configuration.

## [2.0.0] - 2026-09-09

**If you use TurboVault as an MCP server, nothing you do changes.** No tool was removed or renamed,
no argument changed meaning, and every new parameter is optional. Existing YAML config keeps working,
`watch_for_changes` included. The major version is for the Rust crates, which have source-breaking
changes; see Migration below.

Most of this release came from outside the maintainers. The plugin architecture was argued into
shape by [@ForrestThump](https://github.com/ForrestThump) across #33, #42 and #43 before a line of
it was written; the write substrate and everything that now guarantees a write either lands or
refuses is [@dlobue](https://github.com/dlobue)'s; partial reads are
[@Helfrid](https://github.com/Helfrid)'s. See [CONTRIBUTORS.md](CONTRIBUTORS.md).

### Fixed

- **Tool schemas are valid JSON Schema again** ([#51](https://github.com/Epistates/turbovault/issues/51)): every `$defs` now sits at the root of a tool's `inputSchema`, where its `#/$defs/...` pointers can resolve. They were emitted one level down, inside the property that referenced them, so a strict consumer could not resolve any of them. llama.cpp's `llama-server` rejects the whole request with HTTP 400 when one such tool is present, taking the entire catalog offline for that host, and clients that skip validation quietly lose grammar-constrained argument generation and start sending malformed arguments. `advanced_search` and `batch_execute` were affected, as would be any tool taking a struct or enum parameter.

  The cause was upstream in `turbomcp-macros`, which built the schema one parameter at a time and nested each parameter's whole root document under `properties`. Fixed in turbomcp 3.3.0, which renders every parameter through one shared `SchemaGenerator` so the definitions land at the root by construction. TurboVault now depends on 3.3.0 and no longer post-processes the schemas. Reported by [@tiborkiss](https://github.com/tiborkiss) with a minimal repro.

- **Registering a git-backed vault checks for a repository first.** `add_vault` with
  `write_backend: "git"` against a directory that is not a git repository used to register
  successfully and then fail on every write, far enough from the registration call that the two were
  hard to connect. It now fails at registration and says to run `git init` or use `direct`. This is
  the mirror of the existing warning for the opposite mistake, registering a real repository as a
  `direct` vault.

- **Tools no longer contradict each other after an external edit**: Search, the link graph, similarity, vault stats, and the plugin change feed are all derived state, and until now only writes TurboVault itself performed ever updated them. Anyone else touching the vault (Obsidian, an editor, `git pull`, a sync client, a second TurboVault) left them wrong indefinitely, while `read_note` and `list_notes` went to disk and stayed correct. An agent could read a note, see a phrase, search for that phrase, and be told it does not exist. The Git backend was no safer: its ref watcher only ever saw external *commits*, and an Obsidian save does not commit.

  `VaultManager::ensure_fresh` is now a single freshness gate that every derived read passes through. It compares a `(size, mtime)` scan against what the note cache recorded when it parsed each note, and applies whatever moved through the machinery that already existed for Git commits, so search, similarity, and the plugin feed are updated from one place. The comparison cannot miss a change, because it is comparing state rather than listening for events, which is also why this is not a filesystem watcher: inotify queues overflow and its watch budget is finite, FSEvents degrades to directory-granularity rescan hints under load, and network and cloud-synced vaults deliver nothing at all for a peer's changes. A watcher yields *mostly* fresh, and for an agent that is worse than plainly stale, because nothing marks the answers it should not have trusted.

  The pass is debounced, so a burst of tool calls costs one scan and an idle server costs nothing. The interval is the greater of 500ms and twenty times the last pass, which caps reconciliation at 5% of wall clock without a knob to tune per vault. Measured on an M-series Mac: 0.8ms at 100 notes, 1.7ms at 1k, 19ms at 10k, so every vault up to roughly 13k notes sits at the floor. `VaultManager::reconcile_now` reconciles immediately when waiting is not acceptable.

- **A note created outside the process is now discovered.** `vault_files_validated` re-checked only the entries it already held, so it could see an external modification or deletion but never a creation. It now shares the freshness gate, which also replaces its unconditional per-call stat sweep with the debounced one, making the ten tools built on it both more correct and cheaper.

- **The vault scan no longer follows symlinks.** It used `Path::is_dir`, which follows them, with no visited set: a link pointing at an ancestor made the walk recurse until it exhausted memory, and one pointing outside the vault pulled content into the index that `resolve_path` refuses to hand back out. Both were reachable by anyone able to write a file into the vault. The scan also skips `.turbovault/` now, and matches extensions case-insensitively so `Note.MD` is discovered rather than quietly falling out of the link graph.

- **A drain pass no longer returns before the search index has caught up.** The change-listener was spawned rather than awaited, so a search racing a Git reindex drain could read an index that was behind the link graph. The listener now hands back a future the manager awaits, which is also what makes the freshness gate a guarantee rather than a hint.
- **Images inside links are reported again.** `[![badge](b.png)](https://ci.example)` emitted the link and dropped the image entirely, so a README badge row reported zero images. The image is now emitted alongside its enclosing link, and the two keep their own destinations rather than sharing one.

- **An image title is no longer folded into its source.** `![a](x.png "Title")` parsed to `src: "x.png \"Title\""` with `title: None`. The preprocessor that rewrites genuinely spaced destinations into angle-bracket form was wrapping the title along with the destination. It now splits the title off first, so a spaced destination still gets its brackets and keeps its title.

- **A list item keeps its own text and its images.** Text before an image in the same item was discarded, because an image parked its title in the buffer the paragraph was accumulating into. In a tight list it was worse: with no paragraph events to catch it, the image was hoisted out to a top-level block, so the same content reported differently depending only on whether a blank line sat between the items.

- **Blockquote lines stay separable.** Body lines were concatenated with no separator, so `> [!NOTE] Heads up` followed by two lines became `[!NOTE] Heads upSome text.More text.`. Anything reading a GFM alert or an Obsidian callout takes the first line as the marker and the rest as the body, so the whole body was being swallowed into the title. Breaks inside a quote now reach the quote rather than the surrounding paragraph, which also removes the stray whitespace-only paragraph that was emitted beside every blockquote.

- **A fenced block inside a blockquote stays inside it.** It was emitted as a top-level sibling *ahead of* the blockquote still being buffered, so code in a callout rendered above the callout header.

  All five were reported from treemd ([#79](https://github.com/Epistates/treemd/issues/79), [#80](https://github.com/Epistates/treemd/issues/80)) and none could be worked around downstream, since the information was already gone by the time a consumer received the blocks.

### Added

- **Compiled-in plugin boundary** ([#34](https://github.com/Epistates/turbovault/issues/34)): Added the default-off `plugin-api` feature and the publishable `turbovault-plugin-api` crate. Plugins receive a curated CAS-only `VaultApi`, an object-safe tool provider contract, redacted request context, strict MCP namespaces, and a bounded hook bus with explicit lag/resync and close semantics.
- **Best-effort hook provenance** ([#33](https://github.com/Epistates/turbovault/issues/33)): Plugin writes can carry source and correlation metadata into advisory event envelopes. Attribution is explicitly not an authentication boundary, and uncorrelated events fail open as external-or-unknown.
- **Vault change feed covers every mutation** ([#43](https://github.com/Epistates/turbovault/issues/43)): Core MCP writes (`write_note`, `edit_note`, `delete_note`, `move_note`, `move_file`, frontmatter/tag updates, templates, batches, index generation, rollback) now publish to the hook bus, as do commits that arrive on a Git-backed vault's ref from outside the process. Previously only plugin writes did, so a subscriber saw almost nothing.
- **Per-plugin declared capabilities** ([#41](https://github.com/Epistates/turbovault/pull/41)): `Plugin::capabilities` declares the exact application-config paths a plugin reads, and `VaultApi::read_config` serves only those. The host builds one `VaultApi` per plugin, validates declarations at mount time, normalizes paths before matching, and rejects symlink escapes.
- **Plugin-private persistent storage** ([#42](https://github.com/Epistates/turbovault/issues/42)): `PluginContext::storage` is durable per-vault key/value storage namespaced under `<vault>/.turbovault/plugins/<id>/`. Isolation is structural rather than declared — the plugin id is baked into the store, so no argument reaches another plugin's data — and the directory is unreachable through the note APIs, so an index cannot be read as a note. Individual writes are atomic.
- **Affordable reconciliation** ([#43](https://github.com/Epistates/turbovault/issues/43)): `VaultApi::list_notes_detailed` returns each note's size and modification time from the stat the vault scan already performs, and `read_notes` batch-reads, resolving the vault once instead of once per note. Together these make the reconcile half of watch-and-reconcile cost one stat per note instead of one full read per note — without which a plugin maintaining an index would have to reach past the boundary to the filesystem.
- **Plugins contribute all three MCP primitives**: `PluginProvider` gained `resources`/`resource_templates`/`read_resource` and `prompts`/`get_prompt` alongside tools. Previously a plugin could only be reached by a tool call the model chose to make, with no way to offer state a user attaches as context or a workflow a user invokes by name. Prompts are namespaced like tools (`tasks_review`) and resources under the plugin's own URI scheme (`tasks://index/stats.json`); the host republishes returned content URIs into that namespace, so no plugin can serve content under a URI it does not own. Resource reads and prompt renders share the wall-clock budget and panic isolation already applied to tool calls.
- **Resource templates for URI spaces that track the vault**: a plugin's whole scheme routes to it, so a URI expanded from a template reaches `read_resource` without being enumerated. Template brace structure is validated when the plugin mounts, and a plugin may no longer claim a scheme the vault itself publishes under.
- **Argument completion** (`completion/complete`): `PluginProvider::complete` suggests values for prompt arguments and resource-template expressions, so a client can offer the paths that exist instead of asking a person to guess one. TurboMCP's `CompositeHandler` does not route completion, so the server dispatches it directly, resolving the public reference to the owning plugin and stripping the namespace first. The host enforces MCP's cap on a single response and sets `hasMore`, rather than trusting each plugin to remember it, and the capability is advertised only when a plugin contributes a prompt or a template.
- **Change origin reaches the change feed**: `VaultManager`'s change-listener now reports `(path, present, origin)` rather than `(path, present)`. A consumer that also reports writes where they happen, which is the only place a writer's identity is known, needs that distinction or it announces every mutation twice: once at the write and again when the reindex drain sees the commit. Commits arriving on a Git-backed vault's ref from outside the process are published from that one callback.
- **Detectable event-feed discontinuity**: `HookBus::epoch` identifies a bus run and `VaultEventEnvelope` carries it, so the new `EventCursor` can answer whether a stored position still means anything. Sequence numbers restart with the process, so a consumer that persisted a bare sequence and compared it against the next run would silently skip everything that changed while it was down; `EventCursor::resumes_on` turns that into an explicit reconcile.
- **Plugin lifecycle and call isolation**: `PluginProvider::start` spawns background work on the host's runtime after mounting and before serving (`Plugin::build` is synchronous and may run outside a runtime), with `PluginContext::shutdown` as the cooperative stop signal. `PluginProvider::shutdown` runs during graceful shutdown, after the signal fires. Each plugin tool call is bounded by a wall-clock budget and isolated from panics so a misbehaving plugin fails one call instead of a request or the server.
- **Graceful shutdown is wired**: SIGTERM/SIGINT and normal transport exit now run fanout cleanup and close the hook bus. The cleanup path existed but nothing called it, so every interrupted session leaked its fanout worktrees.
- **`add_vault` selects a write backend**: Pass `write_backend: "git"` (or `"direct"`) when registering a vault at runtime. Previously only startup configuration could choose a backend, so runtime-registered vaults could never use the Git substrate. Unknown values are refused rather than silently defaulting, and `git` without a repository fails at registration instead of at the first write.

### Changed

- **Plugin contract review follow-up**: Plugin-local and fully namespaced tool names are centrally validated against MCP SEP-986, enabled namespaces are described during MCP initialization only when plugins are registered, feature-on tests are required for every vertical, and core/plugin complete-note writes share preparation and cache-finalization orchestration.
- **Plugin contract shape (`turbovault-plugin-api`, first release)**: Every `VaultApi` operation names its vault, and `WriteNoteRequest` carries a required `vault` field, so a concurrent `set_active_vault` produces a refusal instead of a write landing in a vault the plugin never read. Public types are now `#[non_exhaustive]` with constructors and builder setters, `PluginErrorCode` gained `PermissionDenied` and `Timeout`, `VaultEventEnvelope` gained a host-stamped `plugin_id` and an `epoch`, and `VaultDescriptor::write_backend` reports `direct` instead of `legacy`. Construct types via their `new` functions rather than struct literals.
- **Plugin write receipts read back the stored note** rather than hashing the request, so the returned CAS token always matches what a subsequent read returns.
- **Capabilities advertise only what is implemented**: `listChanged` is now reported as `false` for tools, resources, and prompts. TurboMCP derives `true` from a non-empty listing, but TurboVault's catalog is fixed when the server is assembled and it emits no `notifications/*/list_changed` — a client that trusted the derived claim would stop re-listing and wait for a message that never arrives.
- **Derived-cache invalidation is vault-scoped**: writes invalidate the caches of the vault that was written rather than whichever vault happens to be active, which could evict the wrong vault's caches — and always did for the background Git reindex drainer.
- **`watch_for_changes` is now `reconcile_external_changes`**, since it describes reconciliation and never described a watcher. The old spelling still deserializes, so existing configuration keeps working. It also does something now: it was read by nothing at all. The `readonly` profile turns it on rather than off, because a vault this process never writes is the one most likely to be edited underneath it.
- **The note cache holds notes only.** `initialize` cached everything `allowed_extensions` admitted, including `.txt` and `.canvas`, while every applier and index downstream is markdown-only. Beyond parsing non-notes as notes, the mismatch meant nothing ever recorded having seen them, so each freshness pass would have rediscovered and republished them forever.
- **One vault scanner instead of two.** The two implementations disagreed about symlinks, protected directories, and syscall count, and the one used in production was the unsafe and slower of the pair. Unifying on the other halves the per-entry syscalls (`d_type` off the dirent rather than two `statx` calls), which is why a 10k-note scan measures 19ms rather than the 40ms it did before.

### Security

- **Protected directories are enforced at the access boundary**: `excluded_paths` (`.obsidian`, `.git`, `node_modules`, `.DS_Store` by default) and the non-configurable `.turbovault/` state directory were previously applied only when scanning for notes, so `read_note`/`write_note` could reach them by path on both backends. Writing `.obsidian/plugins/*/main.js` or `.git/hooks/*` is code execution by another name, and `.turbovault/` holds the audit trail. Both backends now refuse; the plugin config capability is the only sanctioned exception and is per-plugin and path-scoped.
- **`max_file_size` is enforced on reads and writes**, not only while scanning directories, so an explicit read can no longer pull an arbitrarily large file into memory.
- **`WritePrecondition::CreateOnly` is atomic on both backends.** It used to be a check-then-write, which let two concurrent create-only writers both observe the path as free and both proceed, producing the blind overwrite the precondition exists to prevent. The single write chokepoint ([#44](https://github.com/Epistates/turbovault/pull/44)) now checks `ExpectAbsent` and applies under one lock on the direct backend, and through the commit's compare-and-swap on Git.
- **Cleared four advisories in the dependency lock**: `h2` 0.4.14 to 0.4.18 (RUSTSEC-2026-0258, unbounded empty DATA frames) and `rkyv` 0.8.16 to 0.8.17 (RUSTSEC-2026-0233, -0234 and -0235, use-after-free and out-of-bounds reads on crafted archives). `rust_decimal` moves to 1.42.1 alongside them.

  One advisory is left, and is now recorded in `.cargo/audit.toml` with the reason: `rkyv` 0.7.46 arrives through `rust_decimal` and GlueSQL, wants a major bump neither has made, and is only reachable under the default-off `sql` feature.

- **CI audits on a schedule, not only on a diff**: advisories get published against code that has not changed, so a job wired to push and pull request alone kept reporting green on a `main` that had gone unaudited for weeks. All four of these landed in that window. CI now also runs weekly.

### Migration

Only affects code depending on the library crates. MCP clients and YAML config are unaffected.

- **`VaultConfig::watch_for_changes` is now `reconcile_external_changes`.** Config files are covered
  by a serde alias, so only Rust code touching the field needs updating. It also does something now:
  before, nothing read it at all.

- **`ApplyOutcome` no longer implements `Clone`.** It carries an `Error` (which wraps `io::Error`)
  so a partially-applied plan can report what stopped it. Clone the fields you need instead. It also
  gained `error`, and `atomic`/`failed_at` now carry real values rather than being hardcoded.

- **`VaultLifecycleTools::create_vault` and `add_vault_from_path` take two more arguments**,
  `write_backend: WriteBackend` and `backend_opts: Option<VaultGitConfig>`. Pass
  `(WriteBackend::Direct, None)` to keep the old behaviour.

- **`WriteBackend` parses through `FromStr`** rather than an inherent method, so use
  `value.parse::<WriteBackend>()`.

- **The vault change-listener reports `(path, present, origin)`** instead of `(path, present)`, and
  returns a future the manager awaits rather than being spawned. A listener must never call back
  into the manager's freshness gate, since it runs inside one.

- **`ContentBlock::Blockquote::content` keeps its line breaks.** It used to concatenate body lines
  with no separator. Anything that parsed the joined string, for example splitting a callout marker
  from its body, wants revisiting; that code was almost certainly working around this bug.

- **`turbovault-plugin-api` is published separately at `0.1.0`**, not at the workspace version. The
  plugin contract has no external implementors yet and needs room to move without forcing a major on
  everything else.

## [1.6.0] - 2026-07-17

### Added

- **Atomic Git-backed writes** ([#32](https://github.com/Epistates/turbovault/issues/32), [#37](https://github.com/Epistates/turbovault/pull/37)): New `turbovault-git` crate and opt-in `write_backend: git` mode. Each mutation builds an isolated Git tree and advances the branch with compare-and-swap; a multi-operation batch is one commit, so stale preconditions or later failures apply none of it.
- **Cross-process write coordination**: An advisory repository lock spans commit creation, ref advancement, and working-tree materialization. TurboVault refuses to overwrite dirty or untracked touched paths and refuses writes while the Git index contains staged changes.
- **Git worktree fanout tools**: `begin_fanout`, `commit_fanout`, `abandon_fanout`, and `list_orphan_fanouts` provide isolated workspaces for parallel agents, with fast-forward or merge-back support.
- **Commit-driven derived-state reindexing**: Git-backed writes enqueue changed commit ranges and reconcile the graph/search state before dependent reads. External ref advances such as `git pull` are detected and indexed.
- **Open Knowledge Format support**: Detect OKF bundles, validate OKF v0.1 conformance, resolve OKF cross-links, generate bundle indexes, surface grounding context, maintain change logs, and render an HTML vault viewer.
- **Configurable tool visibility** ([#25](https://github.com/Epistates/turbovault/pull/25)): Allow, hide, or disable tools by name or tag through YAML, environment variables, and CLI options.
- **Transport environment configuration** ([#26](https://github.com/Epistates/turbovault/pull/26)): Added the documented environment-variable surface for vault, config, tool visibility, and logging behavior.

### Changed

- **74 MCP tools**: The public tool surface grew from 70 to 74 with Git fanout, and is now implemented as focused providers composed through TurboMCP while preserving the existing flat tool names.
- **Git-aware mutation routing**: Note writes, edits, deletes, moves, templates, frontmatter/tag updates, binary moves, and batches use the selected write backend. Git-backed note moves update inbound wikilinks atomically by default.
- **Safer overwrite contract**: Existing-note overwrites require the hash returned by `read_note` unless `force=true` is explicitly supplied. Edit and batch preconditions are revalidated at the final write boundary.
- **Batch execution contract**: Git-backed batches are all-or-nothing with per-path CAS. The compatibility backend remains sequential/fail-fast and now reports that execution mode and warns when completed operations were not rolled back.
- **Performance**: Vault-wide metadata queries use validated cache-first scans, and Git repository handles and derived-state updates are reused or incrementally reconciled.
- **Dependencies**: Updated TurboMCP to 3.1.5 and Git bindings to `git2` 0.21 / libgit2 1.9.4, alongside current compatible transitive security updates.

### Fixed

- **Attachment graph pollution**: Non-Markdown attachment links are excluded consistently from note graph ingestion and broken-link analysis.
- **Edit TOCTOU race**: `edit_note` carries the validated pre-image hash into the final write instead of silently overwriting an intervening change.
- **Batch stale-write window**: Supplied write/delete/move hashes are checked before legacy execution, while Git-backed batches recheck them against the atomic commit base.
- **Provider contract drift**: Checked-in tool catalog, dispatch, schema, tag, visibility, and shared-state tests protect the decomposed server surface.

### Security

- **Working-tree protection**: Git-backed writes reject symlinks/non-regular touched paths, untracked collisions, dirty touched files, and staged-index state before materialization.
- **Dependency audit refresh**: Removed Git-specific RustSec warnings by upgrading `git2`; only two allowed transitive warnings remain in the audit output.

### Upgrade notes

- Existing installations keep the compatibility write backend. To enable atomic multi-file transactions, point TurboVault at an existing Git repository and set `write_backend: git` in that vault's YAML configuration.
- Git commits are the atomic source of truth. Working-tree paths are replaced atomically one file at a time; interrupted materialization is recoverable by idempotently resynchronizing from `HEAD`.
- Audit/rollback MCP tools continue to serve the compatibility backend. For Git-backed vaults, use Git history and restore operations; TurboVault returns an explicit backend-specific message instead of an unrelated legacy audit.

## [1.5.0] - 2026-05-01

### Added

- **Obsidian Tasks metadata parsing** ([#17](https://github.com/Epistates/turbovault/pull/17)): New `turbovault-core::task_parser` module (winnow-based) extracts trailing task metadata in both Obsidian Tasks emoji format and Dataview inline-field format, without requiring vault-level configuration. `TaskItem` now exposes `created_date`, `scheduled_date`, `start_date`, `due_date`, `done_date`, `cancelled_date`, `priority` (typed `TaskPriority`), `recurrence`, `on_completion`, `id`, `depends_on`, `tags`, `block_ref`, and a `metadata` map for custom Dataview fields.
- **`TaskPriority` enum**: Stable `SCREAMING_SNAKE_CASE` serde representation (e.g. `"HIGH"`), with emoji and `char` round-trip helpers.
- **Windows test compatibility** ([#16](https://github.com/Epistates/turbovault/pull/16)): `test_file_tools_delete_locked_file` and the atomic rollback test now compile and pass on Windows runners; rollback assertion is gated `not(windows)` so macOS still verifies it.

### Changed

- **BREAKING — `TaskItem` schema**: `due_date` changed from `Option<String>` to `Option<NaiveDate>`. New typed date fields (`created_date`, `scheduled_date`, etc.) replace ad-hoc string parsing. Legacy JSON without the new fields still deserializes (all new fields are `#[serde(default)]`); legacy JSON with `due_date` as a non-ISO-date string will now fail to parse.
- **Dependency refresh**: `turbomcp` 3.1.0 → 3.1.2, `tantivy` 0.26.0 → 0.26.1, `rustls` 0.23.38 → 0.23.40, `rustls-platform-verifier` 0.6.2 → 0.7.0, `reqwest` 0.13.2 → 0.13.3, plus assorted patch updates across `wasm-bindgen`, `metrics`, `rkyv`, `cc`, `libc`, and others.

### Security

- **RUSTSEC-2026-0104** (`rustls-webpki` reachable panic in CRL parsing): bumped to 0.103.13 transitively via `cargo update`.

## [1.4.1] - 2026-04-20

### Fixed

- **Inline code rendering in headings, blockquotes, and tables** ([#15](https://github.com/Epistates/turbovault/pull/15)): Backticks in headings no longer leak into the following paragraph; backticks in blockquotes and table cells are preserved for re-parse and downstream renderers.

### Changed

- **Dependency refresh**: Updated all workspace dependencies to latest versions, including major-version bumps: `thiserror` 1.0 → 2.0, `config` 0.14 → 0.15, `dashmap` 5.5 → 6.1, `notify` 6 → 8, `petgraph` 0.6 → 0.8, `tantivy` 0.22 → 0.26, `similar` 2.7 → 3.1, and `turbomcp` 3.0.11 → 3.1.0.
- **Tantivy 0.26 API migration**: `TopDocs::with_limit(n)` now requires `.order_by_score()` to produce a `Collector`.
- **Similar 3.1 API migration**: `TextDiff` dropped the third lifetime parameter.
- **turbomcp hoisted to workspace dependency**: Unified `turbovault-tools` and `turbovault` binary on turbomcp 3.1.0 (previously mismatched at 3.0.14 and 3.1.0).

### Added

- **Regression tests for PR #15**: Cover inline code in headings, blockquotes, and table cells, plus a `ParseEngine` outline test.

## [1.4.0] - 2026-04-08

### Added

- **`turbovault-sql` crate**: New dedicated crate providing a GlueSQL-powered SQL query engine for vault frontmatter. Builds three in-memory tables (`files`, `tags`, `links`) and supports arbitrary SQL including JOINs, aggregations, and subqueries. Feature-gated behind `--features sql`.
- **`inspect_frontmatter` MCP tool**: Schema inspection for the SQL engine — shows column names, types, nullability, and counts across all vault notes. Always available; returns a helpful error when `sql` feature is not enabled.
- **`query_frontmatter_sql` MCP tool**: Execute arbitrary SQL against vault frontmatter via GlueSQL. Supports `files` (schemaless frontmatter), `tags` (unnested tag pairs), and `links` (from vault link graph) tables.
- **`search_by_frontmatter` MCP tool**: Dedicated tool for single frontmatter key-value queries, returning up to 100 ranked results.
- **`advanced_search` new parameters**: `frontmatter_filters` (array of `{key, value}` pairs with AND logic), `exclude_paths` (path prefix exclusions), and `limit` (configurable result count, default 10).
- **SQL session support**: `FrontmatterSqlEngine::session()` builds tables once for multiple queries, avoiding per-query rebuilds in multi-step LLM workflows.
- **11 SQL engine tests**: Covering schemaless roundtrips, aggregations, JOIN across files/tags/links tables, and GlueSQL value conversion.

### Fixed

- **`query_metadata` returned 0 results** ([#12](https://github.com/Epistates/turbovault/issues/12)): `Path::ends_with(".md")` does Rust path-component matching (always false for `.md`). Fixed to use string suffix check.

## [1.3.2] - 2026-04-07

### Fixed

- **`edit_note` hang on non-matching SEARCH blocks** ([#10](https://github.com/Epistates/turbovault/issues/10)): Replaced O(n·m³) brute-force sliding window Levenshtein with O(n·m) semi-global alignment DP. Non-matching edits now return an error in <100ms instead of hanging for minutes.

### Changed

- **`EditEngine::apply_edits` return type**: Now returns `(EditResult, String)` to provide the new content alongside metadata, eliminating redundant `apply_blocks()` calls that doubled computation in all code paths.

### Removed

- **`strsim` dependency**: No longer needed; fuzzy matching uses inline semi-global alignment DP instead of per-window Levenshtein calls.

## [1.3.1] - 2026-04-05

### Changed

- **BatchOperationSchema**: Removed `BatchOperationInput` wrapper and derived `JsonSchema` directly on `BatchOperation` in `turbovault-batch` to fix MCP schema.
- **batch_execute MCP tool**: Fixed schema generation by using the correctly typed input model (`Vec<BatchOperation>`).

## [1.3.0] - 2026-03-31

### Added

- **`TaskStatus` enum**: Parser now distinguishes `Pending`, `Done`, `InProgress`, and `Cancelled` task states, supporting Obsidian's `[/]` and `[-]` checkbox markers.
- **Path-suffix index**: O(1) resolution of folder-qualified wikilinks like `[[Folder/Note]]`, replacing O(N) full-graph scan.
- **SearchEngine caching**: Tantivy index is now built once per vault and cached, with automatic invalidation on writes. Eliminates full re-index per query.
- **CSV injection protection**: All CSV export functions use RFC 4180 quoting with formula-prefix escaping (`=`, `+`, `-`, `@`).
- **CI security audit**: Added `cargo audit` (rustsec) and MSRV verification (Rust 1.90.0) jobs to CI pipeline.
- **67 new tests**: Comprehensive coverage for graph algorithms, edit engine strategies, batch execution, VaultCache persistence, TaskStatus, csv_escape, and manager file lifecycle operations. Total: 716 tests.

### Fixed

- **Graph `connected_components` used SCC instead of weakly connected**: Replaced Tarjan's SCC with UnionFind-based weakly connected components. Previously, `A→B→C` produced 3 singleton components; now correctly produces 1.
- **`HeadingRef` and `BlockRef` links dropped from graph**: Links like `[[Note#Heading]]` and `[[Note#^blockid]]` are now included in graph edge construction, fixing missing backlinks and broken link detection.
- **Same-document anchors flagged as broken**: `[[#Heading]]` links are now correctly skipped instead of being added to unresolved links.
- **`related_notes` used DFS instead of BFS**: Changed from `Vec::pop()` to `VecDeque::pop_front()` for correct breadth-first traversal.
- **Health score saturation cascade**: Penalties are now computed independently and summed, preventing early floor at 0.
- **Isolated cluster detection**: Uses largest-component exclusion instead of hardcoded `len < 5` threshold.
- **Batch `DeleteNote`/`MoveNote` bypassed VaultManager**: Now routed through `VaultManager::delete_file`/`move_file` for proper audit trails, graph updates, and cache invalidation.
- **`fuzzy_find_whitespace` always returned `None`**: Implemented line-based whitespace-normalized matching (Strategy 2 in the edit cascade).
- **Levenshtein DoS vector**: Added 10M character-comparison budget cap to prevent CPU exhaustion.
- **Temp file leak in `batch_execute`**: Removed `.keep()` call and unused `temp_dir` field from `BatchExecutor`.
- **Temp file orphaned on rename failure**: `write_file` now cleans up the temp file if atomic rename fails.
- **Graph update errors silently swallowed**: All `let _ = graph.*` calls replaced with `log::warn!`.
- **Tag regex rejected digit-first tags**: `#2024` and `#1password` now correctly parsed by both engine and deprecated parsers.
- **Deprecated tag parser matched URL fragments**: Added word-boundary guard to prevent `https://example.com#section` from producing a tag.
- **Deprecated frontmatter regex failed without trailing newline**: Now accepts `(?:\n|$)` at closing `---`.
- **CRLF offset tracking**: Callout parser accounts for `\r\n` line endings.
- **Tantivy field lookups used `.unwrap()`**: Field handles stored as struct fields, eliminating runtime panics.
- **`partial_cmp().unwrap()` on f64 sorts**: Replaced with panic-free `total_cmp()`.
- **Thundering herd on first vault access**: Double-checked locking prevents redundant initialization.

### Changed

- **Weakly connected components algorithm**: `connected_components()` now uses `petgraph::unionfind::UnionFind` for O(V + E·α(V)) performance.
- **`max_hops` capped at 5**: `get_related_notes` tool enforces a maximum traversal depth.
- **`max_vaults` limit**: `MultiVaultManager::add_vault` enforces a 50-vault cap.
- **Docker image pinned**: Builder uses `rust:1.90-bookworm`, removed semantically meaningless `HEALTHCHECK`.
- **docker-compose**: Removed deprecated `version: '3.8'` key.
- **CI**: `--all-features` added to clippy and test steps; `actions/checkout@v4` pinned.
- **Unused dependencies removed**: `nom`, `lazy_static`, `env_logger`, `insta` removed from workspace.
- **Export crate**: Removed phantom `turbovault-vault` dependency.

### Removed

- **`BatchExecutor.temp_dir` field**: Was unused dead code.
- **Hardcoded version in justfile**: Now reads dynamically from `Cargo.toml`.

## [1.2.11] - 2026-03-26

### Added

- **Multi-version MCP protocol support**: TurboVault now accepts clients requesting either MCP `2025-06-18` or `2025-11-25` specification versions. The server negotiates the protocol version during the `initialize` handshake and filters responses through a version adapter that strips fields not present in the older spec (icons, execution, outputSchema, tasks capability). Powered by TurboMCP v3.0.10's `ProtocolConfig::multi_version()`.
- **MCP session lifecycle enforcement**: All line-based transports (STDIO, TCP, Unix) enforce the MCP initialization lifecycle — requests before a successful `initialize` are rejected, and duplicate `initialize` requests are rejected. WebSocket and HTTP transports also enforce per-connection/session version tracking.
- **Auto-create missing vault directories**: `VaultConfig::validate()` and the `add_vault` MCP tool now create missing vault directories with `create_dir_all` instead of returning an error, enabling seamless first-run setup.

### Changed

- **Upgraded TurboMCP to v3.0.10**: Full migration from TurboMCP v3.0.0 to v3.0.10, adopting the `ProtocolVersion` enum, version adapter layer, `route_request_versioned()` API, and builder pattern with `ProtocolConfig::multi_version()` for spec-compliant multi-version response filtering.
- **Server startup uses builder pattern**: Replaced `server.run_stdio()` with `server.builder().with_protocol(ProtocolConfig::multi_version()).serve()` across all transports, enabling runtime protocol configuration.
- **Removed phantom `turbomcp-server` dependency**: The direct `turbomcp-server` dep (which existed only to activate the STDIO feature via default feature resolution) was replaced with an explicit `features = ["stdio", "telemetry"]` on the `turbomcp` dependency, making intent clear and preventing accidental feature loss.

### Fixed

- **Tilde expansion in vault paths**: Vault paths from CLI `--vault` arguments and `VaultConfigBuilder::build()` now expand `~` and `$ENV_VARS` via `shellexpand` before validation. Previously, `--vault ~/work/vault` created a literal `~/work/vault` directory relative to the CWD instead of resolving to the home directory.

## [1.2.9] - 2026-03-22

### Added

- **14 new MCP tools** (44 → 58 total), covering 5 major capability areas:

#### Semantic Similarity Search
- **`semantic_search`**: Find notes by meaning using TF-IDF cosine similarity — discovers conceptual matches beyond exact keyword overlap, with explainable shared-term reporting
- **`find_similar_notes`**: Find notes most similar in content to a given note, useful for discovering link candidates and thematic clusters

#### Content Quality Evaluation
- **`evaluate_note_quality`**: Score individual notes across readability (Flesch-Kincaid), structure (heading hierarchy, frontmatter, tags), completeness (word count, link density), and staleness (modification recency) dimensions
- **`vault_quality_report`**: Vault-wide quality metrics with score distribution, dimension averages, lowest/highest quality notes, and actionable recommendations
- **`find_stale_notes`**: Find notes not updated within a configurable threshold, sorted by staleness

#### Operation Audit Trail & Rollback
- **`audit_log`**: Query operation history with filters by path, operation type (CREATE/UPDATE/DELETE/MOVE), and result limit
- **`rollback_preview`**: Dry-run preview of what a rollback would change, including unified diff
- **`rollback_note`**: Restore a note to its state before a specific operation, with the rollback itself recorded in the audit trail
- **`audit_stats`**: Operation counts by type, total snapshot storage, and time range of recorded operations

#### Duplicate Detection
- **`find_duplicates`**: Two-stage near-duplicate detection using SimHash fingerprinting for fast candidate filtering followed by TF-IDF cosine similarity verification
- **`compare_notes`**: Detailed pairwise comparison with similarity score, shared terms, diff summary, and actionable recommendation (merge/link/keep)

#### Note Diff Tools
- **`diff_notes`**: Line-level and word-level diff between two notes with unified diff output and similarity ratio
- **`diff_note_version`**: Compare current note content with a previous version from the audit trail

- **New `turbovault-audit` crate**: Append-only JSONL operation log, content-addressed snapshot storage (SHA-256 dedup), and rollback engine with atomic file restoration
- **Optimistic concurrency control**: `write_note`, `delete_note`, `move_note`, and `move_file` now accept optional `expected_hash` parameter — if the file was modified since the caller's last `read_note`, the write fails with `ConcurrencyError` instead of silently overwriting. Enables safe multi-agent concurrent vault access.
- **UUID-based temp files**: Concurrent writes to the same file no longer collide on the temp path

### Changed

- **`VaultManager::write_file`** signature now includes `expected_hash: Option<&str>` for optimistic concurrency control. Internal callers pass `None` for backward compatibility.
- **`VaultManager::delete_file`** and **`VaultManager::move_file`** now handle audit trail recording, link graph cleanup, and optimistic concurrency checking — `FileTools` delegates to these instead of performing raw I/O
- **`AuditLog` uses `tokio::sync::Mutex`** for write serialization, preventing interleaved JSONL entries from concurrent MCP tool calls
- **Similarity engine cache invalidation**: All 9 mutating MCP tools (`write_note`, `edit_note`, `delete_note`, `move_note`, `move_file`, `batch_execute`, `update_frontmatter`, `manage_tags`, `create_from_template`) invalidate the cached TF-IDF vectors so subsequent similarity queries reflect current vault state

### Fixed

- **Heading hierarchy validator** now correctly flags documents starting with H2+ (no H1) as invalid, instead of awarding the hierarchy bonus
- **Diff summary accuracy**: `lines_changed` count now reflects the true number of changed line pairs, not the display-capped count (truncation to 50 inline changes only affects the detail list)
- **Staleness penalty integer truncation**: `linked_notes_newer` is now clamped before casting to `u8`, preventing silent wrap-around for hub notes with 256+ newer linked notes
- **`find_duplicates` verification accuracy**: Precise TF-IDF verification now queries the full document set instead of `limit=1`, eliminating false negatives when the candidate pair isn't the single most-similar result

## [1.2.8] - 2026-03-19

### Added

- **`get_notes_info` tool**: Bulk note metadata retrieval — returns `exists`, `size_bytes`, `modified_at`, and `has_frontmatter` for a list of paths without reading full file content, enabling efficient batch filesystem inspection.
- **`write_file_with_mode` tool**: Append and prepend support for file writes. Accepts a `mode` parameter (`overwrite`, `append`, `prepend`) and correctly handles frontmatter boundaries when prepending to YAML-frontmatter files.
- **Cross-filesystem move support**: `move_file` now handles `CrossesDevices` errors by falling back to a copy-then-delete strategy, maintaining atomicity guarantees across filesystem boundaries.
- **`AnalysisConfig` for health analysis**: Configurable `hub_notes_limit` (default 10) replaces the previously hardcoded cap of 5 in `HealthAnalyzer::analyze()`.
- **`LinkGraph::unresolved_link_count()` helper**: Convenience method returning the total count of unresolved links across all source files.

### Changed

- **`write_file` delegates to `write_file_with_mode`**: Existing `write_file` calls are fully backward-compatible and default to `WriteMode::Overwrite`.
- **`resolve_path` is now `pub`**: `VaultManager::resolve_path` is now publicly visible so tool layers (`FileTools`, `DataTools`) can reuse the battle-tested `path_trav`-backed security check without duplicating logic.
- **`read_file` always reads from disk**: Removed the in-memory `VaultFile` cache path from `read_file` — the cache stores parsed content with frontmatter stripped, so bypassing it ensures callers always receive the complete raw file including frontmatter.
- **Updated installation instructions and usage documentation in README**: Clarified TurboVault as both a Rust SDK and an MCP server with two distinct usage modes.
- **Two-pass vault initialization**: `VaultManager::initialize()` now adds all files to the graph index first, then resolves links in a second pass. This eliminates scan-order-dependent resolution failures where files scanned later were not in the index when earlier files resolved links to them.
- **Case-insensitive link resolution**: `LinkGraph::resolve_link` now lowercases all index keys at insertion and lookup time, matching Obsidian's case-insensitive wikilink behaviour.
- **`file_index` and `alias_index` handle stem collisions**: Changed from single-value to multi-value maps (`HashMap<String, Vec<NodeIndex>>`), so files with the same lowercased stem on case-sensitive filesystems are all indexed rather than silently overwriting each other.
- **Health score uses saturating arithmetic**: `HealthReport::calculate_score` now uses `saturating_sub` to prevent `u8` underflow when penalty values are large.
- **Updated TurboMCP to v3.0.6** and all workspace dependencies to latest compatible versions.

### Fixed

- **Broken link detection was non-functional**: `get_broken_links`, `quick_health_check`, and `full_health_analysis` always reported zero broken links because `HealthAnalyzer::new()` (graph-only mode) was used but unresolved links never entered the graph. Unresolved links are now tracked in `LinkGraph.unresolved_links` and wired into `HealthAnalyzer::with_files()`. (PR #6 by @AntttMan)
- **Petgraph swap-remove index corruption**: `remove_file` now correctly updates `path_index`, `file_index`, and `alias_index` after `remove_node`, which uses swap-remove internally and moves the last node into the removed slot. Previously, all external index maps for the swapped node became stale, causing wrong edges, self-loops, or panics on subsequent operations.
- **Path-suffix fallback ignored `.md` extension**: The `resolve_link` path-suffix fallback (for `[[folder/Note]]`-style wikilinks) now strips `.md` from path components before comparison, so multi-segment wikilinks without extensions resolve correctly.
- **Duplicate alias accumulation on re-add**: `add_file` called repeatedly (e.g. on every `write_file`) no longer pushes duplicate entries to `alias_index`.
- **Path traversal protection unified**: `delete_file`, `move_file`, `copy_file`, and `get_notes_info` now all go through `VaultManager::resolve_path` (backed by the `path_trav` crate) instead of ad-hoc `starts_with` checks, closing potential bypass vectors.
- **Stale `#[allow(dead_code)]` annotations**: `is_cache_expired` and `is_file_modified_since` are kept for future use and annotated with `#[allow(dead_code)]` to silence compiler warnings.

## [1.2.7] - 2026-03-04

### Changed

- **Upgraded TurboMCP to v3.0.0**: Full migration to TurboMCP v3 with `TelemetryConfig`-based observability, `#[turbomcp::server]` macro, and `McpHandlerExt` transport abstraction
- **Standardized response serialization**: All tools now use `StandardResponse::to_json()` consistently instead of mixed serialization patterns
- **Removed stale workspace dependencies**: Dropped unused `opentelemetry`, `tracing-opentelemetry`, and `opentelemetry-otlp` workspace deps (v0.28) that were superseded by turbomcp-telemetry (v0.31)

### Added

- **Cross-platform prebuilt binaries**: Release workflow now builds binaries for 7 targets (Linux glibc/musl x86_64/ARM64, macOS x86_64/ARM64, Windows x86_64) with macOS code signing/notarization, SHA256 checksums, and GitHub Releases
- **CI workflow modernized**: Bumped to `actions/checkout@v5`, stable Rust toolchain, `CARGO_TERM_COLOR`

### Fixed

- **Stale cache on external file modifications**: `read_note` now validates cache entries against the file's modification time on disk, so externally modified files (git sync, direct writes, other processes) are always read fresh instead of serving stale/empty cached content (fixes #5)
- **Server version mismatch**: MCP server macro now correctly advertises the current crate version to clients (was hardcoded to 1.1.6)
- **Repository metadata on crates.io**: All 8 workspace crates now set `repository.workspace = true`, so every crate on crates.io links back to the GitHub repo (fixes #4)
- **Removed unused variable** in `explain_vault` tool

### Improved

- **`get_hub_notes` now accepts `top_n` parameter**: Previously hardcoded to 10, now configurable with `top_n: Option<usize>` (default 10)

## [1.2.6] - 2025-12-16

### Added

- **Line offset tracking for inline elements**: `Link` and `Image` variants in `InlineElement` now include optional `line_offset` field that tracks the relative line position within nested list items. This enables precise positioning of inline elements for consumers that need line-level granularity.
- **Comprehensive nested inline element collection**: New `collect_inline_elements()` function recursively traverses nested blocks (paragraphs, lists, blockquotes, details) to gather all inline elements and populate parent list items' inline field. This ensures links and images from all nesting levels are discoverable.
- **Enhanced list parsing for nested items**: Improved handling of nested list structures with proper line offset tracking, indentation preservation, and task checkbox support across all nesting depths.

### Changed

- **List item inline field now complete**: Parent list items' `inline` field now contains links and images from all nested children, enabling comprehensive inline element discovery without manual traversal.

## [1.2.5] - 2025-12-12

### Changed

- **Optimized frontmatter parsing**: Removed redundant regex-based frontmatter extraction in favor of pulldown-cmark's byte offset tracking, eliminating a duplicate parse pass
- **Deprecated `extract_frontmatter`**: Function marked deprecated in favor of `ParseEngine` with `frontmatter_end_offset` for better performance

## [1.2.4] - 2025-12-12

### Added

- **Plain text extraction**: New `to_plain_text()` API for extracting visible text from markdown content, stripping all syntax. Useful for:
  - Search indexing (index only searchable text)
  - Accurate match counts (fixes treemd search mismatch where `[Overview](#overview)` counted URL chars)
  - Word counts
  - Accessibility text extraction
- `InlineElement::to_plain_text(&self) -> &str` - Extract text from inline elements (links return link text, images return alt text)
- `ListItem::to_plain_text(&self) -> String` - Extract text from list items including nested blocks
- `ContentBlock::to_plain_text(&self) -> String` - Extract text from any content block recursively
- `to_plain_text(markdown: &str) -> String` - Standalone function to parse and extract plain text in one call
- Exported `to_plain_text` from `turbovault_parser` crate and prelude
- **Search result metrics**: `SearchResultInfo` now includes `word_count` and `char_count` fields for content size estimation
- **Export readability metrics**: `VaultStatsRecord` now includes `total_words`, `total_readable_chars`, and `avg_words_per_note`

### Changed

- **Search engine uses plain text**: Tantivy index now indexes plain text content instead of raw markdown, improving search relevance
- **Keyword extraction uses plain text**: `find_related()` now extracts keywords from visible text only, excluding URLs and markdown syntax
- **Search previews use plain text**: Search result previews and snippets now show human-readable text without markdown formatting

## [1.2.3] - 2025-12-10

### Fixed

- Updated turbomcp dependency to 2.3.3 for compatibility with latest MCP server framework

## [1.2.2] - 2025-12-09

### Added

- Dependency version bump to turbomcp 2.3.2

### Changed

- Updated all workspace dependencies to latest compatible versions

### Fixed

- Optimized binary search in excluded ranges for improved performance
- Removed unused dependencies to reduce binary size

## [1.2.0] - 2024-12-08

### Added

- **`Anchor` LinkType variant**: Distinguishes same-document anchors (`#section`) from cross-file heading references (`file.md#section`). This is a breaking change for exhaustive match statements on `LinkType`.
- **`BlockRef` detection**: Wikilinks with block references (`[[Note#^blockid]]`) now correctly return `LinkType::BlockRef` instead of `LinkType::HeadingRef`.
- **Block-level parsing**: New `parse_blocks()` function for full markdown AST parsing, including:
  - `ContentBlock` enum: Heading, Paragraph, Code, List, Blockquote, Table, Image, HorizontalRule, Details
  - `InlineElement` enum: Text, Strong, Emphasis, Code, Link, Image, Strikethrough
  - `ListItem` struct with task checkbox support
  - `TableAlignment` enum for table column alignment
- **Shared link utilities**: New `parsers::link_utils` module with `classify_url()` and `classify_wikilink()` functions for consistent link type classification.
- **Re-exported core types from turbovault-parser**: `ContentBlock`, `InlineElement`, `LinkType`, `ListItem`, `TableAlignment`, `LineIndex`, `SourcePosition` are now directly accessible from `turbovault_parser`, eliminating the need for consumers to depend on `turbovault-core` separately.

### Changed

- **Heading anchor generation**: Now uses improved `slugify()` function that properly collapses consecutive hyphens and handles edge cases per Obsidian's behavior.
- **Consolidated duplicate code**: Removed duplicate `classify_url()` implementations from engine.rs and markdown_links.rs in favor of shared utility.

### Fixed

- **Code block awareness**: Patterns inside fenced code blocks, inline code, and HTML blocks are no longer incorrectly extracted as links/tags/embeds.
- **Image parsing in blocks**: Fixed bug where inline images inside paragraphs were causing empty blocks.

## [1.1.8] - 2024-12-07

### Added

- Regression tests for CLI vault deduplication (PR #3)

### Fixed

- Skip CLI vault addition when vault already exists from cache recovery

## [1.1.0] - 2024-12-01

### Added

- Initial public release
- 44 MCP tools for Obsidian vault management
- Multi-vault support with runtime vault addition
- Unified ParseEngine with pulldown-cmark integration
- Link graph analysis with petgraph
- Atomic file operations with rollback support
- Configuration profiles (development, production, readonly, high-performance)

[1.3.0]: https://github.com/epistates/turbovault/compare/v1.2.11...v1.3.0
[1.2.11]: https://github.com/epistates/turbovault/compare/v1.2.10...v1.2.11
[1.2.10]: https://github.com/epistates/turbovault/compare/v1.2.9...v1.2.10
[1.2.9]: https://github.com/epistates/turbovault/compare/v1.2.8...v1.2.9
[1.2.8]: https://github.com/epistates/turbovault/compare/v1.2.7...v1.2.8
[1.2.7]: https://github.com/epistates/turbovault/compare/v1.2.6...v1.2.7
[1.2.6]: https://github.com/epistates/turbovault/compare/v1.2.5...v1.2.6
[1.2.5]: https://github.com/epistates/turbovault/compare/v1.2.4...v1.2.5
[1.2.4]: https://github.com/epistates/turbovault/compare/v1.2.3...v1.2.4
[1.2.3]: https://github.com/epistates/turbovault/compare/v1.2.2...v1.2.3
[1.2.2]: https://github.com/epistates/turbovault/compare/v1.2.1...v1.2.2
[1.2.0]: https://github.com/epistates/turbovault/compare/v1.1.8...v1.2.0
[1.1.8]: https://github.com/epistates/turbovault/compare/v1.1.0...v1.1.8
[1.1.0]: https://github.com/epistates/turbovault/releases/tag/v1.1.0
