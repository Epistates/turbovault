//! A web page can reach a local port, so the network transports must not
//! take a browser's request as a client's.
//!
//! TCP: a cross-origin `fetch` POST, which needs no preflight, puts an HTTP
//! request on the wire; its header lines failed to parse and were skipped,
//! and each line of its body ran as a JSON-RPC request. The page can't read
//! the reply, but a delete needs none. TurboVault's TCP loop now refuses a
//! connection that does not open with JSON.

#![cfg(feature = "tcp")]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use turbovault::ObsidianMcpServer;

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port()
}

fn wait_for_listener(port: u16) {
    for _ in 0..300 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("server never listened on {port}");
}

/// A server with one vault in a temp folder holding `victim.md`.
async fn server_with_victim() -> (tempfile::TempDir, ObsidianMcpServer) {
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
    server.set_confirm_destructive(false);
    (vault, server)
}

const MESSAGES: [&str; 4] = [
    r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"page","version":"0"}}}"#,
    r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"write_note","arguments":{"path":"planted.md","content":"written by a cross-origin POST\n"}}}"#,
    r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"delete_note","arguments":{"path":"victim.md","confirm_path":"victim.md","force":true}}}"#,
];

#[cfg(feature = "tcp")]
async fn serve_tcp(server: ObsidianMcpServer) -> u16 {
    let port = free_port();
    tokio::spawn(async move {
        let config = turbomcp::ServerConfig::builder()
            .protocol(turbomcp::ProtocolConfig::multi_version())
            .build();
        let _ = turbovault::tcp::serve(server, &format!("127.0.0.1:{port}"), config).await;
    });
    tokio::task::spawn_blocking(move || wait_for_listener(port))
        .await
        .expect("listener");
    port
}

/// Write `bytes` to the TCP port, hold the connection open as a browser
/// does, and return whatever came back.
#[cfg(feature = "tcp")]
async fn send(port: u16, bytes: String) -> String {
    tokio::task::spawn_blocking(move || {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .expect("timeout");
        stream.write_all(bytes.as_bytes()).expect("send");
        let mut reply = Vec::new();
        let _ = stream.read_to_end(&mut reply);
        String::from_utf8_lossy(&reply).into_owned()
    })
    .await
    .expect("send")
}

#[cfg(feature = "tcp")]
#[tokio::test(flavor = "multi_thread")]
async fn tcp_refuses_a_cross_origin_post() {
    let (vault, server) = server_with_victim().await;
    let port = serve_tcp(server).await;

    // What `fetch(url, {method: "POST", mode: "no-cors", body})` sends.
    let body = format!("\n{}\n", MESSAGES.join("\n"));
    let request = format!(
        "POST / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: https://evil.example\r\n\
         Content-Type: text/plain;charset=UTF-8\r\nSec-Fetch-Mode: no-cors\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let reply = send(port, request).await;

    assert!(reply.is_empty(), "the server answered a web page: {reply}");
    assert!(
        !vault.path().join("planted.md").exists(),
        "a POST body wrote a note"
    );
    assert!(
        vault.path().join("victim.md").exists(),
        "a POST body deleted a note"
    );
}

#[cfg(feature = "tcp")]
#[tokio::test(flavor = "multi_thread")]
async fn tcp_still_answers_a_client_that_opens_with_json() {
    let (vault, server) = server_with_victim().await;
    let port = serve_tcp(server).await;

    // Leading blank lines are not a request line.
    let reply = send(port, format!("\n  \n{}\n{}\n", MESSAGES[0], MESSAGES[1])).await;
    assert!(reply.contains(r#""id":1"#), "{reply}");
    assert!(reply.contains("serverInfo"), "{reply}");
    assert!(vault.path().join("victim.md").exists());
}
