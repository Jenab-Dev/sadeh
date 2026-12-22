use std::time::Instant;

use http::header::{HeaderName, HeaderValue};

use crate::error::SadehError;
use crate::http::{CoreRequest, CoreResponse};
use crate::middleware::Middleware;

/// Helmet-style security response headers with safe defaults.
#[derive(Debug, Clone)]
pub struct SecurityHeadersConfig {
    pub content_type_options: bool,
    pub frame_options: Option<String>,
    pub referrer_policy: Option<String>,
    pub dns_prefetch_control: Option<String>,
    pub content_security_policy: Option<String>,
    pub permissions_policy: Option<String>,
    /// Opt-in HSTS max-age (seconds) for HTTPS production deployments.
    pub hsts_max_age: Option<u64>,
    pub hsts_include_subdomains: bool,
}

impl Default for SecurityHeadersConfig {
    fn default() -> Self {
        Self {
            content_type_options: true,
            frame_options: Some("DENY".to_owned()),
            referrer_policy: Some("strict-origin-when-cross-origin".to_owned()),
            dns_prefetch_control: Some("off".to_owned()),
            content_security_policy: Some("default-src 'self'".to_owned()),
            permissions_policy: Some("camera=(), microphone=(), geolocation=()".to_owned()),
            hsts_max_age: None,
            hsts_include_subdomains: true,
        }
    }
}

pub struct SecurityHeadersMiddleware {
    headers: Vec<(HeaderName, HeaderValue)>,
}

impl SecurityHeadersMiddleware {
    pub fn new(config: SecurityHeadersConfig) -> Result<Self, SadehError> {
        let mut headers = Vec::new();
        if config.content_type_options {
            headers.push((
                HeaderName::from_static("x-content-type-options"),
                HeaderValue::from_static("nosniff"),
            ));
        }
        if let Some(v) = config.frame_options {
            headers.push((
                HeaderName::from_static("x-frame-options"),
                parse_hdr(&v, "frame_options")?,
            ));
        }
        if let Some(v) = config.referrer_policy {
            headers.push((
                HeaderName::from_static("referrer-policy"),
                parse_hdr(&v, "referrer_policy")?,
            ));
        }
        if let Some(v) = config.dns_prefetch_control {
            headers.push((
                HeaderName::from_static("x-dns-prefetch-control"),
                parse_hdr(&v, "dns_prefetch_control")?,
            ));
        }
        if let Some(v) = config.content_security_policy {
            headers.push((
                HeaderName::from_static("content-security-policy"),
                parse_hdr(&v, "content_security_policy")?,
            ));
        }
        if let Some(v) = config.permissions_policy {
            headers.push((
                HeaderName::from_static("permissions-policy"),
                parse_hdr(&v, "permissions_policy")?,
            ));
        }
        if let Some(max_age) = config.hsts_max_age {
            let val = if config.hsts_include_subdomains {
                format!("max-age={max_age}; includeSubDomains")
            } else {
                format!("max-age={max_age}")
            };
            headers.push((
                HeaderName::from_static("strict-transport-security"),
                parse_hdr(&val, "hsts")?,
            ));
        }
        Ok(Self { headers })
    }
}

fn parse_hdr(value: &str, name: &str) -> Result<HeaderValue, SadehError> {
    HeaderValue::from_str(value)
        .map_err(|_| SadehError::config(format!("invalid security header value for '{name}'")))
}

impl Middleware for SecurityHeadersMiddleware {
    fn after(&self, _req: &CoreRequest, resp: &mut CoreResponse, _started_at: Instant) {
        for (name, value) in &self.headers {
            if !resp.headers.contains_key(name) {
                resp.headers.insert(name.clone(), value.clone());
            }
        }
    }
}
