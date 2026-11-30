//! # Link Graph Analysis
//!
//! Link graph implementation for Obsidian vault relationships using petgraph.
//!
//! Provides:
//! - Directed graph of vault files and links
//! - Link resolution (the linking note's folder, vault paths, names, aliases)
//! - Backlink queries
//! - Related notes discovery (BFS)
//! - Orphan detection
//! - Cycle detection
//! - Graph statistics
//! - Centrality (betweenness, closeness, eigenvector)
//! - Vault health analysis
//! - Broken link detection
//!
//! ## Quick Start
//!
//! ```
//! use turbovault_graph::LinkGraph;
//!
//! // A graph for the vault at /vault. Notes are added by full path and
//! // named by their path inside the vault.
//! let graph = LinkGraph::with_root("/vault");
//!
//! // The graph is built by adding VaultFile objects
//! // and their links will be indexed automatically
//! println!("Nodes: {}", graph.node_count());
//! println!("Edges: {}", graph.edge_count());
//! ```
//!
//! ## Core Concepts
//!
//! ### Nodes and Edges
//! - **Nodes**: Represent vault files (notes)
//! - **Edges**: Represent links between files
//! - **Directed**: Links flow from source to target
//!
//! ### Which note a link means
//!
//! The [`graph`] module documents the rules. In short: a link is read from
//! the linking note's own folder first, then as a path from the vault root,
//! then by name, alias and trailing path, without regard to case or to how
//! accents are encoded. A link no note answers to may still name a file that
//! is not a note ([`LinkGraph::set_attachments`]).
//!
//! The graph stays equal to one rebuilt from scratch however it is updated:
//! a note that is added, removed or given another alias re-points the links
//! in other notes that it affects.
//!
//! ### Graph Operations
//!
//! - **Backlinks**: Find all notes linking to a given note
//! - **Forward Links**: Find all notes linked from a given note
//! - **Related Notes**: Discover related notes through BFS traversal
//! - **Orphans**: Find isolated notes with no links in or out
//! - **Centrality**: [`LinkGraph::centrality`], see the [`centrality`] module
//!
//! ### Vault Health Metrics
//!
//! The health analyzer provides:
//! - **Health Score**: Overall vault connectivity (0-100)
//! - **Connectivity Rate**: Percentage of connected notes
//! - **Link Density**: Ratio of existing links to possible links
//! - **Broken Links**: Links to non-existent targets
//! - **Orphaned Notes**: Isolated notes with no relationships
//!
//! ## Advanced Usage
//!
//! ### Finding Broken Links
//!
//! ```
//! use turbovault_graph::{LinkGraph, HealthAnalyzer};
//!
//! let graph = LinkGraph::new();
//!
//! // Create health analyzer for comprehensive analysis
//! let analyzer = HealthAnalyzer::new(&graph);
//!
//! // Analyze vault health (includes broken link detection)
//! if let Ok(report) = analyzer.analyze() {
//!     for broken in &report.broken_links {
//!         println!("Broken: {} -> {}",
//!             broken.source_file.display(),
//!             broken.target
//!         );
//!     }
//! }
//! ```
//!
//! ### Graph Statistics
//!
//! ```
//! use turbovault_graph::LinkGraph;
//!
//! let graph = LinkGraph::new();
//! println!("Nodes: {}", graph.node_count());
//! println!("Edges: {}", graph.edge_count());
//! ```
//!
//! ## Modules
//!
//! - [`graph`] - Main LinkGraph implementation
//! - [`health`] - Vault health analysis
//! - [`centrality`] - Betweenness, closeness and eigenvector centrality
//!
//! ## Performance Characteristics
//!
//! Built on `petgraph` for optimal performance:
//! - Graph construction: O(n + m) where n = nodes, m = edges
//! - Updating one note: O(its links), plus the links in other notes that
//!   ask for a name it gained or lost
//! - Backlink queries: O(degree)
//! - Orphan detection: O(n)
//! - Cycle detection: O(n + m)
//! - Health analysis: O(n + m)
//! - Centrality: O(n (n + m)) up to 2,000 notes, O(n + m) above

#![warn(missing_docs, unreachable_pub)]

pub mod centrality;
pub mod graph;
pub mod health;

pub use centrality::{Centrality, EXACT_CENTRALITY_LIMIT, NoteCentrality};
pub use graph::{GraphStats, LinkGraph, MAX_LINK_PATH_PARTS};
pub use health::{AnalysisConfig, BrokenLink, HealthAnalyzer, HealthCounts, HealthReport};

/// The graph types, for a glob import.
pub mod prelude {
    pub use crate::centrality::{Centrality, NoteCentrality};
    pub use crate::graph::{GraphStats, LinkGraph};
    pub use crate::health::{
        AnalysisConfig, BrokenLink, HealthAnalyzer, HealthCounts, HealthReport,
    };
    pub use turbovault_core::prelude::*;
}
