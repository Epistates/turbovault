//! The tool-call metrics TurboVault has always exposed for Prometheus:
//! `mcp_tool_calls_total` (by `tool` and `status`) and
//! `mcp_tool_duration_seconds` (by `tool`).
//!
//! Recorded through the `metrics` facade, so they cost nothing until the
//! binary installs a recorder (`--metrics-port`).

/// One finished tool call: whether it succeeded and how long it took.
pub(crate) fn record_tool_call(tool: &str, success: bool, duration_seconds: f64) {
    let status = if success { "success" } else { "error" };
    metrics::counter!(
        "mcp_tool_calls_total",
        "tool" => tool.to_string(),
        "status" => status,
    )
    .increment(1);
    metrics::histogram!("mcp_tool_duration_seconds", "tool" => tool.to_string())
        .record(duration_seconds);
}
