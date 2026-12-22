use http::StatusCode;
use thiserror::Error;

/// High-level category for errors produced by `sadeh-core`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    BadRequest,
    PayloadTooLarge,
    UnsupportedMediaType,
    NotFound,
    MethodNotAllowed,
    RequestTimeout,
    InvalidRoute,
    ServerConfig,
    BindFailed,
    ResponseAlreadySent,
    HandlerError,
    Internal,
}

/// Structured error returned by core operations.
#[derive(Debug, Clone, Error)]
#[error("{message}")]
pub struct SadehError {
    kind: ErrorKind,
    message: String,
}

impl SadehError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::BadRequest, message)
    }

    pub fn payload_too_large(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::PayloadTooLarge, message)
    }

    pub fn invalid_route(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidRoute, message)
    }

    pub fn config(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::ServerConfig, message)
    }

    pub fn bind_failed(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::BindFailed, message)
    }

    pub fn response_already_sent(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::ResponseAlreadySent, message)
    }

    pub fn handler_error(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::HandlerError, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Internal, message)
    }

    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    /// Map an error category to a safe public HTTP status code.
    pub fn status_code(&self) -> StatusCode {
        match self.kind {
            ErrorKind::BadRequest => StatusCode::BAD_REQUEST,
            ErrorKind::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            ErrorKind::UnsupportedMediaType => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ErrorKind::NotFound => StatusCode::NOT_FOUND,
            ErrorKind::MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
            ErrorKind::RequestTimeout => StatusCode::GATEWAY_TIMEOUT,
            ErrorKind::InvalidRoute
            | ErrorKind::ServerConfig
            | ErrorKind::BindFailed
            | ErrorKind::ResponseAlreadySent
            | ErrorKind::HandlerError
            | ErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}
