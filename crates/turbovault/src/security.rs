//! Who can reach the server and which directories it will serve.
//!
//! Settings come from the `security` section of the TurboVault YAML config,
//! with the matching command-line flags (and their environment variables)
//! taking precedence:
//!
//! ```yaml
//! security:
//!   # Directories add_vault may register vaults inside.
//!   allowed_vault_roots: ["~/Vaults"]
//!   auth:
//!     mode: jwt                        # none (default), bearer or jwt
//!     resource: https://vault.example.com/mcp
//!     issuer: https://auth.example.com
//!     jwks_uri: https://auth.example.com/.well-known/jwks.json
//!     required_scopes: ["vault:read"]
//!   rate_limit:
//!     requests: 120
//!     window_secs: 60
//!   allowed_origins: ["https://app.example.com"]
//!   trusted_proxies: ["10.0.0.0/8"]
//! ```
//!
//! The rules they feed:
//!
//! - **Vault registration.** With `allowed_vault_roots` set, `add_vault`
//!   (registering or creating) only accepts directories inside those roots. Without it
//!   they accept any directory on the stdio transport, where the caller is
//!   the local user's own client, and none on a network transport, where the
//!   caller could be anyone who can reach the port. A filesystem root, the
//!   home directory and the hidden and application-data directories inside
//!   it are refused under every policy; see [`VaultRootPolicy`].
//! - **Network exposure.** The HTTP and WebSocket transports may listen
//!   beyond loopback only with authentication configured. The refusal can be
//!   overridden with `allow_unauthenticated_network` for a deployment that
//!   authenticates in front of TurboVault, and it is logged loudly.
//! - **Authentication** (HTTP and WebSocket) makes the server an OAuth 2.1
//!   protected resource: every request needs `Authorization: Bearer
//!   <token>`, and the server publishes its protected resource metadata
//!   (RFC 9728). `jwt` validates tokens from an authorization server,
//!   including their audience; `bearer` accepts one of a fixed set of shared
//!   secrets, for a client configured with the token directly.
//! - **Browser origins** (HTTP and WebSocket). A request from a browser page
//!   is admitted only when the page's origin is in `allowed_origins`, even
//!   for a page served from localhost. A client that sends no `Origin` is
//!   not a browser and is not checked.
//! - **Rate limiting** (HTTP and WebSocket) is per client. It is off on
//!   loopback unless asked for, and on at [`DEFAULT_NETWORK_RATE_LIMIT`]
//!   requests a minute when the server is reachable from the network.

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use turbovault_tools::VaultRootPolicy;

/// Requests a minute each client may make when the HTTP server listens
/// beyond loopback and no rate limit was configured.
pub const DEFAULT_NETWORK_RATE_LIMIT: u32 = 600;

/// Minimum length of a static bearer token, matching TurboMCP's API key
/// validation.
pub const MIN_BEARER_TOKEN_LENGTH: usize = 32;

/// The `security` section of the TurboVault YAML config.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SecuritySettings {
    /// Directories runtime vault registration may point inside.
    pub allowed_vault_roots: Vec<PathBuf>,
    /// HTTP authentication.
    pub auth: AuthSettings,
    /// HTTP rate limit.
    pub rate_limit: Option<RateLimitSettings>,
    /// Browser origins the HTTP and WebSocket transports accept. A page
    /// served from localhost is admitted only when its origin is listed.
    pub allowed_origins: Vec<String>,
    /// Reverse proxies whose forwarded client address headers are trusted.
    pub trusted_proxies: Vec<String>,
    /// Listen beyond loopback without authentication. Only for a deployment
    /// that authenticates in front of TurboVault.
    pub allow_unauthenticated_network: bool,
}

/// How HTTP requests are authenticated.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum AuthMode {
    /// No authentication.
    #[default]
    None,
    /// One of a fixed set of shared secret tokens.
    Bearer,
    /// JWTs from an OAuth authorization server, validated against its JWKS.
    Jwt,
}

/// `security.auth`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuthSettings {
    /// Authentication mode.
    pub mode: AuthMode,
    /// This server's canonical URL, the audience tokens must be issued for.
    /// Defaults to `http://<host>:<port>/mcp`.
    pub resource: Option<String>,
    /// Authorization servers advertised in the protected resource metadata.
    /// Defaults to the JWT issuer.
    pub authorization_servers: Vec<String>,
    /// `bearer`: file holding the accepted tokens, one per line.
    pub token_file: Option<PathBuf>,
    /// `jwt`: the expected `iss`.
    pub issuer: Option<String>,
    /// `jwt`: where the issuer's signing keys are published.
    pub jwks_uri: Option<String>,
    /// `jwt`: the expected `aud`. Defaults to `resource`.
    pub audience: Option<String>,
    /// `jwt`: scopes every token must carry.
    pub required_scopes: Vec<String>,
}

/// `security.rate_limit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RateLimitSettings {
    /// Requests allowed per window, per client. `0` turns rate limiting off.
    pub requests: u32,
    /// Window length in seconds.
    #[serde(default = "default_window_secs")]
    pub window_secs: u64,
}

fn default_window_secs() -> u64 {
    60
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct SecurityConfigFile {
    security: SecuritySettings,
}

impl SecuritySettings {
    /// Read the `security` section of a TurboVault YAML config. Other
    /// sections are ignored; an unknown key inside `security` is an error,
    /// so a misspelled setting is not silently left at its default.
    pub fn from_yaml_str(yaml: &str) -> anyhow::Result<Self> {
        use anyhow::Context;
        let file: SecurityConfigFile = yaml_serde::from_str(yaml)
            .context("invalid `security` section in TurboVault config")?;
        Ok(file.security)
    }

    /// [`Self::from_yaml_str`] for a file on disk.
    pub async fn load(path: &Path) -> anyhow::Result<Self> {
        use anyhow::Context;
        let yaml = tokio::fs::read_to_string(path)
            .await
            .with_context(|| format!("failed to read TurboVault config {}", path.display()))?;
        Self::from_yaml_str(&yaml)
            .with_context(|| format!("failed to parse TurboVault config {}", path.display()))
    }

    /// The registration policy for `transport`. See the module docs.
    pub fn vault_root_policy(&self, transport: &str) -> Result<VaultRootPolicy, String> {
        if !self.allowed_vault_roots.is_empty() {
            let roots: Vec<PathBuf> = self
                .allowed_vault_roots
                .iter()
                .map(|root| expand_operator_path(root))
                .collect::<Result<_, _>>()?;
            return VaultRootPolicy::within(roots).map_err(|error| error.to_string());
        }
        Ok(if transport == "stdio" {
            VaultRootPolicy::anywhere()
        } else {
            VaultRootPolicy::closed()
        })
    }

    /// Refuse a listening configuration that would expose the server to the
    /// network without authentication. See the module docs.
    pub fn check_exposure(&self, transport: &str, host: &str) -> Result<(), String> {
        let networked = matches!(transport, "http" | "websocket");
        if self.auth.mode != AuthMode::None && !networked {
            return Err(format!(
                "authentication is only supported on the http and websocket transports, \
                 not {transport}"
            ));
        }
        if !networked || is_loopback(host) {
            return Ok(());
        }
        if self.allow_unauthenticated_network {
            if self.auth.mode == AuthMode::None {
                tracing::warn!(
                    "Listening on {host} over {transport} WITHOUT AUTHENTICATION because \
                     allow_unauthenticated_network is set: anyone who can reach this port can \
                     read and write every registered vault"
                );
            }
            return Ok(());
        }
        if self.auth.mode != AuthMode::None {
            return Ok(());
        }
        Err(format!(
            "refusing to listen on {host} without authentication: anyone who can reach \
             the port could read and write every registered vault. Configure \
             --auth-mode bearer or jwt, or listen on 127.0.0.1"
        ))
    }

    /// The rate limit to apply on the HTTP and WebSocket transports, as
    /// (requests, window).
    pub fn effective_rate_limit(&self, host: &str) -> Option<(u32, std::time::Duration)> {
        match self.rate_limit {
            Some(RateLimitSettings { requests: 0, .. }) => None,
            Some(RateLimitSettings {
                requests,
                window_secs,
            }) => Some((requests, std::time::Duration::from_secs(window_secs.max(1)))),
            None if is_loopback(host) => None,
            None => Some((
                DEFAULT_NETWORK_RATE_LIMIT,
                std::time::Duration::from_secs(60),
            )),
        }
    }
}

/// Whether `host` only accepts connections from this machine.
pub fn is_loopback(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Expand `~` and `$VAR` in a path the operator wrote.
pub fn expand_operator_path(path: &Path) -> Result<PathBuf, String> {
    shellexpand::full(&path.to_string_lossy())
        .map(|expanded| PathBuf::from(expanded.into_owned()))
        .map_err(|error| format!("Failed to expand path {}: {error}", path.display()))
}

/// Read static bearer tokens from `path`: one per line, blank lines and
/// lines starting with `#` ignored. Each must be at least
/// [`MIN_BEARER_TOKEN_LENGTH`] characters.
///
/// On Unix the file must be private to its owner: a file other users can
/// read gives them a token, and one they can write lets them add their own,
/// so a group- or world-accessible one is refused.
pub fn read_bearer_tokens(path: &Path) -> Result<Vec<String>, String> {
    use std::io::Read;

    let cannot_read =
        |error: std::io::Error| format!("cannot read token file {}: {error}", path.display());
    let mut file = std::fs::File::open(path).map_err(cannot_read)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = file.metadata().map_err(cannot_read)?.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(format!(
                "token file {} can be opened by other users (mode {mode:03o}). \
                 Make it private to the user the server runs as: chmod 600 {}",
                path.display(),
                path.display()
            ));
        }
    }
    let mut text = String::new();
    file.read_to_string(&mut text).map_err(cannot_read)?;
    parse_bearer_tokens(&text).map_err(|error| format!("token file {}: {error}", path.display()))
}

fn parse_bearer_tokens(text: &str) -> Result<Vec<String>, String> {
    let tokens: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect();
    if tokens.is_empty() {
        return Err("no tokens".to_string());
    }
    if let Some(index) = tokens
        .iter()
        .position(|token| token.len() < MIN_BEARER_TOKEN_LENGTH)
    {
        return Err(format!(
            "token {} is shorter than {MIN_BEARER_TOKEN_LENGTH} characters",
            index + 1
        ));
    }
    Ok(tokens)
}

/// HTTP authorization, built from [`AuthSettings`].
#[cfg(feature = "http")]
pub mod http_auth {
    use std::sync::Arc;
    use std::time::Duration;

    use futures::future::BoxFuture;
    use subtle::ConstantTimeEq;
    use turbomcp::HttpAuthenticator;
    use turbomcp::auth::{
        Algorithm, AuthError, AuthPrincipal, BearerValidator, HttpJwks, JwtValidator,
        ResourceMetadata, ResourceServer,
    };

    use super::{AuthMode, AuthSettings, read_bearer_tokens};

    /// How long fetched JWKS signing keys are trusted before they are
    /// fetched again. A key the cache doesn't know triggers a refetch sooner.
    const JWKS_TTL: Duration = Duration::from_secs(60 * 60);

    /// Signature algorithms a JWT may be signed with: the asymmetric ones
    /// authorization servers commonly use. A shared-secret (HS*) signature
    /// is never accepted.
    const JWT_ALGORITHMS: [Algorithm; 3] = [Algorithm::ES256, Algorithm::RS256, Algorithm::PS256];

    /// Accepts any one of a fixed set of tokens, compared in constant time.
    pub struct StaticBearerValidator {
        tokens: Vec<String>,
    }

    impl StaticBearerValidator {
        /// Accept `tokens`, each at least
        /// [`super::MIN_BEARER_TOKEN_LENGTH`] characters.
        pub fn new(tokens: Vec<String>) -> Self {
            Self { tokens }
        }
    }

    impl BearerValidator for StaticBearerValidator {
        fn validate<'a>(
            &'a self,
            token: &'a str,
        ) -> BoxFuture<'a, Result<AuthPrincipal, AuthError>> {
            Box::pin(async move {
                // Every token is compared, so the time taken doesn't depend
                // on which one matched.
                let matched = self.tokens.iter().enumerate().fold(None, |found, (i, t)| {
                    let hit = bool::from(token.as_bytes().ct_eq(t.as_bytes()));
                    found.or(hit.then_some(i))
                });
                match matched {
                    Some(index) => Ok(AuthPrincipal::new(
                        format!("static-token-{}", index + 1),
                        serde_json::Map::new(),
                    )),
                    None => Err(AuthError::InvalidToken("unrecognized token".to_string())),
                }
            })
        }
    }

    /// The authorization an HTTP endpoint is served with.
    pub struct HttpAuthorization {
        resource: String,
        authenticator: Arc<dyn HttpAuthenticator>,
    }

    impl std::fmt::Debug for HttpAuthorization {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("HttpAuthorization")
                .field("resource", &self.resource)
                .finish_non_exhaustive()
        }
    }

    impl HttpAuthorization {
        /// The resource tokens are issued for.
        pub fn resource(&self) -> &str {
            &self.resource
        }

        /// What checks each request's token.
        pub fn authenticator(&self) -> Arc<dyn HttpAuthenticator> {
            Arc::clone(&self.authenticator)
        }
    }

    /// The authorization to configure, or `None` for mode `none`.
    /// `default_resource` is used when `settings.resource` is not set;
    /// `env_token` is a token from `TURBOVAULT_AUTH_TOKEN`.
    ///
    /// Every setting is checked here, so a mistake is reported as a
    /// configuration error rather than found later.
    pub fn build(
        settings: &AuthSettings,
        default_resource: &str,
        env_token: Option<String>,
    ) -> Result<Option<HttpAuthorization>, String> {
        let resource = settings
            .resource
            .clone()
            .unwrap_or_else(|| default_resource.to_string());
        let authenticator: Arc<dyn HttpAuthenticator> = match settings.mode {
            AuthMode::None => return Ok(None),
            AuthMode::Bearer => {
                let mut tokens = match &settings.token_file {
                    Some(path) => read_bearer_tokens(path)?,
                    None => Vec::new(),
                };
                if let Some(token) = env_token {
                    tokens.extend(
                        super::parse_bearer_tokens(&token)
                            .map_err(|error| format!("TURBOVAULT_AUTH_TOKEN: {error}"))?,
                    );
                }
                if tokens.is_empty() {
                    return Err("--auth-mode bearer needs tokens: set --auth-token-file or \
                         TURBOVAULT_AUTH_TOKEN"
                        .to_string());
                }
                let metadata_url = metadata_url(&resource)?;
                // A shared secret has no authorization server; the metadata
                // still has to name one, so it names this resource.
                let servers = authorization_servers(settings, &resource);
                Arc::new(ResourceServer::new(
                    StaticBearerValidator::new(tokens),
                    ResourceMetadata::new(&resource, servers),
                    metadata_url,
                ))
            }
            AuthMode::Jwt => {
                let issuer = settings
                    .issuer
                    .clone()
                    .ok_or("--auth-mode jwt needs --auth-issuer")?;
                let jwks_uri = settings
                    .jwks_uri
                    .clone()
                    .ok_or("--auth-mode jwt needs --auth-jwks-uri")?;
                let metadata_url = metadata_url(&resource)?;
                let jwks = HttpJwks::try_new(jwks_uri, JWKS_TTL)
                    .map_err(|error| format!("cannot fetch JWT signing keys: {error}"))?;
                // Tokens issued for this resource are always accepted, since
                // that is what a client asks for (RFC 8707). A configured
                // audience is accepted as well, for an authorization server
                // that names its APIs some other way.
                let mut validator = JwtValidator::new(jwks, &resource, &issuer)
                    .with_algorithms(JWT_ALGORITHMS.to_vec());
                if let Some(audience) = settings.audience.as_ref().filter(|a| **a != resource) {
                    validator = validator.with_audience(audience);
                }
                let servers = authorization_servers(settings, &issuer);
                let mut metadata = ResourceMetadata::new(&resource, servers);
                if !settings.required_scopes.is_empty() {
                    metadata = metadata.with_scopes_supported(settings.required_scopes.iter());
                }
                Arc::new(
                    ResourceServer::new(validator, metadata, metadata_url)
                        .with_required_scopes(settings.required_scopes.iter()),
                )
            }
        };
        Ok(Some(HttpAuthorization {
            resource,
            authenticator,
        }))
    }

    /// The configured authorization servers, or `fallback` when none are.
    fn authorization_servers(settings: &AuthSettings, fallback: &str) -> Vec<String> {
        if settings.authorization_servers.is_empty() {
            vec![fallback.to_string()]
        } else {
            settings.authorization_servers.clone()
        }
    }

    /// Where the protected resource metadata for `resource` is published:
    /// the well-known path inserted ahead of the resource's own path
    /// (RFC 9728 section 3.1), which the endpoint serves.
    fn metadata_url(resource: &str) -> Result<String, String> {
        let url = url::Url::parse(resource)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
            .ok_or_else(|| {
                format!(
                    "the auth resource `{resource}` is not an http or https URL like \
                     https://vault.example.com/mcp"
                )
            })?;
        let origin = url.origin().ascii_serialization();
        let path = url.path().trim_end_matches('/');
        Ok(format!(
            "{origin}/.well-known/oauth-protected-resource{path}"
        ))
    }
}

/// The path the WebSocket transport serves MCP on, beside HTTP's `/mcp`.
#[cfg(feature = "websocket")]
pub const WEBSOCKET_PATH: &str = "/ws";

/// The configuration the HTTP endpoint is served with: origin policy,
/// trusted proxies, rate limit, authorization and, for the WebSocket
/// transport, the WebSocket route.
#[cfg(feature = "http")]
pub fn http_config(
    security: &SecuritySettings,
    transport: &str,
    host: &str,
    port: u16,
) -> Result<turbomcp::http::HttpConfig, String> {
    use std::num::NonZeroU32;
    use std::sync::Arc;

    let mut config = turbomcp::http::HttpConfig::new();
    for origin in &security.allowed_origins {
        let is_origin = url::Url::parse(origin).is_ok_and(|url| url.origin().is_tuple());
        if !is_origin {
            return Err(format!(
                "allowed origin `{origin}` is not an origin like https://app.example.com"
            ));
        }
        config = config.with_allowed_origin(origin.as_str());
    }
    config = config.with_trusted_proxies(parse_trusted_proxies(&security.trusted_proxies)?);
    if let Some((requests, window)) = security.effective_rate_limit(host) {
        let burst = NonZeroU32::new(requests).ok_or("rate limit of zero requests")?;
        let limiter = turbomcp::GovernorRateLimiter::per_period(window / requests, burst)
            .ok_or_else(|| {
                format!("rate limit of {requests} requests per {window:?} is too fast")
            })?;
        tracing::info!("Rate limit: {requests} requests per {window:?} per client");
        config = config.with_rate_limiter(Arc::new(limiter));
    }
    let authorization = http_auth::build(
        &security.auth,
        &format!("http://{}/mcp", host_port(host, port)),
        std::env::var("TURBOVAULT_AUTH_TOKEN").ok(),
    )?;
    match authorization {
        Some(authorization) => {
            tracing::info!(
                "Authorization required ({:?}) for resource {}",
                security.auth.mode,
                authorization.resource()
            );
            config = config.with_authenticator(authorization.authenticator());
        }
        None => tracing::warn!(
            "The {transport} transport is unauthenticated: any local process can use every \
             registered vault. Set --auth-mode to require a token"
        ),
    }
    #[cfg(feature = "websocket")]
    if transport == "websocket" {
        config = config.with_websocket(turbomcp::http::WebSocketConfig::new(WEBSOCKET_PATH));
    }
    Ok(config)
}

/// Parse `trusted_proxies`: addresses or CIDR ranges.
#[cfg(feature = "http")]
fn parse_trusted_proxies(proxies: &[String]) -> Result<Vec<ipnet::IpNet>, String> {
    proxies
        .iter()
        .map(|proxy| {
            proxy
                .parse::<ipnet::IpNet>()
                .or_else(|_| proxy.parse::<IpAddr>().map(ipnet::IpNet::from))
                .map_err(|_| format!("trusted proxy `{proxy}` is not an address or a CIDR range"))
        })
        .collect()
}

#[cfg(feature = "http")]
fn host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_hosts() {
        for host in ["127.0.0.1", "::1", "[::1]", "localhost", "127.0.0.2"] {
            assert!(is_loopback(host), "{host}");
        }
        for host in ["0.0.0.0", "::", "192.168.1.5", "example.com"] {
            assert!(!is_loopback(host), "{host}");
        }
    }

    #[test]
    fn network_http_needs_authentication() {
        let open = SecuritySettings::default();
        assert!(open.check_exposure("http", "127.0.0.1").is_ok());
        assert!(open.check_exposure("stdio", "0.0.0.0").is_ok());
        let error = open.check_exposure("http", "0.0.0.0").unwrap_err();
        assert!(error.contains("--auth-mode"), "{error}");

        let authed = SecuritySettings {
            auth: AuthSettings {
                mode: AuthMode::Bearer,
                ..AuthSettings::default()
            },
            ..SecuritySettings::default()
        };
        assert!(authed.check_exposure("http", "0.0.0.0").is_ok());
    }

    #[test]
    fn unauthenticated_websocket_stays_on_loopback() {
        let settings = SecuritySettings::default();
        assert!(settings.check_exposure("websocket", "127.0.0.1").is_ok());
        assert!(settings.check_exposure("websocket", "0.0.0.0").is_err());
        let overridden = SecuritySettings {
            allow_unauthenticated_network: true,
            ..SecuritySettings::default()
        };
        assert!(overridden.check_exposure("websocket", "0.0.0.0").is_ok());
    }

    #[test]
    fn authentication_needs_a_network_transport() {
        let settings = SecuritySettings {
            auth: AuthSettings {
                mode: AuthMode::Jwt,
                ..AuthSettings::default()
            },
            ..SecuritySettings::default()
        };
        assert!(settings.check_exposure("stdio", "127.0.0.1").is_err());
        // The WebSocket route shares the HTTP endpoint's authorization, so
        // it may listen on the network once authenticated.
        assert!(settings.check_exposure("websocket", "0.0.0.0").is_ok());
        assert!(settings.check_exposure("http", "0.0.0.0").is_ok());
    }

    #[test]
    fn registration_closes_on_network_transports_without_roots() {
        let settings = SecuritySettings::default();
        assert!(
            settings
                .vault_root_policy("stdio")
                .unwrap()
                .allows_registration()
        );
        for transport in ["http", "websocket"] {
            assert!(
                !settings
                    .vault_root_policy(transport)
                    .unwrap()
                    .allows_registration(),
                "{transport}"
            );
        }

        let root = tempfile::TempDir::new().unwrap();
        let rooted = SecuritySettings {
            allowed_vault_roots: vec![root.path().to_path_buf()],
            ..SecuritySettings::default()
        };
        let policy = rooted.vault_root_policy("http").unwrap();
        assert!(policy.allows_registration());
        assert!(policy.roots().is_some());
    }

    #[test]
    fn network_rate_limit_defaults_on() {
        let settings = SecuritySettings::default();
        assert_eq!(settings.effective_rate_limit("127.0.0.1"), None);
        assert_eq!(
            settings.effective_rate_limit("0.0.0.0"),
            Some((
                DEFAULT_NETWORK_RATE_LIMIT,
                std::time::Duration::from_secs(60)
            ))
        );
        let off = SecuritySettings {
            rate_limit: Some(RateLimitSettings {
                requests: 0,
                window_secs: 60,
            }),
            ..SecuritySettings::default()
        };
        assert_eq!(off.effective_rate_limit("0.0.0.0"), None);
    }

    #[test]
    fn bearer_tokens_must_be_long() {
        assert!(parse_bearer_tokens("# comment\n\nshort\n").is_err());
        assert!(parse_bearer_tokens("").is_err());
        let token = "a".repeat(MIN_BEARER_TOKEN_LENGTH);
        assert_eq!(
            parse_bearer_tokens(&format!("# tokens\n{token}\n")).unwrap(),
            vec![token]
        );
    }

    #[test]
    fn security_section_parses_and_rejects_typos() {
        let settings = SecuritySettings::from_yaml_str(
            "tool_visibility: {}\nsecurity:\n  allowed_vault_roots: [/srv/vaults]\n  auth:\n    mode: jwt\n    issuer: https://auth.example.com\n  rate_limit:\n    requests: 10\n",
        )
        .unwrap();
        assert_eq!(settings.allowed_vault_roots, [PathBuf::from("/srv/vaults")]);
        assert_eq!(settings.auth.mode, AuthMode::Jwt);
        assert_eq!(
            settings.rate_limit,
            Some(RateLimitSettings {
                requests: 10,
                window_secs: 60
            })
        );
        assert!(SecuritySettings::from_yaml_str("security:\n  allowed_roots: [/x]\n").is_err());
        assert!(
            SecuritySettings::from_yaml_str("vaults: []\n")
                .unwrap()
                .allowed_vault_roots
                .is_empty()
        );
    }

    #[cfg(feature = "http")]
    #[tokio::test]
    async fn static_bearer_tokens_are_checked() {
        use turbomcp::auth::BearerValidator;
        let token = "t".repeat(MIN_BEARER_TOKEN_LENGTH);
        let validator = http_auth::StaticBearerValidator::new(vec![token.clone()]);
        assert!(validator.validate(&token).await.is_ok());
        assert!(
            validator
                .validate(&"u".repeat(MIN_BEARER_TOKEN_LENGTH))
                .await
                .is_err()
        );
        assert!(validator.validate("").await.is_err());
    }

    #[cfg(feature = "http")]
    #[test]
    fn auth_modes_need_their_settings() {
        let bearer = AuthSettings {
            mode: AuthMode::Bearer,
            ..AuthSettings::default()
        };
        assert!(http_auth::build(&bearer, "http://127.0.0.1:3000/mcp", None).is_err());
        assert!(
            http_auth::build(
                &bearer,
                "http://127.0.0.1:3000/mcp",
                Some("x".repeat(MIN_BEARER_TOKEN_LENGTH))
            )
            .unwrap()
            .is_some()
        );
        let jwt = AuthSettings {
            mode: AuthMode::Jwt,
            issuer: Some("https://auth.example.com".to_string()),
            ..AuthSettings::default()
        };
        let error = http_auth::build(&jwt, "http://127.0.0.1:3000/mcp", None).unwrap_err();
        assert!(error.contains("--auth-jwks-uri"), "{error}");
        assert!(
            http_auth::build(&AuthSettings::default(), "http://x/mcp", None)
                .unwrap()
                .is_none()
        );
    }

    #[cfg(feature = "http")]
    #[test]
    fn jwt_settings_are_checked_before_the_server_is_built() {
        let jwt = AuthSettings {
            mode: AuthMode::Jwt,
            issuer: Some("https://auth.example.com".to_string()),
            jwks_uri: Some("https://auth.example.com/.well-known/jwks.json".to_string()),
            // An audience other than the resource is accepted beside it, so
            // building never trips the resource server's audience check.
            audience: Some("vault-api".to_string()),
            required_scopes: vec!["vault:read".to_string()],
            ..AuthSettings::default()
        };
        let authorization = http_auth::build(&jwt, "http://127.0.0.1:3000/mcp", None)
            .unwrap()
            .unwrap();
        assert_eq!(authorization.resource(), "http://127.0.0.1:3000/mcp");

        let not_a_url = AuthSettings {
            resource: Some("vault.example.com".to_string()),
            ..jwt
        };
        let error = http_auth::build(&not_a_url, "http://x/mcp", None).unwrap_err();
        assert!(error.contains("not an http or https URL"), "{error}");
    }

    #[cfg(feature = "http")]
    #[test]
    fn http_settings_are_checked() {
        let bad_origin = SecuritySettings {
            allowed_origins: vec!["app.example.com".to_string()],
            ..SecuritySettings::default()
        };
        let error = http_config(&bad_origin, "http", "127.0.0.1", 3000).unwrap_err();
        assert!(error.contains("not an origin"), "{error}");

        let bad_proxy = SecuritySettings {
            trusted_proxies: vec!["proxy.internal".to_string()],
            ..SecuritySettings::default()
        };
        let error = http_config(&bad_proxy, "http", "127.0.0.1", 3000).unwrap_err();
        assert!(error.contains("not an address"), "{error}");

        let good = SecuritySettings {
            allowed_origins: vec!["https://app.example.com".to_string()],
            trusted_proxies: vec!["10.0.0.0/8".to_string(), "192.168.1.1".to_string()],
            rate_limit: Some(RateLimitSettings {
                requests: 120,
                window_secs: 60,
            }),
            ..SecuritySettings::default()
        };
        assert!(http_config(&good, "http", "127.0.0.1", 3000).is_ok());
    }
}
