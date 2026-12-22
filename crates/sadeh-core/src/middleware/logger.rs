use std::io::Write;
use std::time::Instant;

use serde_json::json;

use crate::error::SadehError;
use crate::http::{CoreRequest, CoreResponse};
use crate::middleware::Middleware;

/// Output format for the Rust-native request logger middleware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoggerFormat {
    Dev,
    Tiny,
    Json,
}

impl LoggerFormat {
    pub fn parse(raw: &str) -> Result<Self, SadehError> {
        match raw.to_ascii_lowercase().as_str() {
            "dev" => Ok(Self::Dev),
            "tiny" => Ok(Self::Tiny),
            "json" => Ok(Self::Json),
            other => Err(SadehError::config(format!(
                "unsupported logger format '{other}' (expected 'dev', 'tiny', or 'json')"
            ))),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LoggerConfig {
    pub format: LoggerFormat,
    /// Optional path prefixes skipped from logging (e.g. `["/health"]`).
    pub skip_paths: Vec<String>,
}

impl Default for LoggerConfig {
    fn default() -> Self {
        Self {
            format: LoggerFormat::Dev,
            skip_paths: Vec::new(),
        }
    }
}

pub struct LoggerMiddleware {
    config: LoggerConfig,
}

impl LoggerMiddleware {
    pub fn new(config: LoggerConfig) -> Self {
        Self { config }
    }
}

impl Middleware for LoggerMiddleware {
    fn after(&self, req: &CoreRequest, resp: &mut CoreResponse, started_at: Instant) {
        let path = req.path();
        if self.config.skip_paths.iter().any(|p| p == path) {
            return;
        }
        let elapsed_ms = started_at.elapsed().as_secs_f64() * 1000.0;
        let status = resp.status.as_u16();
        let bytes = resp.body.len();
        let line = match self.config.format {
            LoggerFormat::Dev => {
                format!(
                    "{} {} {} {:.2}ms {}b\n",
                    req.method, path, status, elapsed_ms, bytes
                )
            }
            LoggerFormat::Tiny => {
                format!("{} {} {} - {} {:.2}ms\n", req.method, path, status, bytes, elapsed_ms)
            }
            LoggerFormat::Json => {
                let mut encoded = serde_json::to_string(&json!({
                    "method": req.method.as_str(),
                    "path": path,
                    "status": status,
                    "duration_ms": (elapsed_ms * 100.0).round() / 100.0,
                    "bytes": bytes,
                    "request_id": req.request_id,
                    "ip": req.remote_addr.ip().to_string(),
                }))
                .unwrap_or_else(|_| "{\"error\":\"log serialization failed\"}".to_owned());
                encoded.push('\n');
                encoded
            }
        };
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(line.as_bytes());
    }
}
