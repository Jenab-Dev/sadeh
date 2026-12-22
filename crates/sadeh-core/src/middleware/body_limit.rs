use http::header::CONTENT_LENGTH;
use http::StatusCode;

use crate::http::{CoreRequest, CoreResponse};
use crate::middleware::{Middleware, MiddlewareAction, MiddlewarePhase};

#[derive(Debug, Clone)]
pub struct BodyLimitConfig {
    pub limit: usize,
}

/// Rust-native per-prefix request body size limit middleware.
/// Rejects oversized `Content-Length` headers in `PreRoute` and actual bodies in `PostBody`.
pub struct BodyLimitPreMiddleware {
    limit: usize,
}

pub struct BodyLimitPostMiddleware {
    limit: usize,
}

impl BodyLimitPreMiddleware {
    pub fn new(config: BodyLimitConfig) -> Self {
        Self { limit: config.limit }
    }
}

impl BodyLimitPostMiddleware {
    pub fn new(config: BodyLimitConfig) -> Self {
        Self { limit: config.limit }
    }
}

impl Middleware for BodyLimitPreMiddleware {
    fn phase(&self) -> MiddlewarePhase {
        MiddlewarePhase::PreRoute
    }

    fn before(&self, req: &mut CoreRequest) -> MiddlewareAction {
        if let Some(len) = req
            .headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<usize>().ok())
        {
            if len > self.limit {
                return MiddlewareAction::Respond(CoreResponse::error_json(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Request body exceeds route body_limit",
                ));
            }
        }
        MiddlewareAction::Continue
    }
}

impl Middleware for BodyLimitPostMiddleware {
    fn phase(&self) -> MiddlewarePhase {
        MiddlewarePhase::PostBody
    }

    fn before(&self, req: &mut CoreRequest) -> MiddlewareAction {
        if req.body.len() > self.limit {
            return MiddlewareAction::Respond(CoreResponse::error_json(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Request body exceeds route body_limit",
            ));
        }
        MiddlewareAction::Continue
    }
}
