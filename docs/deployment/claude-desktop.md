# Claude Desktop and Claude Code

Both run TurboVault as a local process over stdio, which needs no network setup and no authentication.

## Claude Code

```bash
claude mcp add turbovault -- turbovault --vault ~/Documents/Vault
```

Add `--scope user` to make it available in every project. Arguments after `--` go to TurboVault, so any flag from the [configuration guide](../configuration/index.md) works, for example `--config ~/.turbovault/config.yaml`.

## Claude Desktop

Find the binary's full path (Claude Desktop doesn't use your shell's `PATH`):

```bash
which turbovault          # e.g. /Users/you/.cargo/bin/turbovault
```

Edit `claude_desktop_config.json`, in `~/Library/Application Support/Claude/` on macOS or `%APPDATA%\Claude\` on Windows:

```json
{
  "mcpServers": {
    "turbovault": {
      "command": "/Users/you/.cargo/bin/turbovault",
      "args": ["--vault", "/Users/you/Documents/Vault", "--profile", "production"]
    }
  }
}
```

On Windows:

```json
{
  "mcpServers": {
    "turbovault": {
      "command": "C:\\Users\\You\\.cargo\\bin\\turbovault.exe",
      "args": ["--vault", "C:\\Users\\You\\Documents\\Vault"]
    }
  }
}
```

Quit and reopen Claude Desktop. TurboVault's tools appear under the tools menu.

To work with several vaults, drop `--vault` and pass `--config` instead, or let the agent register vaults with `add_vault`. Claude Desktop starts a new process per conversation; registered vaults are remembered between them. See [Multiple vaults](../configuration/multi-vault.md).

## What to expect

- The agent sees the 30 core tools. Add `--show-advanced-tools` to the arguments to list the other 22; they're callable by name either way.
- Deleting a note, replacing one (a move onto it, a blind write, regenerating a hand-written index), a rollback that deletes a note or discards later changes, a batch that does any of these, and adding a vault ask you to confirm when the client supports elicitation.
- Notes are also available as resources (`obsidian://note/{vault}/{path}`), and the server offers nine prompts, such as `triage_vault`, `ingest_source` and `lint_vault`.

## Troubleshooting

- **No tools**: check the JSON is valid and the `command` path exists; run it in a terminal with `--version`.
- **"--vault names a folder that does not exist"**: check the path. TurboVault doesn't create a missing folder, and it expands `~` and `$VAR` in `--vault` itself.
- **Logs**: Claude Desktop keeps each server's stderr in its MCP log (`~/Library/Logs/Claude/mcp-server-turbovault.log` on macOS).

More in [Troubleshooting](../troubleshooting/index.md).
