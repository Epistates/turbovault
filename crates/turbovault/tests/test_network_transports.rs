//! The network transports carry real MCP sessions.
//!
//! Each test serves the real server on a local port, configured the way the
//! CLI configures it, and talks to it with the first-party client:
//! connect, list the tools, and call one. WebSocket is a route on the HTTP
//! endpoint, so a server started for it answers both.

#![cfg(feature = "http")]

use std::net::SocketAddr;
use std::time::Duration;

use turbomcp::client::{Client, ClientBuilder};
use turbomcp::http::Http;
use turbovault::ObsidianMcpServer;
use turbovault::security::SecuritySettings;

/// Serve a fresh server for `transport` (`http` or `websocket`) with
/// `settings` on a port of its own, and return where it listens. The
/// listener is bound before this returns, so a client can connect at once.
async fn serve(settings: &SecuritySettings, transport: &str) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind an ephemeral port");
    let addr = listener.local_addr().expect("local addr");
    let config = turbovault::security::http_config(settings, transport, "127.0.0.1", addr.port())
        .expect("the settings are valid");
    let runtime = ObsidianMcpServer::new().expect("server").into_runtime();
    tokio::spawn(async move {
        let _ = runtime
            .serve(Http::listener(listener).with_config(config))
            .await;
    });
    addr
}

fn builder() -> ClientBuilder {
    ClientBuilder::new("turbovault-tests", "1.0.0")
}

/// The shared check: the session lists the core tools and runs one.
async fn assert_session_works(client: &Client) {
    let tools = client.list_all_tools().await.expect("tools/list");
    let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
    assert!(names.contains(&"read_note"), "{names:?}");
    assert!(names.contains(&"list_vaults"), "{names:?}");

    let result = client.call_tool("list_vaults").await.expect("tools/call");
    assert!(!result.is_error, "{result:?}");
}

#[tokio::test]
async fn http_serves_an_mcp_session() {
    let addr = serve(&SecuritySettings::default(), "http").await;
    let client = turbomcp::client::connect_http(builder(), format!("http://{addr}/mcp"))
        .await
        .expect("connect over HTTP");
    assert_session_works(&client).await;
}

#[cfg(feature = "websocket")]
#[tokio::test]
async fn websocket_serves_an_mcp_session() {
    // With the origin policy the CLI serves it with: a client that sends
    // no Origin, as this one, is not a browser.
    let addr = serve(&SecuritySettings::default(), "websocket").await;
    let transport = turbomcp::client::connect_websocket(&format!(
        "ws://{addr}{}",
        turbovault::security::WEBSOCKET_PATH
    ))
    .await
    .expect("open the WebSocket");
    let client = builder()
        .connect(transport)
        .await
        .expect("connect over WebSocket");
    assert_session_works(&client).await;

    // The same server answers plain HTTP clients too.
    let client = turbomcp::client::connect_http(builder(), format!("http://{addr}/mcp"))
        .await
        .expect("connect over HTTP");
    assert_session_works(&client).await;
}

/// Send one HTTP/1.1 request to `addr` and return the status line and
/// headers, and the body.
async fn raw_request(addr: SocketAddr, request: String) -> (String, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
    stream.write_all(request.as_bytes()).await.expect("send");
    let mut response = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut response)).await;
    let text = String::from_utf8_lossy(&response).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    (head.to_string(), body.to_string())
}

/// POST an `initialize` to `/mcp`, with `authorization` if given.
async fn raw_post(addr: SocketAddr, authorization: Option<&str>) -> String {
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"probe","version":"0"}}}"#;
    let auth = authorization
        .map(|value| format!("Authorization: {value}\r\n"))
        .unwrap_or_default();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\n{auth}Content-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    raw_request(addr, request).await.0
}

/// GET `path`, and return the status line and headers, and the body.
async fn raw_get(addr: SocketAddr, path: &str, extra_headers: &str) -> (String, String) {
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\n{extra_headers}Connection: close\r\n\r\n");
    raw_request(addr, request).await
}

/// Settings requiring a bearer token, and the token.
fn bearer_settings(dir: &tempfile::TempDir) -> (SecuritySettings, String) {
    use turbovault::security::{AuthMode, AuthSettings};

    let token = "k".repeat(turbovault::security::MIN_BEARER_TOKEN_LENGTH);
    let token_file = dir.path().join("tokens");
    std::fs::write(&token_file, format!("{token}\n")).unwrap();
    // A token file other users can open is refused.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let settings = SecuritySettings {
        auth: AuthSettings {
            mode: AuthMode::Bearer,
            token_file: Some(token_file),
            ..AuthSettings::default()
        },
        ..SecuritySettings::default()
    };
    (settings, token)
}

/// With `--auth-mode bearer`, a request without the token is refused with a
/// challenge that points at the protected resource metadata, which is
/// served, and one with the token is served.
#[tokio::test]
async fn http_bearer_auth_refuses_requests_without_the_token() {
    let dir = tempfile::TempDir::new().unwrap();
    let (settings, token) = bearer_settings(&dir);
    let addr = serve(&settings, "http").await;

    let refused = raw_post(addr, None).await;
    assert!(refused.starts_with("HTTP/1.1 401"), "{refused}");
    let challenge = refused
        .lines()
        .find(|line| line.to_ascii_lowercase().starts_with("www-authenticate:"))
        .unwrap_or_else(|| panic!("no challenge: {refused}"));
    assert!(
        challenge.to_ascii_lowercase().contains("bearer"),
        "{challenge}"
    );
    let metadata_url = format!("http://{addr}/.well-known/oauth-protected-resource/mcp");
    assert!(
        challenge.contains(&metadata_url),
        "the challenge names the metadata: {challenge}"
    );

    let (head, body) = raw_get(addr, "/.well-known/oauth-protected-resource/mcp", "").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let body = body
        .find('{')
        .map(|start| &body[start..body.rfind('}').map_or(body.len(), |end| end + 1)])
        .unwrap_or(&body);
    let metadata: serde_json::Value =
        serde_json::from_str(body).unwrap_or_else(|e| panic!("the metadata is JSON ({e}): {body}"));
    assert_eq!(
        metadata["resource"],
        format!("http://{addr}/mcp"),
        "{metadata}"
    );

    let wrong = raw_post(addr, Some(&format!("Bearer {}", "x".repeat(40)))).await;
    assert!(wrong.starts_with("HTTP/1.1 401"), "{wrong}");

    let served = raw_post(addr, Some(&format!("Bearer {token}"))).await;
    assert!(served.starts_with("HTTP/1.1 200"), "{served}");
}

/// The first-party client, given the token, holds a whole session.
#[tokio::test]
async fn http_bearer_auth_serves_a_client_with_the_token() {
    let dir = tempfile::TempDir::new().unwrap();
    let (settings, token) = bearer_settings(&dir);
    let addr = serve(&settings, "http").await;

    let transport = turbomcp::client::HttpClientTransport::new(format!("http://{addr}/mcp"))
        .expect("transport")
        .with_bearer(token);
    let client = builder()
        .connect(transport)
        .await
        .expect("connect with the token");
    assert_session_works(&client).await;

    assert!(
        turbomcp::client::connect_http(builder(), format!("http://{addr}/mcp"))
            .await
            .is_err(),
        "a client without the token is refused"
    );
}

/// WebSocket needs the token as much as HTTP does: an upgrade without it is
/// refused before any message is read.
#[cfg(feature = "websocket")]
#[tokio::test]
async fn websocket_needs_the_token_when_auth_is_on() {
    let dir = tempfile::TempDir::new().unwrap();
    let (settings, token) = bearer_settings(&dir);
    let addr = serve(&settings, "websocket").await;

    let upgrade = "Upgrade: websocket\r\nConnection: Upgrade\r\n\
                   Sec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\nSec-WebSocket-Version: 13\r\n";
    let path = turbovault::security::WEBSOCKET_PATH;
    let (refused, _) = raw_get(addr, path, upgrade).await;
    assert!(refused.starts_with("HTTP/1.1 401"), "{refused}");

    let with_token = format!("{upgrade}Authorization: Bearer {token}\r\n");
    let (accepted, _) = raw_get(addr, path, &with_token).await;
    assert!(accepted.starts_with("HTTP/1.1 101"), "{accepted}");
}
