use std::time::Instant;

use http::header::{
    ACCESS_CONTROL_ALLOW_CREDENTIALS, ACCESS_CONTROL_ALLOW_HEADERS,
    ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_EXPOSE_HEADERS,
    ACCESS_CONTROL_MAX_AGE, ACCESS_CONTROL_REQUEST_HEADERS, ACCESS_CONTROL_REQUEST_METHOD,
    ORIGIN, VARY,
};
use http::{HeaderMap, HeaderValue, Method, StatusCode};

use crate::error::SadehError;
use crate::http::{CoreRequest, CoreResponse};
use crate::middleware::{Middleware, MiddlewareAction, MiddlewarePhase};

/// Configuration for the Rust-native CORS middleware.
#[derive(Debug, Clone)]
pub struct CorsConfig {
    /// Allowed origins. `["*"]` allows any origin when `allow_credentials` is `false`.
    pub origins: Vec<String>,
    /// Allowed HTTP methods for preflight responses.
    pub methods: Vec<String>,
    /// Allowed request headers. `["*"]` reflects `Access-Control-Request-Headers`.
    pub allowed_headers: Vec<String>,
    /// Response headers exposed to browser JavaScript.
    pub expose_headers: Vec<String>,
    /// Whether `Access-Control-Allow-Credentials: true` is sent.
    /// Per the Fetch spec, cannot be combined with wildcard `"*"` origin.
    pub allow_credentials: bool,
    /// Optional preflight cache duration in seconds.
    pub max_age: Option<u64>,
}

impl Default for CorsConfig {
    fn default() -> Self {
        Self {
            origins: vec!["*".to_owned()],
            methods: vec![
                "GET".to_owned(),
                "HEAD".to_owned(),
                "PUT".to_owned(),
                "PATCH".to_owned(),
                "POST".to_owned(),
                "DELETE".to_owned(),
            ],
            allowed_headers: vec!["*".to_owned()],
            expose_headers: Vec::new(),
            allow_credentials: false,
            max_age: Some(600),
        }
    }
}

impl CorsConfig {
    pub fn validate(&self) -> Result<(), SadehError> {
        let has_wildcard = self.origins.iter().any(|o| o == "*");
        if self.allow_credentials && has_wildcard {
            return Err(SadehError::config(
                "CORS allow_credentials=True cannot be combined with wildcard origin '*'; specify explicit origins",
            ));
        }
        Ok(())
    }
}

pub struct CorsMiddleware {
    config: CorsConfig,
    wildcard_origin: bool,
    methods_header: HeaderValue,
    allowed_headers_header: Option<HeaderValue>,
    wildcard_headers: bool,
    expose_headers_header: Option<HeaderValue>,
    max_age_header: Option<HeaderValue>,
}

impl CorsMiddleware {
    pub fn new(config: CorsConfig) -> Result<Self, SadehError> {
        config.validate()?;
        let wildcard_origin = config.origins.len() == 1 && config.origins[0] == "*";
        let methods_str = config.methods.join(", ");
        let methods_header = HeaderValue::from_str(&methods_str)
            .map_err(|_| SadehError::config("CORS methods contain invalid header characters"))?;

        let wildcard_headers =
            config.allowed_headers.len() == 1 && config.allowed_headers[0] == "*";
        let allowed_headers_header = if !wildcard_headers && !config.allowed_headers.is_empty() {
            Some(
                HeaderValue::from_str(&config.allowed_headers.join(", ")).map_err(|_| {
                    SadehError::config("CORS allowed_headers contain invalid header characters")
                })?,
            )
        } else {
            None
        };

        let expose_headers_header = if !config.expose_headers.is_empty() {
            Some(
                HeaderValue::from_str(&config.expose_headers.join(", ")).map_err(|_| {
                    SadehError::config("CORS expose_headers contain invalid header characters")
                })?,
            )
        } else {
            None
        };

        let max_age_header = config
            .max_age
            .and_then(|s| HeaderValue::from_str(&s.to_string()).ok());

        Ok(Self {
            config,
            wildcard_origin,
            methods_header,
            allowed_headers_header,
            wildcard_headers,
            expose_headers_header,
            max_age_header,
        })
    }

    fn resolve_origin(&self, req_headers: &HeaderMap) -> Option<HeaderValue> {
        if self.wildcard_origin {
            return Some(HeaderValue::from_static("*"));
        }
        let req_origin = req_headers.get(ORIGIN)?.to_str().ok()?;
        if self.config.origins.iter().any(|allowed| allowed == req_origin) {
            HeaderValue::from_str(req_origin).ok()
        } else {
            None
        }
    }

    fn apply_common_headers(&self, req_headers: &HeaderMap, resp_headers: &mut HeaderMap) {
        if let Some(origin_val) = self.resolve_origin(req_headers) {
            resp_headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin_val);
            if !self.wildcard_origin {
                append_vary(resp_headers, "Origin");
            }
            if self.config.allow_credentials {
                resp_headers.insert(
                    ACCESS_CONTROL_ALLOW_CREDENTIALS,
                    HeaderValue::from_static("true"),
                );
            }
            if let Some(expose) = &self.expose_headers_header {
                resp_headers.insert(ACCESS_CONTROL_EXPOSE_HEADERS, expose.clone());
            }
        }
    }
}

impl Middleware for CorsMiddleware {
    fn phase(&self) -> MiddlewarePhase {
        MiddlewarePhase::PreRoute
    }

    fn before(&self, req: &mut CoreRequest) -> MiddlewareAction {
        let is_preflight = req.method == Method::OPTIONS
            && req.headers.contains_key(ORIGIN)
            && req.headers.contains_key(ACCESS_CONTROL_REQUEST_METHOD);

        if !is_preflight {
            return MiddlewareAction::Continue;
        }

        let mut resp = CoreResponse::empty(StatusCode::NO_CONTENT);
        self.apply_common_headers(&req.headers, &mut resp.headers);

        if resp.headers.contains_key(ACCESS_CONTROL_ALLOW_ORIGIN) {
            resp.headers
                .insert(ACCESS_CONTROL_ALLOW_METHODS, self.methods_header.clone());

            if self.wildcard_headers {
                if let Some(req_hdrs) = req.headers.get(ACCESS_CONTROL_REQUEST_HEADERS) {
                    resp.headers
                        .insert(ACCESS_CONTROL_ALLOW_HEADERS, req_hdrs.clone());
                    append_vary(&mut resp.headers, "Access-Control-Request-Headers");
                } else {
                    resp.headers.insert(
                        ACCESS_CONTROL_ALLOW_HEADERS,
                        HeaderValue::from_static("*"),
                    );
                }
            } else if let Some(allowed) = &self.allowed_headers_header {
                resp.headers
                    .insert(ACCESS_CONTROL_ALLOW_HEADERS, allowed.clone());
            }

            if let Some(max_age) = &self.max_age_header {
                resp.headers
                    .insert(ACCESS_CONTROL_MAX_AGE, max_age.clone());
            }
        }

        MiddlewareAction::Respond(resp)
    }

    fn after(&self, req: &CoreRequest, resp: &mut CoreResponse, _started_at: Instant) {
        if !resp.headers.contains_key(ACCESS_CONTROL_ALLOW_ORIGIN) {
            self.apply_common_headers(&req.headers, &mut resp.headers);
        }
    }

    fn copy_after_headers(&self, src: &HeaderMap, dst: &mut HeaderMap) {
        if !self.wildcard_origin {
            if let Some(val) = src.get(ORIGIN) {
                dst.insert(ORIGIN, val.clone());
            }
        }
    }

    fn needs_after_headers(&self) -> bool {
        !self.wildcard_origin
    }
}

fn append_vary(headers: &mut HeaderMap, token: &str) {
    if let Some(existing) = headers.get(VARY).and_then(|v| v.to_str().ok()) {
        let already = existing
            .split(',')
            .any(|part| part.trim().eq_ignore_ascii_case(token));
        if already {
            return;
        }
        let combined = format!("{existing}, {token}");
        if let Ok(val) = HeaderValue::from_str(&combined) {
            headers.insert(VARY, val);
        }
    } else if let Ok(val) = HeaderValue::from_str(token) {
        headers.insert(VARY, val);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use http::Uri;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    fn make_req(method: Method, origin: Option<&str>, acrm: Option<&str>) -> CoreRequest {
        let mut headers = HeaderMap::new();
        if let Some(o) = origin {
            headers.insert(ORIGIN, HeaderValue::from_str(o).unwrap());
        }
        if let Some(m) = acrm {
            headers.insert(
                ACCESS_CONTROL_REQUEST_METHOD,
                HeaderValue::from_str(m).unwrap(),
            );
        }
        CoreRequest {
            method,
            uri: Uri::from_static("/api/users"),
            version: http::Version::HTTP_11,
            headers,
            body: Bytes::new(),
            parsed_body: None,
            files: Vec::new(),
            params: Default::default(),
            remote_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1234),
            request_id: "test".to_owned(),
        }
    }

    #[test]
    fn rejects_credentials_with_wildcard_origin() {
        let cfg = CorsConfig {
            allow_credentials: true,
            ..CorsConfig::default()
        };
        assert!(CorsMiddleware::new(cfg).is_err());
    }

    #[test]
    fn preflight_allows_configured_origin_and_sets_vary() {
        let cfg = CorsConfig {
            origins: vec!["https://app.example.com".to_owned()],
            allow_credentials: true,
            ..CorsConfig::default()
        };
        let mw = CorsMiddleware::new(cfg).unwrap();
        let mut req = make_req(
            Method::OPTIONS,
            Some("https://app.example.com"),
            Some("POST"),
        );
        match mw.before(&mut req) {
            MiddlewareAction::Respond(resp) => {
                assert_eq!(resp.status, StatusCode::NO_CONTENT);
                assert_eq!(
                    resp.headers.get(ACCESS_CONTROL_ALLOW_ORIGIN).unwrap(),
                    "https://app.example.com"
                );
                assert_eq!(
                    resp.headers.get(ACCESS_CONTROL_ALLOW_CREDENTIALS).unwrap(),
                    "true"
                );
                assert!(resp
                    .headers
                    .get(VARY)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .contains("Origin"));
            }
            MiddlewareAction::Continue => panic!("expected preflight short-circuit"),
        }
    }

    #[test]
    fn preflight_omits_allow_origin_for_disallowed_origin() {
        let cfg = CorsConfig {
            origins: vec!["https://allowed.example".to_owned()],
            ..CorsConfig::default()
        };
        let mw = CorsMiddleware::new(cfg).unwrap();
        let mut req = make_req(Method::OPTIONS, Some("https://evil.example"), Some("GET"));
        match mw.before(&mut req) {
            MiddlewareAction::Respond(resp) => {
                assert_eq!(resp.status, StatusCode::NO_CONTENT);
                assert!(resp.headers.get(ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
            }
            MiddlewareAction::Continue => panic!("expected preflight response"),
        }
    }
}
