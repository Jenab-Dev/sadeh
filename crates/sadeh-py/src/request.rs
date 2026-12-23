use std::net::SocketAddr;
use std::sync::Mutex;

use bytes::Bytes;
use http::header::CONTENT_TYPE;
use http::{HeaderMap, Method, Uri};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList};
use sadeh_core::middleware::body_parser::{decode_form_component, is_json_content_type};
use sadeh_core::{CoreRequest, Params, ParsedBody, UploadedFileData};

use crate::json::{decode_json_bytes_to_py, serde_value_to_py};
use crate::upload::PyUploadedFile;

struct RequestCache {
    method: Option<String>,
    path: Option<String>,
    url: Option<String>,
    ip: Option<String>,
    params: Option<Py<PyDict>>,
    query: Option<Py<PyDict>>,
    headers: Option<Py<PyDict>>,
    cookies: Option<Py<PyDict>>,
    body: Option<Py<PyAny>>,
    body_loaded: bool,
    raw_body: Option<Py<PyBytes>>,
    files_loaded: bool,
    first_file: Option<Py<PyUploadedFile>>,
    files_dict: Option<Py<PyDict>>,
    user: Option<Py<PyAny>>,
}

impl Default for RequestCache {
    fn default() -> Self {
        Self {
            method: None,
            path: None,
            url: None,
            ip: None,
            params: None,
            query: None,
            headers: None,
            cookies: None,
            body: None,
            body_loaded: false,
            raw_body: None,
            files_loaded: false,
            first_file: None,
            files_dict: None,
            user: None,
        }
    }
}

/// Python-facing HTTP request keeping native `sadeh-core` structures until accessed.
///
/// Zero heap allocations occur for `headers`, `params`, `query`, `cookies`, `url`,
/// `ip`, or `body` unless the Python handler actually reads them.
#[pyclass(name = "Request", frozen)]
pub struct PyRequest {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Params,
    remote_addr: SocketAddr,
    request_id: String,
    body_bytes: Bytes,
    parsed_body: Option<ParsedBody>,
    uploaded_files: Vec<UploadedFileData>,
    cache: Mutex<RequestCache>,
}

impl PyRequest {
    pub fn from_core(req: CoreRequest) -> Self {
        Self {
            method: req.method,
            uri: req.uri,
            headers: req.headers,
            params: req.params,
            remote_addr: req.remote_addr,
            request_id: req.request_id,
            body_bytes: req.body,
            parsed_body: req.parsed_body,
            uploaded_files: req.files,
            cache: Mutex::new(RequestCache::default()),
        }
    }

    #[inline]
    pub(crate) fn request_id_str(&self) -> &str {
        &self.request_id
    }

    fn ensure_files_loaded(&self, py: Python<'_>) -> PyResult<()> {
        {
            if self.cache.lock().unwrap().files_loaded {
                return Ok(());
            }
        }
        let dict = PyDict::new(py);
        let mut first: Option<Py<PyUploadedFile>> = None;

        for data in &self.uploaded_files {
            let py_file = Py::new(py, PyUploadedFile::from_data(data.clone()))?;
            if first.is_none() {
                first = Some(py_file.clone_ref(py));
            }
            let field = &data.field_name;
            if let Some(existing) = dict.get_item(field)? {
                let list = existing.cast::<PyList>()?;
                list.append(py_file)?;
            } else {
                let list = PyList::new(py, [py_file])?;
                dict.set_item(field, list)?;
            }
        }

        let mut guard = self.cache.lock().unwrap();
        if !guard.files_loaded {
            guard.first_file = first;
            guard.files_dict = Some(dict.unbind());
            guard.files_loaded = true;
        }
        Ok(())
    }
}

#[pymethods]
impl PyRequest {
    #[getter]
    fn method(&self) -> String {
        let mut guard = self.cache.lock().unwrap();
        if let Some(m) = &guard.method {
            return m.clone();
        }
        let s = self.method.as_str().to_owned();
        guard.method = Some(s.clone());
        s
    }

    #[getter]
    fn path(&self) -> String {
        let mut guard = self.cache.lock().unwrap();
        if let Some(p) = &guard.path {
            return p.clone();
        }
        let s = self.uri.path().to_owned();
        guard.path = Some(s.clone());
        s
    }

    #[getter]
    fn url(&self) -> String {
        let mut guard = self.cache.lock().unwrap();
        if let Some(u) = &guard.url {
            return u.clone();
        }
        let s = self
            .uri
            .path_and_query()
            .map(|pq| pq.as_str().to_owned())
            .unwrap_or_else(|| self.uri.path().to_owned());
        guard.url = Some(s.clone());
        s
    }

    #[getter]
    fn ip(&self) -> String {
        let mut guard = self.cache.lock().unwrap();
        if let Some(ip) = &guard.ip {
            return ip.clone();
        }
        let s = self.remote_addr.ip().to_string();
        guard.ip = Some(s.clone());
        s
    }

    #[getter]
    fn request_id(&self) -> &str {
        &self.request_id
    }

    #[getter]
    fn params(&self, py: Python<'_>) -> PyResult<Py<PyDict>> {
        if let Some(cached) = self.cache.lock().unwrap().params.as_ref() {
            return Ok(cached.clone_ref(py));
        }
        let dict = PyDict::new(py);
        for (k, v) in &self.params {
            dict.set_item(k.as_ref(), v)?;
        }
        let obj = dict.unbind();
        self.cache.lock().unwrap().params = Some(obj.clone_ref(py));
        Ok(obj)
    }

    #[getter]
    fn query(&self, py: Python<'_>) -> PyResult<Py<PyDict>> {
        if let Some(cached) = self.cache.lock().unwrap().query.as_ref() {
            return Ok(cached.clone_ref(py));
        }
        let dict = PyDict::new(py);
        let raw_query = self.uri.query().unwrap_or("");
        for (k, v) in parse_query_pairs(raw_query) {
            insert_multi_value(py, &dict, &k, v)?;
        }
        let obj = dict.unbind();
        self.cache.lock().unwrap().query = Some(obj.clone_ref(py));
        Ok(obj)
    }

    #[getter]
    fn headers(&self, py: Python<'_>) -> PyResult<Py<PyDict>> {
        if let Some(cached) = self.cache.lock().unwrap().headers.as_ref() {
            return Ok(cached.clone_ref(py));
        }
        let dict = PyDict::new(py);
        for (k, v) in &self.headers {
            let val = String::from_utf8_lossy(v.as_bytes());
            if let Some(existing) = dict.get_item(k.as_str())? {
                let prev: String = existing.extract()?;
                dict.set_item(k.as_str(), format!("{prev}, {val}"))?;
            } else {
                dict.set_item(k.as_str(), val.as_ref())?;
            }
        }
        let obj = dict.unbind();
        self.cache.lock().unwrap().headers = Some(obj.clone_ref(py));
        Ok(obj)
    }

    /// Case-insensitive lookup for a single request header.
    fn get(&self, name: &str) -> Option<String> {
        self.headers
            .get(name)
            .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
    }

    #[getter]
    fn cookies(&self, py: Python<'_>) -> PyResult<Py<PyDict>> {
        if let Some(cached) = self.cache.lock().unwrap().cookies.as_ref() {
            return Ok(cached.clone_ref(py));
        }
        let dict = PyDict::new(py);
        for value in self.headers.get_all(http::header::COOKIE) {
            let raw = String::from_utf8_lossy(value.as_bytes());
            for pair in raw.split(';') {
                let pair = pair.trim();
                if let Some((ck, cv)) = pair.split_once('=') {
                    dict.set_item(ck.trim(), cv.trim())?;
                }
            }
        }
        let obj = dict.unbind();
        self.cache.lock().unwrap().cookies = Some(obj.clone_ref(py));
        Ok(obj)
    }

    #[getter]
    fn raw_body(&self, py: Python<'_>) -> Py<PyBytes> {
        if let Some(cached) = self.cache.lock().unwrap().raw_body.as_ref() {
            return cached.clone_ref(py);
        }
        let obj = PyBytes::new(py, &self.body_bytes).unbind();
        self.cache.lock().unwrap().raw_body = Some(obj.clone_ref(py));
        obj
    }

    #[getter]
    fn body(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        {
            let guard = self.cache.lock().unwrap();
            if guard.body_loaded {
                return Ok(guard
                    .body
                    .as_ref()
                    .map(|b| b.clone_ref(py))
                    .unwrap_or_else(|| py.None()));
            }
        }

        let parsed: Py<PyAny> = if let Some(preparsed) = &self.parsed_body {
            match preparsed {
                ParsedBody::Json(value) => serde_value_to_py(py, value.clone())?.unbind(),
                ParsedBody::Form(pairs) => {
                    let dict = PyDict::new(py);
                    for (k, v) in pairs {
                        insert_multi_value(py, &dict, k, v.clone())?;
                    }
                    dict.into_any().unbind()
                }
            }
        } else if self.body_bytes.is_empty() {
            py.None()
        } else {
            let ct = self.headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok());
            if is_json_content_type(ct) {
                decode_json_bytes_to_py(py, &self.body_bytes)?.unbind()
            } else {
                PyBytes::new(py, &self.body_bytes).into_any().unbind()
            }
        };

        let mut guard = self.cache.lock().unwrap();
        guard.body = Some(parsed.clone_ref(py));
        guard.body_loaded = true;
        Ok(parsed)
    }

    #[setter]
    fn set_body(&self, value: Py<PyAny>) {
        let mut guard = self.cache.lock().unwrap();
        guard.body = Some(value);
        guard.body_loaded = true;
    }

    /// First uploaded file handle (for single-file routes), or `None`.
    #[getter]
    fn file(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.ensure_files_loaded(py)?;
        let guard = self.cache.lock().unwrap();
        Ok(guard
            .first_file
            .as_ref()
            .map(|f| f.clone_ref(py).into_any())
            .unwrap_or_else(|| py.None()))
    }

    /// Uploaded files grouped by field name (`dict[str, list[UploadedFile]]`).
    #[getter]
    fn files(&self, py: Python<'_>) -> PyResult<Py<PyDict>> {
        self.ensure_files_loaded(py)?;
        let guard = self.cache.lock().unwrap();
        Ok(guard
            .files_dict
            .as_ref()
            .map(|d| d.clone_ref(py))
            .unwrap_or_else(|| PyDict::new(py).unbind()))
    }

    #[getter]
    fn user(&self, py: Python<'_>) -> Py<PyAny> {
        self.cache
            .lock()
            .unwrap()
            .user
            .as_ref()
            .map(|u| u.clone_ref(py))
            .unwrap_or_else(|| py.None())
    }

    #[setter]
    fn set_user(&self, value: Py<PyAny>) {
        self.cache.lock().unwrap().user = Some(value);
    }

    fn __repr__(&self) -> String {
        format!("<Request {} {}>", self.method.as_str(), self.uri.path())
    }
}

fn insert_multi_value<'py>(
    py: Python<'py>,
    dict: &Bound<'py, PyDict>,
    key: &str,
    value: String,
) -> PyResult<()> {
    if let Some(existing) = dict.get_item(key)? {
        if let Ok(list) = existing.cast::<PyList>() {
            list.append(value)?;
        } else {
            let list = PyList::new(py, [existing])?;
            list.append(value)?;
            dict.set_item(key, list)?;
        }
    } else {
        dict.set_item(key, value)?;
    }
    Ok(())
}

fn parse_query_pairs(query: &str) -> Vec<(String, String)> {
    if query.is_empty() {
        return Vec::new();
    }
    query
        .split('&')
        .filter(|part| !part.is_empty())
        .map(|part| match part.split_once('=') {
            Some((k, v)) => (decode_form_component(k), decode_form_component(v)),
            None => (decode_form_component(part), String::new()),
        })
        .collect()
}
