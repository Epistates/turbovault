# Multiple vaults

A server can hold any number of vaults (up to 50). One is the active vault, the one tools use when a call doesn't name another.

## Registering vaults

**In the config file** (`~/.turbovault/config.yaml` or `--config`), each with its own settings:

```yaml
vaults:
  - name: work
    path: ~/Documents/Work
    is_default: true
    write_backend: git
  - name: personal
    path: ~/Documents/Personal
  - name: archive
    path: ~/Documents/Archive
    allowed_operations: read
```

**At runtime**, the agent calls `add_vault` (with `create: true` to make the folder first). Runtime registration is checked against the vault root policy: see [Security](index.md#security). On a network transport it's off unless `--allowed-vault-roots` is set.

`add_vault` checks the name, the folder and the backend options before it asks the user to confirm, so the user is only asked about a registration that can go ahead. A folder that doesn't exist is refused; pass `create: true` to make it.

`list_vaults` lists them, `set_active_vault` changes the active one, and `remove_vault` unregisters one (its files are left alone). Removing the active vault makes another registered vault active, and the result names it, or says no vault is left.

## Naming a vault per call

Every tool that works inside a vault takes an optional `vault` argument:

```json
{"name": "search", "arguments": {"query": "roadmap", "vault": "work"}}
```

An explicit `vault` wins; otherwise the active vault is used. Naming a vault never changes the active one, so concurrent HTTP sessions can each work in their own vault without switching it under each other. An unknown name is refused with the registered names listed. Note resources carry the vault in their URI (`obsidian://note/{vault}/{path}`).

## What's kept between sessions

Claude Desktop starts a new server process per conversation. TurboVault keeps a registry of the vaults added at runtime with `add_vault`, and of which vault was active, in its cache directory (`~/.cache/turbovault/projects/<hash of the working directory>/`), so a vault registered in one conversation is there in the next. Processes sharing a project merge their registrations rather than overwriting each other's, and a vault removed with `remove_vault` in one conversation stays removed, even when another conversation that started earlier still holds it.

Vaults from the config file and `--vault` (registered as `default`) are never saved to the registry. They're registered from the configuration on every start, so changing a configured vault's folder or settings takes effect on the next start, even when the registry holds a vault of the same name from an earlier session. `--vault` takes the place of a config file vault named `default`. Registry vaults fill in the names the configuration doesn't use.

The active vault at startup is the one the configuration names: the `--vault` vault, or else the config file vault marked `is_default: true`. With neither, it's the one the registry remembers as active last time, if it's still registered, and otherwise the first vault registered: the config file's first vault, then the registry's. What the configuration says always wins over what an earlier session left active, so an agent that switched vaults in one conversation doesn't move the next one. `--vault` overrides a config file `is_default`. Marking more than one vault `is_default` stops startup with an error naming them. The server logs which vault is active at startup and why.

## Isolation

Each vault has its own note cache, link graph, search index, similarity engine, audit trail and write lock. A batch and a fanout work within one vault. Removing a vault drops all of its server-side state.
