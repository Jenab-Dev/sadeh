pub mod body_limit;
pub mod body_parser;
pub mod compression;
pub mod cors;
pub mod ip_filter;
pub mod logger;
pub mod rate_limit;
pub mod security_headers;

use std::sync::Arc;
use std::time::Instant;

use http::HeaderMap;

use crate::http::{CoreRequest, CoreResponse};

pub use body_limit::{BodyLimitConfig, BodyLimitPostMiddleware, BodyLimitPreMiddleware};
pub use body_parser::{JsonParserConfig, JsonParserMiddleware, ParsedBody, UrlEncodedConfig, UrlEncodedMiddleware};
pub use compression::{CompressionConfig, CompressionMiddleware};
pub use cors::{CorsConfig, CorsMiddleware};
pub use ip_filter::{IpFilterConfig, IpFilterMiddleware};
pub use logger::{LoggerConfig, LoggerFormat, LoggerMiddleware};
pub use rate_limit::{RateLimitConfig, RateLimitMiddleware};
pub use security_headers::{SecurityHeadersConfig, SecurityHeadersMiddleware};

/// Control flow returned by a Rust middleware before phase.
pub enum MiddlewareAction {
    Continue,
    Respond(CoreResponse),
}

/// Phase when a Rust-native middleware runs in the request pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MiddlewarePhase {
    /// Runs before routing and before body collection (e.g., logger start, CORS preflight).
    PreRoute,
    /// Runs after body collection and before handler dispatch (e.g., JSON/form parsing).
    PostBody,
}

/// Runtime-agnostic native middleware executed directly inside `sadeh-core`.
pub trait Middleware: Send + Sync + 'static {
    fn phase(&self) -> MiddlewarePhase {
        MiddlewarePhase::PreRoute
    }

    fn before(&self, _req: &mut CoreRequest) -> MiddlewareAction {
        MiddlewareAction::Continue
    }

    fn after(&self, _req: &CoreRequest, _resp: &mut CoreResponse, _started_at: Instant) {}

    /// Copy only the request headers this middleware inspects inside `after(...)`.
    /// Lets `service.rs` avoid cloning the entire `HeaderMap` on every request.
    fn copy_after_headers(&self, _src: &HeaderMap, _dst: &mut HeaderMap) {}

    /// Whether `after` inspects any request header.
    fn needs_after_headers(&self) -> bool {
        false
    }
}

#[derive(Clone)]
struct RegisteredMiddleware {
    prefix: String,
    is_root: bool,
    middleware: Arc<dyn Middleware>,
}

/// Ordered collection of Rust-native middleware with segment-boundary prefix scoping.
#[derive(Clone, Default)]
pub struct MiddlewareStack {
    entries: Vec<RegisteredMiddleware>,
    has_pre_route: bool,
    has_post_body: bool,
    all_pre_root: bool,
    all_post_root: bool,
    needs_after_headers: bool,
}

impl MiddlewareStack {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            has_pre_route: false,
            has_post_body: false,
            all_pre_root: true,
            all_post_root: true,
            needs_after_headers: false,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn needs_after_headers(&self) -> bool {
        self.needs_after_headers
    }

    /// Copy only the headers actually inspected by registered `after` hooks.
    pub fn copy_after_headers(&self, src: &HeaderMap) -> HeaderMap {
        if !self.needs_after_headers {
            return HeaderMap::new();
        }
        let mut dst = HeaderMap::with_capacity(2);
        for entry in &self.entries {
            entry.middleware.copy_after_headers(src, &mut dst);
        }
        dst
    }

    pub fn push(&mut self, prefix: impl Into<String>, middleware: Arc<dyn Middleware>) {
        let mut p = prefix.into();
        if p.is_empty() {
            p.push('/');
        } else if !p.starts_with('/') {
            p.insert(0, '/');
        }
        while p.len() > 1 && p.ends_with('/') {
            p.pop();
        }
        let is_root = p == "/";
        match middleware.phase() {
            MiddlewarePhase::PreRoute => {
                self.has_pre_route = true;
                if !is_root {
                    self.all_pre_root = false;
                }
            }
            MiddlewarePhase::PostBody => {
                self.has_post_body = true;
                if !is_root {
                    self.all_post_root = false;
                }
            }
        }
        if middleware.needs_after_headers() {
            self.needs_after_headers = true;
        }
        self.entries.push(RegisteredMiddleware {
            prefix: p,
            is_root,
            middleware,
        });
    }

    pub fn run_phase(&self, phase: MiddlewarePhase, req: &mut CoreRequest) -> Option<CoreResponse> {
        let (has_any, all_root) = match phase {
            MiddlewarePhase::PreRoute => (self.has_pre_route, self.all_pre_root),
            MiddlewarePhase::PostBody => (self.has_post_body, self.all_post_root),
        };
        if !has_any {
            return None;
        }
        // Avoid heap-allocating `req.path().to_string()` when every middleware is mounted at `/`.
        let owned_path = if all_root {
            None
        } else {
            Some(req.path().to_owned())
        };
        for entry in &self.entries {
            if entry.middleware.phase() != phase {
                continue;
            }
            if !entry.is_root {
                let p = owned_path.as_deref().unwrap_or("");
                if !path_matches_prefix(p, &entry.prefix) {
                    continue;
                }
            }
            if let MiddlewareAction::Respond(resp) = entry.middleware.before(req) {
                return Some(resp);
            }
        }
        None
    }

    /// Runs `after` hooks in reverse registration order across all matching middleware.
    pub fn run_after(&self, req: &CoreRequest, resp: &mut CoreResponse, started_at: Instant) {
        if self.entries.is_empty() {
            return;
        }
        let path = req.path();
        for entry in self.entries.iter().rev() {
            if entry.is_root || path_matches_prefix(path, &entry.prefix) {
                entry.middleware.after(req, resp, started_at);
            }
        }
    }
}

/// Segment-boundary prefix match: `/api` matches `/api` and `/api/users`, NOT `/apiv2`.
pub fn path_matches_prefix(path: &str, prefix: &str) -> bool {
    if prefix == "/" {
        return true;
    }
    let norm_prefix = prefix.trim_end_matches('/');
    if norm_prefix.is_empty() {
        return true;
    }
    if path == norm_prefix {
        return true;
    }
    path.strip_prefix(norm_prefix)
        .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::path_matches_prefix;

    #[test]
    fn prefix_matching_enforces_segment_boundary() {
        assert!(path_matches_prefix("/anything", "/"));
        assert!(path_matches_prefix("/api", "/api"));
        assert!(path_matches_prefix("/api/", "/api"));
        assert!(path_matches_prefix("/api/users", "/api"));
        assert!(path_matches_prefix("/api/users/1", "/api/"));
        assert!(!path_matches_prefix("/apiv2", "/api"));
        assert!(!path_matches_prefix("/apiv2/users", "/api"));
        assert!(!path_matches_prefix("/other", "/api"));
    }
}
