//! # MCP Tools
//!
//! Tools implementation using turbomcp macros and vault manager integration.
//! Designed for LLM vault management with holistic workflows.
//!
//! ## Overview
//!
//! This crate provides the main MCP (Model Context Protocol) tool implementations
//! that enable AI agents to interact with Obsidian vaults. Tools are organized by
//! domain and include file operations, graph analysis, search, validation, and more.
//!
//! ## Core Tool Categories
//!
//! ### File Tools
//!
//! [`file_tools::FileTools`] - Direct file operations:
//! - Read file content
//! - Write/create files
//! - Delete files
//! - List vault files and directories
//! - Get file metadata
//!
//! ### Graph Tools
//!
//! [`graph_tools::GraphTools`] - Link analysis and relationships:
//! - Build vault link graph
//! - Find backlinks to a note
//! - Discover related notes
//! - Detect orphaned notes
//! - Analyze vault health
//! - Find broken links
//!
//! ### Search Tools
//!
//! [`search_tools::SearchTools`] - Full-text search capabilities:
//! - Search vault content
//! - Search file names
//! - Advanced query syntax
//! - Result ranking and filtering
//!
//! ### Analysis Tools
//!
//! [`analysis_tools::AnalysisTools`] - Vault analysis:
//! - Compute vault statistics
//! - Generate health reports
//! - Identify improvement areas
//! - Create recommendations
//!
//! ### Batch Tools
//!
//! [`batch_tools::BatchTools`] - Validated fail-fast operation batches:
//! - Execute multi-file operations
//! - Atomic changesets
//! - Conflict detection
//! - Result tracking
//!
//! ### Metadata Tools
//!
//! [`metadata_tools::MetadataTools`] - Note metadata:
//! - Read frontmatter
//! - Parse tags
//! - Extract headers
//! - Get file properties
//!
//! ### Validation Tools
//!
//! [`validation_tools::ValidationTools`] - Content validation:
//! - Validate frontmatter format
//! - Check link validity
//! - Verify content structure
//! - Report issues
//!
//! ### Export Tools
//!
//! [`export_tools::ExportTools`] - Data export:
//! - Export health reports
//! - Export vault statistics
//! - Export analysis results
//! - Support JSON and CSV formats
//!
//! ### Relationship Tools
//!
//! [`relationship_tools::RelationshipTools`] - Note relationships:
//! - Find note connections
//! - Build relationship maps
//! - Analyze link patterns
//!
//! ### Template Tools
//!
//! [`templates::TemplateEngine`] - Template management:
//! - Define templates
//! - Render templates
//! - Template validation
//!
//! ### Vault Lifecycle
//!
//! [`vault_lifecycle::VaultLifecycleTools`] - Vault management:
//! - Initialize vaults
//! - Backup operations
//! - Migration utilities
//!
//! ## Key Types
//!
//! - [`VaultStats`] - Vault statistics data
//! - [`HealthInfo`] - Vault health metrics
//! - [`BrokenLinkInfo`] - Broken link information
//! - [`SearchResultInfo`] - Search result details
//! - [`SearchQuery`] - Search query specification
//! - [`ValidationReportInfo`] - Validation issue report
//! - [`TemplateDefinition`] - Template specification
//!
//! ## Utilities
//!
//! ### Output Formatting
//!
//! [`output_formatter::OutputFormat`] - The log format for network transports.
//!
//! ### Search Engine
//!
//! [`search_engine::SearchEngine`] - Tantivy-based full-text search:
//! - Index vault content
//! - Execute search queries
//! - Rank results
//!
//! ## Integration with Vault Manager
//!
//! All tools integrate with [`turbovault_vault::VaultManager`] for:
//! - File access and modification
//! - Error handling and validation
//! - Thread-safe operations
//! - Atomic changesets
//!
//! ## Example Usage
//!
//! ```no_run
//! use turbovault_core::Result;
//!
//! #[tokio::main]
//! async fn main() -> Result<()> {
//!     // Initialize tools (typically done by MCP server)
//!     // let tools = initialize_tools(&vault_path).await?;
//!
//!     // Tools are typically called by the MCP server framework
//!     // Example: FileTools::read_file(path).await?
//!
//!     Ok(())
//! }
//! ```
//!
//! ## Error Handling
//!
//! All tools return [`turbovault_core::Result<T>`]:
//! - File not found
//! - Permission denied
//! - Parse errors
//! - Invalid input
//! - Vault errors
//!
//! See [`turbovault_core::error`] for error types.

#![warn(missing_docs, unreachable_pub)]

pub mod analysis_tools;
pub mod audit_tools;
pub mod bases;
pub mod batch_tools;
pub mod canvas_tools;
pub mod diff_tools;
pub mod duplicate_tools;
pub mod export_tools;
pub mod file_tools;
mod frontmatter_edit;
pub mod git_history_tools;
pub mod graph_tools;
pub mod grounding;
pub mod lint;
pub mod metadata_tools;
pub mod moment_format;
pub mod okf_tools;
pub mod output_formatter;
pub mod periodic;
mod plain_text;
pub mod quality_tools;
mod read_modify_write;
pub mod relationship_tools;
mod search_directory;
pub mod search_engine;
mod search_order;
pub mod search_tools;
pub mod similarity_engine;
pub mod task_query;
pub mod templates;
mod tokenizer;
pub mod validation_tools;
pub mod vault_lifecycle;
pub mod viewer;
pub mod wikilink_rewriter;

#[cfg(feature = "sql")]
pub mod sql_engine;

pub use analysis_tools::{AnalysisTools, VaultStats};
pub use audit_tools::{AuditTools, TransactionRollbackResult};
pub use batch_tools::BatchTools;
pub use canvas_tools::CanvasTools;
pub use diff_tools::{DiffResult, DiffSummary, DiffTools};
pub use duplicate_tools::{CompareResult, DuplicateGroup, DuplicateTools};
pub use export_tools::ExportTools;
pub use file_tools::{
    FileTools, NoteInfo, SectionSlice, SliceResult, SliceSpec, WriteMode, WrittenNote,
    obsidian_uri, slice_content,
};
pub use git_history_tools::{
    GitFileChange, GitHistoryEntry, GitHistorySummary, GitHistoryTools, GitRollbackFile,
    GitRollbackPreview, GitRollbackResult,
};
pub use graph_tools::{BrokenLinkInfo, GraphTools, HealthInfo};
pub use grounding::{GroundingAnalysis, GroundingTools, UngroundedNote, UngroundedReport};
pub use lint::{LintCheck, LintIssue, LintTools};
pub use metadata_tools::MetadataTools;
pub use okf_tools::{
    GenerateIndexReport, GeneratedIndex, IndexOutcome, IndexReport, IndexRequest, IndexStatus,
    OkfConceptInfo, OkfTools, OkfValidateReport, log_rel_for,
};
pub use output_formatter::OutputFormat;
pub use quality_tools::{
    QualityScore, QualityTools, StaleNote, StaleNoteRecord, VaultQualityReport,
};
pub use relationship_tools::RelationshipTools;
pub use search_engine::{
    SearchEngine, SearchMatch, SearchPage, SearchQuery, SearchResultInfo, SpellingCorrection,
};
pub use search_tools::SearchTools;
pub use similarity_engine::{SimilarityEngine, SimilarityResult};
pub use templates::{TemplateDefinition, TemplateEngine, TemplateField, TemplateFieldType};
pub use turbovault_batch::{
    BatchOperation, BatchReport, BatchResult, OperationReport, OperationStatus,
};
pub use turbovault_core::VaultRootPolicy;
pub use turbovault_git::{
    CommitLocks, FanoutInfo, MergeStrategy as GitMergeStrategy, Oid, OrphanFanout,
    PathChange as GitPathChange, VaultRepo,
};
pub use validation_tools::{ValidationReportInfo, ValidationTools};
pub use vault_lifecycle::{VaultLifecycleTools, direct_over_git_repo_warning};
pub use viewer::{ViewerTools, VisualizationResult};

#[cfg(feature = "sql")]
pub use sql_engine::FrontmatterSqlEngine;
