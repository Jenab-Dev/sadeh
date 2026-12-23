use std::io;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::thread;

use bytes::Bytes;
use http::header::{HeaderName, HeaderValue, CONTENT_TYPE, LOCATION, SET_COOKIE};
use http::{HeaderMap, StatusCode};
use pyo3::exceptions::{PyFileNotFoundError, PyOSError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyByteArray, PyBytes, PyDict, PyList, PyString};
use sadeh_core::security::sign_value;
use sadeh_core::{build_file_response, CoreBody, CoreResponse, ErrorKind, FileResponseOptions};
use tokio::sync::mpsc;

use crate::json::encode_py_to_json_bytes_shared;
use crate::ResponseAlreadySentError;

/// Bounded backpressure sender used to pump Python async generators into Hyper.
#[pyclass(name = "_StreamSender", frozen)]
pub struct StreamSender {
    tx: Mutex<Option<mpsc::Sender<Result<Bytes, io::Error>>>>,
}

#[pymethods]
impl StreamSender {
    /// Non-blocking send: returns `0` (sent), `1` (full), or `2` (closed).
    fn try_send_bytes(&self, data: &[u8]) -> u8 {
        let tx_opt = self.tx.lock().unwrap().clone();
        let Some(tx) = tx_opt else {
            return 2;
        };
        match tx.try_send(Ok(Bytes::copy_from_slice(data))) {
            Ok(()) => 0,
            Err(mpsc::error::TrySendError::Full(_)) => 1,
            Err(mpsc::error::TrySendError::Closed(_)) => 2,
        }
    }

    /// Blocking send run inside `asyncio.to_thread` when channel buffer is full.
    fn send_bytes_blocking(&self, py: Python<'_>, data: Vec<u8>) -> bool {
        let tx_opt = self.tx.lock().unwrap().clone();
        let Some(tx) = tx_opt else {
            return false;
        };
        py.detach(|| tx.blocking_send(Ok(Bytes::from(data))).is_ok())
    }

    fn send_error(&self, message: &str) {
        if let Some(tx) = self.tx.lock().unwrap().as_ref() {
            let _ = tx.try_send(Err(io::Error::other(message.to_owned())));
        }
    }

    fn close(&self) {
        let _ = self.tx.lock().unwrap().take();
    }
}

static ASYNC_STREAM_PUMP: OnceLock<Py<PyAny>> = OnceLock::new();

fn async_stream_pump(py: Python<'_>) -> PyResult<&'static Py<PyAny>> {
    if let Some(f) = ASYNC_STREAM_PUMP.get() {
        return Ok(f);
    }
    let code = c"
import asyncio

async def _pump_async_stream(aiter, sender):
    try:
        async for chunk in aiter:
            if isinstance(chunk, bytes):
                data = chunk
            elif isinstance(chunk, bytearray):
                data = bytes(chunk)
            elif isinstance(chunk, str):
                data = chunk.encode('utf-8')
            else:
                sender.send_error('res.stream() chunks must be bytes, bytearray, or str')
                return
            state = sender.try_send_bytes(data)
            if state == 1:
                ok = await asyncio.to_thread(sender.send_bytes_blocking, data)
                if not ok:
                    break
            elif state == 2:
                break
    except Exception as exc:
        sender.send_error(str(exc))
    finally:
        sender.close()
        aclose = getattr(aiter, 'aclose', None)
        if callable(aclose):
            try:
                await aclose()
            except Exception:
                pass
";
    let module = PyModule::from_code(
        py,
        code,
        c"sadeh/_stream_helpers.py",
        c"sadeh._stream_helpers",
    )?;
    let _ = ASYNC_STREAM_PUMP.set(module.getattr("_pump_async_stream")?.unbind());
    Ok(ASYNC_STREAM_PUMP.get().expect("ASYNC_STREAM_PUMP initialized"))
}

struct ResponseState {
    status: StatusCode,
    headers: HeaderMap,
    body: CoreBody,
    sent: bool,
}

impl Default for ResponseState {
    fn default() -> Self {
        Self {
            status: StatusCode::OK,
            headers: HeaderMap::new(),
            body: CoreBody::Empty,
            sent: false,
        }
    }
}

/// Python-facing HTTP response with fluent chaining, CRLF validation, and double-send guards.
#[pyclass(name = "Response", frozen)]
pub struct PyResponse {
    state: Mutex<ResponseState>,
}

impl PyResponse {
    pub fn new_internal() -> Self {
        Self {
            state: Mutex::new(ResponseState::default()),
        }
    }

    /// Consume the finalized response once a handler returns.
    pub fn take_response(&self) -> Option<CoreResponse> {
        let mut guard = self.state.lock().unwrap();
        if !guard.sent {
            return None;
        }
        let body = std::mem::replace(&mut guard.body, CoreBody::Empty);
        let headers = std::mem::take(&mut guard.headers);
        Some(CoreResponse::new(guard.status, headers, body))
    }

    pub fn take_response_is_sent(&self) -> bool {
        self.state.lock().unwrap().sent
    }

    fn ensure_not_sent(guard: &ResponseState) -> PyResult<()> {
        if guard.sent {
            Err(ResponseAlreadySentError::new_err(
                "response has already been sent and cannot be modified",
            ))
        } else {
            Ok(())
        }
    }
}

#[pymethods]
impl PyResponse {
    #[getter]
    fn status_code(&self) -> u16 {
        self.state.lock().unwrap().status.as_u16()
    }

    #[getter]
    fn sent(&self) -> bool {
        self.state.lock().unwrap().sent
    }

    fn status<'py>(slf: Bound<'py, Self>, code: u16) -> PyResult<Bound<'py, Self>> {
        let parsed = StatusCode::from_u16(code)
            .map_err(|_| PyValueError::new_err(format!("invalid HTTP status code: {code}")))?;
        {
            let mut guard = slf.get().state.lock().unwrap();
            Self::ensure_not_sent(&guard)?;
            guard.status = parsed;
        }
        Ok(slf)
    }

    fn set<'py>(
        slf: Bound<'py, Self>,
        name: &str,
        value: &str,
    ) -> PyResult<Bound<'py, Self>> {
        let header_name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| PyValueError::new_err(format!("invalid header name: {name:?}")))?;
        let header_value = HeaderValue::from_str(value)
            .map_err(|_| PyValueError::new_err(format!("invalid header value for '{name}'")))?;
        {
            let mut guard = slf.get().state.lock().unwrap();
            Self::ensure_not_sent(&guard)?;
            guard.headers.insert(header_name, header_value);
        }
        Ok(slf)
    }

    /// Alias for `set`, matching Express conventions.
    fn header<'py>(
        slf: Bound<'py, Self>,
        name: &str,
        value: &str,
    ) -> PyResult<Bound<'py, Self>> {
        Self::set(slf, name, value)
    }

    fn get(&self, name: &str) -> Option<String> {
        let header_name = HeaderName::from_bytes(name.as_bytes()).ok()?;
        self.state
            .lock()
            .unwrap()
            .headers
            .get(&header_name)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned)
    }

    fn json<'py>(slf: Bound<'py, Self>, data: &Bound<'py, PyAny>) -> PyResult<Bound<'py, Self>> {
        let encoded = encode_py_to_json_bytes_shared(data)?;
        {
            let mut guard = slf.get().state.lock().unwrap();
            Self::ensure_not_sent(&guard)?;
            if guard.headers.is_empty() || !guard.headers.contains_key(CONTENT_TYPE) {
                guard.headers.insert(
                    CONTENT_TYPE,
                    HeaderValue::from_static("application/json; charset=utf-8"),
                );
            }
            guard.body = CoreBody::Full(encoded);
            guard.sent = true;
        }
        Ok(slf)
    }

    /// Send a `200 OK` JSON response.
    fn ok<'py>(slf: Bound<'py, Self>, data: &Bound<'py, PyAny>) -> PyResult<Bound<'py, Self>> {
        let slf = Self::status(slf, 200)?;
        Self::json(slf, data)
    }

    /// Send a `201 Created` JSON response.
    fn created<'py>(slf: Bound<'py, Self>, data: &Bound<'py, PyAny>) -> PyResult<Bound<'py, Self>> {
        let slf = Self::status(slf, 201)?;
        Self::json(slf, data)
    }

    /// Send an HTML response (`text/html; charset=utf-8`).
    fn html<'py>(slf: Bound<'py, Self>, markup: &str) -> PyResult<Bound<'py, Self>> {
        let mut guard = slf.get().state.lock().unwrap();
        Self::ensure_not_sent(&guard)?;
        if !guard.headers.contains_key(CONTENT_TYPE) {
            guard.headers.insert(
                CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
        }
        guard.body = CoreBody::Full(Bytes::copy_from_slice(markup.as_bytes()));
        guard.sent = true;
        drop(guard);
        Ok(slf)
    }

    /// Send a JSON error response: `res.error(404, "Not found")` or `res.error("Bad input")` (400).
    #[pyo3(signature = (status_or_message, message=None))]
    fn error<'py>(
        slf: Bound<'py, Self>,
        status_or_message: &Bound<'py, PyAny>,
        message: Option<String>,
    ) -> PyResult<Bound<'py, Self>> {
        let (code, msg) = if let Ok(s) = status_or_message.cast::<PyString>() {
            (400u16, s.to_str()?.to_owned())
        } else {
            let code = status_or_message.extract::<u16>().map_err(|_| {
                PyTypeError::new_err(
                    "res.error() expects (status_code, message) or (message,)",
                )
            })?;
            let text = message.unwrap_or_else(|| {
                StatusCode::from_u16(code)
                    .ok()
                    .and_then(|st| st.canonical_reason())
                    .unwrap_or("Error")
                    .to_owned()
            });
            (code, text)
        };
        let slf = Self::status(slf, code)?;
        let dict = PyDict::new(slf.py());
        dict.set_item("error", msg)?;
        Self::json(slf, dict.as_any())
    }

    fn send<'py>(slf: Bound<'py, Self>, data: &Bound<'py, PyAny>) -> PyResult<Bound<'py, Self>> {
        Self::ensure_not_sent(&slf.get().state.lock().unwrap())?;

        if data.is_instance_of::<PyDict>() || data.is_instance_of::<PyList>() {
            return Self::json(slf, data);
        }

        let (bytes, default_ct) = if let Ok(s) = data.cast::<PyString>() {
            (
                Bytes::from(s.to_str()?.as_bytes().to_vec()),
                "text/plain; charset=utf-8",
            )
        } else if let Ok(b) = data.cast::<PyBytes>() {
            (
                Bytes::copy_from_slice(b.as_bytes()),
                "application/octet-stream",
            )
        } else if let Ok(ba) = data.cast::<PyByteArray>() {
            // SAFETY: no Python code runs while copying bytes out of the bytearray.
            let copied = unsafe { Bytes::copy_from_slice(ba.as_bytes()) };
            (copied, "application/octet-stream")
        } else {
            let type_name = data.get_type().name()?.to_string();
            return Err(PyTypeError::new_err(format!(
                "res.send() expects str, bytes, bytearray, dict, or list (got '{type_name}')"
            )));
        };

        {
            let mut guard = slf.get().state.lock().unwrap();
            Self::ensure_not_sent(&guard)?;
            if !guard.headers.contains_key(CONTENT_TYPE) {
                guard
                    .headers
                    .insert(CONTENT_TYPE, HeaderValue::from_static(default_ct));
            }
            guard.body = CoreBody::Full(bytes);
            guard.sent = true;
        }
        Ok(slf)
    }

    #[pyo3(signature = (status=None))]
    fn empty<'py>(slf: Bound<'py, Self>, status: Option<u16>) -> PyResult<Bound<'py, Self>> {
        let mut guard = slf.get().state.lock().unwrap();
        Self::ensure_not_sent(&guard)?;
        if let Some(code) = status {
            guard.status = StatusCode::from_u16(code)
                .map_err(|_| PyValueError::new_err(format!("invalid HTTP status code: {code}")))?;
        } else if guard.status == StatusCode::OK {
            guard.status = StatusCode::NO_CONTENT;
        }
        guard.body = CoreBody::Empty;
        guard.sent = true;
        drop(guard);
        Ok(slf)
    }

    #[pyo3(signature = (url, status=None))]
    fn redirect<'py>(
        slf: Bound<'py, Self>,
        url: &str,
        status: Option<u16>,
    ) -> PyResult<Bound<'py, Self>> {
        let code = status.unwrap_or(302);
        let parsed_status = StatusCode::from_u16(code)
            .map_err(|_| PyValueError::new_err(format!("invalid redirect status code: {code}")))?;
        if !parsed_status.is_redirection() {
            return Err(PyValueError::new_err(format!(
                "redirect status must be 3xx (got {code})"
            )));
        }
        let loc = HeaderValue::from_str(url)
            .map_err(|_| PyValueError::new_err("invalid redirect URL header value"))?;

        {
            let mut guard = slf.get().state.lock().unwrap();
            Self::ensure_not_sent(&guard)?;
            guard.status = parsed_status;
            guard.headers.insert(LOCATION, loc);
            guard.body = CoreBody::Empty;
            guard.sent = true;
        }
        Ok(slf)
    }

    /// Stream a file directly from disk in 64 KiB chunks with MIME, `ETag`, and `Last-Modified`.
    #[pyo3(signature = (path, *, cache_control=None, etag=true, last_modified=true))]
    fn send_file<'py>(
        slf: Bound<'py, Self>,
        path: &str,
        cache_control: Option<String>,
        etag: bool,
        last_modified: bool,
    ) -> PyResult<Bound<'py, Self>> {
        Self::send_file_internal(
            slf,
            path,
            FileResponseOptions {
                cache_control,
                etag,
                last_modified,
                download_filename: None,
            },
        )
    }

    /// Stream a file as an attachment download (`Content-Disposition: attachment`).
    #[pyo3(signature = (path, filename=None, *, cache_control=None))]
    fn download<'py>(
        slf: Bound<'py, Self>,
        path: &str,
        filename: Option<String>,
        cache_control: Option<String>,
    ) -> PyResult<Bound<'py, Self>> {
        let dl_name = filename.unwrap_or_else(|| {
            Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("download")
                .to_owned()
        });
        Self::send_file_internal(
            slf,
            path,
            FileResponseOptions {
                cache_control,
                etag: true,
                last_modified: true,
                download_filename: Some(dl_name),
            },
        )
    }

    /// Stream chunks from a Python sync or async iterable/generator with bounded backpressure.
    #[pyo3(signature = (source, *, content_type="application/octet-stream"))]
    fn stream<'py>(
        slf: Bound<'py, Self>,
        py: Python<'py>,
        source: Bound<'py, PyAny>,
        content_type: &str,
    ) -> PyResult<Bound<'py, Self>> {
        let ct_val = HeaderValue::from_str(content_type)
            .map_err(|_| PyValueError::new_err("invalid content_type header value"))?;

        Self::ensure_not_sent(&slf.get().state.lock().unwrap())?;

        // Support async iterables / async generators directly on the active asyncio loop.
        if source.hasattr("__aiter__")? {
            let asyncio = py.import("asyncio")?;
            let loop_obj = asyncio.call_method0("get_running_loop").map_err(|_| {
                pyo3::exceptions::PyRuntimeError::new_err(
                    "res.stream() with an async iterable requires an 'async def' route handler",
                )
            })?;
            let aiter = source.call_method0("__aiter__")?;
            let (tx, rx) = mpsc::channel::<Result<Bytes, io::Error>>(16);
            let sender = Py::new(
                py,
                StreamSender {
                    tx: Mutex::new(Some(tx)),
                },
            )?;
            let pump_fn = async_stream_pump(py)?;
            let coro = pump_fn.bind(py).call1((aiter, sender))?;

            {
                let mut guard = slf.get().state.lock().unwrap();
                Self::ensure_not_sent(&guard)?;
                if !guard.headers.contains_key(CONTENT_TYPE) {
                    guard.headers.insert(CONTENT_TYPE, ct_val);
                }
                guard.body = CoreBody::Channel(rx);
                guard.sent = true;
            }
            loop_obj.call_method1("create_task", (coro,))?;
            return Ok(slf);
        }

        // Convert sync source into a Python iterator eagerly so non-iterables fail fast.
        let iter_obj = source.try_iter()?.unbind();
        let (tx, rx) = mpsc::channel::<Result<Bytes, io::Error>>(16);

        {
            let mut guard = slf.get().state.lock().unwrap();
            Self::ensure_not_sent(&guard)?;
            if !guard.headers.contains_key(CONTENT_TYPE) {
                guard.headers.insert(CONTENT_TYPE, ct_val);
            }
            guard.body = CoreBody::Channel(rx);
            guard.sent = true;
        }

        // Pump chunks on a dedicated helper thread with backpressure; exits cleanly
        // as soon as the client disconnects and drops `rx`.
        thread::Builder::new()
            .name("sadeh-stream".to_owned())
            .spawn(move || loop {
                let next_item: Option<Result<Bytes, io::Error>> = Python::attach(|py| {
                    let bound = iter_obj.bind(py);
                    match bound.call_method0("__next__") {
                        Ok(chunk) => {
                            let bytes = if let Ok(b) = chunk.cast::<PyBytes>() {
                                Bytes::copy_from_slice(b.as_bytes())
                            } else if let Ok(ba) = chunk.cast::<PyByteArray>() {
                                // SAFETY: no Python code runs during copy.
                                unsafe { Bytes::copy_from_slice(ba.as_bytes()) }
                            } else if let Ok(s) = chunk.cast::<PyString>() {
                                match s.to_str() {
                                    Ok(text) => Bytes::copy_from_slice(text.as_bytes()),
                                    Err(e) => return Some(Err(io::Error::other(e.to_string()))),
                                }
                            } else {
                                return Some(Err(io::Error::other(
                                    "res.stream() chunks must be bytes, bytearray, or str",
                                )));
                            };
                            Some(Ok(bytes))
                        }
                        Err(err) if err.is_instance_of::<pyo3::exceptions::PyStopIteration>(py) => {
                            None
                        }
                        Err(err) => {
                            eprintln!("[sadeh] stream iterator error: {err}");
                            Some(Err(io::Error::other(err.to_string())))
                        }
                    }
                });

                match next_item {
                    Some(Ok(chunk)) => {
                        if tx.blocking_send(Ok(chunk)).is_err() {
                            break;
                        }
                    }
                    Some(Err(err)) => {
                        let _ = tx.blocking_send(Err(err));
                        break;
                    }
                    None => break,
                }
            })
            .map_err(|e| PyOSError::new_err(format!("failed to start stream thread: {e}")))?;

        let _ = py;
        Ok(slf)
    }

    /// Set a cookie with secure defaults (`HttpOnly=True`, `SameSite="Lax"`, `Secure=True`).
    /// Supports optional HMAC-SHA256 signing (`signed=True, secret=...`).
    #[pyo3(signature = (
        name,
        value,
        *,
        max_age=None,
        expires=None,
        path="/",
        domain=None,
        secure=true,
        http_only=true,
        same_site="Lax",
        signed=false,
        secret=None
    ))]
    #[allow(clippy::too_many_arguments)]
    fn cookie<'py>(
        slf: Bound<'py, Self>,
        name: &str,
        value: &str,
        max_age: Option<i64>,
        expires: Option<&str>,
        path: &str,
        domain: Option<&str>,
        secure: bool,
        http_only: bool,
        same_site: &str,
        signed: bool,
        secret: Option<&str>,
    ) -> PyResult<Bound<'py, Self>> {
        validate_cookie_name(name)?;
        let final_val = if signed {
            let key = secret.ok_or_else(|| {
                PyValueError::new_err("cookie(..., signed=True) requires a non-empty secret")
            })?;
            if key.is_empty() {
                return Err(PyValueError::new_err("cookie signing secret must not be empty"));
            }
            sign_value(value, key.as_bytes()).map_err(|e| PyValueError::new_err(e.to_string()))?
        } else {
            validate_cookie_value(value)?;
            value.to_owned()
        };

        let header_str = build_set_cookie_header(
            name,
            &final_val,
            max_age,
            expires,
            path,
            domain,
            secure,
            http_only,
            same_site,
        )?;
        let hv = HeaderValue::from_str(&header_str)
            .map_err(|_| PyValueError::new_err("invalid Set-Cookie header value"))?;

        {
            let mut guard = slf.get().state.lock().unwrap();
            Self::ensure_not_sent(&guard)?;
            guard.headers.append(SET_COOKIE, hv);
        }
        Ok(slf)
    }

    /// Expire and clear a cookie by name using matching `path`/`domain` attributes.
    #[pyo3(signature = (
        name,
        *,
        path="/",
        domain=None,
        secure=true,
        http_only=true,
        same_site="Lax"
    ))]
    #[allow(clippy::too_many_arguments)]
    fn clear_cookie<'py>(
        slf: Bound<'py, Self>,
        name: &str,
        path: &str,
        domain: Option<&str>,
        secure: bool,
        http_only: bool,
        same_site: &str,
    ) -> PyResult<Bound<'py, Self>> {
        validate_cookie_name(name)?;
        let header_str = build_set_cookie_header(
            name,
            "",
            Some(0),
            Some("Thu, 01 Jan 1970 00:00:00 GMT"),
            path,
            domain,
            secure,
            http_only,
            same_site,
        )?;
        let hv = HeaderValue::from_str(&header_str)
            .map_err(|_| PyValueError::new_err("invalid Set-Cookie header value"))?;

        {
            let mut guard = slf.get().state.lock().unwrap();
            Self::ensure_not_sent(&guard)?;
            guard.headers.append(SET_COOKIE, hv);
        }
        Ok(slf)
    }

    fn __repr__(&self) -> String {
        let guard = self.state.lock().unwrap();
        format!("<Response status={} sent={}>", guard.status.as_u16(), guard.sent)
    }
}

impl PyResponse {
    fn send_file_internal<'py>(
        slf: Bound<'py, Self>,
        path: &str,
        opts: FileResponseOptions,
    ) -> PyResult<Bound<'py, Self>> {
        Self::ensure_not_sent(&slf.get().state.lock().unwrap())?;
        let file_resp = build_file_response(Path::new(path), &HeaderMap::new(), &opts).map_err(|e| {
            if e.kind() == ErrorKind::NotFound {
                PyFileNotFoundError::new_err(format!("file not found: {path}"))
            } else {
                PyOSError::new_err(e.to_string())
            }
        })?;

        {
            let mut guard = slf.get().state.lock().unwrap();
            Self::ensure_not_sent(&guard)?;
            guard.status = file_resp.status;
            for (name, value) in file_resp.headers.iter() {
                if !guard.headers.contains_key(name) {
                    guard.headers.insert(name.clone(), value.clone());
                }
            }
            guard.body = file_resp.body;
            guard.sent = true;
        }
        Ok(slf)
    }
}

fn validate_cookie_name(name: &str) -> PyResult<()> {
    if name.is_empty()
        || !name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^'
                        | b'_' | b'`' | b'|' | b'~'
                )
        })
    {
        return Err(PyValueError::new_err(format!("invalid cookie name: {name:?}")));
    }
    Ok(())
}

fn validate_cookie_value(value: &str) -> PyResult<()> {
    if value
        .bytes()
        .any(|b| b <= 0x20 || b == 0x7f || matches!(b, b';' | b',' | b'\\' | b'"'))
    {
        return Err(PyValueError::new_err("cookie value contains invalid characters"));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_set_cookie_header(
    name: &str,
    value: &str,
    max_age: Option<i64>,
    expires: Option<&str>,
    path: &str,
    domain: Option<&str>,
    secure: bool,
    http_only: bool,
    same_site: &str,
) -> PyResult<String> {
    let ss = match same_site.to_ascii_lowercase().as_str() {
        "strict" => "Strict",
        "lax" => "Lax",
        "none" => {
            if !secure {
                return Err(PyValueError::new_err(
                    "SameSite=None requires secure=True",
                ));
            }
            "None"
        }
        other => {
            return Err(PyValueError::new_err(format!(
                "invalid same_site '{other}' (expected 'Strict', 'Lax', or 'None')"
            )));
        }
    };

    let mut out = format!("{name}={value}");
    if let Some(ma) = max_age {
        out.push_str(&format!("; Max-Age={ma}"));
    }
    if let Some(exp) = expires {
        if exp.contains(['\r', '\n', ';']) {
            return Err(PyValueError::new_err("invalid cookie expires value"));
        }
        out.push_str(&format!("; Expires={exp}"));
    }
    if !path.is_empty() {
        if path.contains(['\r', '\n', ';']) {
            return Err(PyValueError::new_err("invalid cookie path"));
        }
        out.push_str(&format!("; Path={path}"));
    }
    if let Some(dom) = domain {
        if dom.contains(['\r', '\n', ';']) {
            return Err(PyValueError::new_err("invalid cookie domain"));
        }
        out.push_str(&format!("; Domain={dom}"));
    }
    if http_only {
        out.push_str("; HttpOnly");
    }
    if secure {
        out.push_str("; Secure");
    }
    out.push_str(&format!("; SameSite={ss}"));
    Ok(out)
}
