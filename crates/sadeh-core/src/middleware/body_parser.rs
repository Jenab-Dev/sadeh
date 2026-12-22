use http::header::CONTENT_TYPE;
use http::StatusCode;
use serde_json::Value;

use crate::http::{CoreRequest, CoreResponse};
use crate::middleware::{Middleware, MiddlewareAction, MiddlewarePhase};

/// Pre-parsed request body attached by Rust-native body-parsing middleware.
#[derive(Debug, Clone)]
pub enum ParsedBody {
    Json(Value),
    Form(Vec<(String, String)>),
}

/// Configuration for the Rust-native JSON body parser middleware.
#[derive(Debug, Clone)]
pub struct JsonParserConfig {
    /// Maximum JSON body size in bytes enforced by this middleware.
    pub limit: usize,
    /// When `true`, only JSON objects and arrays are accepted at top level (RFC 4627 strict).
    pub strict: bool,
}

impl Default for JsonParserConfig {
    fn default() -> Self {
        Self {
            limit: 10 * 1024 * 1024,
            strict: false,
        }
    }
}

pub struct JsonParserMiddleware {
    config: JsonParserConfig,
}

impl JsonParserMiddleware {
    pub fn new(config: JsonParserConfig) -> Self {
        Self { config }
    }
}

impl Middleware for JsonParserMiddleware {
    fn phase(&self) -> MiddlewarePhase {
        MiddlewarePhase::PostBody
    }

    fn before(&self, req: &mut CoreRequest) -> MiddlewareAction {
        if req.parsed_body.is_some() || req.body.is_empty() {
            return MiddlewareAction::Continue;
        }
        let ct = req
            .headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok());
        if !is_json_content_type(ct) {
            return MiddlewareAction::Continue;
        }
        if req.body.len() > self.config.limit {
            return MiddlewareAction::Respond(CoreResponse::error_json(
                StatusCode::PAYLOAD_TOO_LARGE,
                "JSON body exceeds parser limit",
            ));
        }

        match serde_json::from_slice::<Value>(&req.body) {
            Ok(value) => {
                if self.config.strict && !matches!(value, Value::Object(_) | Value::Array(_)) {
                    return MiddlewareAction::Respond(CoreResponse::error_json(
                        StatusCode::BAD_REQUEST,
                        "Strict JSON mode requires a top-level object or array",
                    ));
                }
                req.parsed_body = Some(ParsedBody::Json(value));
                MiddlewareAction::Continue
            }
            Err(err) => MiddlewareAction::Respond(CoreResponse::error_json(
                StatusCode::BAD_REQUEST,
                &format!("Invalid JSON body: {err}"),
            )),
        }
    }
}

/// Configuration for the Rust-native `application/x-www-form-urlencoded` parser.
#[derive(Debug, Clone)]
pub struct UrlEncodedConfig {
    pub limit: usize,
    pub max_fields: usize,
}

impl Default for UrlEncodedConfig {
    fn default() -> Self {
        Self {
            limit: 1024 * 1024,
            max_fields: 1000,
        }
    }
}

pub struct UrlEncodedMiddleware {
    config: UrlEncodedConfig,
}

impl UrlEncodedMiddleware {
    pub fn new(config: UrlEncodedConfig) -> Self {
        Self { config }
    }
}

impl Middleware for UrlEncodedMiddleware {
    fn phase(&self) -> MiddlewarePhase {
        MiddlewarePhase::PostBody
    }

    fn before(&self, req: &mut CoreRequest) -> MiddlewareAction {
        if req.parsed_body.is_some() || req.body.is_empty() {
            return MiddlewareAction::Continue;
        }
        let ct = req
            .headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok());
        if !is_form_content_type(ct) {
            return MiddlewareAction::Continue;
        }
        if req.body.len() > self.config.limit {
            return MiddlewareAction::Respond(CoreResponse::error_json(
                StatusCode::PAYLOAD_TOO_LARGE,
                "URL-encoded body exceeds parser limit",
            ));
        }

        let raw = match std::str::from_utf8(&req.body) {
            Ok(s) => s,
            Err(_) => {
                return MiddlewareAction::Respond(CoreResponse::error_json(
                    StatusCode::BAD_REQUEST,
                    "URL-encoded body must be valid UTF-8",
                ));
            }
        };

        let mut pairs = Vec::new();
        for part in raw.split('&') {
            if part.is_empty() {
                continue;
            }
            if pairs.len() >= self.config.max_fields {
                return MiddlewareAction::Respond(CoreResponse::error_json(
                    StatusCode::BAD_REQUEST,
                    "URL-encoded body exceeds max_fields limit",
                ));
            }
            match part.split_once('=') {
                Some((k, v)) => pairs.push((decode_form_component(k), decode_form_component(v))),
                None => pairs.push((decode_form_component(part), String::new())),
            }
        }
        req.parsed_body = Some(ParsedBody::Form(pairs));
        MiddlewareAction::Continue
    }
}

pub fn is_json_content_type(ct: Option<&str>) -> bool {
    let Some(ct) = ct else {
        return false;
    };
    let essence = ct.split(';').next().unwrap_or("").trim();
    essence.eq_ignore_ascii_case("application/json")
        || essence.to_ascii_lowercase().ends_with("+json")
}

pub fn is_form_content_type(ct: Option<&str>) -> bool {
    let Some(ct) = ct else {
        return false;
    };
    let essence = ct.split(';').next().unwrap_or("").trim();
    essence.eq_ignore_ascii_case("application/x-www-form-urlencoded")
}

pub fn decode_form_component(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((h << 4) | l);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
