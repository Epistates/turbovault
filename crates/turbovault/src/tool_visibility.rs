//! Which tools a client sees and may call: the `tool_visibility` config
//! section, its CLI and environment overrides, and the TurboMCP visibility
//! layer they build.

use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use turbomcp::{McpHandler, VisibilityConfig, VisibilityLayer};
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
    ///
    /// NOTE: tag-based hiding requires `VisibilityLayer::hide_tags()` which is not
    /// yet available in turbomcp. This field is parsed and stored for forward
    /// compatibility; a warning is logged at startup if it is non-empty.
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
    /// Hide tools with these tags; not yet supported by TurboMCP, so only warned about.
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

    /// Apply all visibility rules (name-based and tag-based) to a `VisibilityLayer`.
    ///
    /// Prefer this over `into_visibility_config` in application code; it handles
    /// both the `VisibilityConfig` (name rules) and `disable_tags` (tag rules).
    pub fn apply_to_layer<H: McpHandler>(self, layer: VisibilityLayer<H>) -> VisibilityLayer<H> {
        if !self.hidden_tags.is_empty() {
            tracing::warn!(
                "tool_visibility.hidden_tags is set but tag-based hiding is not yet supported \
                 by turbomcp (hide_tags() API pending). The setting will be ignored. \
                 Use disabled_tags to fully block tagged tools instead."
            );
        }
        let disabled_tags = self.disabled_tags.clone();
        let layer = layer.with_visibility_config(self.into_visibility_config());
        if !disabled_tags.is_empty() {
            layer.disable_tags(disabled_tags)
        } else {
            layer
        }
    }

    /// Wrap `server` in a visibility layer with these rules, as
    /// [`Self::apply_to_layer`] does, and stop serving notes as resources
    /// when the rules keep clients from calling `read_note`: a resource read
    /// is the same read by another name.
    pub fn apply_to_server(
        self,
        server: crate::ObsidianMcpServer,
    ) -> VisibilityLayer<crate::ObsidianMcpServer> {
        let reads_notes = server
            .list_tools()
            .iter()
            .find(|tool| tool.name == "read_note")
            .is_some_and(|tool| self.permits_call(tool));
        server.set_serve_note_resources(reads_notes);
        self.apply_to_layer(VisibilityLayer::new(server))
    }

    /// Convert name-based settings to TurboMCP's `VisibilityConfig`.
    ///
    /// Tag rules are not represented in `VisibilityConfig`; use `apply_to_layer`
    /// to apply the full set of rules including tag-based ones.
    pub fn into_visibility_config(mut self) -> VisibilityConfig {
        let mut config = VisibilityConfig::new();

        // An `allowed` list says exactly what to list, advanced or not.
        if !self.show_advanced_tools && self.allowed.is_empty() {
            for name in ADVANCED_TOOLS {
                if !self.hidden.iter().any(|hidden| hidden == name) {
                    self.hidden.push((*name).to_string());
                }
            }
        }

        if !self.allowed.is_empty() {
            config = config.with_allowed_tools(self.allowed);
        }

        if !self.disabled.is_empty() {
            config = config.with_disabled_tools(self.disabled);
        }

        if !self.hidden.is_empty() {
            config = config.with_hidden_tools(self.hidden);
        }

        if self.require_read_only {
            config = config.require_read_only_tools();
        }

        config
    }

    /// Whether a client may call `tool` under these rules, as the visibility
    /// layer decides it: it is in `allowed` when that is set, not in
    /// `disabled`, carries none of `disabled_tags`, and with
    /// `require_read_only` is annotated read-only and not destructive. A
    /// hidden tool is still callable.
    pub fn permits_call(&self, tool: &turbomcp::Tool) -> bool {
        if !self.allowed.is_empty() && !self.allowed.iter().any(|name| *name == tool.name) {
            return false;
        }
        if self.disabled.iter().any(|name| *name == tool.name) {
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
        let tags = tool
            .meta
            .as_ref()
            .and_then(|meta| meta.get("tags"))
            .and_then(serde_json::Value::as_array);
        !tags.into_iter().flatten().any(|tag| {
            tag.as_str()
                .is_some_and(|tag| self.disabled_tags.iter().any(|disabled| disabled == tag))
        })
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
        let config = settings.into_visibility_config();

        assert!(config.tools.is_listed("read_note"));
        assert!(!config.tools.is_listed("full_health_analysis"));
        assert!(config.tools.is_enabled("full_health_analysis"));
        assert!(!config.tools.is_enabled("delete_note"));
        assert!(config.require_read_only_tools);
    }

    #[test]
    fn empty_config_keeps_all_tools_visible_and_callable() {
        let settings = ToolVisibilitySettings::from_yaml_str("{}").unwrap();
        let config = settings.into_visibility_config();

        assert!(config.tools.is_listed("read_note"));
        assert!(config.tools.is_enabled("delete_note"));
        assert!(!config.require_read_only_tools);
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

        let config = settings.into_visibility_config();

        assert!(config.tools.is_listed("read_note"));
        assert!(!config.tools.is_enabled("delete_note"));
        assert!(!config.tools.is_enabled("write_note"));
        assert!(!config.tools.is_listed("full_health_analysis"));
        assert!(!config.tools.is_listed("query_frontmatter_sql"));
        assert!(config.require_read_only_tools);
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
