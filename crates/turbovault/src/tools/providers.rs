//! Stable, flat MCP facade over focused tool providers.
//!
//! The vault's tools are split across focused providers, each a
//! `#[turbomcp::server]`, mounted flat in one TurboMCP [`Composite`] so their
//! public names stay what they always were. [`ObsidianMcpServer`] wraps that
//! composite: it publishes the catalog (adding the `vault` argument),
//! settles each call's vault, wraps every call (audit trail, panic, write
//! receipts, error polish), serves notes as resources, and routes plugins,
//! which it calls directly so their names and URIs stay under their own
//! namespace.

mod analysis;
mod audit;
mod batch;
mod content;
mod context;
mod discovery;
mod export;
mod fanout;
mod files;
mod graph;
mod metadata;
mod obsidian;
mod relationship;
mod templates;
mod vault;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::{Result, anyhow};
use turbomcp::neutral::{
    self, CallToolResult, CompleteParams, CompleteResult, Content, GetPromptParams,
    GetPromptResult, ListParams, ListPromptsResult, ListResourceTemplatesResult,
    ListResourcesResult, ListToolsResult, Prompt, ReadResourceParams, ReadResourceResult, Resource,
    ResourceTemplate, Tool,
};
use turbomcp::prelude::*;
use turbomcp::{
    Composite, CompositeServer, MethodRouter, ProtocolVersion, ServerNotifier, Subscriber,
    WatchContext,
};
use turbovault_core::ServerConfig;
use turbovault_core::prelude::MultiVaultManager;

#[cfg(feature = "plugin-api")]
use turbovault_core::events::{VaultChange, VaultEventSink, WriteAttribution};
#[cfg(feature = "plugin-api")]
use turbovault_plugin_api::{
    EventAttribution, HookBus, HookEvent, Plugin, PluginContext, PluginError, PluginErrorCode,
    PluginIdentity, PluginProvider, PluginRequestContext, PluginStorage, ShutdownTrigger, VaultApi,
    WriteProvenance, namespaced_prompt_name, namespaced_resource_template, namespaced_resource_uri,
    namespaced_tool_name, validate_mcp_tool_name,
};

/// Wall-clock budget for a single plugin tool call.
///
/// A compiled-in plugin shares the host's runtime, so a call that never
/// returns would hold its request open indefinitely. The budget is generous —
/// it exists to convert a hang into a reportable failure, not to police
/// legitimately slow work, which belongs in a task the plugin owns.
#[cfg(feature = "plugin-api")]
const PLUGIN_CALL_BUDGET: std::time::Duration = std::time::Duration::from_secs(30);

/// Publishes host-observed vault changes onto the plugin hook bus.
///
/// This is the only adapter between TurboVault's internal change vocabulary
/// and the plugin-facing event contract, so the two can evolve separately.
#[cfg(feature = "plugin-api")]
struct HookBusSink {
    hooks: HookBus,
}

#[cfg(feature = "plugin-api")]
impl VaultEventSink for HookBusSink {
    fn publish(
        &self,
        vault: &str,
        change: VaultChange,
        content_hash: Option<String>,
        attribution: WriteAttribution,
    ) {
        let event = match change {
            VaultChange::Created { path } => HookEvent::FileCreated { path },
            VaultChange::Modified { path } => HookEvent::FileModified { path },
            VaultChange::Deleted { path } => HookEvent::FileDeleted { path },
            VaultChange::Renamed { from, to } => HookEvent::FileRenamed { from, to },
            VaultChange::ResyncRequired { reason } => HookEvent::ResyncRequired { reason },
        };
        let plugin_id = attribution.plugin_id.clone();
        let event_attribution = match attribution.source {
            Some(source) => {
                let mut provenance = WriteProvenance::new(source);
                provenance.correlation_id = attribution.correlation_id;
                provenance.note = attribution.note;
                EventAttribution::Attributed(provenance)
            }
            // Nothing known about the writer. Saying so is the point: a
            // consumer must not treat an unattributed change as its own.
            None => EventAttribution::ExternalOrUnknown,
        };
        // A closed bus (shutdown) or an absent subscriber is not a write
        // failure; the feed is advisory by contract.
        let _ = self
            .hooks
            .publish(vault, event, content_hash, plugin_id, event_attribution);
    }
}

use self::analysis::AnalysisProvider;
use self::audit::AuditProvider;
use self::batch::BatchProvider;
use self::content::ContentProvider;
use self::context::ContextProvider;
use self::discovery::DiscoveryProvider;
use self::export::ExportProvider;
use self::fanout::FanoutProvider;
use self::files::FileProvider;
use self::graph::GraphProvider;
use self::metadata::MetadataProvider;
use self::obsidian::ObsidianProvider;
use self::relationship::RelationshipProvider;
use self::templates::TemplateProvider;
use self::vault::VaultProvider;
use super::CoreToolHandler;
use super::{core_prompts, note_resources};

/// The most items one page of a `resources/list` response carries. Only the
/// note resources of a large vault get near it.
const LIST_PAGE_SIZE: usize = 500;

/// Tools whose results are notes, each answered with a `resource_link` to
/// every note it returns after the JSON text, so a client can open, attach
/// or subscribe to one without composing its URI.
const RESOURCE_LINK_TOOLS: &[&str] = &["search", "find_similar"];

/// Core tools that don't work inside one vault: they manage the vault
/// registry, return reference material, or take a vault argument of their
/// own. Every other core tool takes an optional `vault` (see
/// [`with_vault_parameter`]).
const UNSCOPED_TOOLS: &[&str] = &[
    "list_vaults",
    "add_vault",
    "remove_vault",
    "set_active_vault",
    "get_ofm_guide",
    "list_orphan_fanouts",
];

/// What the `vault` argument every vault-scoped tool takes says to a caller.
///
/// Forty-odd tools carry it, so every word costs forty-odd times over in the
/// catalog a client loads. What naming a vault does not do (change the
/// active one) is in `list_vaults`'s description.
const VAULT_PARAMETER_DESCRIPTION: &str =
    "Registered vault to run against (see list_vaults). Default: the active vault.";

/// `tool` with an optional `vault` argument naming the vault the call runs
/// against. The server takes it back out before the tool sees its arguments
/// and resolves the vault through it.
fn with_vault_parameter(mut tool: Tool) -> Tool {
    if let Some(schema) = tool.input_schema.as_object_mut()
        && let Some(properties) = schema
            .entry("properties")
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
    {
        properties.insert(
            "vault".to_string(),
            serde_json::json!({
                "type": "string",
                "description": VAULT_PARAMETER_DESCRIPTION,
            }),
        );
    }
    tool
}

/// Whether any write receipt from a request shows a change that landed, or
/// one whose recovery is pending.
fn writes_landed(writes: &[serde_json::Value]) -> bool {
    writes.iter().any(|write| {
        write["recovery_pending"] == true || write["changed_paths"].as_u64().is_some_and(|n| n > 0)
    })
}

/// `result` with a `resource_link` to each note in its `data`.
fn with_note_links(mut result: CallToolResult) -> CallToolResult {
    if result.is_error {
        return result;
    }
    let Some(structured) = result.structured_content.as_ref() else {
        return result;
    };
    let Some(vault) = structured.get("vault").and_then(|vault| vault.as_str()) else {
        return result;
    };
    let links: Vec<Content> = structured
        .get("data")
        .and_then(|data| data.as_array())
        .into_iter()
        .flatten()
        .filter_map(|hit| {
            let path = hit.get("path")?.as_str()?;
            let mut resource = Resource::new(note_resources::note_uri(vault, path), path)
                .with_mime_type("text/markdown");
            resource.title = hit
                .get("title")
                .and_then(|title| title.as_str())
                .map(str::to_string);
            Some(Content::resource_link(resource))
        })
        .collect();
    result.content.extend(links);
    result
}

/// `tool` with its outputSchema trimmed to what a client needs to read the
/// result. schemars turns every Rust doc comment into a `description` written
/// for this crate's maintainers and gives every subschema a generated
/// `title`; the field names already say what each field holds, and the input
/// schema carries the descriptions an agent needs to call the tool. Dropping
/// both keeps the catalog an agent loads small. So does dropping the Rust
/// integer width schemars records as `format` (with its `minimum: 0`) and the
/// `default` it copies from serde, neither of which says anything about a
/// result. The dialect is the MCP default, so `$schema` goes too.
fn tighten_output_schema(mut tool: Tool) -> Tool {
    if let Some(schema) = tool.output_schema.as_mut() {
        strip_schema_annotations(schema);
    }
    tool
}

/// Remove `description`, `title` and `$schema` keywords from `schema` and
/// every subschema in it. A property that happens to be called `title` or
/// `description` is a name under `properties`, not a keyword, and stays.
fn strip_schema_annotations(schema: &mut serde_json::Value) {
    let serde_json::Value::Object(map) = schema else {
        return;
    };
    for keyword in ["description", "title", "$schema", "default"] {
        map.remove(keyword);
    }
    let rust_width = map
        .get("format")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|format| {
            matches!(
                format,
                "uint"
                    | "uint8"
                    | "uint16"
                    | "uint32"
                    | "uint64"
                    | "int"
                    | "int8"
                    | "int16"
                    | "int32"
                    | "int64"
                    | "float"
                    | "double"
            )
        });
    if rust_width {
        map.remove("format");
        if map.get("minimum") == Some(&serde_json::json!(0)) {
            map.remove("minimum");
        }
    }
    for (keyword, value) in map.iter_mut() {
        match keyword.as_str() {
            // Maps from a name to a subschema.
            "properties" | "$defs" | "definitions" | "patternProperties" => {
                if let serde_json::Value::Object(named) = value {
                    named.values_mut().for_each(strip_schema_annotations);
                }
            }
            // Lists of subschemas.
            "anyOf" | "oneOf" | "allOf" | "prefixItems" => {
                if let serde_json::Value::Array(schemas) = value {
                    schemas.iter_mut().for_each(strip_schema_annotations);
                }
            }
            // A single subschema (or, for `items`, possibly a list of them).
            "items"
            | "additionalProperties"
            | "not"
            | "if"
            | "then"
            | "else"
            | "contains"
            | "propertyNames"
            | "unevaluatedProperties"
            | "unevaluatedItems" => match value {
                serde_json::Value::Array(schemas) => {
                    schemas.iter_mut().for_each(strip_schema_annotations)
                }
                other => strip_schema_annotations(other),
            },
            _ => {}
        }
    }
}

/// The vault a tool call settled on in its first round, carried to the
/// rounds after it in the call's sealed request state.
#[derive(serde::Serialize, serde::Deserialize)]
struct PinnedVault {
    vault: String,
}

/// A plugin's catalog in its own local names, validated when it is built.
#[cfg(feature = "plugin-api")]
struct PluginProviderAdapter {
    tools: Vec<Tool>,
    resources: Vec<Resource>,
    resource_templates: Vec<ResourceTemplate>,
    prompts: Vec<Prompt>,
}

#[cfg(feature = "plugin-api")]
impl PluginProviderAdapter {
    fn new(
        descriptor: &turbovault_plugin_api::PluginDescriptor,
        provider: Arc<dyn PluginProvider>,
    ) -> Result<Self> {
        let tools = provider.tools();
        let resources = provider.resources();
        let resource_templates = provider.resource_templates();
        let prompts = provider.prompts();
        // Local names are validated and de-duplicated here; the corresponding
        // public names are built and checked for cross-plugin collisions where
        // the plugin is mounted.
        let mut names = std::collections::HashSet::new();
        for tool in &tools {
            validate_mcp_tool_name(&tool.name).map_err(|error| {
                anyhow!(
                    "plugin {:?} has an invalid local tool name: {error}",
                    descriptor.id
                )
            })?;
            if !names.insert(tool.name.clone()) {
                return Err(anyhow!(
                    "plugin {:?} advertises tool {:?} more than once",
                    descriptor.id,
                    tool.name
                ));
            }
        }

        let mut uris = std::collections::HashSet::new();
        for resource in &resources {
            if !uris.insert(resource.uri.clone()) {
                return Err(anyhow!(
                    "plugin {:?} advertises resource {:?} more than once",
                    descriptor.id,
                    resource.uri
                ));
            }
        }

        let mut prompt_names = std::collections::HashSet::new();
        for prompt in &prompts {
            if !prompt_names.insert(prompt.name.clone()) {
                return Err(anyhow!(
                    "plugin {:?} advertises prompt {:?} more than once",
                    descriptor.id,
                    prompt.name
                ));
            }
        }

        Ok(Self {
            tools,
            resources,
            resource_templates,
            prompts,
        })
    }
}

/// `result` with every content URI in the plugin's public namespace. A plugin
/// works in local paths and never spells its own scheme, just as it never
/// spells its tool prefix, so the host adds it: what a client reads back then
/// matches what it asked for, and no plugin can serve content under the
/// vault's URIs or another plugin's. A plugin that spelled its own scheme
/// anyway keeps it, once.
#[cfg(feature = "plugin-api")]
fn publish_contents(plugin_id: &str, mut result: ReadResourceResult) -> ReadResourceResult {
    let scheme = format!("{plugin_id}://");
    for contents in &mut result.contents {
        let uri = match contents {
            neutral::ResourceContents::Text { uri, .. }
            | neutral::ResourceContents::Blob { uri, .. } => uri,
            // A kind of contents this host doesn't know carries no URI it
            // could prefix.
            _ => continue,
        };
        if !uri.starts_with(&scheme) {
            *uri = format!("{scheme}{uri}");
        }
    }
    result
}

/// Run one plugin entry point under the host's failure budget.
///
/// A compiled-in plugin shares the process, so a panic or a hang in one is a
/// panic or a hang in the server. Neither is contained here — this is a
/// contract boundary, not a sandbox — but both are converted into a single
/// failed request instead of a poisoned or stalled one.
#[cfg(feature = "plugin-api")]
async fn guarded<T>(
    plugin_id: &str,
    subject: &str,
    call: impl std::future::Future<Output = turbovault_plugin_api::PluginResult<T>>,
) -> turbovault_plugin_api::PluginResult<T> {
    use futures::FutureExt;
    let call = std::panic::AssertUnwindSafe(call);
    match tokio::time::timeout(PLUGIN_CALL_BUDGET, call.catch_unwind()).await {
        Ok(Ok(result)) => result,
        Ok(Err(panic)) => {
            let detail = turbovault_core::panic_message(panic.as_ref());
            tracing::error!("plugin {plugin_id:?} panicked handling {subject}: {detail}");
            Err(PluginError::internal(format!(
                "plugin {plugin_id:?} panicked while handling {subject}: {detail}"
            )))
        }
        Err(_elapsed) => {
            tracing::error!(
                "plugin {plugin_id:?} exceeded the {PLUGIN_CALL_BUDGET:?} budget handling {subject}"
            );
            Err(PluginError::timeout(format!(
                "plugin {plugin_id:?} did not complete {subject} within {PLUGIN_CALL_BUDGET:?}"
            )))
        }
    }
}

#[cfg(feature = "plugin-api")]
fn plugin_error(error: PluginError) -> McpError {
    // The same kinds the vault's own tools report for the same failures (see
    // `to_mcp_error`), so a client reads a plugin's "not found" as one.
    match error.code {
        PluginErrorCode::InvalidInput | PluginErrorCode::Conflict => {
            McpError::invalid_params(error.message)
        }
        PluginErrorCode::NotFound => super::not_found(String::new(), error.message),
        PluginErrorCode::PermissionDenied => McpError::permission_denied(error.message),
        PluginErrorCode::Unavailable => super::unavailable(error.message),
        PluginErrorCode::Timeout => McpError::timeout(error.message),
        // `_` covers codes added to the non-exhaustive contract after this
        // build: an unknown category is a server-side problem, which is the
        // safe default for a caller that cannot act on it.
        PluginErrorCode::Internal | _ => McpError::internal(error.message),
    }
}

/// Map a plugin failure raised while reading a resource.
///
/// A missing resource is a resource error, not a bad request: a client that
/// asked for a URI the plugin no longer serves needs `-32002` to recognize it.
#[cfg(feature = "plugin-api")]
fn plugin_resource_error(uri: &str, error: PluginError) -> McpError {
    match error.code {
        PluginErrorCode::NotFound => McpError::resource_not_found(uri),
        _ => plugin_error(error),
    }
}

/// Map a plugin failure raised while rendering a prompt.
#[cfg(feature = "plugin-api")]
fn plugin_prompt_error(name: &str, error: PluginError) -> McpError {
    match error.code {
        PluginErrorCode::NotFound => super::unknown_prompt(name),
        _ => plugin_error(error),
    }
}

/// Copy the curated subset of request data that crosses the plugin boundary.
#[cfg(feature = "plugin-api")]
fn plugin_request_context(base: &RequestContext) -> PluginRequestContext {
    PluginRequestContext::new(
        base.request_id
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default(),
    )
    .with_user_id(base.identity.subject().map(str::to_string))
    .with_session_id(
        base.extensions
            .get::<turbomcp::SessionId>()
            .map(|id| id.as_str().to_string()),
    )
    .with_client_id(base.client_info.as_ref().map(|info| info.name.clone()))
    .with_metadata(
        base.propagated_meta
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    )
}

/// A plugin the server has mounted, kept as one record.
#[cfg(feature = "plugin-api")]
struct MountedPlugin {
    descriptor: turbovault_plugin_api::PluginDescriptor,
    provider: Arc<dyn PluginProvider>,
    /// Its tools' local names.
    tools: HashSet<String>,
    /// Its prompts' local names.
    prompts: HashSet<String>,
}

/// Every page of a listing, in order, gathered into one list.
fn all_pages<T>(
    mut page: impl FnMut(ListParams) -> McpResult<(Vec<T>, Option<String>)>,
) -> McpResult<Vec<T>> {
    let mut items = Vec::new();
    let mut params = ListParams::new();
    loop {
        let (mut batch, next) = page(params.clone())?;
        items.append(&mut batch);
        match next {
            Some(cursor) => params.cursor = Some(cursor),
            None => return Ok(items),
        }
    }
}

/// The request a listing made while the server is assembled stands in for:
/// nobody's, at the current revision.
fn assembly_context() -> RequestContext {
    RequestContext::new(ProtocolVersion::V2025_11_25)
}

/// Obsidian MCP server with stable public names and focused internal providers.
#[derive(Clone)]
pub struct ObsidianMcpServer {
    core: CoreToolHandler,
    /// The vault's own providers, mounted flat.
    composite: CompositeServer,
    /// Every tool as clients see it, core then plugins, in listing order.
    tools: Arc<Vec<Arc<Tool>>>,
    /// The same tools by name.
    tool_index: Arc<HashMap<String, Arc<Tool>>>,
    /// The vault's fixed resources, then any plugin's.
    resources: Arc<Vec<Resource>>,
    /// Resource templates other than the note template: the providers' and
    /// any plugin's.
    resource_templates: Arc<Vec<ResourceTemplate>>,
    /// Any plugin's prompts, under their public names.
    plugin_prompts: Arc<Vec<Prompt>>,
    /// Core tools that take the optional `vault` argument.
    vault_scoped: Arc<HashSet<String>>,
    /// The tools a client is shown, once the binary has applied its
    /// visibility rules ([`Self::set_listed_tools`]). Results never point a
    /// caller at a tool outside it: a client lets a model call only what it
    /// listed. Unset, nothing is filtered.
    listed_tools: Arc<std::sync::OnceLock<HashSet<String>>>,
    #[cfg(feature = "plugin-api")]
    hooks: HookBus,
    /// Mounted plugins, retained so the server can start, stop and route to
    /// each.
    #[cfg(feature = "plugin-api")]
    plugins: Arc<Vec<MountedPlugin>>,
    /// Fires the shutdown signal handed to every plugin's background work.
    #[cfg(feature = "plugin-api")]
    plugin_shutdown: turbovault_plugin_api::ShutdownTrigger,
}

impl ObsidianMcpServer {
    /// Create a vault-agnostic server and assemble its focused providers.
    pub fn new() -> Result<Self> {
        let core = CoreToolHandler::new()?;
        Self::from_core(core)
    }

    /// Like [`Self::new`], with `config` as the base every vault manager is
    /// built from. The binary passes its `--profile`'s config here.
    pub fn with_config(config: ServerConfig) -> Result<Self> {
        let core = CoreToolHandler::with_config(config)?;
        Self::from_core(core)
    }

    fn from_core(core: CoreToolHandler) -> Result<Self> {
        #[cfg(feature = "plugin-api")]
        {
            Self::assemble(core, Vec::new())
        }
        #[cfg(not(feature = "plugin-api"))]
        {
            Self::assemble(core)
        }
    }

    /// Create a server with compiled-in plugin factories.
    ///
    /// Each plugin is mounted under its validated descriptor ID. This API is
    /// available only with the default-off `plugin-api` Cargo feature.
    #[cfg(feature = "plugin-api")]
    pub fn new_with_plugins(plugins: Vec<Arc<dyn Plugin>>) -> Result<Self> {
        Self::with_config_and_plugins(ServerConfig::default(), plugins)
    }

    /// [`Self::with_config`] and [`Self::new_with_plugins`] together.
    #[cfg(feature = "plugin-api")]
    pub fn with_config_and_plugins(
        config: ServerConfig,
        plugins: Vec<Arc<dyn Plugin>>,
    ) -> Result<Self> {
        let core = CoreToolHandler::with_config(config)?;
        Self::assemble(core, plugins)
    }

    fn assemble(
        core: CoreToolHandler,
        #[cfg(feature = "plugin-api")] plugins: Vec<Arc<dyn Plugin>>,
    ) -> Result<Self> {
        let mut composite = Composite::new(Implementation::new(
            "obsidian-vault",
            env!("CARGO_PKG_VERSION"),
        ));
        macro_rules! mount {
            ($provider:ty) => {
                composite = composite
                    .mount_flat(<$provider>::new(core.clone()).into_server())
                    .map_err(|error| {
                        anyhow!("could not mount {}: {error}", stringify!($provider))
                    })?;
            };
        }
        // Mount order is listing order, which matches the historical
        // monolithic handler: tools/list keeps its order and every descriptor.
        mount!(ContextProvider);
        mount!(FileProvider);
        mount!(GraphProvider);
        mount!(DiscoveryProvider);
        mount!(TemplateProvider);
        mount!(VaultProvider);
        mount!(BatchProvider);
        mount!(FanoutProvider);
        mount!(ExportProvider);
        mount!(MetadataProvider);
        mount!(RelationshipProvider);
        mount!(ContentProvider);
        mount!(AnalysisProvider);
        mount!(AuditProvider);
        mount!(ObsidianProvider);
        let composite = composite.build();

        // The providers' listings are fixed and answer at once, so they are
        // read here, while assembling, where a clash (two providers with one
        // tool name, which the composite refuses to list) stops startup.
        let base = assembly_context();
        let listed_tools = all_pages(|params| {
            futures::executor::block_on(WithTools::list_tools(
                &composite,
                &ListToolsContext::new(base.clone()),
                params,
            ))
            .map(|page| (page.tools, page.next_cursor))
        })
        .map_err(|error| anyhow!("could not list the vault's tools: {error}"))?;
        #[cfg_attr(not(feature = "plugin-api"), allow(unused_mut))]
        let mut resources = all_pages(|params| {
            futures::executor::block_on(WithResources::list_resources(
                &composite,
                &ListResourcesContext::new(base.clone()),
                params,
            ))
            .map(|page| (page.resources, page.next_cursor))
        })
        .map_err(|error| anyhow!("could not list the vault's resources: {error}"))?;
        #[cfg_attr(not(feature = "plugin-api"), allow(unused_mut))]
        let mut resource_templates = all_pages(|params| {
            futures::executor::block_on(WithResources::list_resource_templates(
                &composite,
                &ListResourceTemplatesContext::new(base.clone()),
                params,
            ))
            .map(|page| (page.resource_templates, page.next_cursor))
        })
        .map_err(|error| anyhow!("could not list the vault's resource templates: {error}"))?;

        let mut tools = Vec::new();
        let mut tool_names = HashSet::new();
        let mut vault_scoped = HashSet::new();
        for tool in listed_tools {
            let tool = tighten_output_schema(tool);
            tool_names.insert(tool.name.clone());
            if UNSCOPED_TOOLS.contains(&tool.name.as_str()) {
                tools.push(tool);
            } else {
                vault_scoped.insert(tool.name.clone());
                tools.push(with_vault_parameter(tool));
            }
        }
        #[cfg(feature = "plugin-api")]
        let mut resource_uris: HashSet<String> = resources
            .iter()
            .map(|resource| resource.uri.clone())
            .collect();
        #[cfg_attr(not(feature = "plugin-api"), allow(unused_mut))]
        let mut plugin_prompts: Vec<Prompt> = Vec::new();

        #[cfg(feature = "plugin-api")]
        let (hooks, shutdown, mounted_plugins) = {
            const DEFAULT_HOOK_CAPACITY: usize = 1_024;
            // URI schemes the vault itself publishes under. A plugin mounted on
            // one of these would capture every unlisted URI in it, since a
            // plugin's whole scheme routes to the plugin.
            let reserved_schemes = resources
                .iter()
                .filter_map(|resource| resource.uri.split_once("://"))
                .map(|(scheme, _)| scheme.to_string())
                .collect::<HashSet<_>>();
            let hooks = HookBus::new(DEFAULT_HOOK_CAPACITY);
            let shutdown = ShutdownTrigger::new();
            let mut mounted_plugins: Vec<MountedPlugin> = Vec::new();
            let mut prompt_names = HashSet::new();
            let prompts = &mut plugin_prompts;

            for plugin in plugins {
                let descriptor = plugin.descriptor();
                descriptor
                    .validate()
                    .map_err(|error| anyhow!("invalid plugin descriptor: {error}"))?;
                let prefix = descriptor.id.clone();
                if reserved_schemes.contains(&prefix) {
                    return Err(anyhow!(
                        "plugin {prefix:?} would take over the {prefix}:// resource scheme, which TurboVault already publishes under"
                    ));
                }

                // Capabilities are bound to THIS plugin's facade. Two plugins
                // never share a `VaultApi`, so a config path granted to one is
                // not reachable from the other, and a malformed declaration
                // stops the server here rather than surfacing as a confusing
                // denial at the first call.
                let identity = PluginIdentity::new(prefix.clone(), plugin.capabilities()).map_err(
                    |error| anyhow!("plugin {prefix:?} declared invalid capabilities: {error}"),
                )?;
                let vault = VaultApi::new(
                    super::plugin_host::vault_host(core.clone(), &prefix),
                    identity,
                );
                // Storage is namespaced by construction rather than declared:
                // the plugin id is baked into the store, so there is no
                // argument a plugin could pass to reach another's data.
                let storage =
                    PluginStorage::new(super::plugin_storage::plugin_store(core.clone(), &prefix));

                let provider = plugin
                    .build(PluginContext::new(
                        vault,
                        hooks.clone(),
                        storage,
                        shutdown.signal(),
                    ))
                    .map_err(|error| anyhow!("plugin {prefix:?} failed to build: {error}"))?;
                let adapter = PluginProviderAdapter::new(&descriptor, Arc::clone(&provider))?;

                for tool in adapter.tools.iter() {
                    let mut tool = tool.clone();
                    let local_name = tool.name.clone();
                    let public_name =
                        namespaced_tool_name(&prefix, &local_name).map_err(|error| {
                            anyhow!(
                                "plugin {prefix:?} tool {local_name:?} has an invalid public name: {error}"
                            )
                        })?;
                    tool.name = public_name.clone();
                    if !tool_names.insert(public_name.clone()) {
                        return Err(anyhow!(
                            "plugin tool {public_name:?} collides with an existing public tool"
                        ));
                    }
                    tools.push(tool);
                }

                // A read of `<prefix>://<local>` goes to the plugin as
                // `<local>`, by scheme: see `plugin_owning_scheme`.
                for resource in adapter.resources.iter() {
                    let mut resource = resource.clone();
                    let local_uri = resource.uri.clone();
                    let public_uri =
                        namespaced_resource_uri(&prefix, &local_uri).map_err(|error| {
                            anyhow!(
                                "plugin {prefix:?} resource {local_uri:?} has an invalid public URI: {error}"
                            )
                        })?;
                    resource.uri = public_uri.clone();
                    if !resource_uris.insert(public_uri.clone()) {
                        return Err(anyhow!(
                            "plugin resource {public_uri:?} collides with an existing public resource"
                        ));
                    }
                    resources.push(resource);
                }

                // Templates need no route entry: reads fall through to the
                // owning plugin by scheme, which is the point of a template.
                for template in adapter.resource_templates.iter() {
                    let mut template = template.clone();
                    let local_template = template.uri_template.clone();
                    template.uri_template = namespaced_resource_template(&prefix, &local_template)
                        .map_err(|error| {
                        anyhow!(
                            "plugin {prefix:?} resource template {local_template:?} is invalid: {error}"
                        )
                    })?;
                    resource_templates.push(template);
                }

                for prompt in adapter.prompts.iter() {
                    let mut prompt = prompt.clone();
                    let local_name = prompt.name.clone();
                    let public_name =
                        namespaced_prompt_name(&prefix, &local_name).map_err(|error| {
                            anyhow!(
                                "plugin {prefix:?} prompt {local_name:?} has an invalid public name: {error}"
                            )
                        })?;
                    prompt.name = public_name.clone();
                    if core_prompts::is_core_prompt(&public_name)
                        || !prompt_names.insert(public_name.clone())
                    {
                        return Err(anyhow!(
                            "plugin prompt {public_name:?} collides with an existing public prompt"
                        ));
                    }
                    prompts.push(prompt);
                }

                mounted_plugins.push(MountedPlugin {
                    descriptor,
                    provider,
                    tools: adapter.tools.iter().map(|tool| tool.name.clone()).collect(),
                    prompts: adapter
                        .prompts
                        .iter()
                        .map(|prompt| prompt.name.clone())
                        .collect(),
                });
            }

            // Every write path reports through the core handler; this is what
            // turns those reports into plugin-visible events. Installed before
            // the handler is used so no mutation can slip past unobserved.
            core.set_event_sink(Arc::new(HookBusSink {
                hooks: hooks.clone(),
            }));

            (hooks, shutdown, mounted_plugins)
        };

        let tools: Vec<Arc<Tool>> = tools.into_iter().map(Arc::new).collect();
        let tool_index = tools
            .iter()
            .map(|tool| (tool.name.clone(), Arc::clone(tool)))
            .collect();
        Ok(Self {
            core,
            composite,
            tools: Arc::new(tools),
            tool_index: Arc::new(tool_index),
            resources: Arc::new(resources),
            resource_templates: Arc::new(resource_templates),
            plugin_prompts: Arc::new(plugin_prompts),
            vault_scoped: Arc::new(vault_scoped),
            listed_tools: Arc::new(std::sync::OnceLock::new()),
            #[cfg(feature = "plugin-api")]
            hooks,
            #[cfg(feature = "plugin-api")]
            plugins: Arc::new(mounted_plugins),
            #[cfg(feature = "plugin-api")]
            plugin_shutdown: shutdown,
        })
    }

    /// Every tool clients can be shown, in listing order, before visibility
    /// rules: what the binary decides visibility over.
    pub fn catalog(&self) -> Vec<Tool> {
        self.tools.iter().map(|tool| Tool::clone(tool)).collect()
    }

    /// Send resource notifications through `notifier`, the built server's.
    /// Until this is called, notes are listed and read but nobody is told
    /// when they change. [`Self::into_runtime`] does it for you.
    pub fn attach_notifier(&self, notifier: ServerNotifier) {
        self.core.resource_hub.attach(notifier);
    }

    /// Return the shared bounded hook bus.
    #[cfg(feature = "plugin-api")]
    pub fn hook_bus(&self) -> HookBus {
        self.hooks.clone()
    }

    /// Return the mounted plugin whose URI scheme owns `uri`, if any.
    #[cfg(feature = "plugin-api")]
    fn plugin_owning_scheme(&self, uri: &str) -> Option<&MountedPlugin> {
        let (scheme, _) = uri.split_once("://")?;
        self.plugins
            .iter()
            .find(|plugin| plugin.descriptor.id == scheme)
    }

    /// Return the mounted plugin whose namespace owns the public name `name`.
    ///
    /// Longest prefix wins, so a plugin named `tasks` does not capture a name
    /// belonging to one named `tasks_beta`.
    #[cfg(feature = "plugin-api")]
    fn plugin_owning_name<'a>(&self, name: &'a str) -> Option<(&MountedPlugin, &'a str)> {
        self.plugins
            .iter()
            .filter_map(|plugin| {
                name.strip_prefix(&format!("{}_", plugin.descriptor.id))
                    .map(|local| (plugin, local))
            })
            .max_by_key(|(plugin, _)| plugin.descriptor.id.len())
    }

    /// Initialize the persistent cache after server creation.
    pub async fn init_cache(&self) -> Result<()> {
        self.core.init_cache().await
    }

    /// The vaults saved in the registry and the vault it remembers as active,
    /// read through the handle later saves go through. `None` without a
    /// registry.
    pub(crate) async fn load_saved_vaults(
        &self,
    ) -> Option<Result<(Vec<turbovault_core::VaultConfig>, String)>> {
        self.core.load_saved_vaults().await
    }

    /// Record the vaults `--vault` and the config file registered, which are
    /// never saved to the registry.
    pub(crate) fn set_configured_vaults(&self, names: impl IntoIterator<Item = String>) {
        self.core.set_configured_vaults(names);
    }

    /// Restrict which directories `add_vault` accept.
    pub fn set_vault_root_policy(&self, policy: turbovault_tools::VaultRootPolicy) {
        self.core.set_vault_root_policy(policy);
    }

    /// Whether delete_note, a replacing move_note and a forced rollback_note
    /// ask the user first, when the client supports elicitation. On by
    /// default.
    pub fn set_confirm_destructive(&self, enabled: bool) {
        self.core.set_confirm_destructive(enabled);
    }

    /// Whether notes are listed, served and subscribable as resources, and
    /// linked from search results. On by default. A resource read is a
    /// read_note by another name, so turn it off when clients may not call
    /// read_note
    /// ([`crate::tool_visibility::ToolVisibilitySettings::permits_call`]).
    pub fn set_serve_note_resources(&self, enabled: bool) {
        self.core.set_serve_note_resources(enabled);
    }

    /// The policy `add_vault` check paths against.
    pub fn vault_root_policy(&self) -> turbovault_tools::VaultRootPolicy {
        self.core.vault_root_policy()
    }

    /// Get the shared multi-vault manager.
    pub fn multi_vault(&self) -> Arc<MultiVaultManager> {
        self.core.multi_vault()
    }

    /// Initialize every registered vault (used by the CLI `--init` path).
    pub async fn initialize_registered_vaults(&self) -> Result<()> {
        self.core.initialize_registered_vaults().await
    }

    /// Warn about worktrees left behind by interrupted fanout sessions.
    pub async fn log_orphan_fanouts_warnings(&self) {
        self.core.log_orphan_fanouts_warnings().await;
    }

    /// At shutdown, let go of the fanouts this process opened, keeping their
    /// worktrees and branches for `list_orphan_fanouts` to find.
    pub async fn shutdown_fanouts_best_effort(&self) {
        self.core.shutdown_fanouts_best_effort().await;
    }

    /// Graceful shutdown. Idempotent, best-effort, and safe to call from a
    /// signal handler as well as after the transport's `serve()` returns.
    ///
    /// Closes the plugin hook bus so subscribers observe
    /// `turbovault_plugin_api::HookRecvError::Closed` instead of waiting
    /// forever, then lets go of the fanouts opened by this process. Their
    /// work stays on disk; see [`Self::shutdown_fanouts_best_effort`].
    pub async fn shutdown(&self) {
        #[cfg(feature = "plugin-api")]
        {
            // Signal first, then await: a worker needs to be told to stop
            // before `shutdown` can meaningfully wait for it to finish.
            self.plugin_shutdown.shutdown();
            // Plugins before the bus: a plugin draining work may still want to
            // write, and it can only observe the bus closing after it has
            // stopped.
            for plugin in self.plugins.iter() {
                plugin.provider.shutdown().await;
            }
            self.hooks.close();
        }
        self.core.shutdown_fanouts_best_effort().await;
    }

    /// Start every mounted plugin's background work.
    ///
    /// Call once, on the server's runtime, after vault registration and before
    /// serving. Separate from construction because `Plugin::build` is
    /// synchronous and may run outside a runtime, so a plugin cannot spawn
    /// there.
    ///
    /// A plugin that fails to start aborts startup: it would otherwise serve
    /// tools backed by state nothing is maintaining.
    pub async fn start_plugins(&self) -> Result<()> {
        #[cfg(feature = "plugin-api")]
        for plugin in self.plugins.iter() {
            plugin.provider.start().await.map_err(|error| {
                anyhow!("plugin {:?} failed to start: {error}", plugin.descriptor.id)
            })?;
        }
        Ok(())
    }

    #[doc(hidden)]
    pub async fn get_active_vault_manager_test(
        &self,
    ) -> McpResult<Arc<turbovault_vault::VaultManager>> {
        self.core.get_active_vault_manager_test().await
    }

    #[doc(hidden)]
    pub async fn resolve_commit_message_test(
        &self,
        message: Option<String>,
        fallback: String,
    ) -> McpResult<String> {
        self.core
            .resolve_commit_message_test(message, fallback)
            .await
    }

    #[doc(hidden)]
    pub async fn has_git_locks_test(&self, vault_name: &str) -> bool {
        self.core.has_git_locks_test(vault_name).await
    }

    #[doc(hidden)]
    pub async fn holds_vault_state_test(&self, vault_name: &str) -> bool {
        self.core.holds_vault_state_test(vault_name).await
    }

    #[doc(hidden)]
    pub async fn remove_vault_test(&self, vault_name: &str) -> McpResult<serde_json::Value> {
        self.core.remove_vault_test(vault_name).await
    }

    #[doc(hidden)]
    pub async fn get_or_init_git_locks_test(
        &self,
        vault_name: &str,
    ) -> Arc<turbovault_tools::CommitLocks> {
        self.core.get_or_init_git_locks_test(vault_name).await
    }

    #[doc(hidden)]
    pub async fn register_active_fanout_test(
        &self,
        base_vault: &str,
        fanout_id: &str,
        info: turbovault_tools::FanoutInfo,
        fanout_vault_name: &str,
    ) {
        self.core
            .register_active_fanout_test(base_vault, fanout_id, info, fanout_vault_name)
            .await;
    }

    #[doc(hidden)]
    pub async fn clear_active_fanout_test(&self, base_vault: &str) {
        self.core.clear_active_fanout_test(base_vault).await;
    }
}

impl ObsidianMcpServer {
    /// Tell the server which tools its clients are shown, after visibility
    /// rules (hidden, disabled, advanced) are applied. From then on the tool
    /// names a result suggests (`next_steps`, the tool groups
    /// `get_vault_context` returns) are only listed ones. Takes effect once;
    /// later calls change nothing.
    pub fn set_listed_tools(&self, names: impl IntoIterator<Item = String>) {
        let _ = self.listed_tools.set(names.into_iter().collect());
    }

    /// `result` with every tool name it suggests that isn't listed taken
    /// out: `next_steps`, and the tool groups and OKF tools in
    /// `get_vault_context`.
    fn without_unlisted_tools(&self, mut result: CallToolResult) -> CallToolResult {
        let Some(listed) = self.listed_tools.get() else {
            return result;
        };
        let Some(structured) = result.structured_content.as_mut() else {
            return result;
        };
        let keep = |names: &mut serde_json::Value| {
            if let Some(names) = names.as_array_mut() {
                names.retain(|name| name.as_str().is_none_or(|name| listed.contains(name)));
            }
        };
        if let Some(next_steps) = structured.get_mut("next_steps") {
            keep(next_steps);
        }
        if let Some(data) = structured.get_mut("data") {
            if let Some(groups) = data.get_mut("tools").and_then(|g| g.as_object_mut()) {
                groups.values_mut().for_each(keep);
            }
            if let Some(tools) = data.get_mut("okf").and_then(|okf| okf.get_mut("tools")) {
                keep(tools);
            }
        }
        result
    }
}

impl Default for ObsidianMcpServer {
    fn default() -> Self {
        Self::new().expect("Failed to create default ObsidianMcpServer")
    }
}

/// See [`McpServerCore::instructions`] on [`ObsidianMcpServer`].
const SERVER_INSTRUCTIONS: &str = "\
TurboVault gives you an Obsidian vault: Markdown notes that link to each other with [[wikilinks]]. \
Use it to read, search, write and maintain notes and knowledge bases.

Start with get_vault_context. It names the vault, its size and health, the folders it keeps \
immutable and, when the vault has a conventions note (AGENTS.md), how its owner wants it \
organized and written. Follow those conventions when you write there.

Reading: search finds notes by keyword, tag, folder or frontmatter. read_note returns a note, \
whole or by section, with its hash. get_links and get_related_notes follow the links between \
notes.

Writing: pass the hash from read_note as expected_hash, so an edit someone made since you read \
is never overwritten. edit_note changes part of a note and is the safest way to change one. \
write_note creates, replaces or appends. batch_execute makes several changes as one step. \
move_note and delete_note keep the links between notes intact. Link notes with [[wikilinks]] \
rather than file paths, and give a note frontmatter when the vault's other notes have it.

In an immutable folder you can read, link to and add files, but not change, move or delete them. \
Put what you write about a source in a note outside the folder, and link to the source.

validate_vault lists what is broken or needs upkeep, most serious first: run it after a batch of \
changes, and when asked to tidy or lint a vault.

Every tool takes an optional `vault` naming a registered vault. Without it the active vault is used.";

impl ObsidianMcpServer {
    /// `builder`, built, with this server's resource notifications sent
    /// through it: what to serve. `builder` is this server's `into_server()`
    /// with whatever the binary adds (visibility, interceptors).
    pub fn runtime(&self, builder: ServerBuilder<Self>) -> turbomcp::Server<Self> {
        let server = builder.into_runtime();
        self.attach_notifier(server.notifier());
        server
    }

    /// This server, built as it is and ready to serve.
    pub fn into_runtime(self) -> turbomcp::Server<Self> {
        let builder = self.clone().into_server();
        self.runtime(builder)
    }
}

impl McpServerCore for ObsidianMcpServer {
    fn server_info(&self) -> Implementation {
        let info = Implementation::new("obsidian-vault", env!("CARGO_PKG_VERSION"))
            .with_title("TurboVault")
            .with_website_url(env!("CARGO_PKG_REPOSITORY"));
        #[cfg(feature = "plugin-api")]
        if !self.plugins.is_empty() {
            let namespaces = self
                .plugins
                .iter()
                .map(|plugin| plugin.descriptor.id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return info.with_description(format!(
                "TurboVault with optional plugin namespaces: {namespaces}. Plugin tools use <plugin_id>_<local_tool>; use tools/list for the exact enabled catalog."
            ));
        }
        info
    }

    /// What an agent needs to know before its first call, sent once at
    /// `initialize`. Clients put it in front of the model, and a client that
    /// loads tool definitions on demand may show the model nothing else
    /// about this server until it asks, so it says what the server is for
    /// and how its tools fit together. It names only tools that are always
    /// listed, and never anything from a vault: a vault's own guidance comes
    /// back from `get_vault_context`, as data.
    fn instructions(&self) -> Option<String> {
        Some(SERVER_INSTRUCTIONS.to_string())
    }

    /// Tools, resources (notes among them), prompts, and completion of prompt
    /// arguments and the note template's variables.
    fn register(&self, router: MethodRouter<Self>) -> MethodRouter<Self> {
        router
            .with_tools()
            .with_resources()
            .with_prompts()
            .with_completions()
    }
}

impl WithTools for ObsidianMcpServer {
    /// The tool catalog is fixed when the server is assembled (plugins mount
    /// once and nothing changes them afterwards), so a `listChanged` claim
    /// would promise notifications that never come, and a client that trusts
    /// it stops re-listing.
    fn tools_list_changed(&self) -> bool {
        false
    }

    /// Answered from the catalog, so a call's arguments are checked against
    /// the schema its caller was shown, `vault` included.
    async fn lookup_tool(
        &self,
        _ctx: &ListToolsContext,
        name: String,
    ) -> McpResult<Option<Arc<Tool>>> {
        Ok(self.tool_index.get(&name).cloned())
    }

    async fn list_tools(
        &self,
        _ctx: &ListToolsContext,
        params: ListParams,
    ) -> McpResult<ListToolsResult> {
        params.reject_unknown_cursor("tools")?;
        Ok(ListToolsResult::new(self.catalog()))
    }

    /// Every call is a span, `tool_call`, carrying the tool, the vault it
    /// answered from, its outcome and how long it took, and counts toward the
    /// `mcp_tool_calls_total` and `mcp_tool_duration_seconds` metrics. None of
    /// it carries arguments or note content.
    async fn call_tool(
        &self,
        ctx: &CallToolContext,
        params: neutral::CallToolParams,
    ) -> McpResult<CallToolResult> {
        use tracing::Instrument;
        let name = params.name.clone();
        let span = tracing::info_span!(
            "tool_call",
            tool = %name,
            vault = tracing::field::Empty,
            outcome = tracing::field::Empty,
            duration_ms = tracing::field::Empty,
        );
        async move {
            let started = std::time::Instant::now();
            let result = self.dispatch_tool(ctx, params).await;
            let elapsed = started.elapsed();
            let span = tracing::Span::current();
            let outcome = match &result {
                Ok(r)
                    if r.structured_content
                        .as_ref()
                        .and_then(|v| v.pointer("/meta/writes"))
                        .and_then(|v| v.as_array())
                        .is_some_and(|rows| rows.iter().any(|w| w["recovery_pending"] == true)) =>
                {
                    "recovery_pending"
                }
                Ok(result)
                    if result.is_error
                        || result
                            .structured_content
                            .as_ref()
                            .and_then(|v| v.get("success"))
                            .and_then(|v| v.as_bool())
                            == Some(false) =>
                {
                    "error"
                }
                Ok(_) => "ok",
                Err(_) => "failed",
            };
            if let Some(vault) = result
                .as_ref()
                .ok()
                .and_then(|result| result.structured_content.as_ref())
                .and_then(|structured| structured.get("vault"))
                .and_then(serde_json::Value::as_str)
            {
                span.record("vault", vault);
            }
            span.record("outcome", outcome);
            span.record("duration_ms", elapsed.as_millis() as u64);
            crate::metrics::record_tool_call(&name, outcome == "ok", elapsed.as_secs_f64());
            result
        }
        .instrument(span)
        .await
    }
}

impl WithResources for ObsidianMcpServer {
    /// Every note is a resource, and the vault's change listener tells
    /// clients when notes come and go.
    fn resources_list_changed(&self) -> bool {
        true
    }

    /// A subscriber to a note hears when it changes, by TurboVault or by any
    /// other editor.
    fn resources_subscribe(&self) -> bool {
        true
    }

    async fn watch_resource(&self, _ctx: &WatchContext, uri: String) {
        self.core.watch_resource(&uri).await;
    }

    async fn unwatch_resource(&self, _subscriber: &Subscriber, uri: String) {
        self.core.unwatch_resource(&uri);
    }

    /// The vault's fixed resources, then every note of every vault in use,
    /// in pages of [`LIST_PAGE_SIZE`]. The cursor is the offset of the next
    /// page.
    async fn list_resources(
        &self,
        _ctx: &ListResourcesContext,
        params: ListParams,
    ) -> McpResult<ListResourcesResult> {
        let start = match params.cursor.as_deref() {
            None => 0,
            Some(cursor) => cursor.parse::<usize>().map_err(|_| {
                McpError::invalid_params(format!("unknown resources cursor: {cursor}"))
            })?,
        };
        let mut resources = self.resources.as_ref().clone();
        resources.extend(self.core.note_resources());
        if start > resources.len() {
            return Err(McpError::invalid_params(format!(
                "unknown resources cursor: {start}"
            )));
        }
        let end = (start + LIST_PAGE_SIZE).min(resources.len());
        let next = (end < resources.len()).then(|| end.to_string());
        let page: Vec<Resource> = resources.drain(start..end).collect();
        let mut result = ListResourcesResult::new(page);
        result.next_cursor = next;
        Ok(result)
    }

    async fn list_resource_templates(
        &self,
        _ctx: &ListResourceTemplatesContext,
        params: ListParams,
    ) -> McpResult<ListResourceTemplatesResult> {
        params.reject_unknown_cursor("resource templates")?;
        let mut templates = Vec::new();
        if self.core.serves_note_resources() {
            templates.push(note_resources::note_template());
        }
        templates.extend(self.resource_templates.iter().cloned());
        Ok(ListResourceTemplatesResult::new(templates))
    }

    /// The resource at `uri` for a visibility policy to judge a read by: a
    /// fixed one, any note URI (the note template covers it), and any URI in
    /// a plugin's scheme, which the plugin serves whether or not it listed it.
    async fn lookup_resource(
        &self,
        _ctx: &ListResourcesContext,
        uri: String,
    ) -> McpResult<Option<Resource>> {
        if let Some(resource) = self.resources.iter().find(|resource| resource.uri == uri) {
            return Ok(Some(resource.clone()));
        }
        if self.core.serves_note_resources()
            && let Some((_, path)) = note_resources::parse_note_uri(&uri)
        {
            return Ok(Some(
                Resource::new(uri, path).with_mime_type("text/markdown"),
            ));
        }
        #[cfg(feature = "plugin-api")]
        if self.plugin_owning_scheme(&uri).is_some() {
            return Ok(Some(Resource::new(uri.clone(), uri)));
        }
        Ok(None)
    }

    async fn read_resource(
        &self,
        ctx: &ReadResourceContext,
        params: ReadResourceParams,
    ) -> McpResult<ReadResourceResult> {
        let uri = params.uri.as_str();
        if uri.starts_with(note_resources::NOTE_URI_PREFIX) {
            return self.core.read_note_resource(uri).await;
        }
        // A plugin owns its whole URI scheme: the resources it listed, and a
        // URI expanded from one of its templates though no listing named it,
        // or a template could be advertised and never read. Its listed
        // resources are in `self.resources` too, so this comes first; no
        // plugin may mount on a scheme the vault publishes under.
        #[cfg(feature = "plugin-api")]
        if let Some(plugin) = self.plugin_owning_scheme(uri) {
            let local = uri
                .split_once("://")
                .map(|(_, local)| local)
                .unwrap_or_default();
            let id = &plugin.descriptor.id;
            return guarded(
                id,
                &format!("resource {local:?}"),
                plugin
                    .provider
                    .read_resource(local, plugin_request_context(&ctx.base)),
            )
            .await
            .map(|result| publish_contents(id, result))
            .map_err(|error| plugin_resource_error(uri, error));
        }
        if self.resources.iter().any(|resource| resource.uri == uri) {
            return WithResources::read_resource(&self.composite, ctx, params).await;
        }
        Err(McpError::resource_not_found(uri))
    }
}

impl WithPrompts for ObsidianMcpServer {
    /// Fixed when the server is assembled, like the tools.
    fn prompts_list_changed(&self) -> bool {
        false
    }

    /// The vault's workflow prompts, then any plugin's.
    async fn list_prompts(
        &self,
        _ctx: &ListPromptsContext,
        params: ListParams,
    ) -> McpResult<ListPromptsResult> {
        params.reject_unknown_cursor("prompts")?;
        let mut prompts = core_prompts::prompts();
        prompts.extend(self.plugin_prompts.iter().cloned());
        Ok(ListPromptsResult::new(prompts))
    }

    async fn get_prompt(
        &self,
        ctx: &GetPromptContext,
        params: GetPromptParams,
    ) -> McpResult<GetPromptResult> {
        if core_prompts::is_core_prompt(&params.name) {
            return core_prompts::get(&params.name, &params.arguments);
        }
        #[cfg(feature = "plugin-api")]
        if let Some((plugin, local)) = self.plugin_owning_name(&params.name)
            && plugin.prompts.contains(local)
        {
            let arguments = serde_json::Value::Object(
                params
                    .arguments
                    .iter()
                    .map(|(key, value)| (key.clone(), serde_json::json!(value)))
                    .collect(),
            );
            return guarded(
                &plugin.descriptor.id,
                &format!("prompt {local:?}"),
                plugin.provider.get_prompt(
                    local,
                    Some(arguments),
                    plugin_request_context(&ctx.base),
                ),
            )
            .await
            .map_err(|error| plugin_prompt_error(&params.name, error));
        }
        let _ = ctx;
        Err(super::unknown_prompt(&params.name))
    }
}

impl WithCompletions for ObsidianMcpServer {
    /// Suggest values for a prompt argument or resource-template expression:
    /// the vault's own, then a plugin's, which is asked by its local name.
    async fn complete(
        &self,
        ctx: &CompleteContext,
        params: CompleteParams,
    ) -> McpResult<CompleteResult> {
        if let Some(result) = self.core.complete_core(&params).await {
            return result;
        }
        #[cfg(feature = "plugin-api")]
        {
            self.complete_through_plugin(params, ctx).await
        }
        #[cfg(not(feature = "plugin-api"))]
        {
            let _ = ctx;
            Err(McpError::invalid_params(format!(
                "nothing completes for {:?}",
                params.reference
            )))
        }
    }
}

impl ObsidianMcpServer {
    /// Dispatch a tool call: route it, record it in the audit trail, keep a
    /// panic from ending the request, and finish the result for the client.
    async fn dispatch_tool(
        &self,
        ctx: &CallToolContext,
        params: neutral::CallToolParams,
    ) -> McpResult<CallToolResult> {
        let started = std::time::Instant::now();
        let name = params.name.as_str();
        if !self.tool_index.contains_key(name) {
            return Err(McpError::tool_not_found(name));
        }
        #[cfg(feature = "plugin-api")]
        let plugin_call = self
            .plugin_owning_name(name)
            .filter(|(plugin, local)| plugin.tools.contains(*local));
        // A plugin tool answers from the plugin's own derived state, which
        // this process cannot see and therefore cannot gate at the point of
        // use the way the vault's own tools gate at the manager accessors
        // they call. Reconciling here is what advances the change feed that
        // state is built from, so a plugin index is as current as the
        // vault's own, on the same debounce, without the plugin having to
        // arrange it.
        #[cfg(feature = "plugin-api")]
        if plugin_call.is_some() {
            self.core.ensure_active_vault_fresh().await;
        }
        // A panic is a bug in the tool, and the caller should hear about
        // it as a failed call. Left alone it ends the task answering the
        // request, and the client waits on a response that never comes.
        use futures::FutureExt;
        // Whatever the call changes is recorded in the audit trail as
        // this call's doing.
        let audit_context = turbovault_audit::AuditContext {
            tool: Some(name.to_string()),
            request_id: ctx.base.request_id.as_ref().map(ToString::to_string),
            client_id: ctx.base.client_info.as_ref().map(|info| info.name.clone()),
            user_id: ctx.base.identity.subject().map(str::to_string),
            session_id: ctx
                .base
                .extensions
                .get::<turbomcp::SessionId>()
                .map(|id| id.as_str().to_string()),
        };
        // The vault the call runs against is settled once, here: the one it
        // names in `vault`, or else the vault active as it begins. Pinned for
        // the whole call, a `set_active_vault` landing midway (while the user
        // is asked to confirm a delete, say) can't move the rest of the call
        // to another vault. The tool itself never sees the argument.
        //
        // A call that asks the user something runs again from the top once
        // they answer, on a revision where the client carries the answer
        // back (2026-07-28). The active vault may have changed by then, so
        // the vault the first round settled on travels with the call, sealed
        // into its request state, and the later rounds work on that one.
        let mut params = params.clone();
        let pinned_vault = if self.vault_scoped.contains(name) {
            match params.arguments.remove("vault") {
                None | Some(serde_json::Value::Null) => {
                    match ctx.client.load_state::<PinnedVault>() {
                        Ok(Some(PinnedVault { vault })) => {
                            match self.core.registered_vault(&vault).await {
                                Ok(vault) => Some(vault),
                                Err(error) => return Ok(super::error_result(&error)),
                            }
                        }
                        _ => Some(self.core.multi_vault().get_active_vault().await)
                            .filter(|active| !active.is_empty()),
                    }
                }
                // A vault that isn't registered is the call's mistake, and
                // answered as the tool's error, like any other bad argument.
                Some(serde_json::Value::String(vault)) => {
                    match self.core.registered_vault(&vault).await {
                        Ok(vault) => Some(vault),
                        Err(error) => return Ok(super::error_result(&error)),
                    }
                }
                Some(other) => {
                    return Ok(super::error_result(&McpError::invalid_params(format!(
                        "vault must be the name of a registered vault, not {other}. \
                             Registered vaults: {}",
                        self.core.registered_vault_names().await
                    ))));
                }
            }
        } else {
            None
        };
        if let Some(vault) = &pinned_vault {
            // Only a round that goes on to ask the client anything sends
            // this anywhere.
            let _ = ctx.client.store_state(&PinnedVault {
                vault: vault.clone(),
            });
        }
        let call = async {
            let call = async {
                #[cfg(feature = "plugin-api")]
                if let Some((plugin, local)) = plugin_call {
                    let arguments = serde_json::Value::Object(params.arguments.clone());
                    return Ok(
                        match guarded(
                            &plugin.descriptor.id,
                            &format!("tool {local:?}"),
                            plugin.provider.call_tool(
                                local,
                                arguments,
                                plugin_request_context(&ctx.base),
                            ),
                        )
                        .await
                        {
                            Ok(result) => result,
                            Err(error) => super::error_result(&plugin_error(error)),
                        },
                    );
                }
                WithTools::call_tool(&self.composite, ctx, params.clone()).await
            };
            let call = std::panic::AssertUnwindSafe(audit_context.scope(call));
            let result = call.catch_unwind().await.unwrap_or_else(|panic| {
                let detail = turbovault_core::panic_message(panic.as_ref());
                tracing::error!("tool {name:?} panicked: {detail}");
                // A tool error the model reads, as any failure of the tool.
                Ok(super::error_result(&McpError::internal(format!(
                    "tool {name:?} failed with an internal error: {detail}"
                ))))
            })?;
            // In the call's vault, so a missing note's suggestions come from
            // the vault it was looked for in.
            McpResult::Ok(self.core.polish_error_result(result).await)
        };
        let call = Box::pin(call);
        let (result, writes) = turbovault_vault::substrate::with_write_receipts(async move {
            match pinned_vault {
                Some(vault) => super::in_requested_vault(vault, call).await,
                None => call.await,
            }
        })
        .await;
        let result = result?;
        // A plugin's text block is the plugin's to word; it need not be
        // a copy of its structured result.
        // Its receipts still go in `_meta`, where they change nothing it wrote.
        #[cfg(feature = "plugin-api")]
        if plugin_call.is_some() {
            let mut result = result;
            if !writes.is_empty() {
                result.meta.insert(
                    "io.turbovault/writes".into(),
                    serde_json::Value::Array(writes),
                );
            }
            return Ok(result);
        }
        let mut result = self.without_unlisted_tools(result);
        if result.is_error && writes_landed(&writes) {
            // An error result has no structured payload to carry `meta`, but
            // a multi-change direct write (a rollback, say) can land a prefix
            // before it fails. Say so, and keep the receipts.
            let note = " Some changes in this request landed before the error. Inspect the \
                        receipts in _meta[\"io.turbovault/writes\"] and the affected files \
                        before retrying. Do not replay the write.";
            if let Some(Content::Text { text, .. }) = result.content.first_mut() {
                text.push_str(note);
            }
            result.meta.insert(
                "io.turbovault/writes".into(),
                serde_json::Value::Array(writes),
            );
            return Ok(result);
        }
        if let Some(payload) = result.structured_content.as_mut()
            && let Some(ms) = payload.get_mut("took_ms")
        {
            *ms = serde_json::json!(started.elapsed().as_millis() as u64);
            if !writes.is_empty() {
                if writes.iter().any(|w| w["recovery_pending"] == true) {
                    let message = if writes.iter().any(|w| w["commit"].is_string()) {
                        "Committed. Checkout recovery is pending. Do not replay the write."
                    } else {
                        "Write applied. Audit reconciliation is pending. Inspect .turbovault/audit/pending-audit.json before further writes. Do not replay."
                    };
                    if payload.get("warnings").is_none() {
                        payload["warnings"] = serde_json::json!([]);
                    }
                    if let Some(list) = payload["warnings"].as_array_mut() {
                        list.push(message.into());
                    }
                }
                payload["meta"]["writes"] = serde_json::Value::Array(writes);
            }
        }
        let result = CoreToolHandler::compact_json_text(result);
        if RESOURCE_LINK_TOOLS.contains(&name) && self.core.serves_note_resources() {
            return Ok(with_note_links(result));
        }
        Ok(result)
    }
}

#[cfg(feature = "plugin-api")]
impl ObsidianMcpServer {
    async fn complete_through_plugin(
        &self,
        params: CompleteParams,
        ctx: &CompleteContext,
    ) -> McpResult<CompleteResult> {
        use neutral::CompletionReference;
        use turbovault_plugin_api::CompletionTarget;

        // Resolve the public reference to the plugin that owns it, and to the
        // local identifier that plugin knows the target by.
        let (plugin, target) = match &params.reference {
            CompletionReference::Prompt { name, .. } => {
                let (plugin, local) = self
                    .plugin_owning_name(name)
                    .ok_or_else(|| super::unknown_prompt(name))?;
                (plugin, CompletionTarget::Prompt(local.to_string()))
            }
            CompletionReference::ResourceTemplate { uri, .. } => {
                let plugin = self
                    .plugin_owning_scheme(uri)
                    .ok_or_else(|| McpError::resource_not_found(uri))?;
                let local = uri
                    .split_once("://")
                    .map(|(_, local)| local.to_string())
                    .unwrap_or_default();
                (plugin, CompletionTarget::ResourceTemplate(local))
            }
            other => {
                return Err(McpError::invalid_params(format!(
                    "nothing completes for {other:?}"
                )));
            }
        };

        let completion_request = turbovault_plugin_api::CompletionRequest::new(
            target,
            params.argument.name,
            params.argument.value,
        )
        .with_resolved(params.context_arguments.into_iter().collect());

        let completion = guarded(
            &plugin.descriptor.id,
            "completion",
            plugin
                .provider
                .complete(completion_request, plugin_request_context(&ctx.base)),
        )
        .await
        .map_err(plugin_error)?;

        // TurboMCP cuts the values to MCP's limit for one response and sets
        // `hasMore` when it does, so a plugin can return all it knows.
        let mut result = CompleteResult::new(completion.values);
        if let Some(total) = completion.total {
            result = result.with_total(total);
        }
        if let Some(has_more) = completion.has_more {
            result = result.with_has_more(has_more);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Only the schema assertions below need the JSON value type by name.
    use serde_json::Value;

    /// The context a direct call runs in: a 2025-11-25 client that can't be
    /// asked anything.
    fn test_context() -> RequestContext {
        RequestContext::new(ProtocolVersion::V2025_11_25)
    }

    /// [`test_context`] for the request `id`.
    #[cfg(feature = "plugin-api")]
    fn test_context_with_id(id: &str) -> RequestContext {
        let mut ctx = test_context();
        ctx.request_id = Some(turbomcp::RequestId::from(id));
        ctx
    }

    /// Call the tool `name` as the dispatcher would after decoding it.
    async fn call(
        server: &ObsidianMcpServer,
        name: &str,
        arguments: serde_json::Value,
        ctx: &RequestContext,
    ) -> McpResult<CallToolResult> {
        let arguments = match arguments {
            serde_json::Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        WithTools::call_tool(
            server,
            &CallToolContext::new(ctx.clone()),
            neutral::CallToolParams::new(name, arguments),
        )
        .await
    }

    /// Read the resource at `uri` as the dispatcher would.
    async fn read(
        server: &ObsidianMcpServer,
        uri: &str,
        ctx: &RequestContext,
    ) -> McpResult<ReadResourceResult> {
        WithResources::read_resource(
            server,
            &ReadResourceContext::new(ctx.clone()),
            neutral::ReadResourceParams::new(uri),
        )
        .await
    }

    /// Every resource the server lists.
    async fn listed_resources(server: &ObsidianMcpServer) -> Vec<Resource> {
        WithResources::list_resources(
            server,
            &ListResourcesContext::new(test_context()),
            neutral::ListParams::new(),
        )
        .await
        .expect("resources/list")
        .resources
    }

    /// A client's view of `server`, connected in memory.
    async fn client_of(server: &ObsidianMcpServer) -> turbomcp::client::Client {
        turbomcp::testing::connect(
            server.clone().into_runtime(),
            turbomcp::client::ClientBuilder::new("providers-tests", "1.0.0"),
        )
        .await
        .expect("client connects")
    }

    fn structured(result: CallToolResult) -> serde_json::Value {
        result
            .structured_content
            .expect("tool result should contain structured content")
    }

    #[cfg(feature = "plugin-api")]
    struct ContractPlugin;

    #[cfg(feature = "plugin-api")]
    impl Plugin for ContractPlugin {
        fn descriptor(&self) -> turbovault_plugin_api::PluginDescriptor {
            turbovault_plugin_api::PluginDescriptor::new(
                "contract",
                "Contract Test Plugin",
                "1.0.0",
                "Exercises the stable plugin boundary",
            )
        }

        fn capabilities(&self) -> turbovault_plugin_api::PluginCapabilities {
            turbovault_plugin_api::PluginCapabilities::none()
                .with_config_read(".obsidian/plugins/example/data.json")
        }

        fn build(
            &self,
            context: PluginContext,
        ) -> turbovault_plugin_api::PluginResult<Arc<dyn PluginProvider>> {
            Ok(Arc::new(ContractProvider {
                vault: context.vault,
            }))
        }
    }

    #[cfg(feature = "plugin-api")]
    struct OversizedNamespacePlugin;

    #[cfg(feature = "plugin-api")]
    impl Plugin for OversizedNamespacePlugin {
        fn descriptor(&self) -> turbovault_plugin_api::PluginDescriptor {
            turbovault_plugin_api::PluginDescriptor::new(
                "p".repeat(turbovault_plugin_api::MCP_TOOL_NAME_MAX_LEN),
                "Oversized Namespace",
                "1.0.0",
                "Exercises final public-name validation",
            )
        }

        fn build(
            &self,
            context: PluginContext,
        ) -> turbovault_plugin_api::PluginResult<Arc<dyn PluginProvider>> {
            Ok(Arc::new(ContractProvider {
                vault: context.vault,
            }))
        }
    }

    #[cfg(feature = "plugin-api")]
    struct ContractProvider {
        vault: VaultApi,
    }

    #[cfg(feature = "plugin-api")]
    #[async_trait::async_trait]
    impl PluginProvider for ContractProvider {
        fn tools(&self) -> Vec<Tool> {
            vec![
                Tool::new("round_trip", serde_json::json!({"type": "object"}))
                    .with_description("Create and read a note through VaultApi"),
            ]
        }

        async fn call_tool(
            &self,
            name: &str,
            arguments: serde_json::Value,
            context: PluginRequestContext,
        ) -> turbovault_plugin_api::PluginResult<CallToolResult> {
            if name != "round_trip" {
                return Err(PluginError::not_found(format!("unknown tool {name:?}")));
            }
            let path = arguments
                .get("path")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| PluginError::invalid_input("path is required"))?;
            let content = arguments
                .get("content")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| PluginError::invalid_input("content is required"))?;
            let precondition = arguments
                .get("expected_version")
                .and_then(serde_json::Value::as_str)
                .map(|version| turbovault_plugin_api::WritePrecondition::Match(version.to_string()))
                .unwrap_or(turbovault_plugin_api::WritePrecondition::CreateOnly);
            let vault = self.vault.active_vault().await?;
            let receipt = self
                .vault
                .write_note(
                    turbovault_plugin_api::WriteNoteRequest::new(
                        &vault.name,
                        path,
                        content,
                        precondition,
                    )
                    .with_commit_message(format!("contract plugin creates {path}"))
                    .with_provenance(
                        turbovault_plugin_api::WriteProvenance::new("contract-test")
                            .with_correlation_id(context.request_id),
                    ),
                )
                .await?;
            let snapshot = self.vault.read_note(&vault.name, path).await?;
            let notes = self.vault.list_notes(&vault.name).await?;
            let config = match arguments
                .get("config_path")
                .and_then(serde_json::Value::as_str)
            {
                Some(config_path) => self
                    .vault
                    .read_config(&vault.name, config_path)
                    .await
                    .map(|bytes| bytes.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))?,
                None => None,
            };
            turbovault_plugin_api::json_result(&serde_json::json!({
                "vault": vault,
                "receipt": receipt,
                "snapshot": snapshot,
                "notes": notes,
                "config": config,
            }))
            .map_err(|error| PluginError::internal(error.to_string()))
        }
    }

    #[cfg(feature = "plugin-api")]
    #[tokio::test]
    async fn plugin_tools_are_namespaced_and_use_the_curated_vault_api() {
        use turbovault_core::VaultConfig;
        use turbovault_plugin_api::{EventAttribution, HookEvent};

        let temp = tempfile::TempDir::new().expect("temp vault");
        let server = ObsidianMcpServer::new_with_plugins(vec![Arc::new(ContractPlugin)])
            .expect("plugin composition");
        let config = VaultConfig::builder("plugin-test", temp.path())
            .build()
            .expect("vault config");
        server
            .multi_vault()
            .add_vault(config)
            .await
            .expect("register vault");
        server
            .multi_vault()
            .set_active_vault("plugin-test")
            .await
            .expect("select vault");

        let advertised = server.catalog();
        assert_eq!(advertised.len(), 53);
        assert!(
            advertised
                .iter()
                .any(|tool| tool.name == "contract_round_trip")
        );
        assert!(!advertised.iter().any(|tool| tool.name == "round_trip"));
        let description = server
            .server_info()
            .description
            .expect("enabled plugins should be described during MCP initialization");
        assert!(description.contains("contract"));
        assert!(description.contains("<plugin_id>_<local_tool>"));

        let mut events = server.hook_bus().subscribe().expect("hook subscription");
        let ctx = test_context_with_id("plugin-request");
        let result = call(
            &server,
            "contract_round_trip",
            serde_json::json!({"path": "plugin.md", "content": "# Plugin"}),
            &ctx,
        )
        .await
        .expect("namespaced plugin call");
        let result = structured(result);
        let initial_version = result["receipt"]["version"]
            .as_str()
            .expect("initial version")
            .to_string();
        assert_eq!(result["vault"]["name"], "plugin-test");
        assert_eq!(result["snapshot"]["content"], "# Plugin");
        assert_eq!(result["receipt"]["version"], result["snapshot"]["version"]);
        assert_eq!(result["notes"], serde_json::json!(["plugin.md"]));

        let event = events.recv().await.expect("plugin write event");
        assert_eq!(event.vault, "plugin-test");
        assert_eq!(
            event.event,
            HookEvent::FileCreated {
                path: "plugin.md".to_string()
            }
        );
        assert!(matches!(
            event.attribution,
            EventAttribution::Attributed(turbovault_plugin_api::WriteProvenance {
                source,
                correlation_id: Some(id),
                ..
            }) if source == "contract-test" && id == "plugin-request"
        ));

        let error = call(&server, "round_trip", serde_json::json!({}), &ctx)
            .await
            .expect_err("unprefixed plugin tool must not be public");
        assert!(
            matches!(error.kind(), turbomcp::McpErrorKind::ToolNotFound(_)),
            "{error}"
        );

        let conflict = call(
            &server,
            "contract_round_trip",
            serde_json::json!({"path": "plugin.md", "content": "# Overwrite"}),
            &ctx,
        )
        .await
        .expect("a plugin's failure is its tool result");
        // A conflict asks the caller to retry with different arguments, the
        // same invalid-params kind a stale expected_hash gets from the vault's
        // own tools.
        assert!(
            conflict.is_error,
            "create-only write must refuse overwrites"
        );
        assert_eq!(conflict.meta["io.turbomcp/errorKind"], "invalid_params");

        let updated = call(
            &server,
            "contract_round_trip",
            serde_json::json!({
                "path": "plugin.md",
                "content": "# Updated",
                "expected_version": initial_version.clone(),
            }),
            &ctx,
        )
        .await
        .expect("matching CAS write");
        let updated = structured(updated);
        assert_eq!(updated["snapshot"]["content"], "# Updated");
        assert_ne!(updated["receipt"]["version"], result["receipt"]["version"]);
        let modified = events.recv().await.expect("plugin update event");
        assert!(matches!(
            modified.event,
            HookEvent::FileModified { ref path } if path == "plugin.md"
        ));

        let stale = call(
            &server,
            "contract_round_trip",
            serde_json::json!({
                "path": "plugin.md",
                "content": "# Stale",
                "expected_version": initial_version,
            }),
            &ctx,
        )
        .await
        .expect("a plugin's failure is its tool result");
        assert!(stale.is_error, "stale CAS write must fail");
        assert_eq!(stale.meta["io.turbomcp/errorKind"], "invalid_params");
    }

    #[cfg(feature = "plugin-api")]
    #[test]
    fn duplicate_plugin_namespaces_are_rejected_before_serving() {
        let error = ObsidianMcpServer::new_with_plugins(vec![
            Arc::new(ContractPlugin),
            Arc::new(ContractPlugin),
        ])
        .err()
        .expect("duplicate namespace must fail");
        assert!(
            error.to_string().contains("contract_round_trip")
                || error.to_string().contains("duplicate prefix"),
            "unexpected error: {error}"
        );
    }

    #[cfg(feature = "plugin-api")]
    #[test]
    fn final_namespaced_tool_names_must_conform_to_mcp_sep_986() {
        let error = ObsidianMcpServer::new_with_plugins(vec![Arc::new(OversizedNamespacePlugin)])
            .err()
            .expect("oversized public name must fail");
        assert!(
            error.to_string().contains("invalid public name"),
            "unexpected error: {error}"
        );
    }

    /// Rebuild `value` with every object's keys in sorted order.
    ///
    /// `ToolInputSchema::extra_keywords` is a `HashMap` serialized with
    /// `#[serde(flatten)]`, so its keys come out in the map's iteration order,
    /// which std randomizes per process. With one extra keyword that was
    /// invisible; a schema carrying both `$schema` and a hoisted `$defs` makes
    /// the byte comparison below fail on roughly two runs in three. Sorting
    /// gives the fixture one spelling regardless of how the map iterated.
    fn canonical_json(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut sorted: Vec<_> = map.iter().collect();
                sorted.sort_by_key(|(key, _)| *key);
                Value::Object(
                    sorted
                        .into_iter()
                        .map(|(k, v)| (k.clone(), canonical_json(v)))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(items.iter().map(canonical_json).collect()),
            other => other.clone(),
        }
    }

    /// Every `#/$defs/...` pointer a tool emits has to resolve against that
    /// tool's own schema root, and no subschema may carry `$defs` or declare a
    /// dialect.
    ///
    /// `turbomcp-macros` builds the schema per parameter and nests each
    /// parameter's whole root document under `properties`, which strands the
    /// definitions one level below the pointers that reference them
    /// (Epistates/turbovault#51). A strict consumer then rejects the tool:
    /// llama.cpp's `llama-server` fails the entire request with HTTP 400,
    /// taking every other tool down with it.
    ///
    /// Asserted as a property rather than against the fixture, so it holds for
    /// a tool nobody has added yet and for any parameter shape schemars
    /// decides to generate a definition for.
    #[test]
    fn every_tool_schema_resolves_its_own_defs() {
        let server = ObsidianMcpServer::new().expect("provider composition");

        fn pointers(value: &Value, into: &mut Vec<String>) {
            match value {
                Value::Object(map) => {
                    for (key, nested) in map {
                        if key == "$ref"
                            && let Some(target) = nested.as_str()
                            && let Some(name) = target.strip_prefix("#/$defs/")
                        {
                            into.push(name.to_string());
                        }
                        pointers(nested, into);
                    }
                }
                Value::Array(items) => items.iter().for_each(|item| pointers(item, into)),
                _ => {}
            }
        }

        fn nested_root_keywords(value: &Value, found: &mut Vec<&'static str>) {
            if let Value::Object(map) = value {
                if map.contains_key("$defs") {
                    found.push("$defs");
                }
                if map.contains_key("$schema") {
                    found.push("$schema");
                }
                map.values().for_each(|v| nested_root_keywords(v, found));
            } else if let Value::Array(items) = value {
                items.iter().for_each(|v| nested_root_keywords(v, found));
            }
        }

        for tool in server.catalog() {
            let name = &tool.name;
            let defined: Vec<String> = tool
                .input_schema
                .get("$defs")
                .and_then(Value::as_object)
                .map(|defs| defs.keys().cloned().collect())
                .unwrap_or_default();

            let mut referenced = Vec::new();
            if let Some(properties) = tool.input_schema.get("properties") {
                pointers(properties, &mut referenced);
            }
            for target in &referenced {
                assert!(
                    defined.contains(target),
                    "{name}: $ref #/$defs/{target} does not resolve; root defines {defined:?}"
                );
            }

            // The properties are subschemas, so neither keyword belongs there.
            let mut stray = Vec::new();
            if let Some(properties) = tool.input_schema.get("properties") {
                nested_root_keywords(properties, &mut stray);
            }
            assert!(
                stray.is_empty(),
                "{name}: root-only keywords {stray:?} found inside properties"
            );
        }
    }

    /// The catalog as a 2025-11-25 client receives it on the wire.
    #[tokio::test]
    async fn tools_list_is_byte_for_byte_equivalent_to_the_pre_split_catalog() {
        let server = ObsidianMcpServer::new().expect("provider composition");
        let expected = include_str!("providers/tool_catalog.json").trim_end();
        let listed = client_of(&server)
            .await
            .request("tools/list", serde_json::Map::new())
            .await
            .expect("tools/list");
        let actual = serde_json::to_string_pretty(&canonical_json(&listed["tools"]))
            .expect("serialize tool catalog");

        assert_eq!(server.catalog().len(), 52, "public tool count changed");
        // The fixture is a deliberate tripwire on the public tool surface, so a
        // real change to a tool signature has to be re-blessed on purpose:
        // `UPDATE_TOOL_CATALOG=1 cargo test -p turbovault --lib`. Without this
        // the only way to accept an intended change was to hand-edit ~5k lines
        // of generated JSON.
        if actual != expected && std::env::var_os("UPDATE_TOOL_CATALOG").is_some() {
            let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src/tools/providers/tool_catalog.json");
            std::fs::write(&fixture, format!("{actual}\n")).expect("rewrite tool catalog fixture");
            panic!(
                "tool catalog fixture rewritten at {fixture:?}; re-run without UPDATE_TOOL_CATALOG"
            );
        }
        if actual != expected {
            let actual_bytes = actual.as_bytes();
            let expected_bytes = expected.as_bytes();
            let offset = actual_bytes
                .iter()
                .zip(expected_bytes)
                .position(|(left, right)| left != right)
                .unwrap_or_else(|| actual_bytes.len().min(expected_bytes.len()));
            let start = offset.saturating_sub(120);
            let actual_end = (offset + 240).min(actual_bytes.len());
            let expected_end = (offset + 240).min(expected_bytes.len());
            panic!(
                "public tool catalog changed at byte {offset}\nexpected near mismatch:\n{}\nactual near mismatch:\n{}",
                String::from_utf8_lossy(&expected_bytes[start..expected_end]),
                String::from_utf8_lossy(&actual_bytes[start..actual_end]),
            );
        }
        assert_eq!(server.tool_index.len(), 52);
        assert!(
            server.server_info().description.is_none(),
            "default server must not inject plugin guidance"
        );
        // The version on the wire is derived from the crate, not from the
        // `version = "..."` literal each provider passes to `#[turbomcp::server]`.
        // Those literals are overridden by this impl and never reach a client,
        // so they drift at every release without anyone noticing. This pins the
        // one that matters, and fails if someone "fixes" the drift by
        // hardcoding it here instead.
        assert_eq!(
            server.server_info().version,
            env!("CARGO_PKG_VERSION"),
            "served version must track the crate version"
        );
        #[cfg(feature = "plugin-api")]
        for tool in server.catalog() {
            validate_mcp_tool_name(&tool.name).expect("core tool name must conform to MCP SEP-986");
        }
    }

    /// The instructions go in front of a model before it has seen any tool,
    /// and on a client that loads tools on demand they may be all it sees.
    /// So they must be there, short enough that no client cuts them, and
    /// name only tools every client is shown.
    #[test]
    fn instructions_are_short_and_name_only_listed_tools() {
        let server = ObsidianMcpServer::new().expect("provider composition");
        let instructions = server
            .instructions()
            .expect("the server sends instructions");
        assert!(
            instructions.len() < 2_500,
            "instructions are {} bytes; clients cut long ones",
            instructions.len()
        );
        assert!(!instructions.contains('\u{2014}'));

        let listed: Vec<&str> = server
            .tool_index
            .keys()
            .map(String::as_str)
            .filter(|name| !crate::tool_visibility::ADVANCED_TOOLS.contains(name))
            .collect();
        let named: Vec<&str> = instructions
            .split(|c: char| !(c.is_ascii_lowercase() || c == '_'))
            .filter(|word| word.contains('_'))
            .collect();
        assert!(named.contains(&"get_vault_context"), "{named:?}");
        for name in named {
            // `expected_hash` is a parameter, the one word with an
            // underscore that isn't a tool.
            if name == "expected_hash" {
                continue;
            }
            assert!(
                listed.contains(&name),
                "instructions name `{name}`, which the default tool list doesn't show"
            );
        }
    }

    #[tokio::test]
    async fn resources_keep_their_public_uris_and_route_through_content_provider() {
        let server = ObsidianMcpServer::new().expect("provider composition");
        let resources = listed_resources(&server).await;
        let ctx = test_context();

        assert_eq!(
            resources
                .iter()
                .map(|resource| resource.uri.as_str())
                .collect::<Vec<_>>(),
            [
                "obsidian://syntax/complete-guide",
                "obsidian://syntax/quick-ref",
                "obsidian://examples/sample-note",
            ]
        );

        for resource in resources {
            let result = read(&server, &resource.uri, &ctx)
                .await
                .expect("composed resource");
            assert!(
                !result.contents.is_empty(),
                "empty resource: {}",
                resource.uri
            );
        }
    }

    /// Advertised capabilities are promises. The tool and prompt catalogs are
    /// fixed at assembly, so claiming `listChanged` for them would tell a
    /// client to stop re-listing and wait for a message that never arrives.
    /// Notes are resources that change, and subscribers and listers are told.
    #[tokio::test]
    async fn composed_capabilities_promise_only_what_is_implemented() {
        let server = ObsidianMcpServer::new().expect("provider composition");
        let client = client_of(&server).await;
        let capabilities = client.server_capabilities();

        assert!(
            !capabilities
                .tools
                .as_ref()
                .expect("tools capability")
                .list_changed
        );
        let resources = capabilities
            .resources
            .as_ref()
            .expect("resources capability");
        assert!(resources.list_changed);
        assert!(resources.subscribe);
        assert!(
            !capabilities
                .prompts
                .as_ref()
                .expect("prompts capability")
                .list_changed
        );
        assert!(
            capabilities.completions,
            "prompt arguments and the note template complete"
        );
    }

    #[tokio::test]
    async fn every_advertised_tool_routes_past_the_flat_facade() {
        let server = ObsidianMcpServer::new().expect("provider composition");
        let ctx = test_context();

        for tool in server.catalog() {
            if let Err(error) = call(&server, &tool.name, serde_json::json!({}), &ctx).await {
                // By kind, not code: since TurboMCP 3.5 an unknown tool is
                // `-32602`, which the empty arguments here can also produce.
                assert!(
                    !matches!(error.kind(), turbomcp::McpErrorKind::ToolNotFound(_)),
                    "advertised tool was not routable: {}",
                    tool.name
                );
            }
        }
    }

    #[tokio::test]
    async fn internal_composite_names_are_not_part_of_the_public_api() {
        let server = ObsidianMcpServer::new().expect("provider composition");
        let ctx = test_context();

        let tool_error = call(
            &server,
            "files_read_note",
            serde_json::json!({"path": "x.md"}),
            &ctx,
        )
        .await
        .expect_err("internal tool route must stay private");
        assert!(
            matches!(tool_error.kind(), turbomcp::McpErrorKind::ToolNotFound(_)),
            "{tool_error}"
        );

        let resource_error = read(&server, "content://obsidian://syntax/quick-ref", &ctx)
            .await
            .expect_err("internal resource route must stay private");
        assert!(
            matches!(
                resource_error.kind(),
                turbomcp::McpErrorKind::ResourceNotFound(_)
            ),
            "{resource_error}"
        );
    }

    #[tokio::test]
    async fn providers_share_vault_file_graph_search_and_audit_state() {
        let temp = tempfile::TempDir::new().expect("temp vault");
        let server = ObsidianMcpServer::new().expect("provider composition");
        let ctx = test_context();

        call(
            &server,
            "add_vault",
            serde_json::json!({
                "name": "shared",
                "path": temp.path().to_string_lossy(),
            }),
            &ctx,
        )
        .await
        .expect("vault provider should register the vault");

        call(
            &server,
            "write_note",
            serde_json::json!({
                "path": "target.md",
                "content": "# Target",
            }),
            &ctx,
        )
        .await
        .expect("file provider should create the link target");

        call(
            &server,
            "write_note",
            serde_json::json!({
                "path": "shared.md",
                "content": "# SharedProviderMarker\n\n[[target]]",
            }),
            &ctx,
        )
        .await
        .expect("file provider should use the registered vault");

        let search = structured(
            call(
                &server,
                "search",
                serde_json::json!({"query": "SharedProviderMarker"}),
                &ctx,
            )
            .await
            .expect("discovery provider should see the written note"),
        );
        assert_eq!(search["count"], 1);

        let links = structured(
            call(
                &server,
                "get_links",
                serde_json::json!({"path": "shared.md", "direction": "outgoing"}),
                &ctx,
            )
            .await
            .expect("graph provider should see the written note"),
        );
        let forward_links = links["data"].as_array().expect("forward-link array");
        assert_eq!(forward_links.len(), 1);
        assert!(
            forward_links[0]
                .as_str()
                .expect("forward-link path")
                .ends_with("target.md")
        );

        let context = structured(
            call(&server, "get_vault_context", serde_json::json!({}), &ctx)
                .await
                .expect("context provider should see the registered vault"),
        );
        assert_eq!(context["vault"], "shared");

        let audit = structured(
            call(
                &server,
                "audit_log",
                serde_json::json!({"summary": true}),
                &ctx,
            )
            .await
            .expect("audit provider should share runtime vault state"),
        );
        assert!(
            audit["data"]["total_operations"]
                .as_u64()
                .expect("audit operation count")
                >= 2
        );
    }
}
