use std::time::Duration;

use crate::error::SadehError;

/// Default maximum request body size: 10 MiB.
pub const DEFAULT_MAX_BODY_BYTES: usize = 10 * 1024 * 1024;
/// Default maximum concurrent open TCP connections.
pub const DEFAULT_MAX_CONNECTIONS: usize = 4096;

/// Runtime-agnostic server configuration with secure defaults.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Interface/IP to bind (default: loopback only for safe development).
    pub host: String,
    /// TCP port to bind. Pass `0` to let the OS assign an ephemeral port.
    pub port: u16,
    /// Maximum concurrent open connections enforced via semaphore.
    pub max_connections: usize,
    /// Maximum request body size accepted before returning `413 Payload Too Large`.
    pub max_body_bytes: usize,
    /// End-to-end handler execution timeout before returning `504 Gateway Timeout`.
    pub request_timeout: Duration,
    /// HTTP/1.1 header read timeout (also governs idle keep-alive sockets in hyper).
    /// Set to `None` to disable if a reverse proxy manages idle timeouts.
    pub header_read_timeout: Option<Duration>,
    /// Enable HTTP/1.1 keep-alive.
    pub keep_alive: bool,
    /// Grace period to drain in-flight requests after shutdown is triggered.
    pub shutdown_timeout: Duration,
    /// Attach/propagate validated `x-request-id` headers automatically.
    pub enable_request_id: bool,
    /// Whether proxy headers such as `X-Forwarded-For` are trusted.
    /// Defaults to `false` so client IPs cannot be spoofed directly.
    pub trust_proxy: bool,
    /// Optional Prometheus exposition endpoint served directly by Rust (e.g. `"/metrics"`).
    pub metrics_path: Option<String>,
    /// Automatic WebSocket Ping heartbeat interval (set to `None` to disable).
    pub ws_heartbeat_interval: Option<Duration>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_owned(),
            port: 3000,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            request_timeout: Duration::from_secs(30),
            header_read_timeout: Some(Duration::from_secs(30)),
            keep_alive: true,
            shutdown_timeout: Duration::from_secs(10),
            enable_request_id: true,
            trust_proxy: false,
            metrics_path: None,
            ws_heartbeat_interval: Some(Duration::from_secs(30)),
        }
    }
}

impl ServerConfig {
    /// Validate configuration invariants before binding sockets.
    pub fn validate(&self) -> Result<(), SadehError> {
        if self.host.trim().is_empty() {
            return Err(SadehError::config("host must not be empty"));
        }
        if self.max_connections == 0 {
            return Err(SadehError::config("max_connections must be greater than 0"));
        }
        if self.request_timeout.is_zero() {
            return Err(SadehError::config("request_timeout must be greater than 0"));
        }
        if self.shutdown_timeout.is_zero() {
            return Err(SadehError::config("shutdown_timeout must be greater than 0"));
        }
        Ok(())
    }
}
