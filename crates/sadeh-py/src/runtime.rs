use std::ffi::CString;
use std::sync::{mpsc, Mutex};
use std::thread::{self, JoinHandle};

use http::StatusCode;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple};
use sadeh_core::{CoreResponse, SadehError};
use tokio::sync::oneshot;

use crate::response::PyResponse;

const BRIDGE_HELPER_CODE: &str = r#"
import asyncio
import traceback

def _sadeh_dispatch_single(handler, req, res, done, loop, err_handler, err_is_async):
    async def _run():
        try:
            await handler(req, res)
            done.complete(res)
        except asyncio.CancelledError:
            done.cancel()
        except Exception as exc:
            if err_handler is not None and not res.sent:
                try:
                    if err_is_async:
                        await err_handler(exc, req, res)
                    else:
                        err_handler(exc, req, res)
                    done.complete(res)
                    return
                except Exception as handler_exc:
                    done.fail(str(handler_exc), traceback.format_exc())
                    return
            done.fail(str(exc), traceback.format_exc())
        except BaseException as exc:
            done.fail(str(exc), traceback.format_exc())
    loop.create_task(_run())

def _sadeh_dispatch_chain(steps, req, res, done, loop, err_handler, err_is_async):
    async def _invoke(idx):
        if idx >= len(steps):
            return
        fn, is_async, takes_next = steps[idx]
        called = False
        awaited = False
        def _next():
            nonlocal called
            if called:
                raise RuntimeError("next() called multiple times in the same middleware")
            called = True
            async def _run_next():
                nonlocal awaited
                awaited = True
                await _invoke(idx + 1)
            return _run_next()
        if takes_next:
            if is_async:
                await fn(req, res, _next)
            else:
                result = fn(req, res, _next)
                if result is not None and hasattr(result, "__await__"):
                    await result
                elif called and not awaited:
                    raise TypeError("sync middleware called next() without awaiting it in an async chain; define it with 'async def' and use 'await next()'")
        else:
            if is_async:
                await fn(req, res)
            else:
                result = fn(req, res)
                if result is not None and hasattr(result, "__await__"):
                    raise TypeError("sync route handler returned an unawaited coroutine; define it with 'async def'")

    async def _run():
        try:
            await _invoke(0)
            done.complete(res)
        except asyncio.CancelledError:
            done.cancel()
        except Exception as exc:
            if err_handler is not None and not res.sent:
                try:
                    if err_is_async:
                        await err_handler(exc, req, res)
                    else:
                        err_handler(exc, req, res)
                    done.complete(res)
                    return
                except Exception as handler_exc:
                    done.fail(str(handler_exc), traceback.format_exc())
                    return
            done.fail(str(exc), traceback.format_exc())
        except BaseException as exc:
            done.fail(str(exc), traceback.format_exc())
    loop.create_task(_run())

def _sadeh_dispatch_ws(handler, ws, loop):
    async def _run():
        try:
            await handler(ws)
        except asyncio.CancelledError:
            pass
        except Exception:
            print("[sadeh] unhandled WebSocket exception:\n" + traceback.format_exc(), flush=True)
        finally:
            if not ws.closed:
                await ws.close(1000, "")
    loop.create_task(_run())

def _sadeh_dispatch_ws_auth(auth_fn, req, done, loop):
    async def _run():
        try:
            identity = await auth_fn(req)
            done.complete(identity)
        except asyncio.CancelledError:
            done.cancel()
        except Exception as exc:
            done.fail(str(exc), traceback.format_exc())
    loop.create_task(_run())

def _sadeh_shutdown_loop(loop):
    pending = [t for t in asyncio.all_tasks(loop) if not t.done()]
    for task in pending:
        task.cancel()
    loop.stop()
"#;

/// One-shot completion handle bridging a Python asyncio task back to Tokio.
#[pyclass(name = "_CompletionSender", frozen)]
pub struct CompletionSender {
    tx: Mutex<Option<oneshot::Sender<Result<CoreResponse, SadehError>>>>,
    request_id: String,
}

impl CompletionSender {
    pub fn new(
        tx: oneshot::Sender<Result<CoreResponse, SadehError>>,
        request_id: String,
    ) -> Self {
        Self {
            tx: Mutex::new(Some(tx)),
            request_id,
        }
    }

    fn send_once(&self, result: Result<CoreResponse, SadehError>) {
        if let Some(tx) = self.tx.lock().unwrap().take() {
            let _ = tx.send(result);
        }
    }
}

#[pymethods]
impl CompletionSender {
    fn complete(&self, res: &PyResponse) {
        match res.take_response() {
            Some(core_resp) => self.send_once(Ok(core_resp)),
            None => {
                eprintln!(
                    "[sadeh] async handler completed without sending a response (request_id={})",
                    self.request_id
                );
                self.send_once(Ok(CoreResponse::error_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Handler completed without sending a response",
                )));
            }
        }
    }

    fn cancel(&self) {
        self.send_once(Err(SadehError::handler_error("async handler cancelled")));
    }

    fn fail(&self, message: &str, tb: &str) {
        eprintln!(
            "[sadeh] unhandled async handler exception (request_id={}): {message}\n{tb}",
            self.request_id
        );
        self.send_once(Err(SadehError::handler_error(message.to_string())));
    }
}

/// One-shot completion handle for async pre-handshake WebSocket auth callbacks.
#[pyclass(name = "_WsAuthSender", frozen)]
pub struct WsAuthSender {
    tx: Mutex<Option<oneshot::Sender<Result<Option<String>, SadehError>>>>,
    request_id: String,
}

impl WsAuthSender {
    pub fn new(
        tx: oneshot::Sender<Result<Option<String>, SadehError>>,
        request_id: String,
    ) -> Self {
        Self {
            tx: Mutex::new(Some(tx)),
            request_id,
        }
    }

    fn send_once(&self, result: Result<Option<String>, SadehError>) {
        if let Some(tx) = self.tx.lock().unwrap().take() {
            let _ = tx.send(result);
        }
    }
}

#[pymethods]
impl WsAuthSender {
    fn complete(&self, identity: &Bound<'_, PyAny>) {
        if identity.is_none() {
            self.send_once(Ok(None));
            return;
        }
        match identity.is_truthy() {
            Ok(false) => {
                self.send_once(Ok(None));
                return;
            }
            Err(err) => {
                self.send_once(Err(SadehError::handler_error(err.to_string())));
                return;
            }
            Ok(true) => {}
        }
        match crate::json::encode_py_to_json_bytes(identity)
            .map_err(|e| SadehError::handler_error(format!("ws auth identity must be JSON-serializable: {e}")))
            .and_then(|b| {
                String::from_utf8(b)
                    .map_err(|e| SadehError::handler_error(format!("invalid UTF-8 in ws auth identity: {e}")))
            }) {
            Ok(json_str) => self.send_once(Ok(Some(json_str))),
            Err(err) => {
                eprintln!("[sadeh] ws auth serialization failed (request_id={}): {err}", self.request_id);
                self.send_once(Err(err));
            }
        }
    }

    fn cancel(&self) {
        self.send_once(Err(SadehError::handler_error("ws auth cancelled")));
    }

    fn fail(&self, message: &str, tb: &str) {
        eprintln!(
            "[sadeh] unhandled async ws auth exception (request_id={}): {message}\n{tb}",
            self.request_id
        );
        self.send_once(Err(SadehError::handler_error(message.to_string())));
    }
}

/// Dedicated background Python `asyncio` event loop thread started lazily when
/// any async middleware, route handler, or error handler is registered.
pub struct AsyncBridge {
    event_loop: Py<PyAny>,
    dispatch_single_fn: Py<PyAny>,
    dispatch_chain_fn: Py<PyAny>,
    dispatch_ws_fn: Py<PyAny>,
    dispatch_ws_auth_fn: Py<PyAny>,
    shutdown_fn: Py<PyAny>,
    thread: Option<JoinHandle<()>>,
}

impl AsyncBridge {
    pub fn start() -> Result<Self, SadehError> {
        let (ready_tx, ready_rx) = mpsc::sync_channel::<
            Result<(Py<PyAny>, Py<PyAny>, Py<PyAny>, Py<PyAny>, Py<PyAny>, Py<PyAny>), String>,
        >(1);

        let handle = thread::Builder::new()
            .name("sadeh-asyncio".to_string())
            .spawn(move || {
                let setup = Python::attach(
                    |py| -> PyResult<(Py<PyAny>, Py<PyAny>, Py<PyAny>, Py<PyAny>, Py<PyAny>, Py<PyAny>, Py<PyAny>)> {
                        let asyncio = py.import("asyncio")?;
                        let event_loop = asyncio.call_method0("new_event_loop")?;
                        asyncio.call_method1("set_event_loop", (&event_loop,))?;

                        let code = CString::new(BRIDGE_HELPER_CODE).expect("valid python helper");
                        let filename = CString::new("sadeh/_async_bridge.py").expect("valid name");
                        let mod_name = CString::new("sadeh._async_bridge").expect("valid name");
                        let module = PyModule::from_code(py, &code, &filename, &mod_name)?;

                        let dispatch_single = module.getattr("_sadeh_dispatch_single")?.unbind();
                        let dispatch_chain = module.getattr("_sadeh_dispatch_chain")?.unbind();
                        let dispatch_ws = module.getattr("_sadeh_dispatch_ws")?.unbind();
                        let dispatch_ws_auth = module.getattr("_sadeh_dispatch_ws_auth")?.unbind();
                        let shutdown_fn = module.getattr("_sadeh_shutdown_loop")?.unbind();
                        Ok((
                            event_loop.clone().unbind(),
                            event_loop.unbind(),
                            dispatch_single,
                            dispatch_chain,
                            dispatch_ws,
                            dispatch_ws_auth,
                            shutdown_fn,
                        ))
                    },
                );

                let (
                    loop_for_run,
                    loop_for_caller,
                    dispatch_single,
                    dispatch_chain,
                    dispatch_ws,
                    dispatch_ws_auth,
                    shutdown_fn,
                ) = match setup {
                    Ok(items) => items,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err.to_string()));
                        return;
                    }
                };

                if ready_tx
                    .send(Ok((
                        loop_for_caller,
                        dispatch_single,
                        dispatch_chain,
                        dispatch_ws,
                        dispatch_ws_auth,
                        shutdown_fn,
                    )))
                    .is_err()
                {
                    return;
                }

                let _ = Python::attach(|py| -> PyResult<()> {
                    let loop_bound = loop_for_run.bind(py);
                    let _ = loop_bound.call_method0("run_forever");
                    let asyncio = py.import("asyncio")?;
                    let pending = asyncio.call_method1("all_tasks", (loop_bound,))?;
                    let has_pending: bool = pending.is_truthy()?;
                    if has_pending {
                        let items = pending.try_iter()?.collect::<PyResult<Vec<_>>>()?;
                        let args = PyTuple::new(py, items)?;
                        let kwargs = PyDict::new(py);
                        kwargs.set_item("return_exceptions", true)?;
                        let gather = asyncio.call_method("gather", args, Some(&kwargs))?;
                        let _ = loop_bound.call_method1("run_until_complete", (gather,));
                    }
                    let _ = loop_bound.call_method0("close");
                    Ok(())
                });
            })
            .map_err(|e| SadehError::internal(format!("failed to spawn asyncio thread: {e}")))?;

        match ready_rx.recv() {
            Ok(Ok((
                event_loop,
                dispatch_single_fn,
                dispatch_chain_fn,
                dispatch_ws_fn,
                dispatch_ws_auth_fn,
                shutdown_fn,
            ))) => Ok(Self {
                event_loop,
                dispatch_single_fn,
                dispatch_chain_fn,
                dispatch_ws_fn,
                dispatch_ws_auth_fn,
                shutdown_fn,
                thread: Some(handle),
            }),
            Ok(Err(msg)) => Err(SadehError::internal(format!(
                "failed to initialize asyncio event loop: {msg}"
            ))),
            Err(_) => Err(SadehError::internal(
                "asyncio thread terminated before signaling ready",
            )),
        }
    }

    pub fn schedule_single(
        &self,
        py: Python<'_>,
        handler: Py<PyAny>,
        req: Py<crate::request::PyRequest>,
        res: Py<PyResponse>,
        done: Py<CompletionSender>,
        error_handler: Option<(&Py<PyAny>, bool)>,
    ) -> PyResult<()> {
        let loop_bound = self.event_loop.bind(py);
        let dispatch_bound = self.dispatch_single_fn.bind(py);
        let (err_obj, err_is_async) = match error_handler {
            Some((h, is_async)) => (h.clone_ref(py), is_async),
            None => (py.None(), false),
        };
        loop_bound.call_method1(
            "call_soon_threadsafe",
            (
                dispatch_bound,
                handler,
                req,
                res,
                done,
                loop_bound,
                err_obj,
                err_is_async,
            ),
        )?;
        Ok(())
    }

    pub fn schedule_chain(
        &self,
        py: Python<'_>,
        steps: Vec<(Py<PyAny>, bool, bool)>,
        req: Py<crate::request::PyRequest>,
        res: Py<PyResponse>,
        done: Py<CompletionSender>,
        error_handler: Option<(&Py<PyAny>, bool)>,
    ) -> PyResult<()> {
        let loop_bound = self.event_loop.bind(py);
        let dispatch_bound = self.dispatch_chain_fn.bind(py);
        let py_steps = PyList::empty(py);
        for (callback, is_async, takes_next) in steps {
            py_steps.append((callback, is_async, takes_next))?;
        }
        let (err_obj, err_is_async) = match error_handler {
            Some((h, is_async)) => (h.clone_ref(py), is_async),
            None => (py.None(), false),
        };
        loop_bound.call_method1(
            "call_soon_threadsafe",
            (
                dispatch_bound,
                py_steps,
                req,
                res,
                done,
                loop_bound,
                err_obj,
                err_is_async,
            ),
        )?;
        Ok(())
    }

    pub fn schedule_ws(
        &self,
        py: Python<'_>,
        handler: Py<PyAny>,
        ws: Py<crate::ws::PyWebSocket>,
    ) -> PyResult<()> {
        let loop_bound = self.event_loop.bind(py);
        let dispatch_bound = self.dispatch_ws_fn.bind(py);
        loop_bound.call_method1("call_soon_threadsafe", (dispatch_bound, handler, ws, loop_bound))?;
        Ok(())
    }

    pub fn schedule_ws_auth(
        &self,
        py: Python<'_>,
        auth_fn: Py<PyAny>,
        req: Py<crate::request::PyRequest>,
        done: Py<WsAuthSender>,
    ) -> PyResult<()> {
        let loop_bound = self.event_loop.bind(py);
        let dispatch_bound = self.dispatch_ws_auth_fn.bind(py);
        loop_bound.call_method1(
            "call_soon_threadsafe",
            (dispatch_bound, auth_fn, req, done, loop_bound),
        )?;
        Ok(())
    }

    /// Stop the event loop cleanly and join its OS thread.
    ///
    /// Callers holding Python thread state must call this inside `py.detach(...)`.
    pub fn shutdown(&mut self) {
        let _ = Python::attach(|py| -> PyResult<()> {
            let loop_bound = self.event_loop.bind(py);
            let shutdown_bound = self.shutdown_fn.bind(py);
            let _ = loop_bound.call_method1("call_soon_threadsafe", (shutdown_bound, loop_bound));
            Ok(())
        });
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for AsyncBridge {
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.shutdown();
        }
    }
}
