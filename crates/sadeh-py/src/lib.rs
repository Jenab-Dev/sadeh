use pyo3::create_exception;
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyDict;

mod adapter;
mod app;
mod json;
mod request;
mod response;
mod runtime;
mod upload;
mod ws;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

create_exception!(_core, ResponseAlreadySentError, PyRuntimeError);

#[pyfunction]
fn hash_password(py: Python<'_>, password: &str) -> PyResult<String> {
    let pw = password.to_owned();
    py.detach(|| sadeh_core::security::hash_password(&pw))
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn verify_password(py: Python<'_>, password: &str, hashed: &str) -> PyResult<bool> {
    let pw = password.to_owned();
    let h = hashed.to_owned();
    py.detach(|| sadeh_core::security::verify_password(&pw, &h))
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn jwt_create(payload: &Bound<'_, PyDict>, secret: &str) -> PyResult<String> {
    let val = json::py_to_serde_value(payload.as_any(), 0)?;
    sadeh_core::security::jwt_create_hs256(&val, secret.as_bytes())
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
#[pyo3(signature = (token, secret, *, issuer=None, audience=None, leeway=0))]
fn jwt_verify<'py>(
    py: Python<'py>,
    token: &str,
    secret: &str,
    issuer: Option<&str>,
    audience: Option<&str>,
    leeway: u64,
) -> PyResult<Bound<'py, PyAny>> {
    let val = sadeh_core::security::jwt_verify_hs256(
        token,
        secret.as_bytes(),
        issuer,
        audience,
        leeway,
    )
    .map_err(|e| PyValueError::new_err(e.to_string()))?;
    json::serde_value_to_py(py, val)
}

#[pyfunction]
fn ed25519_generate_keypair() -> PyResult<(String, String)> {
    sadeh_core::security::ed25519_generate_keypair_b64()
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn jwt_create_eddsa(payload: &Bound<'_, PyDict>, private_key: &str) -> PyResult<String> {
    let val = json::py_to_serde_value(payload.as_any(), 0)?;
    sadeh_core::security::jwt_create_eddsa(&val, private_key)
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
#[pyo3(signature = (token, public_key, *, issuer=None, audience=None, leeway=0))]
fn jwt_verify_eddsa<'py>(
    py: Python<'py>,
    token: &str,
    public_key: &str,
    issuer: Option<&str>,
    audience: Option<&str>,
    leeway: u64,
) -> PyResult<Bound<'py, PyAny>> {
    let val = sadeh_core::security::jwt_verify_eddsa(
        token,
        public_key,
        issuer,
        audience,
        leeway,
    )
    .map_err(|e| PyValueError::new_err(e.to_string()))?;
    json::serde_value_to_py(py, val)
}

#[pyfunction]
fn sign_value(value: &str, secret: &str) -> PyResult<String> {
    sadeh_core::security::sign_value(value, secret.as_bytes())
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn unsign_value(signed: &str, secret: &str) -> Option<String> {
    sadeh_core::security::unsign_value(signed, secret.as_bytes())
}

#[pyfunction]
fn random_token_hex(num_bytes: usize) -> PyResult<String> {
    sadeh_core::security::random_token_hex(num_bytes)
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pymodule]
fn _core(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add(
        "ResponseAlreadySentError",
        m.py().get_type::<ResponseAlreadySentError>(),
    )?;
    m.add_class::<app::NativeApp>()?;
    m.add_class::<app::ServerHandle>()?;
    m.add_class::<request::PyRequest>()?;
    m.add_class::<response::PyResponse>()?;
    m.add_class::<response::StreamSender>()?;
    m.add_class::<runtime::CompletionSender>()?;
    m.add_class::<runtime::WsAuthSender>()?;
    m.add_class::<upload::PyUploadedFile>()?;
    m.add_class::<ws::PyWebSocket>()?;
    m.add_function(wrap_pyfunction!(hash_password, m)?)?;
    m.add_function(wrap_pyfunction!(verify_password, m)?)?;
    m.add_function(wrap_pyfunction!(jwt_create, m)?)?;
    m.add_function(wrap_pyfunction!(jwt_verify, m)?)?;
    m.add_function(wrap_pyfunction!(ed25519_generate_keypair, m)?)?;
    m.add_function(wrap_pyfunction!(jwt_create_eddsa, m)?)?;
    m.add_function(wrap_pyfunction!(jwt_verify_eddsa, m)?)?;
    m.add_function(wrap_pyfunction!(sign_value, m)?)?;
    m.add_function(wrap_pyfunction!(unsign_value, m)?)?;
    m.add_function(wrap_pyfunction!(random_token_hex, m)?)?;
    Ok(())
}
