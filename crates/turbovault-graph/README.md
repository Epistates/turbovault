# turbovault-graph

[![Crates.io](https://img.shields.io/crates/v/turbovault-graph.svg)](https://crates.io/crates/turbovault-graph)
[![Docs.rs](https://docs.rs/turbovault-graph/badge.svg)](https://docs.rs/turbovault-graph)
[![License](https://img.shields.io/crates/l/turbovault-graph.svg)](https://github.com/epistates/turbovault/blob/main/LICENSE)

The link graph of an Obsidian vault, and the health analysis built on it, for [TurboVault](https://github.com/epistates/turbovault).

## What it does

- **`LinkGraph`** keeps notes as nodes and resolved links as edges (a petgraph `StableDiGraph`). `add_file` adds a note and `update_links` sets its outgoing links, one note at a time, and `remove_file` takes a note out. Which note a link means depends on which notes exist, so the graph keeps every link filed under the name it asks for and resolves again exactly the links a new note, a removed note or a changed alias could affect. After any sequence of changes it equals a graph rebuilt from scratch.
- **Resolution** follows Obsidian, without regard to case or to how accents are encoded. A link is read from the linking note's own folder first, then as a path from the vault root, then by name, by alias and by trailing path; of several notes with the same name, the one in the fewest folders wins, then the first by path. `LinkGraph::with_root` tells the graph where the vault is, so a link can't resolve through the folders above it.
- **Attachments**: a link no note answers to may name a file that isn't a note. Give the graph the vault's listing of such files (`set_attachments`) and a link to one is valid when the file exists and broken when it doesn't; without a listing, a target with an attachment's extension is assumed to be there. The graph reads no files itself.
- **Queries**: backlinks and forward links, related notes within N hops, orphans, cycles, connected components, degrees, and the broken links still waiting for a target.
- **`HealthAnalyzer`** scores the graph from 0 to 100 and lists broken links (with suggested targets), orphans, dead ends, hubs and isolated clusters. Each list has its own cheap pass, so counting doesn't require the full analysis.
- **Centrality**: `LinkGraph::centrality` measures betweenness (Brandes' algorithm), closeness (breadth-first search) and eigenvector centrality (power iteration) for every note, reading links in both directions. It is exact up to 2,000 notes; above that, betweenness and closeness are estimated from a fixed sample of notes and the result says so.

## Example

```rust
use std::path::{Path, PathBuf};
use turbovault_graph::{HealthAnalyzer, LinkGraph};
use turbovault_parser::Parser;

fn main() -> turbovault_core::Result<()> {
    let parser = Parser::new(PathBuf::from("/vault"));
    let notes = [
        parser.parse_file(Path::new("/vault/a.md"), "See [[b]] and [[missing]].")?,
        parser.parse_file(Path::new("/vault/b.md"), "Back to [[a]].")?,
    ];

    // Add every note first, then its links, so each link is resolved once.
    let mut graph = LinkGraph::with_root("/vault");
    for note in &notes {
        graph.add_file(note)?;
    }
    for note in &notes {
        graph.update_links(note)?;
    }

    let backlinks = graph.backlinks(&PathBuf::from("/vault/b.md"))?;
    println!("{} note(s) link to b", backlinks.len());

    let report = HealthAnalyzer::new(&graph).analyze()?;
    println!("health {} with {} broken link(s)", report.health_score, report.broken_links.len());
    Ok(())
}
```

In TurboVault, `VaultManager` (turbovault-vault) owns the graph and keeps it in step with the vault, including edits made outside TurboVault.

## License

MIT
