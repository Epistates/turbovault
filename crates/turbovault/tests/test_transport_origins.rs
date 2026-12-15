//! A web page can reach a local port, so the network transports must not
//! take a browser's request as a client's.
//!
//! HTTP: on 2026-07-28 a single POST is a whole request, with no handshake
//! before it, so a page's cross-origin `fetch` could call a tool. A request
//! that carries an Origin the operator has not listed is refused before it
//! is read.
//!
//! WebSocket: a page can read what a WebSocket sends back. Only configured
//! origins are admitted, localhost included.

#![cfg(feature = "http")]

use std::net::SocketAddr;
use std::time::Duration;

use turbomcp::http::Http;
use turbovault::ObsidianMcpServer;
use turbovault::security::SecuritySettings;

/// A server with one vault in a temp folder holding `victim.md`, served for
/// `transport` with `origins` allowed, and where it listens.
async fn serve_victim(origins: &[&str], transport: &str) -> (tempfile::TempDir, SocketAddr) {
    let vault = tempfile::TempDir::new().expect("temp vault");
    std::fs::write(vault.path().join("victim.md"), "# Victim\n\nimportant\n").expect("victim");
    let server = ObsidianMcpServer::new().expect("server");
    server
        .multi_vault()
        .add_vault(
            turbovault_core::VaultConfig::builder("default", vault.path())
                .build()
                .expect("vault config"),
        )
        .await
        .expect("register vault");
    server
        .multi_vault()
        .set_active_vault("default")
        .await
        .expect("activate vault");
    server.set_confirm_destructive(false);

    let settings = SecuritySettings {
        allowed_origins: origins.iter().map(|origin| origin.to_string()).collect(),
        ..Default::default()
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let config = turbovault::security::http_config(&settings, transport, "127.0.0.1", addr.port())
        .expect("the settings are valid");
    let runtime = server.into_runtime();
    tokio::spawn(async move {
        let _ = runtime
            .serve(Http::listener(listener).with_config(config))
            .await;
    });
    (vault, addr)
}

/// Write `request` to `addr` and return the status line.
async fn status_of(addr: SocketAddr, request: String) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
    stream.write_all(request.as_bytes()).await.expect("send");
    let mut response = Vec::new();
    let mut buf = [0u8; 1024];
    // The status line is all that's needed, and a WebSocket that upgraded
    // stays open, so read until the first line ends.
    while !response.windows(2).any(|pair| pair == b"\r\n") {
        match tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf)).await {
            Ok(Ok(read)) if read > 0 => response.extend_from_slice(&buf[..read]),
            _ => break,
        }
    }
    String::from_utf8_lossy(&response)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string()
}

/// A stateless (2026-07-28) `tools/call` of `name` with `arguments`, posted
/// with `origin` if given: what a page's `fetch` would send.
fn tool_call_post(addr: SocketAddr, origin: Option<&str>, name: &str, arguments: &str) -> String {
    let body = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"_meta":{{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{{"name":"page","version":"0"}},"io.modelcontextprotocol/clientCapabilities":{{}}}},"name":"{name}","arguments":{arguments}}}}}"#
    );
    let origin = origin
        .map(|origin| format!("Origin: {origin}\r\n"))
        .unwrap_or_default();
    format!(
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\n{origin}Content-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\nMCP-Protocol-Version: 2026-07-28\r\n\
         Mcp-Method: tools/call\r\nMcp-Name: {name}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[tokio::test]
async fn http_refuses_a_tool_call_from_a_page_it_does_not_know() {
    let (vault, addr) = serve_victim(&[], "http").await;

    // A client that sends no Origin is not a browser, and is served: the
    // request is one the server runs.
    let planted = r#"{"path":"planted.md","content":"written by a POST\n"}"#;
    let status = status_of(addr, tool_call_post(addr, None, "write_note", planted)).await;
    assert!(status.contains("200"), "no Origin: {status}");
    assert!(
        vault.path().join("planted.md").exists(),
        "the request is one that writes"
    );

    for origin in [
        "https://evil.example",
        "http://localhost:4321",
        "http://127.0.0.1:4321",
    ] {
        let delete = r#"{"path":"victim.md","confirm_path":"victim.md","on_backlinks":"force"}"#;
        let status = status_of(
            addr,
            tool_call_post(addr, Some(origin), "delete_note", delete),
        )
        .await;
        assert!(status.contains("403"), "Origin {origin}: {status}");
        assert!(
            vault.path().join("victim.md").exists(),
            "Origin {origin}: a page deleted a note"
        );
    }
}

#[tokio::test]
async fn http_serves_a_page_the_operator_lists() {
    let (vault, addr) = serve_victim(&["https://app.example.com"], "http").await;
    let planted = r#"{"path":"planted.md","content":"written by a listed page\n"}"#;
    let status = status_of(
        addr,
        tool_call_post(addr, Some("https://app.example.com"), "write_note", planted),
    )
    .await;
    assert!(status.contains("200"), "a listed origin: {status}");
    assert!(vault.path().join("planted.md").exists());
}

#[cfg(feature = "websocket")]
async fn upgrade_status(origins: &[&str], origin: Option<&str>) -> String {
    let (_vault, addr) = serve_victim(origins, "websocket").await;
    let mut request = format!(
        "GET {} HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\n\
         Connection: Upgrade\r\nSec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\n\
         Sec-WebSocket-Version: 13\r\n",
        turbovault::security::WEBSOCKET_PATH
    );
    if let Some(origin) = origin {
        request.push_str(&format!("Origin: {origin}\r\n"));
    }
    request.push_str("\r\n");
    status_of(addr, request).await
}

#[cfg(feature = "websocket")]
#[tokio::test]
async fn websocket_admits_only_configured_origins() {
    for origin in [
        "https://evil.example",
        "http://localhost:4321",
        "http://127.0.0.1:4321",
    ] {
        let status = upgrade_status(&[], Some(origin)).await;
        assert!(status.contains("403"), "Origin {origin}: {status}");
    }
    // A client that sends no Origin is not a browser.
    let status = upgrade_status(&[], None).await;
    assert!(status.contains("101"), "no Origin: {status}");
    // An origin the operator lists is admitted, localhost or not.
    let status = upgrade_status(&["http://localhost:4321"], Some("http://localhost:4321")).await;
    assert!(status.contains("101"), "a listed origin: {status}");
}
