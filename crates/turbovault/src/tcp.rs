//! The TCP transport, served with a check TurboMCP's own loop doesn't make.
//!
//! The transport reads newline-delimited JSON-RPC, and a web page can open a
//! connection to a local port with an ordinary cross-origin `fetch`. The
//! browser writes an HTTP request: its request line and headers fail to
//! parse and are skipped, and each line of the body after them runs as a
//! JSON-RPC request. A page needs no response to delete a note, and a
//! simple POST needs no preflight, so any page the user visits could drive
//! the vault. Every JSON-RPC message starts with `{` or `[`, and every
//! HTTP request starts with a method name, so a connection is refused
//! unless the first thing it sends is JSON.

use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpListener;
use turbomcp_server::transport::LineTransportRunner;
use turbomcp_server::{ConnectionCounter, McpHandler, RequestContext, ServerConfig};

/// Serve `handler` on TCP at `addr` until the process ends, refusing any
/// connection whose first bytes are not a JSON-RPC message.
///
/// Otherwise this is TurboMCP's TCP transport: `config` sets the protocol,
/// the message size limit and the connection limit, and each connection is
/// a session of its own.
pub async fn serve<H: McpHandler>(
    handler: H,
    addr: &str,
    config: ServerConfig,
) -> std::io::Result<()> {
    handler
        .on_initialize()
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|e| std::io::Error::new(e.kind(), format!("Failed to bind to {addr}: {e}")))?;
    let connections = Arc::new(ConnectionCounter::new(
        config.connection_limits.max_tcp_connections,
    ));
    tracing::info!(
        "MCP server listening on tcp://{addr} (max {} connections)",
        connections.max()
    );

    loop {
        let (stream, peer) = listener.accept().await?;
        let Some(slot) = connections.try_acquire_arc() else {
            tracing::warn!(
                "Connection from {peer} refused: at capacity ({}/{})",
                connections.current(),
                connections.max()
            );
            continue;
        };
        let handler = handler.clone();
        let config = config.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let (reader, writer) = stream.into_split();
            let mut reader = BufReader::new(reader);
            match opens_with_json(&mut reader).await {
                Ok(true) => {}
                Ok(false) => {
                    tracing::warn!(
                        "Connection from {peer} refused: it did not open with a JSON-RPC \
                         message (a web page's request looks like this)"
                    );
                    return;
                }
                Err(error) => {
                    tracing::debug!("TCP connection from {peer} ended before a message: {error}");
                    return;
                }
            }
            let runner = LineTransportRunner::with_config(handler, config);
            if let Err(error) = runner.run(reader, writer, RequestContext::tcp).await {
                tracing::error!("TCP connection error from {peer}: {error}");
            }
            tracing::debug!("TCP connection from {peer} closed");
        });
    }
}

/// Whether the first thing `reader` holds, past any whitespace, opens a JSON
/// value: `{` for a message, `[` for a batch. Whitespace is consumed; the
/// byte that decides is left for the transport to read. A connection that
/// closes first is `Ok(false)`.
pub async fn opens_with_json<R>(reader: &mut R) -> std::io::Result<bool>
where
    R: AsyncBufReadExt + Unpin,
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
