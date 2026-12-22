use std::future::Future;
use std::pin::Pin;

use crate::error::SadehError;
use crate::http::{CoreRequest, CoreResponse};
use crate::router::MethodMask;
use crate::ws::WsSession;

/// Opaque identifier referring to a registered handler or route chain in a runtime adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HandlerId(pub usize);

/// Target passed to [`HandlerAdapter::call_fallback`] when no route matched
/// but runtime-level middleware applies to the request path.
#[derive(Debug, Clone, Copy)]
pub enum DispatchTarget {
    NotFound,
    MethodNotAllowed(MethodMask),
}

/// Runtime-agnostic execution contract invoked after routing succeeds.
///
/// Phase 1 provides a Python implementation inside `sadeh-py`. Keeping this
/// trait free of PyO3 types allows future runtimes to reuse `sadeh-core`
/// without rewriting HTTP, routing, or built-in middleware infrastructure.
pub trait HandlerAdapter: Send + Sync + 'static {
    fn call(
        &self,
        handler_id: HandlerId,
        request: CoreRequest,
    ) -> Pin<Box<dyn Future<Output = Result<CoreResponse, SadehError>> + Send + 'static>>;

    /// Returns whether runtime-level middleware applies to `path`.
    /// When `false`, `sadeh-core` answers `404`/`405` directly without crossing
    /// into the guest runtime.
    fn has_middleware_for(&self, _path: &str) -> bool {
        false
    }

    /// Invoked on `404`/`405` only when [`Self::has_middleware_for`] returned `true`.
    fn call_fallback(
        &self,
        _target: DispatchTarget,
        _request: CoreRequest,
    ) -> Option<Pin<Box<dyn Future<Output = Result<CoreResponse, SadehError>> + Send + 'static>>>
    {
        None
    }

    /// Returns whether the WebSocket route requires pre-handshake authentication.
    fn has_ws_auth(&self, _handler_id: HandlerId) -> bool {
        false
    }

    /// Authenticate a WebSocket upgrade request before sending `101 Switching Protocols`.
    /// Returns `Ok(Some(user_json))` to accept the upgrade, or `Ok(None)` to reject with `401`.
    fn check_ws_auth(
        &self,
        _handler_id: HandlerId,
        _request: CoreRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, SadehError>> + Send + 'static>> {
        Box::pin(async { Ok(None) })
    }

    /// Invoked after a WebSocket RFC 6455 upgrade succeeds.
    fn call_ws(&self, _handler_id: HandlerId, _session: WsSession) {}
}
