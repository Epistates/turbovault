//! Logs, traces and metrics: the `tracing` subscriber every transport logs
//! through, the optional OTLP export of traces and metrics, and the optional
//! Prometheus endpoint.

use std::net::{Ipv4Addr, SocketAddr};

use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

/// How the process reports what it does.
#[derive(Debug, Clone, Default)]
pub(crate) struct ObservabilitySettings {
    /// The service name traces and metrics are reported under.
    pub service_name: String,
    /// The log filter when `RUST_LOG` is not set.
    pub log_filter: String,
    /// Log JSON rather than human-readable lines.
    pub json_logs: bool,
    /// Log to stderr rather than stdout. On stdio, stdout is the MCP channel.
    pub stderr: bool,
    /// Export traces and metrics over OTLP to this collector.
    pub otlp_endpoint: Option<String>,
    /// Serve Prometheus metrics on this port, on 127.0.0.1.
    pub metrics_port: Option<u16>,
}

/// Keeps the OTLP exporters running. Dropping it flushes what is pending.
#[must_use = "dropping the guard stops the OTLP export"]
pub(crate) struct ObservabilityGuard {
    _otlp: Option<turbomcp::telemetry::TelemetryGuard>,
}

/// Install the subscriber, and start the OTLP export and the Prometheus
/// endpoint when they are asked for. Call once, inside the Tokio runtime.
pub(crate) fn init(
    settings: &ObservabilitySettings,
) -> Result<ObservabilityGuard, Box<dyn std::error::Error>> {
    let otlp = match &settings.otlp_endpoint {
        Some(endpoint) => Some(turbomcp::telemetry::init_otlp_providers(
            turbomcp::telemetry::OtlpConfig::new(&settings.service_name).with_endpoint(endpoint),
        )?),
        None => None,
    };
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(&settings.log_filter));
    let fmt = tracing_subscriber::fmt::layer();
    let fmt = match (settings.json_logs, settings.stderr) {
        (true, true) => fmt.json().with_writer(std::io::stderr).boxed(),
        (true, false) => fmt.json().boxed(),
        (false, true) => fmt.with_writer(std::io::stderr).boxed(),
        (false, false) => fmt.boxed(),
    };
    tracing_subscriber::registry()
        .with(filter)
        .with(otlp.as_ref().map(|guard| guard.tracing_layer()))
        .with(fmt)
        .try_init()?;
    if let Some(endpoint) = &settings.otlp_endpoint {
        tracing::info!("Exporting traces and metrics over OTLP to {endpoint}");
    }
    if let Some(port) = settings.metrics_port {
        serve_prometheus(port)?;
        tracing::info!("Serving Prometheus metrics on http://127.0.0.1:{port}/metrics");
    }
    Ok(ObservabilityGuard { _otlp: otlp })
}

/// Serve the metrics [`crate::metrics`] records in the Prometheus text
/// format at `http://127.0.0.1:<port>/metrics`. Loopback only: the counts
/// name every tool called, which is not for the network to read.
fn serve_prometheus(port: u16) -> Result<(), String> {
    metrics_exporter_prometheus::PrometheusBuilder::new()
        .with_http_listener(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
        .install()
        .map_err(|error| format!("cannot serve Prometheus metrics on port {port}: {error}"))
}
