use std::cell::RefCell;

use bytes::Bytes;
use pyo3::exceptions::{PyOverflowError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple};
use serde_json::ser::CompactFormatter;
use serde_json::{Map, Number, Serializer, Value};

const MAX_JSON_DEPTH: usize = 128;
const MAX_SCRATCH_CAP: usize = 64 * 1024;

thread_local! {
    static JSON_SCRATCH: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(4096));
}

/// Serialize a Python value directly into UTF-8 JSON `Bytes` using a thread-local
/// scratch buffer (avoids intermediate DOM trees and repeated buffer reallocations).
pub fn encode_py_to_json_bytes_shared(obj: &Bound<'_, PyAny>) -> PyResult<Bytes> {
    use serde::Serialize;
    JSON_SCRATCH.with(|cell| {
        let mut buf = cell.borrow_mut();
        buf.clear();
        let mut ser = Serializer::with_formatter(&mut *buf, CompactFormatter);
        let res = PyJsonRef::new(obj, 0).serialize(&mut ser);
        let out = match res {
            Ok(()) => Ok(Bytes::copy_from_slice(&buf)),
            Err(err) => Err(map_wrapper_err(err)),
        };
        if buf.capacity() > MAX_SCRATCH_CAP {
            buf.truncate(0);
            buf.shrink_to(4096);
        }
        out
    })
}

/// Serialize a Python value directly into UTF-8 JSON bytes without building an
/// intermediate `serde_json::Value` DOM tree.
///
/// Strict RFC 8259 semantics: rejects `NaN`/`Infinity`, non-string dict keys,
/// unsupported Python objects, and nesting deeper than `MAX_JSON_DEPTH`.
pub fn encode_py_to_json_bytes(obj: &Bound<'_, PyAny>) -> PyResult<Vec<u8>> {
    encode_py_to_json_bytes_shared(obj).map(|b| b.to_vec())
}

/// Convert UTF-8 JSON bytes directly into Python objects without invoking `json.loads`.
pub fn decode_json_bytes_to_py<'py>(py: Python<'py>, data: &[u8]) -> PyResult<Bound<'py, PyAny>> {
    let value: Value = serde_json::from_slice(data)
        .map_err(|e| PyValueError::new_err(format!("invalid JSON body: {e}")))?;
    serde_value_to_py(py, value)
}

struct PyJsonRef<'a, 'py> {
    obj: &'a Bound<'py, PyAny>,
    depth: usize,
}

impl<'a, 'py> PyJsonRef<'a, 'py> {
    #[inline]
    fn new(obj: &'a Bound<'py, PyAny>, depth: usize) -> Self {
        Self { obj, depth }
    }
}

impl<'a, 'py> serde::Serialize for PyJsonRef<'a, 'py> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{Error as _, SerializeMap, SerializeSeq};

        if self.depth > MAX_JSON_DEPTH {
            return Err(S::Error::custom(format!(
                "JSON nesting depth exceeded limit of {MAX_JSON_DEPTH} (possible circular reference)"
            )));
        }
        let obj = self.obj;
        if obj.is_none() {
            return serializer.serialize_unit();
        }
        if obj.is_instance_of::<PyBool>() {
            let b = obj.extract::<bool>().map_err(S::Error::custom)?;
            return serializer.serialize_bool(b);
        }
        if obj.is_instance_of::<PyInt>() {
            if let Ok(i) = obj.extract::<i64>() {
                return serializer.serialize_i64(i);
            }
            if let Ok(u) = obj.extract::<u64>() {
                return serializer.serialize_u64(u);
            }
            return Err(S::Error::custom(
                "integer is outside the 64-bit signed/unsigned JSON range",
            ));
        }
        if obj.is_instance_of::<PyFloat>() {
            let f = obj.extract::<f64>().map_err(S::Error::custom)?;
            if !f.is_finite() {
                return Err(S::Error::custom(
                    "non-finite float (NaN/Infinity) is not valid JSON",
                ));
            }
            return serializer.serialize_f64(f);
        }
        if let Ok(s) = obj.cast::<PyString>() {
            let text = s.to_str().map_err(S::Error::custom)?;
            return serializer.serialize_str(text);
        }
        if let Ok(list) = obj.cast::<PyList>() {
            let mut seq = serializer.serialize_seq(Some(list.len()))?;
            for item in list.iter() {
                seq.serialize_element(&PyJsonRef::new(&item, self.depth + 1))?;
            }
            return seq.end();
        }
        if let Ok(tuple) = obj.cast::<PyTuple>() {
            let mut seq = serializer.serialize_seq(Some(tuple.len()))?;
            for item in tuple.iter() {
                seq.serialize_element(&PyJsonRef::new(&item, self.depth + 1))?;
            }
            return seq.end();
        }
        if let Ok(dict) = obj.cast::<PyDict>() {
            let mut map = serializer.serialize_map(Some(dict.len()))?;
            for (k, v) in dict.iter() {
                let key_s = k
                    .cast::<PyString>()
                    .map_err(|_| S::Error::custom("JSON object keys must be strings"))?;
                let key_str = key_s.to_str().map_err(S::Error::custom)?;
                map.serialize_entry(key_str, &PyJsonRef::new(&v, self.depth + 1))?;
            }
            return map.end();
        }
        let type_name = obj
            .get_type()
            .name()
            .map(|n| n.to_string())
            .unwrap_or_else(|_| "unknown".to_owned());
        Err(S::Error::custom(format!(
            "TYPEERR:Object of type '{type_name}' is not JSON serializable"
        )))
    }
}

fn map_wrapper_err(err: serde_json::Error) -> PyErr {
    let msg = err.to_string();
    if let Some(stripped) = msg.strip_prefix("TYPEERR:") {
        PyTypeError::new_err(stripped.to_owned())
    } else if msg.contains("keys must be strings") {
        PyTypeError::new_err(msg)
    } else if msg.contains("64-bit signed/unsigned") {
        PyOverflowError::new_err(msg)
    } else {
        PyValueError::new_err(msg)
    }
}

/// Convert a Python value into a `serde_json::Value` (used by cold paths such as `jwt_create`).
pub fn py_to_serde_value(obj: &Bound<'_, PyAny>, depth: usize) -> PyResult<Value> {
    if depth > MAX_JSON_DEPTH {
        return Err(PyValueError::new_err(format!(
            "JSON nesting depth exceeded limit of {MAX_JSON_DEPTH} (possible circular reference)"
        )));
    }
    if obj.is_none() {
        return Ok(Value::Null);
    }
    if obj.is_instance_of::<PyBool>() {
        return Ok(Value::Bool(obj.extract::<bool>()?));
    }
    if obj.is_instance_of::<PyInt>() {
        if let Ok(i) = obj.extract::<i64>() {
            return Ok(Value::Number(Number::from(i)));
        }
        if let Ok(u) = obj.extract::<u64>() {
            return Ok(Value::Number(Number::from(u)));
        }
        return Err(PyOverflowError::new_err(
            "integer is outside the 64-bit signed/unsigned JSON range",
        ));
    }
    if obj.is_instance_of::<PyFloat>() {
        let f = obj.extract::<f64>()?;
        if !f.is_finite() {
            return Err(PyValueError::new_err(
                "non-finite float (NaN/Infinity) is not valid JSON",
            ));
        }
        let num = Number::from_f64(f)
            .ok_or_else(|| PyValueError::new_err("float cannot be represented in JSON"))?;
        return Ok(Value::Number(num));
    }
    if let Ok(s) = obj.cast::<PyString>() {
        return Ok(Value::String(s.to_str()?.to_owned()));
    }
    if let Ok(list) = obj.cast::<PyList>() {
        let mut items = Vec::with_capacity(list.len());
        for item in list.iter() {
            items.push(py_to_serde_value(&item, depth + 1)?);
        }
        return Ok(Value::Array(items));
    }
    if let Ok(tuple) = obj.cast::<PyTuple>() {
        let mut items = Vec::with_capacity(tuple.len());
        for item in tuple.iter() {
            items.push(py_to_serde_value(&item, depth + 1)?);
        }
        return Ok(Value::Array(items));
    }
    if let Ok(dict) = obj.cast::<PyDict>() {
        let mut map = Map::with_capacity(dict.len());
        for (k, v) in dict.iter() {
            let key = k
                .extract::<String>()
                .map_err(|_| PyTypeError::new_err("JSON object keys must be strings"))?;
            map.insert(key, py_to_serde_value(&v, depth + 1)?);
        }
        return Ok(Value::Object(map));
    }
    let type_name = obj.get_type().name()?.to_string();
    Err(PyTypeError::new_err(format!(
        "Object of type '{type_name}' is not JSON serializable"
    )))
}

pub fn serde_value_to_py<'py>(py: Python<'py>, value: Value) -> PyResult<Bound<'py, PyAny>> {
    match value {
        Value::Null => Ok(py.None().into_bound(py)),
        Value::Bool(b) => Ok(PyBool::new(py, b).to_owned().into_any()),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(i.into_pyobject(py)?.into_any())
            } else if let Some(u) = n.as_u64() {
                Ok(u.into_pyobject(py)?.into_any())
            } else if let Some(f) = n.as_f64() {
                Ok(PyFloat::new(py, f).into_any())
            } else {
                Err(PyValueError::new_err("JSON number out of supported range"))
            }
        }
        Value::String(s) => Ok(PyString::new(py, &s).into_any()),
        Value::Array(arr) => {
            let list = PyList::empty(py);
            for item in arr {
                list.append(serde_value_to_py(py, item)?)?;
            }
            Ok(list.into_any())
        }
        Value::Object(map) => {
            let dict = PyDict::new(py);
            for (k, v) in map {
                dict.set_item(k, serde_value_to_py(py, v)?)?;
            }
            Ok(dict.into_any())
        }
    }
}
