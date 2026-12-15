//! Which tools a client sees and may call: the `tool_visibility` config
//! section, its CLI and environment overrides, and how they are installed on
//! the server: a visibility policy for what may be called, and a `tools/list`
//! filter for what is listed.

use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use turbomcp::neutral::Tool;
use turbomcp::{ComponentKind, IntoServerBuilder, ServerBuilder, VisibleComponent};
use turbovault_core::VaultConfig;

/// User-facing tool visibility settings loaded from TurboVault config.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolVisibilitySettings {
    /// If non-empty, only these exact tool names are listed and callable.
    pub allowed: Vec<String>,
    /// Exact tool names omitted from `tools/list` but still callable by name.
    pub hidden: Vec<String>,
    /// Exact tool names omitted from `tools/list` and rejected on direct calls.
    pub disabled: Vec<String>,
    /// Disable ALL tools carrying any of these tags (e.g. `["delete", "admin"]`).
    pub disabled_tags: Vec<String>,
    /// Hide tools with these tags from `tools/list` (still callable by name).
    pub hidden_tags: Vec<String>,
    /// Hide tools that are not annotated read-only by TurboMCP.
    pub require_read_only: bool,
    /// List the advanced tools ([`ADVANCED_TOOLS`]) too. Off by default: they
    /// are left out of `tools/list` (still callable by name), so an agent
    /// starts from the core set. An `allowed` list also lists whatever it
    /// names.
    pub show_advanced_tools: bool,
}

/// Tools left out of `tools/list` unless `show_advanced_tools` is set: the
/// specialised, administrative and maintenance tools an agent rarely needs to
/// discover. Each is still callable by name, and listed with
/// `--show-advanced-tools`.
pub const ADVANCED_TOOLS: &[&str] = &[
    "remove_vault",
    "move_file",
    "diff_notes",
    "compare_notes",
    "find_duplicates",
    "suggest_links",
    "note_quality",
    "find_stale_notes",
    "analyze_grounding",
    "okf_validate",
    "generate_index",
    "append_log_entry",
    "visualize",
    "export",
    "audit_log",
    "rollback_preview",
    "rollback_note",
    "fanout",
    "list_orphan_fanouts",
    "find_notes_from_template",
    "inspect_frontmatter",
    "query_frontmatter_sql",
];

/// CLI/env overrides merged with file-based tool visibility settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolVisibilityOverrides {
    /// If non-empty, only these exact tool names are listed and callable.
    pub allowed: Vec<String>,
    /// Exact tool names left out of `tools/list` but still callable by name.
    pub hidden: Vec<String>,
    /// Exact tool names left out of `tools/list` and refused when called.
    pub disabled: Vec<String>,
    /// Disable every tool carrying any of these tags.
    pub disabled_tags: Vec<String>,
    /// Tools with these tags are left out of `tools/list`, still callable by name.
    pub hidden_tags: Vec<String>,
    /// Hide every tool that isn't annotated read-only.
    pub require_read_only: bool,
    /// List the advanced tools too.
    pub show_advanced_tools: bool,
}

/// Top-level shape of the TurboVault `--config` / `TURBOVAULT_CONFIG` YAML file.
///
/// Both the `tool_visibility:` section AND the `vaults:` section live here so
/// the file has ONE canonical shape readable by both consumers
/// (`ToolVisibilitySettings::from_yaml_file` for the visibility rules,
/// `TurboVaultConfigFile::load` for vault registration). xj8-followon: the
/// earlier xj8 wiring had `ServerConfig::load_vaults` read the same path as a
/// bare `Vec<VaultConfig>`, conflicting with the tool-visibility parser. See
/// also turbovault-wbk (closed by this unification).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct TurboVaultConfigFile {
    /// The `tool_visibility:` section.
    pub tool_visibility: ToolVisibilitySettings,
    /// The `vaults:` section: vaults to register at startup.
    pub vaults: Vec<VaultConfig>,
}

impl TurboVaultConfigFile {
    /// Parse a TurboVault YAML config file.
    pub fn from_yaml_str(yaml: &str) -> anyhow::Result<Self> {
        yaml_serde::from_str(yaml).context("invalid TurboVault YAML config")
    }

    /// Load and parse a TurboVault YAML config file from disk.
    pub async fn load(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        let path = path.as_ref();
        let yaml = tokio::fs::read_to_string(path)
            .await
            .with_context(|| format!("failed to read TurboVault config {}", path.display()))?;
        Self::from_yaml_str(&yaml)
            .with_context(|| format!("failed to parse TurboVault config {}", path.display()))
    }
}

impl ToolVisibilitySettings {
    /// Parse the `tool_visibility` section from a TurboVault YAML config.
    pub fn from_yaml_str(yaml: &str) -> anyhow::Result<Self> {
        let config = TurboVaultConfigFile::from_yaml_str(yaml)?;
        Ok(config.tool_visibility)
    }

    /// Load the `tool_visibility` section from a YAML config file.
    pub async fn from_yaml_file(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        let config = TurboVaultConfigFile::load(path).await?;
        Ok(config.tool_visibility)
    }

    /// Merge CLI/env overrides into file settings.
    pub fn merge_cli(&mut self, overrides: ToolVisibilityOverrides) {
        extend_clean(&mut self.allowed, overrides.allowed);
        extend_clean(&mut self.hidden, overrides.hidden);
        extend_clean(&mut self.disabled, overrides.disabled);
        extend_clean(&mut self.disabled_tags, overrides.disabled_tags);
        extend_clean(&mut self.hidden_tags, overrides.hidden_tags);
        self.require_read_only |= overrides.require_read_only;
        self.show_advanced_tools |= overrides.show_advanced_tools;
    }

    /// What these rules decide for `tools`: which may be called, and which
    /// of those are listed.
    pub fn resolve(&self, tools: &[Tool]) -> ResolvedToolVisibility {
        let callable: HashSet<String> = tools
            .iter()
            .filter(|tool| self.permits_call(tool))
            .map(|tool| tool.name.clone())
            .collect();
        let listed = tools
            .iter()
            .filter(|tool| callable.contains(&tool.name) && self.lists(tool))
            .map(|tool| tool.name.clone())
            .collect();
        ResolvedToolVisibility {
            every_tool_callable: callable.len() == tools.len(),
            callable: Arc::new(callable),
            listed: Arc::new(listed),
        }
    }

    /// Build `server` with these rules installed, and tell it which tools
    /// are listed, so results only point at those. It also stops serving
    /// notes as resources when the rules keep clients from calling
    /// `read_note`: a resource read is the same read by another name.
    pub fn apply_to_server(
        &self,
        server: &crate::ObsidianMcpServer,
    ) -> ServerBuilder<crate::ObsidianMcpServer> {
        let visibility = self.resolve(&server.catalog());
        server.set_serve_note_resources(visibility.is_callable("read_note"));
        server.set_listed_tools(visibility.listed.iter().cloned());
        visibility.install(server.clone().into_server())
    }

    /// Whether a callable `tool` is also listed: not named in `hidden`,
    /// carrying none of `hidden_tags`, and not one of the [`ADVANCED_TOOLS`]
    /// unless those are shown. An `allowed` list lists everything it names.
    fn lists(&self, tool: &Tool) -> bool {
        if self.hidden.contains(&tool.name) {
            return false;
        }
        if turbomcp::tags::of(&tool.meta).any(|tag| self.hidden_tags.iter().any(|t| t == tag)) {
            return false;
        }
        self.show_advanced_tools
            || !self.allowed.is_empty()
            || !ADVANCED_TOOLS.contains(&tool.name.as_str())
    }

    /// Whether a client may call `tool` under these rules: it is in `allowed` when that is set, not in
    /// `disabled`, carries none of `disabled_tags`, and with
    /// `require_read_only` is annotated read-only and not destructive. A
    /// hidden tool is still callable.
    pub fn permits_call(&self, tool: &Tool) -> bool {
        if !self.allowed.is_empty() && !self.allowed.contains(&tool.name) {
            return false;
        }
        if self.disabled.contains(&tool.name) {
            return false;
        }
        if self.require_read_only
            && !tool.annotations.as_ref().is_some_and(|annotations| {
                annotations.read_only_hint == Some(true)
                    && annotations.destructive_hint != Some(true)
            })
        {
            return false;
        }
        !turbomcp::tags::of(&tool.meta)
            .any(|tag| self.disabled_tags.iter().any(|disabled| disabled == tag))
    }

    /// Whether an allow, hide, disable, tag or read-only rule is set; `show_advanced_tools` doesn't count.
    pub fn has_rules(&self) -> bool {
        !self.allowed.is_empty()
            || !self.hidden.is_empty()
            || !self.disabled.is_empty()
            || !self.disabled_tags.is_empty()
            || !self.hidden_tags.is_empty()
            || self.require_read_only
    }
}

/// The tools a server's clients may call and see, as
/// [`ToolVisibilitySettings::resolve`] decided them.
#[derive(Debug, Clone)]
pub struct ResolvedToolVisibility {
    callable: Arc<HashSet<String>>,
    listed: Arc<HashSet<String>>,
    every_tool_callable: bool,
}

impl ResolvedToolVisibility {
    /// Whether a client may call the tool `name`.
    pub fn is_callable(&self, name: &str) -> bool {
        self.callable.contains(name)
    }

    /// Whether `tools/list` shows the tool `name`.
    pub fn is_listed(&self, name: &str) -> bool {
        self.listed.contains(name)
    }

    /// Install these decisions on `builder`. A tool that may not be called
    /// is refused exactly as an unknown one is, and left out of every list;
    /// one that is callable but not listed is only left out of `tools/list`.
    pub fn install<S: turbomcp::McpServerCore>(
        self,
        mut builder: ServerBuilder<S>,
    ) -> ServerBuilder<S> {
        if !self.every_tool_callable {
            let callable = Arc::clone(&self.callable);
            builder = builder.with_visibility(Arc::new(move |component: &VisibleComponent<'_>| {
                component.kind != ComponentKind::Tool || callable.contains(component.id)
            }));
        }
        if self.listed.len() < self.callable.len() {
            let listed = self.listed;
            builder = builder.with_interceptor(turbomcp::intercept::on_list_tools(
                move |ctx, params, next| {
                    let listed = Arc::clone(&listed);
                    async move {
                        let mut result = next.run(ctx, params).await?;
                        result.tools.retain(|tool| listed.contains(&tool.name));
                        Ok(result)
                    }
                },
            ));
        }
        builder
    }
}

/// Default TurboVault user config path: `.turbovault/config.yaml` in the
/// home directory. The home directory is looked up the way `~` is expanded
/// everywhere else, so it is found on Windows too, where `HOME` is usually
/// unset.
pub fn default_config_path() -> Option<PathBuf> {
    let home = shellexpand::tilde("~");
    (home != "~").then(|| {
        PathBuf::from(home.as_ref())
            .join(".turbovault")
            .join("config.yaml")
    })
}

fn extend_clean(target: &mut Vec<String>, values: Vec<String>) {
    for value in values {
        let value = value.trim();
        if !value.is_empty() && !target.iter().any(|existing| existing == value) {
            target.push(value.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A few tools shaped like the server's: read-only reads, a destructive
    /// write, and an advanced tool.
    fn catalog() -> Vec<Tool> {
        use turbomcp::neutral::ToolAnnotations;
        let tool = |name: &str, read_only: bool| {
            Tool::new(name, serde_json::json!({"type": "object"})).with_annotations(
                ToolAnnotations::new()
                    .with_read_only(read_only)
                    .with_destructive(!read_only),
            )
        };
        vec![
            tool("read_note", true),
            tool("search_notes_by_tag", true),
            tool("full_health_analysis", true),
            tool("query_frontmatter_sql", true),
            tool("audit_log", true),
            tool("write_note", false),
            tool("delete_note", false),
        ]
    }

    #[test]
    fn hidden_tags_leave_tools_callable_but_unlisted() {
        let tagged = |name: &str, tag: &str| {
            Tool::new(name, serde_json::json!({"type": "object"}))
                .with_meta_entry(turbomcp::meta::keys::TAGS, serde_json::json!([tag]))
        };
        let tools = vec![tagged("delete_note", "delete"), tagged("graph", "analysis")];
        let settings = ToolVisibilitySettings {
            hidden_tags: vec!["analysis".to_string()],
            disabled_tags: vec!["delete".to_string()],
            ..ToolVisibilitySettings::default()
        };
        let resolved = settings.resolve(&tools);
        assert!(resolved.is_callable("graph"));
        assert!(!resolved.is_listed("graph"));
        assert!(!resolved.is_callable("delete_note"));
    }

    #[test]
    fn parses_tool_visibility_from_yaml() {
        let yaml = r#"
tool_visibility:
  allowed:
    - read_note
    - search
    - full_health_analysis
  hidden:
    - full_health_analysis
  disabled:
    - delete_note
  require_read_only: true
"#;

        let settings = ToolVisibilitySettings::from_yaml_str(yaml).unwrap();
        assert!(settings.require_read_only);
        let resolved = settings.resolve(&catalog());

        assert!(resolved.is_listed("read_note"));
        assert!(!resolved.is_listed("full_health_analysis"));
        assert!(resolved.is_callable("full_health_analysis"));
        assert!(!resolved.is_callable("delete_note"));
        // Not in `allowed`, so neither listed nor callable.
        assert!(!resolved.is_callable("search_notes_by_tag"));
    }

    #[test]
    fn empty_config_keeps_all_tools_visible_and_callable() {
        let settings = ToolVisibilitySettings::from_yaml_str("{}").unwrap();
        let resolved = settings.resolve(&catalog());

        assert!(resolved.is_listed("read_note"));
        assert!(resolved.is_listed("delete_note"));
        assert!(resolved.is_callable("delete_note"));
        // Advanced tools are callable but left out of the list by default.
        assert!(resolved.is_callable("audit_log"));
        assert!(!resolved.is_listed("audit_log"));
    }

    #[test]
    fn cli_overrides_merge_with_file_settings() {
        let yaml = r#"
tool_visibility:
  hidden:
    - full_health_analysis
  disabled:
    - delete_note
"#;

        let mut settings = ToolVisibilitySettings::from_yaml_str(yaml).unwrap();
        settings.merge_cli(ToolVisibilityOverrides {
            allowed: vec!["read_note".to_string()],
            hidden: vec!["query_frontmatter_sql".to_string()],
            disabled: vec!["write_note".to_string()],
            disabled_tags: vec![],
            hidden_tags: vec![],
            require_read_only: true,
            show_advanced_tools: false,
        });

        assert!(settings.require_read_only);
        assert_eq!(settings.allowed, ["read_note"]);
        assert_eq!(settings.disabled, ["delete_note", "write_note"]);
        assert_eq!(
            settings.hidden,
            ["full_health_analysis", "query_frontmatter_sql"]
        );
        let resolved = settings.resolve(&catalog());

        assert!(resolved.is_listed("read_note"));
        assert!(!resolved.is_callable("delete_note"));
        assert!(!resolved.is_callable("write_note"));
        assert!(!resolved.is_listed("full_health_analysis"));
        assert!(!resolved.is_listed("query_frontmatter_sql"));
    }

    #[test]
    fn disabled_tags_round_trips_through_yaml() {
        let yaml = r#"
tool_visibility:
  disabled_tags:
    - delete
    - admin
"#;
        let settings = ToolVisibilitySettings::from_yaml_str(yaml).unwrap();
        assert_eq!(settings.disabled_tags, vec!["delete", "admin"]);
        assert!(settings.hidden_tags.is_empty());
    }

    #[test]
    fn hidden_tags_round_trips_through_yaml() {
        let yaml = r#"
tool_visibility:
  hidden_tags:
    - semantic
    - export
"#;
        let settings = ToolVisibilitySettings::from_yaml_str(yaml).unwrap();
        assert_eq!(settings.hidden_tags, vec!["semantic", "export"]);
        assert!(settings.disabled_tags.is_empty());
    }

    #[test]
    fn cli_overrides_merge_disabled_tags() {
        let yaml = r#"
tool_visibility:
  disabled_tags:
    - delete
"#;
        let mut settings = ToolVisibilitySettings::from_yaml_str(yaml).unwrap();
        settings.merge_cli(ToolVisibilityOverrides {
            disabled_tags: vec!["admin".to_string(), "delete".to_string()], // "delete" is duplicate
            ..Default::default()
        });
        // "delete" must not be added twice
        assert_eq!(settings.disabled_tags, vec!["delete", "admin"]);
    }

    #[test]
    fn has_rules_true_when_disabled_tags_set() {
        let settings = ToolVisibilitySettings {
            disabled_tags: vec!["delete".to_string()],
            ..Default::default()
        };
        assert!(settings.has_rules());
    }

    #[test]
    fn has_rules_true_when_hidden_tags_set() {
        let settings = ToolVisibilitySettings {
            hidden_tags: vec!["semantic".to_string()],
            ..Default::default()
        };
        assert!(settings.has_rules());
    }

    /// The default config file is in the home directory `~` expands to.
    #[test]
    fn the_default_config_path_is_under_the_home_directory() {
        let home = shellexpand::tilde("~");
        if home == "~" {
            return;
        }
        assert_eq!(
            default_config_path(),
            Some(
                PathBuf::from(home.as_ref())
                    .join(".turbovault")
                    .join("config.yaml")
            )
        );
    }

    #[test]
    fn has_rules_false_when_all_empty() {
        assert!(!ToolVisibilitySettings::default().has_rules());
    }

    #[test]
    fn tag_deduplication_in_merge() {
        let mut settings = ToolVisibilitySettings {
            disabled_tags: vec!["write".to_string()],
            ..Default::default()
        };
        // Merging the same tag twice should result in it appearing once.
        settings.merge_cli(ToolVisibilityOverrides {
            disabled_tags: vec!["write".to_string(), "write".to_string()],
            ..Default::default()
        });
        assert_eq!(settings.disabled_tags, vec!["write"]);
    }
}
