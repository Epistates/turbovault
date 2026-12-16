# Troubleshooting

## The client shows no tools

- Run the exact `command` from the client config in a terminal with `--version`. Claude Desktop doesn't use your shell's `PATH`, so give the full path.
- Check the client's log. Claude Desktop keeps each server's stderr in `~/Library/Logs/Claude/mcp-server-turbovault.log` on macOS.
- Only the 30 core tools are listed by default. If a tool you expect is missing, it may be advanced: add `--show-advanced-tools`, or call it by name. `--allowed-tools`, `--disabled-tools` and `--profile read-only` also narrow the list.

## The server stops at startup over a vault's folder

A folder named by `--vault` or the config file must exist and be a directory. TurboVault doesn't create a missing one, so a mistyped path stops startup with a message naming it, instead of serving an empty vault. Create the folder, or correct the path. `--vault` and the config file expand `~` and `$VAR`; paths an agent passes to `add_vault` expand `~` only. To have an agent make a new vault, call `add_vault` with `create: true`.

## `add_vault` is refused

The message names the rule that refused it:

- **"cannot be registered as a vault"**: the path is a filesystem root, your home directory or something containing it, a hidden or application-data directory under home, or a system directory. These are never accepted at runtime; list the vault in the config file if you really mean it.
- **"outside the directories this server allows vaults in"**: `--allowed-vault-roots` is set and the path isn't inside one of them.
- **"registering vaults at runtime is turned off"**: you're on a network transport without `--allowed-vault-roots`. Set it, or list the vaults in the config file.

## The server won't start on a network transport

- **"refusing to listen ... without authentication"**: HTTP and WebSocket beyond loopback need `--auth-mode bearer` or `jwt`. Inside Docker, `--host 0.0.0.0` counts as beyond loopback.
- **"The tcp transport was removed in TurboVault 6.0"** (or unix): use stdio for a local client, or http for a network one.
- **A browser client gets 403**: the page's origin isn't in `--allowed-origins`. Pages served from localhost need listing too.
- **Bearer tokens refused at startup**: each token must be at least 32 characters.

`--allow-unauthenticated-network` lifts these refusals for a deployment that authenticates in a proxy in front of TurboVault.

## A write is refused

- **A conflict** says which kind it is, and what to do:
  - the note changed since it was read: read it again and retry with the new `hash`;
  - something already exists at the path: read it and pass its `hash` as `expected_hash` to replace it, or choose another path;
  - on a Git-backed vault, a file the write would touch has changes Git hasn't committed ("differs from HEAD"): commit or discard them first. Nothing was written.
- **"is matched by .gitignore"**: the vault sets `git.include_ignored: false`, so paths `.gitignore` matches aren't written. Set it to `true`, or change `.gitignore`.
- **Permission denied on `.obsidian`, `.git` or `.turbovault`**: those folders are protected; the note tools never enter them.
- **"allowed_operations"**: the vault is configured to refuse this kind of change (for example `allowed_operations: read`).
- **"Git index contains staged changes"**: something staged changes in the vault's repository. Commit or unstage them.
- **"commit ... landed, but writing it to the working tree failed"**: the change is committed, and the next write (or a restart) writes it out. Look for another Git process holding `index.lock`, or a full disk.

## A read is refused

- **"is a folder, not a note"** or **"isn't UTF-8 text"**: the path names a folder, or a file that isn't text. Give the path of a note.
- **"no vault named ..."** or **"Vault '...' not found"**: the `vault` argument, or `list_vaults`'s `name`, isn't a registered vault. The message lists the ones there are.

## Search or the graph misses a recent edit

TurboVault checks for outside edits before serving search, graph and similarity results, at most every 500 ms (longer on very large vaults). If an edit still doesn't appear:

- Make sure `reconcile_external_changes` isn't `false` for the vault, and that the profile isn't `minimal`.
- Tools that preserve modification times (`rsync -t`, `cp -p`) can hide an edit that doesn't change the file's size. Touch the file, or restart the server.
- A note over `max_file_size` (10 MiB by default) isn't indexed.

To rebuild a vault's search index from scratch, stop the server and delete its directory under `~/.cache/turbovault/search/`. An index written by a version that indexed notes differently is rebuilt on its own the first time it is opened.

## A note is missing from search and the graph

A note is left out of the index when its file isn't valid UTF-8, or when the Markdown parser fails on it. The vault still opens and every other note is served. The skipped note doesn't appear in search, links, the graph or anything else built from parsed notes. Its file is still in the vault, and `read_note` still returns it if it's UTF-8.

- `validate_vault` without a `path` lists each skipped note as an `index` error, with the reason.
- `vault_health` warns that its counts leave them out, and names them.
- The log has a `Skipping <path>: <reason>` line for each.

Re-save a note that isn't UTF-8 in that encoding. A note is tried again as soon as its file changes. If the reason is that the Markdown parser failed, that is a bug in the parser: please [report it](#reporting-a-problem) with the part of the note that triggers it.

## Memory or speed

- Startup on 50,000 notes takes about 2.5 s and 0.9 GB; most reads take a few milliseconds. See the [performance table](../api-reference/tools.md#performance).
- `--init` scans at startup instead of on the first call.
- The similarity engine (`find_similar`, `find_duplicates`, `compare_notes`) is built on first use and is the largest user of memory on a big vault.

## Logs

```bash
RUST_LOG=debug turbovault --vault /path/to/vault 2>debug.log
```

Logs go to stderr. Remove personal paths before attaching a log to an issue.

## Reporting a problem

Open an issue at <https://github.com/epistates/turbovault/issues> with `turbovault --version`, your OS, the transport and profile, roughly how many notes the vault has, the steps to reproduce, and the relevant log lines. Report security problems privately: see [SECURITY.md](../../SECURITY.md).

See also the [FAQ](faq.md).
