use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use http::header::{HeaderName, HeaderValue, RETRY_AFTER};
use http::StatusCode;

use crate::error::SadehError;
use crate::http::{CoreRequest, CoreResponse};
use crate::middleware::{Middleware, MiddlewareAction, MiddlewarePhase};

static X_RATELIMIT_LIMIT: HeaderName = HeaderName::from_static("x-ratelimit-limit");
static X_RATELIMIT_REMAINING: HeaderName = HeaderName::from_static("x-ratelimit-remaining");
static X_RATELIMIT_RESET: HeaderName = HeaderName::from_static("x-ratelimit-reset");

const EVICT_THRESHOLD: usize = 4096;

#[derive(Debug, Clone)]
pub struct RateLimitConfig {
    pub max_requests: u64,
    pub window: Duration,
    /// Optional header used as key when running behind a trusted reverse proxy.
    /// Defaults to `None` (client socket IP).
    pub key_header: Option<String>,
    /// Maximum tracked keys before evicting expired entries (prevents memory DoS).
    pub max_tracked_keys: usize,
    pub message: String,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            max_requests: 100,
            window: Duration::from_secs(60),
            key_header: None,
            max_tracked_keys: 50_000,
            message: "Too Many Requests".to_owned(),
        }
    }
}

struct WindowEntry {
    count: u64,
    reset_at: Instant,
}

struct RateState {
    buckets: HashMap<String, WindowEntry>,
    limit_hdr: HeaderValue,
}

/// Fixed-window in-process rate limiter executing purely in Rust with bounded memory.
pub struct RateLimitMiddleware {
    config: RateLimitConfig,
    state: Mutex<RateState>,
}

impl RateLimitMiddleware {
    pub fn new(config: RateLimitConfig) -> Result<Self, SadehError> {
        if config.max_requests == 0 {
            return Err(SadehError::config("rate_limit max_requests must be > 0"));
        }
        if config.window.is_zero() {
            return Err(SadehError::config("rate_limit window must be > 0"));
        }
        let limit_hdr = HeaderValue::from_str(&config.max_requests.to_string())
            .map_err(|_| SadehError::config("invalid max_requests header"))?;
        Ok(Self {
            config,
            state: Mutex::new(RateState {
                buckets: HashMap::new(),
                limit_hdr,
            }),
        })
    }

    fn extract_key(&self, req: &CoreRequest) -> String {
        if let Some(hdr) = &self.config.key_header {
            if let Some(val) = req.headers.get(hdr).and_then(|v| v.to_str().ok()) {
                let first = val.split(',').next().unwrap_or("").trim();
                if !first.is_empty() {
                    return first.to_owned();
                }
            }
        }
        req.remote_addr.ip().to_string()
    }
}

impl Middleware for RateLimitMiddleware {
    fn phase(&self) -> MiddlewarePhase {
        MiddlewarePhase::PreRoute
    }

    fn before(&self, req: &mut CoreRequest) -> MiddlewareAction {
        let now = Instant::now();
        let key = self.extract_key(req);

        let (allowed, remaining, retry_after_secs, limit_hdr) = {
            let mut state = self.state.lock().unwrap();
            if state.buckets.len() >= EVICT_THRESHOLD {
                state.buckets.retain(|_, entry| entry.reset_at > now);
            }
            if !state.buckets.contains_key(&key) && state.buckets.len() >= self.config.max_tracked_keys {
                // Hard cap reached under key-flooding attack: reject new keys safely.
                (false, 0u64, self.config.window.as_secs().max(1), state.limit_hdr.clone())
            } else {
                let entry = state.buckets.entry(key).or_insert(WindowEntry {
                    count: 0,
                    reset_at: now + self.config.window,
                });
                if now >= entry.reset_at {
                    entry.count = 0;
                    entry.reset_at = now + self.config.window;
                }
                entry.count = entry.count.saturating_add(1);
                let retry = entry.reset_at.saturating_duration_since(now).as_secs().max(1);
                if entry.count <= self.config.max_requests {
                    (
                        true,
                        self.config.max_requests - entry.count,
                        retry,
                        state.limit_hdr.clone(),
                    )
                } else {
                    (false, 0u64, retry, state.limit_hdr.clone())
                }
            }
        };

        if allowed {
            return MiddlewareAction::Continue;
        }

        let mut resp = CoreResponse::error_json(StatusCode::TOO_MANY_REQUESTS, &self.config.message);
        resp.headers.insert(X_RATELIMIT_LIMIT.clone(), limit_hdr);
        resp.headers
            .insert(X_RATELIMIT_REMAINING.clone(), HeaderValue::from_static("0"));
        if let Ok(val) = HeaderValue::from_str(&retry_after_secs.to_string()) {
            resp.headers.insert(X_RATELIMIT_RESET.clone(), val.clone());
            resp.headers.insert(RETRY_AFTER, val);
        }
        let _ = remaining;
        MiddlewareAction::Respond(resp)
    }

    fn after(&self, req: &CoreRequest, resp: &mut CoreResponse, _started_at: Instant) {
        if resp.headers.contains_key(&X_RATELIMIT_LIMIT) {
            return;
        }
        let key = self.extract_key(req);
        let now = Instant::now();
        let state = self.state.lock().unwrap();
        if let Some(entry) = state.buckets.get(&key) {
            let rem = self.config.max_requests.saturating_sub(entry.count);
            let reset = entry.reset_at.saturating_duration_since(now).as_secs();
            resp.headers
                .insert(X_RATELIMIT_LIMIT.clone(), state.limit_hdr.clone());
            if let Ok(v) = HeaderValue::from_str(&rem.to_string()) {
                resp.headers.insert(X_RATELIMIT_REMAINING.clone(), v);
            }
            if let Ok(v) = HeaderValue::from_str(&reset.to_string()) {
                resp.headers.insert(X_RATELIMIT_RESET.clone(), v);
            }
        }
    }

    fn copy_after_headers(&self, src: &http::HeaderMap, dst: &mut http::HeaderMap) {
        if let Some(hdr) = &self.config.key_header {
            if let Ok(name) = HeaderName::from_bytes(hdr.as_bytes()) {
                if let Some(val) = src.get(&name) {
                    dst.insert(name, val.clone());
                }
            }
        }
    }

    fn needs_after_headers(&self) -> bool {
        self.config.key_header.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use http::{HeaderMap, Method, Uri, Version};
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    fn make_req(ip: Ipv4Addr) -> CoreRequest {
        CoreRequest {
            method: Method::GET,
            uri: Uri::from_static("/api"),
            version: Version::HTTP_11,
            headers: HeaderMap::new(),
            body: Bytes::new(),
            parsed_body: None,
            files: Vec::new(),
            params: Default::default(),
            remote_addr: SocketAddr::new(IpAddr::V4(ip), 4000),
            request_id: "r".to_owned(),
        }
    }

    #[test]
    fn enforces_limit_and_isolates_ips() {
        let mw = RateLimitMiddleware::new(RateLimitConfig {
            max_requests: 2,
            window: Duration::from_secs(60),
            ..RateLimitConfig::default()
        })
        .unwrap();
        let mut r1 = make_req(Ipv4Addr::new(10, 0, 0, 1));
        let mut r2 = make_req(Ipv4Addr::new(10, 0, 0, 2));

        assert!(matches!(mw.before(&mut r1), MiddlewareAction::Continue));
        assert!(matches!(mw.before(&mut r1), MiddlewareAction::Continue));
        match mw.before(&mut r1) {
            MiddlewareAction::Respond(resp) => {
                assert_eq!(resp.status, StatusCode::TOO_MANY_REQUESTS);
                assert!(resp.headers.contains_key(RETRY_AFTER));
            }
            MiddlewareAction::Continue => panic!("expected 429"),
        }
        assert!(matches!(mw.before(&mut r2), MiddlewareAction::Continue));
    }
}
