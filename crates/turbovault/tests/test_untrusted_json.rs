//! A client's message is untrusted input, and a stack overflow aborts the
//! whole server. serde_json holds parsing to 128 levels of nesting, but
//! before 1.0.157 a message could nest JSON inside
//! `$serde_json::private::RawValue` strings and pass that limit
//! (RUSTSEC-2026-0650). TurboMCP turns on serde_json's `raw_value` feature,
//! so every TurboVault build parsed those strings. The real binary, spawned
//! over stdio, must answer the next request after such a message.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tempfile::TempDir;

/// The advisory's payload: `layers` strings, each holding 120 levels of
/// arrays around the next.
fn nested_raw_value(layers: usize) -> String {
    let mut nested = "1".to_string();
    for _ in 0..layers {
        let text = format!("{}{nested}{}", "[".repeat(120), "]".repeat(120))
            .replace('\\', "\\u005c")
            .replace('"', "\\u0022");
        nested = format!(r#"{{"$serde_json::private::RawValue":"{text}"}}"#);
    }
    nested
}

#[test]
fn a_deeply_nested_raw_value_does_not_crash_the_server() {
    let vault = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let mut server = Command::new(env!("CARGO_BIN_EXE_turbovault"))
        .arg("--vault")
        .arg(vault.path())
        .arg("--init")
        // Keep the spawned server's vault registry out of the user's cache.
        .env("XDG_CACHE_HOME", cache.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn the server");

    let mut stdin = server.stdin.take().unwrap();
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":1,"method":"ping","params":{}}}"#,
        nested_raw_value(100)
    )
    .unwrap();
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":2,"method":"initialize","params":{{"protocolVersion":"2025-06-18","capabilities":{{}},"clientInfo":{{"name":"untrusted-json","version":"0"}}}}}}"#
    )
    .unwrap();
    stdin.flush().unwrap();

    let (lines, replies) = mpsc::channel();
    let stdout = server.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if lines.send(line).is_err() {
                break;
            }
        }
    });

    let deadline = Instant::now() + Duration::from_secs(30);
    let answered = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match replies.recv_timeout(left) {
            Ok(line) => {
                let Ok(reply) = serde_json::from_str::<serde_json::Value>(&line) else {
                    continue;
                };
                if reply["id"] == 2 {
                    break reply;
                }
            }
            Err(_) => {
                let exit = server.try_wait().ok().flatten();
                let _ = server.kill();
                panic!("the server never answered initialize (exit: {exit:?})");
            }
        }
    };
    let _ = server.kill();
    assert!(
        answered["result"]["serverInfo"].is_object(),
        "initialize failed: {answered}"
    );
}
