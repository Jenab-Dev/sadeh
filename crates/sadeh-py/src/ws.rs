use std::sync::{Arc, Mutex, OnceLock};

use bytes::Bytes;
use pyo3::exceptions::{PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyByteArray, PyBytes, PyDict, PyList, PyString};
use sadeh_core::middleware::body_parser::decode_form_component;
use sadeh_core::{CoreRequest, WsHub, WsIncoming, WsPayload, WsSession};
use tokio::sync::mpsc;

use crate::json::encode_py_to_json_bytes;

struct WsHelpers {
    recv_text: Py<PyAny>,
    recv_bytes: Py<PyAny>,
    recv_json: Py<PyAny>,
}

static WS_HELPERS: OnceLock<WsHelpers> = OnceLock::new();

fn ws_helpers(py: Python<'_>) -> PyResult<&'static WsHelpers> {
    if let Some(h) = WS_HELPERS.get() {
        return Ok(h);
    }
    let code = c"
import json
async def _recv_text(ws):
    msg = await ws.receive()
    if msg['type'] == 'text':
        return msg['data']
    if msg['type'] == 'close':
        return None
    raise TypeError(f\"expected text frame, got {msg['type']}\")

async def _recv_bytes(ws):
    msg = await ws.receive()
    if msg['type'] == 'bytes':
        return msg['data']
    if msg['type'] == 'close':
        return None
    raise TypeError(f\"expected binary frame, got {msg['type']}\")

async def _recv_json(ws):
    msg = await ws.receive()
    if msg['type'] == 'close':
        return None
    if msg['type'] == 'text':
        return json.loads(msg['data'])
    if msg['type'] == 'bytes':
        return json.loads(msg['data'].decode('utf-8'))
    raise TypeError(f\"unsupported frame type: {msg['type']}\")
";
    let module = PyModule::from_code(py, code, c"sadeh/_ws_helpers.py", c"sadeh._ws_helpers")?;
    let built = WsHelpers {
        recv_text: module.getattr("_recv_text")?.unbind(),
        recv_bytes: module.getattr("_recv_bytes")?.unbind(),
        recv_json: module.getattr("_recv_json")?.unbind(),
    };
    let _ = WS_HELPERS.set(built);
    Ok(WS_HELPERS.get().expect("WS_HELPERS initialized"))
}

/// Python-facing active WebSocket connection backed by Rust `WsHub` + `hyper-tungstenite`.
#[pyclass(name = "WebSocket", frozen)]
pub struct PyWebSocket {
    id: u64,
    request: CoreRequest,
    outbound: mpsc::Sender<WsPayload>,
    inbound: Arc<tokio::sync::Mutex<mpsc::Receiver<WsIncoming>>>,
    hub: Arc<WsHub>,
    user: Mutex<Option<Py<PyAny>>>,
    closed: Mutex<bool>,
}

impl PyWebSocket {
    pub fn from_session(py: Python<'_>, session: WsSession) -> PyResult<Self> {
        let initial_user = match session.auth_user {
            Some(raw_json) => {
                let val: serde_json::Value = serde_json::from_str(&raw_json).map_err(|e| {
                    PyValueError::new_err(format!("invalid ws auth user payload: {e}"))
                })?;
                Some(crate::json::serde_value_to_py(py, val)?.unbind())
            }
            None => None,
        };
        Ok(Self {
            id: session.id,
            request: session.request,
            outbound: session.outbound,
            inbound: Arc::new(tokio::sync::Mutex::new(session.inbound)),
            hub: session.hub,
            user: Mutex::new(initial_user),
            closed: Mutex::new(false),
        })
    }
}

#[pymethods]
impl PyWebSocket {
    #[getter]
    fn id(&self) -> u64 {
        self.id
    }

    #[getter]
    fn path(&self) -> &str {
        self.request.path()
    }

    #[getter]
    fn url(&self) -> String {
        self.request.url()
    }

    #[getter]
    fn ip(&self) -> String {
        self.request.remote_addr.ip().to_string()
    }

    #[getter]
    fn params(&self, py: Python<'_>) -> PyResult<Py<PyDict>> {
        let dict = PyDict::new(py);
        for (k, v) in &self.request.params {
            dict.set_item(k.as_ref(), v)?;
        }
        Ok(dict.unbind())
    }

    #[getter]
    fn query(&self, py: Python<'_>) -> PyResult<Py<PyDict>> {
        let dict = PyDict::new(py);
        let raw = self.request.query();
        if !raw.is_empty() {
            for part in raw.split('&').filter(|p| !p.is_empty()) {
                let (k, v) = match part.split_once('=') {
                    Some((k, v)) => (decode_form_component(k), decode_form_component(v)),
                    None => (decode_form_component(part), String::new()),
                };
                if let Some(existing) = dict.get_item(&k)? {
                    if let Ok(list) = existing.cast::<PyList>() {
                        list.append(v)?;
                    } else {
                        let list = PyList::new(py, [existing])?;
                        list.append(v)?;
                        dict.set_item(&k, list)?;
                    }
                } else {
                    dict.set_item(k, v)?;
                }
            }
        }
        Ok(dict.unbind())
    }

    #[getter]
    fn headers(&self, py: Python<'_>) -> PyResult<Py<PyDict>> {
        let dict = PyDict::new(py);
        for (k, v) in &self.request.headers {
            dict.set_item(k.as_str(), String::from_utf8_lossy(v.as_bytes()).as_ref())?;
        }
        Ok(dict.unbind())
    }

    fn get(&self, name: &str) -> Option<String> {
        self.request
            .headers
            .get(name)
            .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
    }

    #[getter]
    fn cookies(&self, py: Python<'_>) -> PyResult<Py<PyDict>> {
        let dict = PyDict::new(py);
        for value in self.request.headers.get_all(http::header::COOKIE) {
            let raw = String::from_utf8_lossy(value.as_bytes());
            for pair in raw.split(';') {
                if let Some((ck, cv)) = pair.trim().split_once('=') {
                    dict.set_item(ck.trim(), cv.trim())?;
                }
            }
        }
        Ok(dict.unbind())
    }

    #[getter]
    fn user(&self, py: Python<'_>) -> Py<PyAny> {
        self.user
            .lock()
            .unwrap()
            .as_ref()
            .map(|u| u.clone_ref(py))
            .unwrap_or_else(|| py.None())
    }

    #[setter]
    fn set_user(&self, value: Py<PyAny>) {
        *self.user.lock().unwrap() = Some(value);
    }

    #[getter]
    fn closed(&self) -> bool {
        *self.closed.lock().unwrap()
    }

    fn join(&self, room: &str) {
        self.hub.join_room(self.id, room);
    }

    fn leave(&self, room: &str) {
        self.hub.leave_room(self.id, room);
    }

    #[pyo3(signature = (data, *, room=None, exclude_self=false))]
    fn broadcast(
        &self,
        data: &Bound<'_, PyAny>,
        room: Option<&str>,
        exclude_self: bool,
    ) -> PyResult<usize> {
        let payload = if let Ok(s) = data.cast::<PyString>() {
            WsPayload::Text(s.to_str()?.to_owned())
        } else if let Ok(b) = data.cast::<PyBytes>() {
            WsPayload::Binary(Bytes::copy_from_slice(b.as_bytes()))
        } else if let Ok(ba) = data.cast::<PyByteArray>() {
            // SAFETY: no Python code runs while copying bytes.
            WsPayload::Binary(unsafe { Bytes::copy_from_slice(ba.as_bytes()) })
        } else {
            return Err(PyTypeError::new_err(
                "broadcast() expects str, bytes, or bytearray",
            ));
        };
        let exclude = if exclude_self { Some(self.id) } else { None };
        Ok(self.hub.broadcast(payload, room, exclude))
    }

    #[pyo3(signature = (data, *, room=None, exclude_self=false))]
    fn broadcast_json(
        &self,
        data: &Bound<'_, PyAny>,
        room: Option<&str>,
        exclude_self: bool,
    ) -> PyResult<usize> {
        let encoded = encode_py_to_json_bytes(data)?;
        let text = String::from_utf8(encoded)
            .map_err(|e| PyValueError::new_err(format!("invalid UTF-8 JSON: {e}")))?;
        let exclude = if exclude_self { Some(self.id) } else { None };
        Ok(self.hub.broadcast(WsPayload::Text(text), room, exclude))
    }

    fn _send_text_sync(&self, text: &str) -> PyResult<()> {
        self.outbound
            .blocking_send(WsPayload::Text(text.to_owned()))
            .map_err(|_| PyRuntimeError::new_err("WebSocket connection is closed"))
    }

    fn _send_bytes_sync(&self, data: &[u8]) -> PyResult<()> {
        self.outbound
            .blocking_send(WsPayload::Binary(Bytes::copy_from_slice(data)))
            .map_err(|_| PyRuntimeError::new_err("WebSocket connection is closed"))
    }

    fn _close_sync(&self, code: u16, reason: &str) {
        *self.closed.lock().unwrap() = true;
        let _ = self.outbound.blocking_send(WsPayload::Close {
            code,
            reason: reason.to_owned(),
        });
    }

    fn _receive_sync(&self, py: Python<'_>) -> PyResult<Py<PyDict>> {
        let inbound = Arc::clone(&self.inbound);
        let msg = py.detach(|| {
            let mut rx = inbound.blocking_lock();
            rx.blocking_recv()
        });
        let out = PyDict::new(py);
        match msg {
            Some(WsIncoming::Text(text)) => {
                out.set_item("type", "text")?;
                out.set_item("data", text)?;
            }
            Some(WsIncoming::Binary(bin)) => {
                out.set_item("type", "bytes")?;
                out.set_item("data", PyBytes::new(py, &bin))?;
            }
            Some(WsIncoming::Closed { code, reason }) => {
                *self.closed.lock().unwrap() = true;
                out.set_item("type", "close")?;
                out.set_item("code", code)?;
                out.set_item("reason", reason)?;
            }
            None => {
                *self.closed.lock().unwrap() = true;
                out.set_item("type", "close")?;
                out.set_item("code", 1000u16)?;
                out.set_item("reason", "")?;
            }
        }
        Ok(out.unbind())
    }

    fn send_text<'py>(slf: Py<Self>, py: Python<'py>, text: String) -> PyResult<Bound<'py, PyAny>> {
        let asyncio = py.import("asyncio")?;
        let method = slf.bind(py).getattr("_send_text_sync")?;
        asyncio.call_method1("to_thread", (method, text))
    }

    fn send_bytes<'py>(
        slf: Py<Self>,
        py: Python<'py>,
        data: Vec<u8>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let asyncio = py.import("asyncio")?;
        let method = slf.bind(py).getattr("_send_bytes_sync")?;
        asyncio.call_method1("to_thread", (method, data))
    }

    fn send_json<'py>(
        slf: Py<Self>,
        py: Python<'py>,
        data: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let encoded = encode_py_to_json_bytes(data)?;
        let text = String::from_utf8(encoded)
            .map_err(|e| PyValueError::new_err(format!("invalid UTF-8 JSON: {e}")))?;
        Self::send_text(slf, py, text)
    }

    fn receive<'py>(slf: Py<Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let asyncio = py.import("asyncio")?;
        let method = slf.bind(py).getattr("_receive_sync")?;
        asyncio.call_method1("to_thread", (method,))
    }

    fn receive_text<'py>(slf: Py<Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        ws_helpers(py)?.recv_text.bind(py).call1((slf,))
    }

    fn receive_bytes<'py>(slf: Py<Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        ws_helpers(py)?.recv_bytes.bind(py).call1((slf,))
    }

    fn receive_json<'py>(slf: Py<Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        ws_helpers(py)?.recv_json.bind(py).call1((slf,))
    }

    #[pyo3(signature = (code=1000, reason=None))]
    fn close<'py>(
        slf: Py<Self>,
        py: Python<'py>,
        code: u16,
        reason: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let asyncio = py.import("asyncio")?;
        let method = slf.bind(py).getattr("_close_sync")?;
        asyncio.call_method1("to_thread", (method, code, reason.unwrap_or_default()))
    }

    fn __repr__(&self) -> String {
        format!("<WebSocket id={} path={}>", self.id, self.request.path())
    }
}
