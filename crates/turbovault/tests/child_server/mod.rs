//! The real `turbovault` binary, spawned as a child process and driven over
//! stdio by the first-party client: nothing in process, so every request
//! crosses the JSON-RPC framing a host would use.

#![allow(dead_code)]

use std::ops::Deref;
use std::path::Path;

use serde_json::{Map, Value};
use tokio::process::Command;
use turbomcp::client::{Client, ClientBuilder, ClientResult, ServerProcess, connect_child};
use turbomcp::neutral::CallToolResult;

/// A connected client and the server process it talks to. Dropping it kills
/// the server.
pub struct ChildServer {
    pub client: Client,
    process: ServerProcess,
}

impl Deref for ChildServer {
    type Target = Client;

    fn deref(&self) -> &Client {
        &self.client
    }
}

/// Start the binary with `args`, its vault registry under `cache_home` so a
/// run never touches the cache of the person running it, and connect.
pub async fn spawn(args: &[String], cache_home: &Path) -> ChildServer {
    spawn_with(
        ClientBuilder::new("turbovault-tests", "1.0.0"),
        args,
        cache_home,
    )
    .await
}

/// [`spawn`], connecting with `builder` (a forced protocol revision, say).
pub async fn spawn_with(builder: ClientBuilder, args: &[String], cache_home: &Path) -> ChildServer {
    let mut command = Command::new(env!("CARGO_BIN_EXE_turbovault"));
    command.args(args).env("XDG_CACHE_HOME", cache_home);
    let (client, process) = connect_child(builder, command)
        .await
        .expect("the server starts and answers the handshake over stdio");
    ChildServer { client, process }
}

/// `arguments` as a JSON object; anything else is an empty one.
pub fn object(arguments: Value) -> Map<String, Value> {
    match arguments {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// Call `name` with `arguments` over the wire.
pub async fn call_raw(
    client: &Client,
    name: &str,
    arguments: Value,
) -> ClientResult<CallToolResult> {
    client.call_tool(name).arguments(object(arguments)).await
}

/// The tool's payload: its structured content, or else its first text block
/// read as JSON.
pub fn payload(result: &CallToolResult) -> Value {
    if let Some(structured) = &result.structured_content {
        return structured.clone();
    }
    let text = result
        .text_content()
        .unwrap_or_else(|| panic!("no text content in the tool result: {result:?}"));
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("the tool's text content is not JSON ({e}): {text}"))
}

/// Call `name`, require that it succeeded, and return its payload.
pub async fn call(client: &Client, name: &str, arguments: Value) -> Value {
    let result = call_raw(client, name, arguments)
        .await
        .unwrap_or_else(|e| panic!("{name} failed as a request: {e}"));
    assert!(
        !result.is_error,
        "{name} returned a tool error: {}",
        result.text_content().unwrap_or_default()
    );
    payload(&result)
}

/// Whether a call was refused, as a tool error or a protocol one.
pub fn refused(result: &ClientResult<CallToolResult>) -> bool {
    match result {
        Ok(result) => result.is_error,
        Err(_) => true,
    }
}
