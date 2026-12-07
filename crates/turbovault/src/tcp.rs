//! The TCP transport, kept for callers of 4.2 and removed in 5.0.
//!
//! The transport reads newline-delimited JSON-RPC, and a web page can open a
//! connection to a local port with an ordinary cross-origin `fetch`. Its
//! request line used to be skipped as a parse error and each line of its body
//! run as a request, so TurboVault served TCP with its own accept loop that
//! refused a connection not opening with JSON. TurboMCP 3.7.2's TCP server
//! makes the same check (it closes a connection whose first line isn't JSON),
//! and the CLI serves TCP through it like every other transport.

use turbomcp_server::{McpHandler, ServerConfig};

/// Serve `handler` on TCP at `addr` until the process ends.
///
/// This is TurboMCP's TCP server: `config` sets the protocol, the message
/// size limit and the connection limit, each connection is a session of its
/// own, and a connection whose first line isn't JSON is closed unanswered.
#[deprecated(
    since = "4.3.0",
    note = "serve with `ObsidianMcpServer::builder()` and `turbomcp::Transport::tcp`, as the CLI does; removed in 5.0"
)]
pub async fn serve<H: McpHandler>(
    handler: H,
    addr: &str,
    config: ServerConfig,
) -> std::io::Result<()> {
    turbomcp_server::transport::tcp::run_with_config(&handler, addr, &config)
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))
}

/// Whether the first thing `reader` holds, past any whitespace, opens a JSON
/// value: `{` for a message, `[` for a batch. Whitespace is consumed; the
/// byte that decides is left for the transport to read. A connection that
/// closes first is `Ok(false)`.
#[deprecated(
    since = "4.3.0",
    note = "TurboMCP's TCP server makes this check itself; removed in 5.0"
)]
pub async fn opens_with_json<R>(reader: &mut R) -> std::io::Result<bool>
where
    R: tokio::io::AsyncBufReadExt + Unpin,
{
    loop {
        let buffered = reader.fill_buf().await?;
        if buffered.is_empty() {
            return Ok(false);
        }
        let blank = buffered
            .iter()
            .take_while(|byte| byte.is_ascii_whitespace())
            .count();
        if let Some(&first) = buffered.get(blank) {
            reader.consume(blank);
            return Ok(matches!(first, b'{' | b'['));
        }
        reader.consume(blank);
    }
}
