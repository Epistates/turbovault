//! TurboVault command-line parsing and runtime orchestration.

use crate::ObsidianMcpServer;
use crate::tool_visibility::{
    ToolVisibilityOverrides, ToolVisibilitySettings, TurboVaultConfigFile, default_config_path,
};
use clap::Parser;
use std::path::PathBuf;
use turbomcp::telemetry::TelemetryConfig;
use turbomcp::{McpServerExt, ProtocolConfig};
use turbovault_core::ConfigProfile;
use turbovault_core::config::{VaultGitConfig, WriteBackend};
use turbovault_tools::{
    OutputFormat, VaultLifecycleTools, VaultRootPolicy, direct_over_git_repo_warning,
};

use crate::security::{AuthMode, RateLimitSettings, SecuritySettings};

/// TurboVault Server - AI-powered vault management
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
pub struct Args {
    /// Path to the Obsidian vault directory
    #[arg(short, long, env = "OBSIDIAN_VAULT_PATH")]
    vault: Option<PathBuf>,

    /// Write backend for the --vault shorthand: `direct` (default) or `git`
    /// (turbovault-kdq). Vaults registered from --config carry their own
    /// `write_backend` key and ignore this.
    #[arg(long, env = "TURBOVAULT_VAULT_WRITE_BACKEND")]
    vault_write_backend: Option<WriteBackend>,

    /// Settings for the --vault shorthand's selected write backend, as JSON
    /// (e.g. '{"branch":"main","require_commit_message":true}'). Only the git
    /// backend has any, so this requires --vault-write-backend git.
    #[arg(long, env = "TURBOVAULT_VAULT_BACKEND_OPTS")]
    vault_backend_opts: Option<String>,

    /// Configuration profile: development, production, read-only,
    /// high-performance, minimal, multi-vault or collaboration. Sets the log
    /// level (RUST_LOG overrides it) and the settings every vault starts from;
    /// read-only (or readonly) also refuses every mutating tool.
    #[arg(
        short,
        long,
        default_value = "development",
        env = "TURBOVAULT_PROFILE",
        value_parser = parse_profile
    )]
    profile: ConfigProfile,

    /// Transport mode (stdio, http, websocket, tcp, unix)
    #[arg(short, long, default_value = "stdio", env = "TURBOVAULT_TRANSPORT")]
    transport: String,

    /// Host/interface to bind for network transports (http, websocket, tcp)
    #[arg(long, default_value = "127.0.0.1", env = "TURBOVAULT_HOST")]
    host: String,

    /// Port to bind for network transports (http, websocket, tcp)
    #[arg(long, default_value = "3000", env = "TURBOVAULT_PORT")]
    port: u16,

    /// Socket path for the unix transport. Defaults to `turbovault.sock` in
    /// a private (0700) directory under `$XDG_RUNTIME_DIR`, or under
    /// `~/.turbovault/run` without one.
    #[arg(long, env = "TURBOVAULT_SOCKET_PATH")]
    socket_path: Option<String>,

    /// Comma-separated directories `add_vault` may
    /// register vaults inside. Without it, runtime registration accepts any
    /// directory on stdio and none on a network transport. The home
    /// directory, its hidden and application-data directories, and system
    /// directories are refused either way. Overrides
    /// `security.allowed_vault_roots` in the config file.
    #[arg(long, value_delimiter = ',', env = "TURBOVAULT_ALLOWED_VAULT_ROOTS")]
    allowed_vault_roots: Vec<PathBuf>,

    /// HTTP authentication: `none`, `bearer` (shared secret tokens from
    /// --auth-token-file or TURBOVAULT_AUTH_TOKEN) or `jwt` (tokens from an
    /// OAuth authorization server). Required to listen beyond loopback.
    #[arg(long, value_enum, env = "TURBOVAULT_AUTH_MODE")]
    auth_mode: Option<AuthMode>,

    /// `bearer` mode: file of accepted tokens, one per line, each at least
    /// 32 characters.
    #[arg(long, env = "TURBOVAULT_AUTH_TOKEN_FILE")]
    auth_token_file: Option<PathBuf>,

    /// This server's canonical URL, which tokens must be issued for.
    /// Defaults to `http://<host>:<port>/mcp`.
    #[arg(long, env = "TURBOVAULT_AUTH_RESOURCE")]
    auth_resource: Option<String>,

    /// `jwt` mode: the expected token issuer.
    #[arg(long, env = "TURBOVAULT_AUTH_ISSUER")]
    auth_issuer: Option<String>,

    /// `jwt` mode: URL of the issuer's signing keys (JWKS).
    #[arg(long, env = "TURBOVAULT_AUTH_JWKS_URI")]
    auth_jwks_uri: Option<String>,

    /// `jwt` mode: the expected audience. Defaults to --auth-resource.
    #[arg(long, env = "TURBOVAULT_AUTH_AUDIENCE")]
    auth_audience: Option<String>,

    /// `jwt` mode: comma-separated scopes every token must carry.
    #[arg(long, value_delimiter = ',', env = "TURBOVAULT_AUTH_REQUIRED_SCOPES")]
    auth_required_scopes: Vec<String>,

    /// Comma-separated authorization servers to advertise in the protected
    /// resource metadata. Defaults to the JWT issuer.
    #[arg(
        long,
        value_delimiter = ',',
        env = "TURBOVAULT_AUTH_AUTHORIZATION_SERVERS"
    )]
    auth_authorization_servers: Vec<String>,

    /// HTTP requests each client may make per --rate-limit-window-secs. `0`
    /// turns rate limiting off. Defaults to off on loopback and 600 a minute
    /// otherwise.
    #[arg(long, env = "TURBOVAULT_RATE_LIMIT")]
    rate_limit: Option<u32>,

    /// Rate limit window in seconds (default 60).
    #[arg(long, env = "TURBOVAULT_RATE_LIMIT_WINDOW_SECS")]
    rate_limit_window_secs: Option<u64>,

    /// Comma-separated browser origins the HTTP and WebSocket transports
    /// accept. HTTP also accepts any localhost origin; WebSocket, which a
    /// page can read replies from, accepts only these.
    #[arg(long, value_delimiter = ',', env = "TURBOVAULT_ALLOWED_ORIGINS")]
    allowed_origins: Vec<String>,

    /// Comma-separated reverse proxy addresses or CIDRs whose forwarded
    /// client address headers are trusted, for per-client rate limiting.
    #[arg(long, value_delimiter = ',', env = "TURBOVAULT_TRUSTED_PROXIES")]
    trusted_proxies: Vec<String>,

    /// Export traces over OTLP to this collector endpoint, such as
    /// `http://localhost:4317`. Off unless set.
    #[arg(long, env = "OTEL_EXPORTER_OTLP_ENDPOINT")]
    otlp_endpoint: Option<String>,

    /// The service name traces and metrics are reported under.
    #[arg(long, default_value = "turbovault", env = "OTEL_SERVICE_NAME")]
    service_name: String,

    /// Serve Prometheus metrics on this port, on 127.0.0.1 only. Off unless
    /// set.
    #[arg(long, env = "TURBOVAULT_METRICS_PORT")]
    metrics_port: Option<u16>,

    /// Don't ask the user before delete_note, a move_note that replaces a
    /// note, a forced rollback_note, a batch_execute that does either, or
    /// add_vault. By default TurboVault asks through the client when the
    /// client supports elicitation.
    #[arg(
        long,
        env = "TURBOVAULT_NO_CONFIRM_DESTRUCTIVE",
        action = clap::ArgAction::SetTrue
    )]
    no_confirm_destructive: bool,

    /// Listen beyond loopback without authentication. Only for deployments
    /// that authenticate in front of TurboVault.
    #[arg(
        long,
        env = "TURBOVAULT_ALLOW_UNAUTHENTICATED_NETWORK",
        action = clap::ArgAction::SetTrue
    )]
    allow_unauthenticated_network: bool,

    /// Output format for non-STDIO transports (json, human, text)
    /// Note: STDIO transport always uses JSON per MCP protocol specification
    #[arg(long, default_value = "json", env = "TURBOVAULT_OUTPUT_FORMAT")]
    output_format: String,

    /// Initialize vault on startup (scan and build graph)
    #[arg(long, action = clap::ArgAction::SetTrue)]
    init: bool,

    /// TurboVault YAML config path. Reads the `tool_visibility` section if present.
    #[arg(long, env = "TURBOVAULT_CONFIG")]
    config: Option<PathBuf>,

    /// Comma-separated exact tool names to expose. If set, only these tools are listed/callable.
    #[arg(long, value_delimiter = ',', env = "TURBOVAULT_ALLOWED_TOOLS")]
    allowed_tools: Vec<String>,

    /// Comma-separated exact tool names to hide from tools/list while keeping direct calls allowed.
    #[arg(long, value_delimiter = ',', env = "TURBOVAULT_HIDDEN_TOOLS")]
    hidden_tools: Vec<String>,

    /// Comma-separated exact tool names to remove from tools/list and reject on direct calls.
    #[arg(long, value_delimiter = ',', env = "TURBOVAULT_DISABLED_TOOLS")]
    disabled_tools: Vec<String>,

    /// Comma-separated tags: every tool carrying any of these tags is disabled.
    #[arg(long, value_delimiter = ',', env = "TURBOVAULT_DISABLED_TAGS")]
    disabled_tags: Vec<String>,

    /// Comma-separated tags: tools carrying them are hidden from tools/list
    /// but still callable by name.
    /// NOTE: no-op until turbomcp hide_tags() is available; a warning is logged at startup.
    #[arg(long, value_delimiter = ',', env = "TURBOVAULT_HIDDEN_TAGS")]
    hidden_tags: Vec<String>,

    /// Hide all tools not annotated as read-only by TurboMCP.
    #[arg(
        long,
        env = "TURBOVAULT_REQUIRE_READ_ONLY_TOOLS",
        action = clap::ArgAction::SetTrue
    )]
    require_read_only_tools: bool,

    /// List the advanced tools as well as the core set. They are callable by
    /// name either way; this only puts them in tools/list.
    #[arg(
        long,
        env = "TURBOVAULT_SHOW_ADVANCED_TOOLS",
        action = clap::ArgAction::SetTrue
    )]
    show_advanced_tools: bool,

    /// Comma-separated compiled-in plugins to enable, by ID (e.g.
    /// `vector_search`). None are enabled unless named here, so a binary
    /// built with every plugin behaves like one built with none by default.
    #[arg(long, value_delimiter = ',', env = "TURBOVAULT_PLUGINS")]
    plugins: Vec<String>,
}

/// Parse process arguments and run the CLI.
pub async fn run_from_env() -> Result<(), Box<dyn std::error::Error>> {
    run(Args::parse()).await
}

/// The compiled-in plugins to mount: those this binary was built with that
/// `--plugins` names. A plugin compiled in but not named stays unmounted, and
/// naming one this binary doesn't have stops startup rather than being
/// ignored.
#[cfg(feature = "plugin-api")]
fn compiled_in_plugins(
    enabled: &[String],
) -> Result<Vec<std::sync::Arc<dyn turbovault_plugin_api::Plugin>>, String> {
    let available = available_plugins();
    let ids: Vec<String> = available.iter().map(|p| p.descriptor().id).collect();
    if let Some(unknown) = enabled.iter().find(|name| !ids.contains(name)) {
        return Err(unknown_plugin_error(unknown, &ids));
    }
    Ok(available
        .into_iter()
        .filter(|plugin| enabled.contains(&plugin.descriptor().id))
        .collect())
}

fn unknown_plugin_error(name: &str, available: &[String]) -> String {
    if available.is_empty() {
        format!("unknown plugin '{name}': this binary was built without any plugins")
    } else {
        format!(
            "unknown plugin '{name}': this binary has {}",
            available.join(", ")
        )
    }
}

/// Every plugin this binary was built with, based on which plugin Cargo
/// features are on. Each plugin feature is default-off and responsible for
/// pushing its own factory here; `plugin-api` compiled in on its own, with no
/// individual plugin feature, has none. See
/// `mounts_no_plugins_without_a_plugin_feature` below.
#[cfg(feature = "plugin-api")]
#[allow(
    clippy::vec_init_then_push,
    reason = "each plugin feature conditionally pushes its own entry; with none enabled this \
              is legitimately Vec::new() and nothing else, which vec![] cannot express"
)]
fn available_plugins() -> Vec<std::sync::Arc<dyn turbovault_plugin_api::Plugin>> {
    #[allow(unused_mut)]
    let mut plugins: Vec<std::sync::Arc<dyn turbovault_plugin_api::Plugin>> = Vec::new();
    #[cfg(feature = "vector-search")]
    plugins.push(std::sync::Arc::new(
        turbovault_plugin_vector::VectorSearchPlugin::new(),
    ));
    plugins
}

/// Run TurboVault using already-parsed CLI arguments.
pub async fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let tool_visibility = load_tool_visibility(&args).await?;

    // Validate output format (unless STDIO transport, which always uses JSON)
    let output_format = resolve_output_format(&args)?;
    validate_transport(&args.transport)?;
    let security = load_security_settings(&args).await?;
    security.check_exposure(&args.transport, &args.host)?;
    let root_policy = security.vault_root_policy(&args.transport)?;

    // One tracing subscriber for every transport and format, so `tracing`
    // events and `log` records (bridged by tracing-log) both reach it. STDIO
    // must log JSON to stderr: stdout is the MCP channel. Network transports
    // log to stdout, as JSON or human-readable per --output-format.
    let mut telemetry = TelemetryConfig::builder()
        .service_name(&args.service_name)
        .service_version(env!("CARGO_PKG_VERSION"))
        .log_level(args.profile.log_filter())
        .json_logs(args.transport == "stdio" || output_format == OutputFormat::Json)
        .stderr_output(args.transport == "stdio");
    // Traces leave the process only when an endpoint is named, and metrics
    // are served only when a port is, on loopback.
    if let Some(endpoint) = &args.otlp_endpoint {
        telemetry = telemetry.otlp_endpoint(endpoint);
    }
    if let Some(port) = args.metrics_port {
        telemetry = telemetry.prometheus_port(port);
    }
    let _observability_guard = telemetry.build().init()?;
    if let Some(endpoint) = &args.otlp_endpoint {
        tracing::info!("Exporting traces over OTLP to {endpoint}");
    }
    if let Some(port) = args.metrics_port {
        tracing::info!("Serving Prometheus metrics on http://127.0.0.1:{port}/metrics");
    }

    tracing::info!("Turbo Vault MCP Server v{}", env!("CARGO_PKG_VERSION"));
    tracing::info!("Profile: {}", args.profile);
    tracing::info!(
        "Transport: {} | Log format: {:?}",
        args.transport,
        output_format
    );

    // Create vault-agnostic server instance (no vault required at startup)
    let base_config = args.profile.create_config();
    #[cfg(feature = "plugin-api")]
    let server = ObsidianMcpServer::with_config_and_plugins(
        base_config,
        compiled_in_plugins(&args.plugins)?,
    )
    .map_err(|e| format!("Failed to create MCP server: {}", e))?;
    #[cfg(not(feature = "plugin-api"))]
    let server = {
        if let Some(name) = args.plugins.first() {
            return Err(unknown_plugin_error(name, &[]).into());
        }
        ObsidianMcpServer::with_config(base_config)
            .map_err(|e| format!("Failed to create MCP server: {}", e))?
    };

    tracing::info!("MCP Server created (vault-agnostic mode)");
    match root_policy.roots() {
        Some(roots) => tracing::info!("Runtime vault registration is limited to {roots:?}"),
        None if root_policy.allows_registration() => {}
        None => tracing::info!(
            "Runtime vault registration is off on the {} transport; set \
             --allowed-vault-roots to allow it",
            args.transport
        ),
    }
    server.set_vault_root_policy(root_policy.clone());
    server.set_confirm_destructive(!args.no_confirm_destructive);

    // The registry of vaults added at runtime, kept per project, so a new
    // process per conversation remembers them.
    if let Err(e) = server.init_cache().await {
        tracing::warn!(
            "Failed to initialize the vault registry: {}. Vaults added at runtime won't be \
             remembered.",
            e
        );
    }
    let configured = configured_vaults(&args).await?;
    let (saved, remembered_active) = match server.load_saved_vaults().await {
        Some(Ok(saved)) => saved,
        Some(Err(error)) => {
            tracing::warn!("Couldn't read the vault registry: {error}. Starting without it.");
            (Vec::new(), String::new())
        }
        None => (Vec::new(), String::new()),
    };
    register_vaults(&server, configured, saved, &remembered_active, &root_policy).await?;
    if server.multi_vault().vault_count().await == 0 {
        tracing::info!("No vault is registered. Use the add_vault tool to register one.");
    }

    if args.init {
        tracing::info!("Scanning registered vaults and building derived indexes...");
        server.initialize_registered_vaults().await?;
    }
    server.log_orphan_fanouts_warnings().await;
    // After vault registration so a plugin's first reconciliation pass sees
    // the vaults it is meant to index, and before serving so no tool call
    // arrives at a plugin whose worker has not started.
    server.start_plugins().await?;

    // Cleanup must run on BOTH exit paths: a termination signal (the common
    // case for network transports and for a client killing the process) and a
    // normal `serve()` return (stdio, when the client closes stdin). The signal
    // task owns its own clone because `server` is consumed by the visibility
    // layer below.
    spawn_shutdown_signal_handler(server.clone());
    let shutdown_handle = server.clone();

    // Start server with multi-version protocol support.
    // Accepts both MCP 2025-06-18 and 2025-11-25 clients.
    tracing::info!("Starting TurboVault Server (multi-version MCP protocol)");
    if tool_visibility.has_rules() {
        tracing::info!(
            "Tool visibility configured: allowed={} hidden={} disabled={} \
             disabled_tags={} hidden_tags={} require_read_only={}",
            tool_visibility.allowed.len(),
            tool_visibility.hidden.len(),
            tool_visibility.disabled.len(),
            tool_visibility.disabled_tags.len(),
            tool_visibility.hidden_tags.len(),
            tool_visibility.require_read_only
        );
    }

    let server = tool_visibility.apply_to_server(server);
    // Results suggest only tools the client is shown.
    shutdown_handle.set_listed_tools(
        turbomcp::McpHandler::list_tools(&server)
            .into_iter()
            .map(|tool| tool.name),
    );

    match args.transport.as_str() {
        "stdio" => {
            tracing::info!("Running in STDIO mode for MCP protocol");
            server
                .builder()
                .with_protocol(ProtocolConfig::multi_version())
                .serve()
                .await?;
        }
        #[cfg(feature = "http")]
        "http" => {
            let addr = format!("{}:{}", args.host, args.port);
            tracing::info!("Running HTTP server on {}", addr);
            tracing::info!("Output format: {:?}", output_format);
            let config = crate::security::http_server_config(&security, &args.host, args.port)?;
            server
                .builder()
                .with_config(config)
                .transport(turbomcp::Transport::http(&addr))
                .serve()
                .await?;
        }
        #[cfg(feature = "websocket")]
        "websocket" => {
            let addr = format!("{}:{}", args.host, args.port);
            tracing::info!("Running WebSocket server on {}", addr);
            tracing::info!("Output format: {:?}", output_format);
            server
                .builder()
                .with_config(crate::security::websocket_server_config(&security))
                .transport(turbomcp::Transport::websocket(&addr))
                .serve()
                .await?;
        }
        #[cfg(feature = "tcp")]
        "tcp" => {
            let addr = format!("{}:{}", args.host, args.port);
            tracing::info!("Running TCP server on {}", addr);
            tracing::info!("Output format: {:?}", output_format);
            // TurboVault's own accept loop, which refuses a web page's
            // request before any of it is read as a message.
            let config = turbomcp_server::ServerConfig::builder()
                .protocol(ProtocolConfig::multi_version())
                .build();
            crate::tcp::serve(server, &addr, config).await?;
        }
        #[cfg(feature = "unix")]
        "unix" => {
            let socket_path = match args.socket_path.clone() {
                Some(path) => path,
                None => crate::security::default_socket_path()?
                    .to_string_lossy()
                    .into_owned(),
            };
            crate::security::warn_if_socket_dir_is_shared(std::path::Path::new(&socket_path));
            tracing::info!("Running Unix socket server on {}", socket_path);
            tracing::info!("Output format: {:?}", output_format);
            server
                .builder()
                .with_protocol(ProtocolConfig::multi_version())
                .transport(turbomcp::Transport::unix(&socket_path))
                .serve()
                .await?;
        }
        transport => {
            #[cfg(not(feature = "http"))]
            if transport == "http" {
                return Err("HTTP transport not enabled. Rebuild with --features http".into());
            }
            #[cfg(not(feature = "websocket"))]
            if transport == "websocket" {
                return Err(
                    "WebSocket transport not enabled. Rebuild with --features websocket".into(),
                );
            }
            #[cfg(not(feature = "tcp"))]
            if transport == "tcp" {
                return Err("TCP transport not enabled. Rebuild with --features tcp".into());
            }
            #[cfg(not(feature = "unix"))]
            if transport == "unix" {
                return Err(
                    "Unix socket transport not enabled. Rebuild with --features unix".into(),
                );
            }
            return Err(format!(
                "Unknown transport '{}'. Valid options: stdio{}{}{}{}",
                transport,
                if cfg!(feature = "http") { ", http" } else { "" },
                if cfg!(feature = "websocket") {
                    ", websocket"
                } else {
                    ""
                },
                if cfg!(feature = "tcp") { ", tcp" } else { "" },
                if cfg!(feature = "unix") { ", unix" } else { "" },
            )
            .into());
        }
    }

    shutdown_handle.shutdown().await;
    Ok(())
}

/// Run [`ObsidianMcpServer::shutdown`] when the process is asked to terminate,
/// then exit. Without this, plugin hook subscribers never observe the bus
/// closing. Open fanouts are kept either way; the startup scan reports them
/// as orphans on the next run.
fn spawn_shutdown_signal_handler(server: ObsidianMcpServer) {
    tokio::spawn(async move {
        wait_for_termination_signal().await;
        tracing::info!("Termination signal received; running graceful shutdown");
        server.shutdown().await;
        std::process::exit(0);
    });
}

#[cfg(unix)]
async fn wait_for_termination_signal() {
    use tokio::signal::unix::{SignalKind, signal};

    // A failure to install a handler must not take the server down; fall back
    // to interrupt-only so the process still cleans up on Ctrl-C.
    let mut terminate = match signal(SignalKind::terminate()) {
        Ok(stream) => stream,
        Err(error) => {
            tracing::warn!("Could not install SIGTERM handler: {error}");
            let _ = tokio::signal::ctrl_c().await;
            return;
        }
    };
    tokio::select! {
        _ = terminate.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}

#[cfg(not(unix))]
async fn wait_for_termination_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

async fn load_tool_visibility(
    args: &Args,
) -> Result<ToolVisibilitySettings, Box<dyn std::error::Error>> {
    let default_path = default_config_path();
    load_tool_visibility_with_default(args, default_path.as_deref()).await
}

/// The config file `--config` names, or the default one when it exists.
fn config_file_path(args: &Args) -> Option<PathBuf> {
    args.config
        .clone()
        .or_else(|| default_config_path().filter(|path| path.exists()))
}

/// The vaults the operator configured: the config file's, in its order, then
/// `--vault` as `default`, which takes the place of a config file vault of
/// that name.
async fn configured_vaults(
    args: &Args,
) -> Result<Vec<turbovault_core::VaultConfig>, Box<dyn std::error::Error>> {
    let mut vaults: Vec<turbovault_core::VaultConfig> = Vec::new();
    if let Some(path) = config_file_path(args) {
        let config = TurboVaultConfigFile::load(&path).await?;
        for mut vault in config.vaults {
            if vaults.iter().any(|known| known.name == vault.name) {
                return Err(format!(
                    "the config file {} lists the vault '{}' more than once",
                    path.display(),
                    vault.name
                )
                .into());
            }
            vault.path = expand_vault_path(&vault.path)?;
            if !vault.path.is_dir() {
                return Err(format!(
                    "the config file {} gives vault '{}' a folder that {}: {}. Create the \
                     folder or correct the path; to make a new vault, leave it out of the config \
                     and call add_vault with create: true",
                    path.display(),
                    vault.name,
                    if vault.path.exists() {
                        "isn't a directory"
                    } else {
                        "does not exist"
                    },
                    vault.path.display()
                )
                .into());
            }
            // Every setting is checked now, not when the vault is first
            // opened, so a misspelled allowed_operations name can't leave a
            // vault meant to be locked down open until then.
            vault.validate().map_err(|error| {
                format!("the config file {} is invalid: {error}", path.display())
            })?;
            vaults.push(vault);
        }
    }
    if let Some(vault_path) = &args.vault {
        let vault_path = expand_vault_path(vault_path)?;
        if !vault_path.is_dir() {
            return Err(format!(
                "--vault names a folder that {}: {}. Create the folder or correct the path; to \
                 make a new vault, start without --vault and call add_vault with create: true",
                if vault_path.exists() {
                    "isn't a directory"
                } else {
                    "does not exist"
                },
                vault_path.display()
            )
            .into());
        }
        let write_backend = args.vault_write_backend.unwrap_or_default();
        let backend_opts = args
            .vault_backend_opts
            .as_deref()
            .map(serde_json::from_str::<VaultGitConfig>)
            .transpose()
            .map_err(|error| format!("Invalid --vault-backend-opts JSON: {error}"))?;
        // Through the same funnel the MCP tools use, so the shorthand cannot
        // drift on the backend selection, including the warning about a
        // direct vault over a Git repository and the refusal of backend
        // options for a backend that has none.
        let mut vault =
            VaultLifecycleTools::build_config("default", &vault_path, write_backend, backend_opts)
                .map_err(|error| format!("Failed to create vault config: {error}"))?;
        if let Some(index) = vaults.iter().position(|known| known.name == vault.name) {
            tracing::info!("--vault takes the place of the config file's vault 'default'");
            vaults.remove(index);
        }
        // The vault named on the command line is the one to start on, as a
        // flag overrides the config file: it is marked, and no other is.
        for other in vaults.iter_mut().filter(|other| other.is_default) {
            tracing::info!(
                "--vault is active at startup, not '{}', which the config file marks is_default",
                other.name
            );
            other.is_default = false;
        }
        vault.is_default = true;
        vaults.push(vault);
    }
    let marked: Vec<&str> = vaults
        .iter()
        .filter(|vault| vault.is_default)
        .map(|vault| vault.name.as_str())
        .collect();
    if marked.len() > 1 {
        return Err(format!(
            "only one vault may set is_default, but {} all do. Remove is_default from all but \
             the vault that should be active at startup",
            marked
                .iter()
                .map(|name| format!("'{name}'"))
                .collect::<Vec<_>>()
                .join(", ")
        )
        .into());
    }
    Ok(vaults)
}

/// Register the configured vaults, then the saved ones they don't name, and
/// choose the active vault: the configured vault marked `is_default` (the
/// `--vault` one, when given), else the one the registry remembers, if it's
/// still registered, else the first registered. What the operator configured
/// always wins over what an earlier session left behind.
///
/// A configured vault always takes the configured settings: a saved vault of
/// the same name, left by an earlier session, is not registered, so a changed
/// `--vault` folder or config file setting takes effect on the next start. A
/// saved vault is held to the same root policy a runtime registration is,
/// since a tool call most likely added it.
async fn register_vaults(
    server: &ObsidianMcpServer,
    configured: Vec<turbovault_core::VaultConfig>,
    saved: Vec<turbovault_core::VaultConfig>,
    remembered_active: &str,
    root_policy: &VaultRootPolicy,
) -> Result<(), Box<dyn std::error::Error>> {
    let vaults = server.multi_vault();
    let mut registered: Vec<String> = Vec::new();
    for vault in &configured {
        if vault.write_backend == WriteBackend::Git
            && !turbovault_tools::VaultRepo::is_git_repo(&vault.path)
        {
            return Err(format!(
                "vault '{}' selects write_backend=git but {} is not a Git repository",
                vault.name,
                vault.path.display()
            )
            .into());
        }
        // The inverse mismatch, direct over a Git repository, bypasses Git
        // silently rather than failing, so it warns and registers.
        if let Some(warning) = direct_over_git_repo_warning(vault) {
            tracing::warn!("{warning}");
        }
        tracing::info!(
            "Registering configured vault '{}' at {} with write_backend={}",
            vault.name,
            vault.path.display(),
            vault.write_backend.name()
        );
        vaults
            .add_vault(vault.clone())
            .await
            .map_err(|error| format!("Failed to add vault '{}': {error}", vault.name))?;
        registered.push(vault.name.clone());
    }

    for vault in saved {
        if let Some(configured) = configured.iter().find(|known| known.name == vault.name) {
            if !paths_refer_to_same_vault(&vault.path, &configured.path) {
                tracing::info!(
                    "Configured vault '{}' at {} takes the place of the saved one at {}",
                    vault.name,
                    configured.path.display(),
                    vault.path.display()
                );
            }
            continue;
        }
        if let Err(reason) = restorable(&vault, root_policy) {
            tracing::warn!("Not restoring saved vault '{}': {reason}", vault.name);
            continue;
        }
        if let Some(warning) = direct_over_git_repo_warning(&vault) {
            tracing::warn!("{warning}");
        }
        let (name, path) = (vault.name.clone(), vault.path.clone());
        match vaults.add_vault(vault).await {
            Ok(()) => {
                tracing::info!("Restored vault '{name}' at {}", path.display());
                registered.push(name);
            }
            Err(error) => tracing::warn!("Couldn't restore vault '{name}': {error}"),
        }
    }

    let remembered = (!remembered_active.is_empty())
        .then_some(remembered_active)
        .filter(|name| registered.iter().any(|known| known == name));
    if remembered.is_none() && !remembered_active.is_empty() {
        tracing::info!(
            "The vault active last time, '{remembered_active}', is no longer registered"
        );
    }
    let marked = configured
        .iter()
        .find(|vault| vault.is_default)
        .map(|vault| vault.name.as_str());
    // Said with its reason, so a person whose startup vault changed (an
    // is_default that was ignored before 4.2 now counts) can see why.
    let chosen = marked
        .map(|name| {
            (
                name,
                "it is the configured startup vault (--vault, or is_default in the config file)",
            )
        })
        .or(remembered.map(|name| (name, "it was active when the server last ran")))
        .or(registered.first().map(|name| {
            let why = if registered.len() == 1 {
                "it is the only vault registered"
            } else {
                "it was registered first, and no vault is marked is_default"
            };
            (name.as_str(), why)
        }));
    if let Some((active, why)) = chosen {
        vaults.set_active_vault(active).await?;
        tracing::info!("Active vault: '{active}', because {why}");
    }
    server.set_configured_vaults(configured.into_iter().map(|vault| vault.name));
    Ok(())
}

async fn load_tool_visibility_with_default(
    args: &Args,
    default_path: Option<&std::path::Path>,
) -> Result<ToolVisibilitySettings, Box<dyn std::error::Error>> {
    let mut settings = match args.config.as_deref() {
        Some(path) => ToolVisibilitySettings::from_yaml_file(path).await?,
        None => match default_path.filter(|path| path.exists()) {
            Some(path) => ToolVisibilitySettings::from_yaml_file(path).await?,
            None => ToolVisibilitySettings::default(),
        },
    };

    settings.merge_cli(ToolVisibilityOverrides {
        allowed: args.allowed_tools.clone(),
        hidden: args.hidden_tools.clone(),
        disabled: args.disabled_tools.clone(),
        disabled_tags: args.disabled_tags.clone(),
        hidden_tags: args.hidden_tags.clone(),
        // The read-only profile is the same gate as --require-read-only-tools:
        // unannotated or mutating tools are hidden and refused, failing closed.
        require_read_only: args.require_read_only_tools || args.profile.is_read_only(),
        show_advanced_tools: args.show_advanced_tools,
    });

    Ok(settings)
}

fn parse_profile(name: &str) -> Result<ConfigProfile, String> {
    name.parse()
}

fn resolve_output_format(args: &Args) -> Result<OutputFormat, String> {
    if args.transport == "stdio" {
        Ok(OutputFormat::Json)
    } else {
        args.output_format.parse()
    }
}

fn validate_transport(transport: &str) -> Result<(), String> {
    match transport {
        "stdio" => Ok(()),
        "http" if cfg!(feature = "http") => Ok(()),
        "websocket" if cfg!(feature = "websocket") => Ok(()),
        "tcp" if cfg!(feature = "tcp") => Ok(()),
        "unix" if cfg!(feature = "unix") => Ok(()),
        "http" => Err("HTTP transport not enabled. Rebuild with --features http".to_string()),
        "websocket" => {
            Err("WebSocket transport not enabled. Rebuild with --features websocket".to_string())
        }
        "tcp" => Err("TCP transport not enabled. Rebuild with --features tcp".to_string()),
        "unix" => {
            Err("Unix socket transport not enabled. Rebuild with --features unix".to_string())
        }
        unknown => Err(format!(
            "Unknown transport '{}'. Valid options: stdio{}{}{}{}",
            unknown,
            if cfg!(feature = "http") { ", http" } else { "" },
            if cfg!(feature = "websocket") {
                ", websocket"
            } else {
                ""
            },
            if cfg!(feature = "tcp") { ", tcp" } else { "" },
            if cfg!(feature = "unix") { ", unix" } else { "" },
        )),
    }
}

/// The `security` settings: the config file's section, with the matching
/// command-line flags taking precedence.
async fn load_security_settings(
    args: &Args,
) -> Result<SecuritySettings, Box<dyn std::error::Error>> {
    let file = match config_file_path(args) {
        Some(path) => SecuritySettings::load(&path).await?,
        None => SecuritySettings::default(),
    };
    Ok(merge_security_flags(file, args))
}

fn merge_security_flags(mut settings: SecuritySettings, args: &Args) -> SecuritySettings {
    if !args.allowed_vault_roots.is_empty() {
        settings.allowed_vault_roots = args.allowed_vault_roots.clone();
    }
    let auth = &mut settings.auth;
    if let Some(mode) = args.auth_mode {
        auth.mode = mode;
    }
    auth.token_file = args.auth_token_file.clone().or(auth.token_file.take());
    auth.resource = args.auth_resource.clone().or(auth.resource.take());
    auth.issuer = args.auth_issuer.clone().or(auth.issuer.take());
    auth.jwks_uri = args.auth_jwks_uri.clone().or(auth.jwks_uri.take());
    auth.audience = args.auth_audience.clone().or(auth.audience.take());
    if !args.auth_required_scopes.is_empty() {
        auth.required_scopes = args.auth_required_scopes.clone();
    }
    if !args.auth_authorization_servers.is_empty() {
        auth.authorization_servers = args.auth_authorization_servers.clone();
    }
    if args.rate_limit.is_some() || args.rate_limit_window_secs.is_some() {
        let current = settings.rate_limit;
        settings.rate_limit = Some(RateLimitSettings {
            requests: args
                .rate_limit
                .or(current.map(|limit| limit.requests))
                .unwrap_or(crate::security::DEFAULT_NETWORK_RATE_LIMIT),
            window_secs: args
                .rate_limit_window_secs
                .or(current.map(|limit| limit.window_secs))
                .unwrap_or(60),
        });
    }
    if !args.allowed_origins.is_empty() {
        settings.allowed_origins = args.allowed_origins.clone();
    }
    if !args.trusted_proxies.is_empty() {
        settings.trusted_proxies = args.trusted_proxies.clone();
    }
    settings.allow_unauthenticated_network |= args.allow_unauthenticated_network;
    settings
}

/// Whether a vault from the persistent cache may be registered again, under
/// the same rules a runtime registration is.
fn restorable(
    config: &turbovault_core::VaultConfig,
    policy: &VaultRootPolicy,
) -> Result<(), String> {
    if is_fanout_vault_name(&config.name) {
        return Err("it is a fanout worktree from an earlier session".to_string());
    }
    policy
        .check(&config.path)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// `<base>-fanout-<8 hex>`, the name `fanout` (action `begin`) registers its scratch
/// worktree under.
fn is_fanout_vault_name(name: &str) -> bool {
    name.rsplit_once("-fanout-").is_some_and(|(base, id)| {
        !base.is_empty() && id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

fn paths_refer_to_same_vault(existing: &std::path::Path, requested: &std::path::Path) -> bool {
    match (existing.canonicalize(), requested.canonicalize()) {
        (Ok(existing), Ok(requested)) => existing == requested,
        _ => existing == requested,
    }
}

fn expand_vault_path(path: &std::path::Path) -> Result<PathBuf, String> {
    shellexpand::full(&path.to_string_lossy())
        .map(|expanded| PathBuf::from(expanded.into_owned()))
        .map_err(|error| format!("Failed to expand vault path: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `plugin-api` alone (no individual plugin feature such as
    /// `vector-search`) must compile in and mount nothing; a plugin feature
    /// being off is what a user asked for by not enabling it.
    #[cfg(all(feature = "plugin-api", not(feature = "vector-search")))]
    #[test]
    fn mounts_no_plugins_without_a_plugin_feature() {
        assert!(available_plugins().is_empty());
        assert!(compiled_in_plugins(&[]).unwrap().is_empty());
    }

    /// A release binary compiles vector search in; it stays unmounted until
    /// `--plugins vector_search` asks for it.
    #[cfg(feature = "vector-search")]
    #[test]
    fn compiled_in_plugins_mount_only_when_named() {
        assert!(compiled_in_plugins(&[]).unwrap().is_empty());
        let named = compiled_in_plugins(&["vector_search".to_string()]).unwrap();
        assert_eq!(named.len(), 1);
        let err = compiled_in_plugins(&["vector".to_string()])
            .err()
            .expect("an unknown plugin is an error");
        assert!(err.contains("vector_search"), "{err}");
    }

    #[test]
    fn plugins_flag_parses_a_list() {
        assert!(args(&[]).plugins.is_empty());
        assert_eq!(
            args(&["--plugins", "vector_search,other"]).plugins,
            vec!["vector_search".to_string(), "other".to_string()]
        );
    }

    #[cfg(feature = "vector-search")]
    #[test]
    fn vector_search_feature_mounts_exactly_the_vector_search_plugin() {
        let plugins = available_plugins();
        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0].descriptor().id, "vector_search");
    }

    fn args(extra: &[&str]) -> Args {
        let mut argv = vec!["turbovault"];
        argv.extend_from_slice(extra);
        Args::try_parse_from(argv).expect("CLI arguments")
    }

    #[test]
    fn fanout_vault_names_are_recognized() {
        assert!(is_fanout_vault_name("notes-fanout-0a1b2c3d"));
        assert!(!is_fanout_vault_name("notes-fanout-plan"));
        assert!(!is_fanout_vault_name("-fanout-0a1b2c3d"));
        assert!(!is_fanout_vault_name("notes"));
    }

    #[test]
    fn cached_vaults_are_held_to_the_root_policy() {
        let vault = tempfile::TempDir::new().unwrap();
        let config = turbovault_core::VaultConfig::builder("notes", vault.path())
            .build()
            .unwrap();
        assert!(restorable(&config, &VaultRootPolicy::anywhere()).is_ok());
        assert!(restorable(&config, &VaultRootPolicy::closed()).is_err());

        let fanout = turbovault_core::VaultConfig::builder("notes-fanout-0a1b2c3d", vault.path())
            .build()
            .unwrap();
        assert!(restorable(&fanout, &VaultRootPolicy::anywhere()).is_err());
    }

    #[test]
    fn security_flags_override_the_config_file() {
        let file = SecuritySettings::from_yaml_str(
            "security:\n  allowed_vault_roots: [/srv/a]\n  auth:\n    mode: jwt\n    issuer: https://a\n  rate_limit:\n    requests: 5\n    window_secs: 10\n",
        )
        .unwrap();
        let merged = merge_security_flags(
            file,
            &args(&[
                "--allowed-vault-roots",
                "/srv/b,/srv/c",
                "--auth-mode",
                "bearer",
                "--rate-limit",
                "7",
            ]),
        );
        assert_eq!(
            merged.allowed_vault_roots,
            [PathBuf::from("/srv/b"), PathBuf::from("/srv/c")]
        );
        assert_eq!(merged.auth.mode, AuthMode::Bearer);
        assert_eq!(merged.auth.issuer.as_deref(), Some("https://a"));
        assert_eq!(
            merged.rate_limit,
            Some(RateLimitSettings {
                requests: 7,
                window_secs: 10
            })
        );
    }

    #[test]
    fn socket_path_has_no_shared_default() {
        assert_eq!(args(&[]).socket_path, None);
    }

    #[test]
    fn parses_network_and_visibility_arguments() {
        let args = args(&[
            "--transport",
            "http",
            "--host",
            "0.0.0.0",
            "--port",
            "4312",
            "--output-format",
            "human",
            "--allowed-tools",
            "read_note,search",
            "--hidden-tools",
            "audit_stats",
            "--disabled-tags",
            "write,delete",
            "--require-read-only-tools",
        ]);

        assert_eq!(args.transport, "http");
        assert_eq!(args.host, "0.0.0.0");
        assert_eq!(args.port, 4312);
        assert_eq!(args.output_format, "human");
        assert_eq!(args.allowed_tools, ["read_note", "search"]);
        assert_eq!(args.hidden_tools, ["audit_stats"]);
        assert_eq!(args.disabled_tags, ["write", "delete"]);
        assert!(args.require_read_only_tools);
    }

    #[test]
    fn parses_the_observability_and_confirmation_flags() {
        let parsed = args(&[
            "--otlp-endpoint",
            "http://localhost:4317",
            "--metrics-port",
            "9464",
            "--service-name",
            "vault-prod",
            "--no-confirm-destructive",
        ]);
        assert_eq!(
            parsed.otlp_endpoint.as_deref(),
            Some("http://localhost:4317")
        );
        assert_eq!(parsed.metrics_port, Some(9464));
        assert_eq!(parsed.service_name, "vault-prod");
        assert!(parsed.no_confirm_destructive);

        let defaults = args(&[]);
        assert_eq!(defaults.metrics_port, None);
        assert!(
            !defaults.no_confirm_destructive,
            "confirmation is on by default"
        );
    }

    /// The --vault shorthand's backend selection is a wire-visible name with no
    /// golden catalog behind it, so pin the spelling here.
    #[test]
    fn parses_the_vault_backend_selection_flags() {
        let args = args(&[
            "--vault-write-backend",
            "git",
            "--vault-backend-opts",
            r#"{"branch":"main"}"#,
        ]);

        assert_eq!(args.vault_write_backend, Some(WriteBackend::Git));
        assert_eq!(
            args.vault_backend_opts.as_deref(),
            Some(r#"{"branch":"main"}"#)
        );
    }

    #[test]
    fn stdio_always_resolves_to_json_output() {
        let args = args(&[
            "--transport",
            "stdio",
            "--output-format",
            "not-a-real-format",
        ]);
        assert_eq!(resolve_output_format(&args).unwrap(), OutputFormat::Json);
    }

    /// #88: `--profile` accepted any string and only picked a log level, so
    /// `--profile readonly` enforced nothing. It parses to a real profile now,
    /// and a name it doesn't know stops startup instead of running writable.
    #[test]
    fn profile_is_parsed_and_unknown_names_are_rejected() {
        assert_eq!(args(&[]).profile, ConfigProfile::Development);
        assert_eq!(
            args(&["--profile", "readonly"]).profile,
            ConfigProfile::ReadOnly
        );
        assert_eq!(
            args(&["--profile", "production"]).profile,
            ConfigProfile::Production
        );
        let err = Args::try_parse_from(["turbovault", "--profile", "prod"]).unwrap_err();
        assert!(err.to_string().contains("unknown profile"), "{err}");
    }

    #[tokio::test]
    async fn readonly_profile_turns_on_the_read_only_gate() {
        let readonly = args(&["--profile", "readonly"]);
        let settings = load_tool_visibility_with_default(&readonly, None)
            .await
            .unwrap();
        assert!(settings.require_read_only);

        let development = args(&[]);
        let settings = load_tool_visibility_with_default(&development, None)
            .await
            .unwrap();
        assert!(!settings.require_read_only);
    }

    #[test]
    fn network_output_format_is_validated() {
        let human = args(&["--transport", "http", "--output-format", "human"]);
        assert_eq!(resolve_output_format(&human).unwrap(), OutputFormat::Human);

        let invalid = args(&[
            "--transport",
            "http",
            "--output-format",
            "not-a-real-format",
        ]);
        assert!(
            resolve_output_format(&invalid)
                .unwrap_err()
                .contains("Unknown output format")
        );
    }

    #[test]
    fn transport_validation_reflects_compiled_features() {
        assert!(validate_transport("stdio").is_ok());

        for (name, enabled) in [
            ("http", cfg!(feature = "http")),
            ("websocket", cfg!(feature = "websocket")),
            ("tcp", cfg!(feature = "tcp")),
            ("unix", cfg!(feature = "unix")),
        ] {
            assert_eq!(
                validate_transport(name).is_ok(),
                enabled,
                "transport {name}"
            );
        }

        let unknown = validate_transport("carrier-pigeon").unwrap_err();
        assert!(unknown.contains("Unknown transport 'carrier-pigeon'"));
        assert!(unknown.contains("stdio"));
    }

    #[tokio::test]
    async fn explicit_visibility_config_merges_cli_overrides() {
        let temp = tempfile::TempDir::new().unwrap();
        let config = temp.path().join("config.yaml");
        tokio::fs::write(
            &config,
            "tool_visibility:\n  hidden: [audit_log]\n  disabled_tags: [delete]\n",
        )
        .await
        .unwrap();

        let args = args(&[
            "--config",
            config.to_str().unwrap(),
            "--hidden-tools",
            "audit_stats",
            "--disabled-tags",
            "admin,delete",
            "--require-read-only-tools",
        ]);
        let settings = load_tool_visibility_with_default(&args, None)
            .await
            .unwrap();

        assert_eq!(settings.hidden, ["audit_log", "audit_stats"]);
        assert_eq!(settings.disabled_tags, ["delete", "admin"]);
        assert!(settings.require_read_only);
    }

    #[tokio::test]
    async fn existing_default_visibility_config_is_loaded() {
        let temp = tempfile::TempDir::new().unwrap();
        let config = temp.path().join("config.yaml");
        tokio::fs::write(&config, "tool_visibility:\n  disabled: [delete_note]\n")
            .await
            .unwrap();

        let settings = load_tool_visibility_with_default(&args(&[]), Some(&config))
            .await
            .unwrap();
        assert_eq!(settings.disabled, ["delete_note"]);
    }

    #[tokio::test]
    async fn missing_default_visibility_config_uses_empty_settings() {
        let temp = tempfile::TempDir::new().unwrap();
        let missing = temp.path().join("missing.yaml");
        let settings = load_tool_visibility_with_default(&args(&[]), Some(&missing))
            .await
            .unwrap();
        assert_eq!(settings, ToolVisibilitySettings::default());
    }

    #[test]
    fn vault_path_comparison_does_not_conflate_missing_paths() {
        let temp = tempfile::TempDir::new().unwrap();
        let first = temp.path().join("missing-a");
        let second = temp.path().join("missing-b");

        assert!(paths_refer_to_same_vault(&first, &first));
        assert!(!paths_refer_to_same_vault(&first, &second));
    }

    #[test]
    fn vault_path_comparison_canonicalizes_existing_paths() {
        let temp = tempfile::TempDir::new().unwrap();
        let nested = temp.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        let equivalent = nested.join("..").join("nested");

        assert!(paths_refer_to_same_vault(&nested, &equivalent));
    }

    #[test]
    fn absolute_vault_path_expansion_is_stable() {
        let temp = tempfile::TempDir::new().unwrap();
        assert_eq!(expand_vault_path(temp.path()).unwrap(), temp.path());
    }

    /// The active vault at startup: the configured vault marked
    /// `is_default`, else the one the registry remembers while it is
    /// registered, else the first registered. A remembered vault never beats
    /// a marked one.
    #[tokio::test]
    async fn the_active_vault_is_marked_then_remembered_then_first() {
        let dirs: Vec<tempfile::TempDir> =
            (0..3).map(|_| tempfile::TempDir::new().unwrap()).collect();
        let vault = |name: &str, dir: usize, marked: bool| {
            let mut builder = turbovault_core::VaultConfig::builder(name, dirs[dir].path());
            if marked {
                builder = builder.as_default();
            }
            builder.build().unwrap()
        };
        let active_after = |configured, saved, remembered: &'static str| async move {
            let server = ObsidianMcpServer::new().unwrap();
            register_vaults(
                &server,
                configured,
                saved,
                remembered,
                &VaultRootPolicy::anywhere(),
            )
            .await
            .unwrap();
            server.multi_vault().get_active_vault().await
        };

        let configured = || vec![vault("a", 0, false), vault("b", 1, true)];
        let saved = || vec![vault("c", 2, false)];
        assert_eq!(active_after(configured(), saved(), "c").await, "b");
        assert_eq!(active_after(configured(), saved(), "a").await, "b");
        assert_eq!(active_after(configured(), saved(), "gone").await, "b");
        assert_eq!(active_after(configured(), saved(), "").await, "b");
        let unmarked = || vec![vault("a", 0, false), vault("b", 1, false)];
        assert_eq!(active_after(unmarked(), saved(), "c").await, "c");
        assert_eq!(active_after(unmarked(), saved(), "gone").await, "a");
        assert_eq!(active_after(unmarked(), saved(), "").await, "a");
        assert_eq!(active_after(Vec::new(), saved(), "").await, "c");
    }

    /// A configured vault takes the place of a saved one of the same name,
    /// saved vaults it doesn't name are restored, and the remembered vault
    /// becomes active.
    #[tokio::test]
    async fn configured_vaults_take_the_place_of_saved_ones() {
        let saved_default = tempfile::TempDir::new().unwrap();
        let configured_default = tempfile::TempDir::new().unwrap();
        let extra = tempfile::TempDir::new().unwrap();
        let server = ObsidianMcpServer::new().unwrap();
        let vault = |name: &str, path: &std::path::Path| {
            turbovault_core::VaultConfig::builder(name, path)
                .build()
                .unwrap()
        };

        register_vaults(
            &server,
            vec![vault("default", configured_default.path())],
            vec![
                vault("default", saved_default.path()),
                vault("extra", extra.path()),
            ],
            "extra",
            &VaultRootPolicy::anywhere(),
        )
        .await
        .unwrap();

        let vaults = server.multi_vault();
        assert_eq!(
            vaults.get_vault_config("default").await.unwrap().path,
            configured_default.path()
        );
        assert_eq!(
            vaults.get_vault_config("extra").await.unwrap().path,
            extra.path()
        );
        assert_eq!(vaults.get_active_vault().await, "extra");
    }
}
