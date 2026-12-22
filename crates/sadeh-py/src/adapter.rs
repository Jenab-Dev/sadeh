use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use http::header::ALLOW;
use http::StatusCode;
use pyo3::prelude::*;
use pyo3::types::PyCFunction;
use sadeh_core::middleware::path_matches_prefix;
use sadeh_core::{
    CoreRequest, CoreResponse, DispatchTarget, HandlerAdapter, HandlerId, SadehError, WsSession,
};
use tokio::sync::oneshot;

use crate::request::PyRequest;
use crate::response::PyResponse;
use crate::runtime::{AsyncBridge, CompletionSender, WsAuthSender};
use crate::ws::PyWebSocket;

pub struct PyCallable {
    pub callback: Py<PyAny>,
    pub is_async: bool,
}

pub struct PyMiddlewareEntry {
    pub prefix: String,
    pub callable: PyCallable,
}

/// Bridges `sadeh-core`'s runtime-agnostic [`HandlerAdapter`] to Python handlers
/// and executes matched Python middleware chains in a single boundary crossing.
pub struct PyHandlerAdapter {
    route_chains: Vec<Vec<PyCallable>>,
    ws_handlers: Vec<Py<PyAny>>,
    ws_auths: Vec<Option<PyCallable>>,
    py_middlewares: Vec<PyMiddlewareEntry>,
    error_handler: Option<PyCallable>,
    async_bridge: Option<Arc<AsyncBridge>>,
}

impl PyHandlerAdapter {
    pub fn new(
        route_chains: Vec<Vec<PyCallable>>,
        ws_handlers: Vec<Py<PyAny>>,
        ws_auths: Vec<Option<PyCallable>>,
        py_middlewares: Vec<PyMiddlewareEntry>,
        error_handler: Option<PyCallable>,
        async_bridge: Option<Arc<AsyncBridge>>,
    ) -> Self {
        Self {
            route_chains,
            ws_handlers,
            ws_auths,
            py_middlewares,
            error_handler,
            async_bridge,
        }
    }

    fn error_ref(&self, py: Python<'_>) -> Option<(Py<PyAny>, bool)> {
        self.error_handler
            .as_ref()
            .map(|e| (e.callback.clone_ref(py), e.is_async))
    }

    fn collect_matching_middlewares(
        &self,
        py: Python<'_>,
        path: &str,
    ) -> Vec<(Py<PyAny>, bool, bool)> {
        let mut out = Vec::new();
        for mw in &self.py_middlewares {
            if path_matches_prefix(path, &mw.prefix) {
                out.push((mw.callable.callback.clone_ref(py), mw.callable.is_async, true));
            }
        }
        out
    }
}

impl HandlerAdapter for PyHandlerAdapter {
    fn has_middleware_for(&self, path: &str) -> bool {
        self.py_middlewares
            .iter()
            .any(|mw| path_matches_prefix(path, &mw.prefix))
    }

    fn call(
        &self,
        handler_id: HandlerId,
        request: CoreRequest,
    ) -> Pin<Box<dyn Future<Output = Result<CoreResponse, SadehError>> + Send + 'static>> {
        let Some(route_chain) = self.route_chains.get(handler_id.0) else {
            return Box::pin(async move {
                Err(SadehError::internal(format!(
                    "handler id {} out of range",
                    handler_id.0
                )))
            });
        };

        // Pure Rust check (zero GIL acquisition, zero `path.to_owned()`, zero `clone_ref`).
        let err_async = self.error_handler.as_ref().is_some_and(|e| e.is_async);
        let no_py_mw = self.py_middlewares.is_empty();

        // Ultra-fast path: no Python middleware and a single route handler.
        if no_py_mw && route_chain.len() == 1 {
            let only = &route_chain[0];
            if !only.is_async && !err_async {
                let res = Python::attach(|py| {
                    let py_req = Py::new(py, PyRequest::from_core(request)).map_err(|e| {
                        SadehError::internal(format!("failed to create Request: {e}"))
                    })?;
                    let py_res = Py::new(py, PyResponse::new_internal()).map_err(|e| {
                        SadehError::internal(format!("failed to create Response: {e}"))
                    })?;
                    match only.callback.call1(py, (py_req.bind(py), py_res.bind(py))) {
                        Ok(ret) => {
                            // Fast skip: avoid `hasattr("__await__")` (which raises & clears
                            // an AttributeError in CPython) for None / Response return values.
                            if !ret.is_none(py)
                                && !ret.bind(py).is_instance_of::<PyResponse>()
                                && ret.bind(py).hasattr("__await__").unwrap_or(false)
                            {
                                let rid = py_req.get().request_id_str();
                                eprintln!(
                                    "[sadeh] sync handler returned an unawaited coroutine (request_id={rid}); define it with 'async def'"
                                );
                                return Err(SadehError::handler_error(
                                    "sync handler returned an unawaited coroutine",
                                ));
                            }
                            finalize_sync_response(&py_res, py_req.get().request_id_str())
                        }
                        Err(err) => {
                            let err_h = self.error_ref(py);
                            let rid = py_req.get().request_id_str().to_owned();
                            handle_sync_error(py, err, err_h, &py_req, &py_res, &rid)
                        }
                    }
                });
                return Box::pin(std::future::ready(res));
            }

            // Single async handler fast path (1 GIL acquisition instead of 2).
            let Some(bridge) = self.async_bridge.as_ref().map(Arc::clone) else {
                return Box::pin(async move {
                    Err(SadehError::internal(
                        "async handler registered without an active AsyncBridge",
                    ))
                });
            };
            let request_id = request.request_id.clone();
            let (tx, rx) = oneshot::channel();
            let scheduled = Python::attach(|py| -> PyResult<()> {
                let single_cb = only.callback.clone_ref(py);
                let err_h = self.error_ref(py);
                let err_pair = err_h.as_ref().map(|(h, a)| (h, *a));
                let py_req = Py::new(py, PyRequest::from_core(request))?;
                let py_res = Py::new(py, PyResponse::new_internal())?;
                let done = Py::new(py, CompletionSender::new(tx, request_id))?;
                bridge.schedule_single(py, single_cb, py_req, py_res, done, err_pair)
            });
            if let Err(err) = scheduled {
                return Box::pin(async move {
                    Err(SadehError::handler_error(format!(
                        "failed to schedule async handler: {err}"
                    )))
                });
            }
            return Box::pin(async move {
                match rx.await {
                    Ok(res) => res,
                    Err(_) => Err(SadehError::handler_error(
                        "async handler task ended without producing a response",
                    )),
                }
            });
        }

        // General chain path (Python middleware and/or multi-handler route):
        // determine async flag in pure Rust without acquiring GIL first.
        let path = request.path();
        let any_async = err_async
            || self
                .py_middlewares
                .iter()
                .any(|mw| path_matches_prefix(path, &mw.prefix) && mw.callable.is_async)
            || route_chain.iter().any(|s| s.is_async);

        if any_async {
            let Some(bridge) = self.async_bridge.as_ref().map(Arc::clone) else {
                return Box::pin(async move {
                    Err(SadehError::internal(
                        "async handler registered without an active AsyncBridge",
                    ))
                });
            };
            let request_id = request.request_id.clone();
            let (tx, rx) = oneshot::channel();
            let scheduled = Python::attach(|py| -> PyResult<()> {
                let mut steps = self.collect_matching_middlewares(py, request.path());
                let route_len = route_chain.len();
                for (idx, step) in route_chain.iter().enumerate() {
                    let takes_next = idx + 1 < route_len;
                    steps.push((step.callback.clone_ref(py), step.is_async, takes_next));
                }
                let err_h = self.error_ref(py);
                let err_pair = err_h.as_ref().map(|(h, a)| (h, *a));
                let py_req = Py::new(py, PyRequest::from_core(request))?;
                let py_res = Py::new(py, PyResponse::new_internal())?;
                let done = Py::new(py, CompletionSender::new(tx, request_id))?;
                bridge.schedule_chain(py, steps, py_req, py_res, done, err_pair)
            });

            if let Err(err) = scheduled {
                return Box::pin(async move {
                    Err(SadehError::handler_error(format!(
                        "failed to schedule async handler: {err}"
                    )))
                });
            }

            return Box::pin(async move {
                match rx.await {
                    Ok(res) => res,
                    Err(_) => Err(SadehError::handler_error(
                        "async handler task ended without producing a response",
                    )),
                }
            });
        }

        // Pure-sync chain fast path: single GIL acquisition inline.
        let res = {
            let request_id = request.request_id.clone();
            Python::attach(|py| {
                let mut steps = self.collect_matching_middlewares(py, request.path());
                let route_len = route_chain.len();
                for (idx, step) in route_chain.iter().enumerate() {
                    let takes_next = idx + 1 < route_len;
                    steps.push((step.callback.clone_ref(py), step.is_async, takes_next));
                }
                let err_h = self.error_ref(py);
                let py_req = Py::new(py, PyRequest::from_core(request))
                    .map_err(|e| SadehError::internal(format!("failed to create Request: {e}")))?;
                let py_res = Py::new(py, PyResponse::new_internal())
                    .map_err(|e| SadehError::internal(format!("failed to create Response: {e}")))?;
                let steps_arc = Arc::new(steps);
                match run_sync_step(py, Arc::clone(&steps_arc), 0, &py_req, &py_res) {
                    Ok(()) => finalize_sync_response(&py_res, &request_id),
                    Err(err) => handle_sync_error(py, err, err_h, &py_req, &py_res, &request_id),
                }
            })
        };
        Box::pin(std::future::ready(res))
    }

    fn call_fallback(
        &self,
        target: DispatchTarget,
        request: CoreRequest,
    ) -> Option<Pin<Box<dyn Future<Output = Result<CoreResponse, SadehError>> + Send + 'static>>>
    {
        let path = request.path().to_owned();
        if !self.has_middleware_for(&path) {
            return None;
        }

        let request_id = request.request_id.clone();
        let (has_async, steps, err_handler) = Python::attach(|py| {
            let mut matching = self.collect_matching_middlewares(py, &path);
            let err_h = self.error_ref(py);
            let err_async = err_h.as_ref().is_some_and(|(_, a)| *a);
            let terminal = make_terminal_fallback(py, target);
            if let Ok(term_cb) = terminal {
                matching.push((term_cb, false, false));
            }
            let any_async = err_async || matching.iter().any(|(_, a, _)| *a);
            (any_async, matching, err_h)
        });

        if has_async {
            let bridge = self.async_bridge.as_ref().map(Arc::clone)?;
            let (tx, rx) = oneshot::channel();
            let scheduled = Python::attach(|py| -> PyResult<()> {
                let py_req = Py::new(py, PyRequest::from_core(request))?;
                let py_res = Py::new(py, PyResponse::new_internal())?;
                let done = Py::new(py, CompletionSender::new(tx, request_id))?;
                let err_pair = err_handler.as_ref().map(|(h, a)| (h, *a));
                bridge.schedule_chain(py, steps, py_req, py_res, done, err_pair)
            });
            if let Err(err) = scheduled {
                return Some(Box::pin(async move {
                    Err(SadehError::handler_error(format!(
                        "failed to schedule async middleware fallback: {err}"
                    )))
                }));
            }
            return Some(Box::pin(async move {
                match rx.await {
                    Ok(res) => res,
                    Err(_) => Err(SadehError::handler_error(
                        "async middleware fallback ended without a response",
                    )),
                }
            }));
        }

        let res = execute_sync_chain(steps, err_handler, request);
        Some(Box::pin(std::future::ready(res)))
    }

    fn has_ws_auth(&self, handler_id: HandlerId) -> bool {
        self.ws_auths
            .get(handler_id.0)
            .is_some_and(Option::is_some)
    }

    fn check_ws_auth(
        &self,
        handler_id: HandlerId,
        request: CoreRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, SadehError>> + Send + 'static>> {
        let Some(Some(auth_entry)) = self.ws_auths.get(handler_id.0) else {
            return Box::pin(async { Ok(None) });
        };
        let request_id = request.request_id.clone();
        let (auth_cb, is_async) = Python::attach(|py| {
            (auth_entry.callback.clone_ref(py), auth_entry.is_async)
        });

        if is_async {
            let Some(bridge) = self.async_bridge.as_ref().map(Arc::clone) else {
                return Box::pin(async {
                    Err(SadehError::internal(
                        "async ws auth registered without an active AsyncBridge",
                    ))
                });
            };
            let (tx, rx) = oneshot::channel();
            let scheduled = Python::attach(|py| -> PyResult<()> {
                let py_req = Py::new(py, PyRequest::from_core(request))?;
                let done = Py::new(py, WsAuthSender::new(tx, request_id))?;
                bridge.schedule_ws_auth(py, auth_cb, py_req, done)
            });
            if let Err(err) = scheduled {
                return Box::pin(async move {
                    Err(SadehError::handler_error(format!(
                        "failed to schedule async ws auth: {err}"
                    )))
                });
            }
            return Box::pin(async move {
                match rx.await {
                    Ok(res) => res,
                    Err(_) => Err(SadehError::handler_error(
                        "async ws auth ended without a result",
                    )),
                }
            });
        }

        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                Python::attach(|py| -> Result<Option<String>, SadehError> {
                    let py_req = Py::new(py, PyRequest::from_core(request))
                        .map_err(|e| SadehError::internal(format!("failed to create Request: {e}")))?;
                    let identity = auth_cb
                        .call1(py, (py_req.bind(py),))
                        .map_err(|e| {
                            eprintln!("[sadeh] ws auth exception (request_id={request_id}): {e}");
                            SadehError::handler_error(e.to_string())
                        })?;
                    let bound = identity.bind(py);
                    if bound.is_none() || !bound.is_truthy().unwrap_or(false) {
                        return Ok(None);
                    }
                    let encoded = crate::json::encode_py_to_json_bytes(bound).map_err(|e| {
                        SadehError::handler_error(format!(
                            "ws auth identity must be JSON-serializable: {e}"
                        ))
                    })?;
                    String::from_utf8(encoded)
                        .map(Some)
                        .map_err(|e| SadehError::handler_error(format!("invalid UTF-8: {e}")))
                })
            })
            .await
            .map_err(|e| SadehError::internal(format!("sync ws auth task panicked: {e}")))?
        })
    }

    fn call_ws(&self, handler_id: HandlerId, session: WsSession) {
        let Some(handler) = self.ws_handlers.get(handler_id.0) else {
            return;
        };
        let Some(bridge) = self.async_bridge.as_ref().map(Arc::clone) else {
            return;
        };
        let _ = Python::attach(|py| -> PyResult<()> {
            let py_ws = Py::new(py, PyWebSocket::from_session(py, session)?)?;
            bridge.schedule_ws(py, handler.clone_ref(py), py_ws)
        });
    }
}

fn make_terminal_fallback(py: Python<'_>, target: DispatchTarget) -> PyResult<Py<PyAny>> {
    let f = PyCFunction::new_closure(
        py,
        None,
        None,
        move |args: &Bound<'_, pyo3::types::PyTuple>, _kwargs: Option<&Bound<'_, pyo3::types::PyDict>>| -> PyResult<()> {
            let res_any = args.get_item(1)?;
            let res = res_any.cast::<PyResponse>()?;
            if res.get().take_response_is_sent() {
                return Ok(());
            }
            match target {
                DispatchTarget::NotFound => {
                    let msg = pyo3::types::PyDict::new(args.py());
                    msg.set_item("error", "Not Found")?;
                    res_any.call_method1("status", (404,))?.call_method1("json", (msg,))?;
                }
                DispatchTarget::MethodNotAllowed(mask) => {
                    let allow = mask.to_allow_header();
                    let msg = pyo3::types::PyDict::new(args.py());
                    msg.set_item("error", "Method Not Allowed")?;
                    res_any
                        .call_method1("status", (405,))?
                        .call_method1("set", (ALLOW.as_str(), allow))?
                        .call_method1("json", (msg,))?;
                }
            }
            Ok(())
        },
    )?;
    Ok(f.into_any().unbind())
}

fn execute_sync_chain(
    steps: Vec<(Py<PyAny>, bool, bool)>,
    error_handler: Option<(Py<PyAny>, bool)>,
    request: CoreRequest,
) -> Result<CoreResponse, SadehError> {
    let request_id = request.request_id.clone();
    Python::attach(|py| {
        let py_req = Py::new(py, PyRequest::from_core(request))
            .map_err(|e| SadehError::internal(format!("failed to create Request: {e}")))?;
        let py_res = Py::new(py, PyResponse::new_internal())
            .map_err(|e| SadehError::internal(format!("failed to create Response: {e}")))?;

        let steps_arc = Arc::new(steps);
        let outcome = run_sync_step(py, Arc::clone(&steps_arc), 0, &py_req, &py_res);
        match outcome {
            Ok(()) => finalize_sync_response(&py_res, &request_id),
            Err(err) => handle_sync_error(py, err, error_handler, &py_req, &py_res, &request_id),
        }
    })
}

fn run_sync_step(
    py: Python<'_>,
    steps: Arc<Vec<(Py<PyAny>, bool, bool)>>,
    idx: usize,
    py_req: &Py<PyRequest>,
    py_res: &Py<PyResponse>,
) -> PyResult<()> {
    if idx >= steps.len() {
        return Ok(());
    }
    let (cb, _, takes_next) = &steps[idx];
    if *takes_next {
        let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let next_steps = Arc::clone(&steps);
        let next_req = py_req.clone_ref(py);
        let next_res = py_res.clone_ref(py);
        let called_flag = Arc::clone(&called);

        let next_fn = PyCFunction::new_closure(
            py,
            None,
            None,
            move |args: &Bound<'_, pyo3::types::PyTuple>,
                  _kwargs: Option<&Bound<'_, pyo3::types::PyDict>>|
                  -> PyResult<()> {
                if called_flag.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    return Err(pyo3::exceptions::PyRuntimeError::new_err(
                        "next() called multiple times in the same middleware",
                    ));
                }
                run_sync_step(args.py(), Arc::clone(&next_steps), idx + 1, &next_req, &next_res)
            },
        )?;
        let ret = cb.call1(py, (py_req.bind(py), py_res.bind(py), next_fn))?;
        if !ret.is_none(py)
            && !ret.bind(py).is_instance_of::<PyResponse>()
            && ret.bind(py).hasattr("__await__").unwrap_or(false)
        {
            return Err(pyo3::exceptions::PyTypeError::new_err(
                "sync middleware returned an unawaited coroutine; define it with 'async def'",
            ));
        }
    } else {
        let ret = cb.call1(py, (py_req.bind(py), py_res.bind(py)))?;
        if !ret.is_none(py)
            && !ret.bind(py).is_instance_of::<PyResponse>()
            && ret.bind(py).hasattr("__await__").unwrap_or(false)
        {
            return Err(pyo3::exceptions::PyTypeError::new_err(
                "sync handler returned an unawaited coroutine; define it with 'async def'",
            ));
        }
    }
    Ok(())
}

fn finalize_sync_response(
    py_res: &Py<PyResponse>,
    request_id: &str,
) -> Result<CoreResponse, SadehError> {
    match py_res.get().take_response() {
        Some(core_resp) => Ok(core_resp),
        None => {
            eprintln!(
                "[sadeh] handler completed without sending a response (request_id={request_id})"
            );
            Ok(CoreResponse::error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Handler completed without sending a response",
            ))
        }
    }
}

fn handle_sync_error(
    py: Python<'_>,
    err: PyErr,
    error_handler: Option<(Py<PyAny>, bool)>,
    py_req: &Py<PyRequest>,
    py_res: &Py<PyResponse>,
    request_id: &str,
) -> Result<CoreResponse, SadehError> {
    if let Some((handler, _)) = error_handler {
        if !py_res.get().take_response_is_sent() {
            let exc_val = err.into_value(py);
            match handler.call1(py, (exc_val, py_req.bind(py), py_res.bind(py))) {
                Ok(_) => return finalize_sync_response(py_res, request_id),
                Err(handler_err) => {
                    let tb = handler_err
                        .traceback(py)
                        .and_then(|t| t.format().ok())
                        .unwrap_or_default();
                    eprintln!(
                        "[sadeh] error handler failed (request_id={request_id}): {handler_err}\n{tb}"
                    );
                    return Err(SadehError::handler_error(handler_err.to_string()));
                }
            }
        }
    }
    let tb = err
        .traceback(py)
        .and_then(|t| t.format().ok())
        .unwrap_or_default();
    eprintln!("[sadeh] unhandled handler exception (request_id={request_id}): {err}\n{tb}");
    Err(SadehError::handler_error(err.to_string()))
}
