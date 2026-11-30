# Keep a vault as a knowledge base

A knowledge base that an agent maintains has three layers. **Sources** are what you collect: articles, papers, transcripts, exports. They stay exactly as they were captured. **Pages** are what the agent writes from them: a summary of each source, a page for each person, organization and concept, comparisons, an overview. **Conventions** say how the vault is organized, so every agent that connects works the same way.

You curate the sources and ask the questions. The agent does the bookkeeping: it reads each new source, updates every page the source touches, keeps the cross-references and the index current, and records what it did. This is the pattern often called an "LLM wiki". Obsidian is where you read the result; TurboVault is how the agent writes it safely.

This guide shows what TurboVault adds to that pattern and how to set a vault up for it.

## What TurboVault does for each part

| The pattern needs | TurboVault gives you |
|---|---|
| Sources the agent can read but never change | A vault's own rules file marks folders **immutable**: files there can be added, read, searched and linked to, and no tool can change, move or delete one |
| Conventions every agent follows | `get_vault_context`, the first call an agent makes, returns the vault's conventions note |
| One source updating ten pages at once | `batch_execute`: on a Git-backed vault the whole ingest is one commit, and it lands completely or not at all |
| Edits that never lose yours | Every write can be held to the hash of what was read, so an edit you made in Obsidian in the meantime is never overwritten |
| A health check | `validate_vault` lists, in one call, what is broken and what needs upkeep |
| Renames that don't break links | `move_note` rewrites every link that points at the note |
| History and undo | Every write is a Git commit (Git backend) or an audited change you can roll back (plain folder) |

## Set it up

The quickest way is to ask the agent. In a client that shows MCP prompts, run the `start_knowledge_base` prompt (in Claude Code, `/mcp__turbovault__start_knowledge_base`). It proposes the layout below and creates it when you agree.

A layout that works:

```
your-vault/
├── .turbovault.yaml     the vault's rules (you write this one)
├── AGENTS.md            the conventions note
├── index.md             a catalog of every page
├── log.md               what happened and when
├── raw/                 sources, kept as captured
├── sources/             one summary page per source
├── entities/            people, organizations, places, products
└── concepts/            ideas, methods, themes
```

None of the folder names are required. The two files below are what TurboVault reads.

### The rules file: `.turbovault.yaml`

Create this file yourself, in the vault's folder:

```yaml
# Folders whose files can be added but never changed, moved or deleted.
immutable:
  - raw

# The note that tells agents how this vault works.
# Without this line, TurboVault looks for AGENTS.md, then CLAUDE.md.
conventions: AGENTS.md
```

- **`immutable`** takes one path or a list. A write that would replace, edit, move or delete a file under one of them is refused, on both write backends, whichever tool asks. Adding a new file is allowed, so an agent can save a source it found for you, and that source is then immutable too. This is a rule TurboVault enforces on what agents write through it, not protection on the files: changes you make yourself, in Obsidian or a file manager, are not affected.
- **`conventions`** names the conventions note.

The conventions note is returned to agents only when the vault has a `.turbovault.yaml`, even an empty one. Every agent that connects is sent to that note and told to follow it, so the owner opts in to it, and an agent that has been misled by something it read can't plant one in a vault that never had one. For the same reason, once the vault has a `.turbovault.yaml` no agent can write, move or delete the note. When an agent wants to improve the conventions, it tells you what it would change, and you edit the note in Obsidian. (An agent can draft the first version before you add the rules file, as the `start_knowledge_base` prompt does.)

The file belongs to the vault's owner. No tool can read or write it, so an agent can't loosen the rules, and it travels with the vault (commit it, on a Git-backed vault, so every checkout has it): every client that opens the vault gets the same rules without any launch flags. If the file has a mistake (a misspelled key, a path outside the vault), TurboVault refuses every write to the vault until it is fixed, and says why. A rules file that silently protected nothing would be worse.

`get_vault_context` tells the agent which folders are immutable, so it knows before it tries.

### The conventions note: `AGENTS.md`

This is an ordinary note, which you improve over time, often on the agent's suggestion. Write it for a reader who knows nothing else about the vault. A useful one covers:

- what each folder holds;
- the frontmatter every page carries;
- how pages are named and linked;
- the routine for each job: ingesting a source, answering a question, linting.

A starting point:

```markdown
# How this knowledge base works

Sources are in `raw/` and are never edited. Everything else is written from them.

## Pages
- `sources/`: one page per source, named after it, summarizing what it says.
- `entities/`: one page per person, organization, place or product.
- `concepts/`: one page per idea or method.

Every page has this frontmatter:
- `type`: `source`, `entity` or `concept`
- `description`: one sentence, used by the index
- `sources`: the sources the page draws on, each as `resource: raw/<file>`

Link pages with [[wikilinks]]. After a claim, link the source it comes from.
When two sources disagree, keep both claims and say which source says which.

## Index and log
`index.md` lists every page by category, as a link and its description.
`log.md` is newest first: a `## YYYY-MM-DD` heading per day, one bullet per
ingest, question or lint pass.
```

TurboVault returns up to 8,000 bytes of the note from `get_vault_context`; a longer note is cut at a line and the agent reads the rest with `read_note`.

## The routines

Each routine has a prompt that spells out the steps for the agent.

**Ingest a source** (`ingest_source`). Put a source in `raw/` (the [Obsidian Web Clipper](https://obsidian.md/clipper) saves articles as Markdown) and ask the agent to ingest it. It reads the source, finds the pages it touches, and writes the summary page, the page updates and any new pages as one batch. Then it updates the index and the log, and checks its own work with `validate_vault`.

**Ask a question** (`ask_vault`). The agent reads the index, searches, reads the pages, and answers with a link after each claim to the page it comes from. A good answer (a comparison, an analysis) can be filed back as a page, so it isn't lost in a chat history.

**Lint** (`lint_vault`). The agent runs `validate_vault`, fixes what is mechanical, then reads pages that share a subject and reports what needs your judgment.

## What `validate_vault` checks

One call returns a paged list, most serious first. Each issue has the note, the line where there is one, a suggested fix and the other notes involved.

| Check | Finds |
|---|---|
| `frontmatter` | A block that can't be read (so the note has no properties), and `tags`, `aliases` or `cssclasses` written the way Obsidian 1.9 dropped |
| `links` | Links to notes, headings and blocks that don't exist. Each missing page is listed once, with the notes that link to it, most wanted first: these are the concepts your vault mentions and never wrote up |
| `stale` | Pages past their `stale_after` date, and pages last written before a source they cite was changed |
| `sources` | A page's source that isn't in the vault, and sources in an immutable folder that no page cites yet (what is waiting to be ingested) |
| `lifecycle` | Deprecated pages that others still link to, a `superseded_by` that points nowhere, and pages changed since they were last verified |
| `catalog` | Notes missing from their folder's `index.md`, and pages with no `description` for an index to show |
| `orphans` | Notes that no other note links to |
| `mentions` | A note that names another note in plain text without linking to it |

Pass `checks` to run only some, or `path` to check one note.

Two things it leaves to a reader, because they need judgment: whether two pages contradict each other, and whether a claim is still true. The `lint_vault` prompt has the agent look for both.

## Provenance and review

TurboVault reads the frontmatter the [Open Knowledge Format](https://github.com/open-knowledge-format/open-knowledge-format) (version 0.3) defines for saying where a page came from and whether it is still current. All of it is optional. Use what helps.

```yaml
---
type: concept
description: How grid batteries earn revenue from frequency regulation.
sources:
  - resource: /raw/whitlock-2024.md
  - resource: https://example.com/market-report
generated: { by: "research-agent/1.0", at: "2026-11-20T10:00:00Z" }
verified:
  - { by: "human:nick", at: "2026-11-22" }
stale_after: "2027-06-01"
status: stable
---
```

- **`sources`** lists what the page draws on. A path that starts with `/` is from the vault's root; any other path is from the page's own folder.
- **`generated`** says who wrote the current text and when. **`verified`** records each check of it. A check counts only if it is at least as recent as `generated.at`: when an agent rewrites a page after you reviewed it, you haven't read the new text, and `validate_vault` reports the page as changed since it was verified.
- **`stale_after`** is the date from which the page should be checked again.
- **`status`** is `draft`, `stable` (the default) or `deprecated`. A deprecated page can name its replacement in `superseded_by`.

## Recommended settings

- **Use the Git backend** for a knowledge base (`write_backend: git` in the [config file](../configuration/index.md)). Every ingest is then one commit you can read, diff and revert.
- **Keep Obsidian open** next to the agent. TurboVault notices your edits before it serves search or link results, and holds each of its own writes to what it last read.
- **Index and log helpers.** `generate_index` writes a folder's `index.md` from its notes' descriptions, and `append_log_entry` adds a dated entry to `log.md`. Both are advanced tools: start the server with `--show-advanced-tools` to list them.
