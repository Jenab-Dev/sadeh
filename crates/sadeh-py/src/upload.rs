use std::path::{Path, PathBuf};
use std::sync::Mutex;

use pyo3::exceptions::{PyFileNotFoundError, PyOSError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyDict;
use sadeh_core::uploads::{safe_join_within, sanitize_original_filename, UploadedFileData};

struct FileMutableState {
    filename: String,
    path: PathBuf,
    url: Option<String>,
    saved: bool,
    deleted: bool,
}

/// Python-facing handle for a streamed multipart upload file backed by a temp file on disk.
#[pyclass(name = "UploadedFile", frozen)]
pub struct PyUploadedFile {
    data: UploadedFileData,
    state: Mutex<FileMutableState>,
}

impl PyUploadedFile {
    pub fn from_data(data: UploadedFileData) -> Self {
        let initial_filename = data.filename.clone();
        let initial_path = data.temp_path.clone();
        Self {
            data,
            state: Mutex::new(FileMutableState {
                filename: initial_filename,
                path: initial_path,
                url: None,
                saved: false,
                deleted: false,
            }),
        }
    }

    pub fn field_name_ref(&self) -> &str {
        &self.data.field_name
    }
}

#[pymethods]
impl PyUploadedFile {
    #[getter]
    fn field_name(&self) -> &str {
        &self.data.field_name
    }

    #[getter]
    fn filename(&self) -> String {
        self.state.lock().unwrap().filename.clone()
    }

    #[getter]
    fn original_filename(&self) -> &str {
        &self.data.original_filename
    }

    #[getter]
    fn content_type(&self) -> &str {
        &self.data.content_type
    }

    #[getter]
    fn size(&self) -> u64 {
        self.data.size
    }

    #[getter]
    fn extension(&self) -> &str {
        &self.data.extension
    }

    #[getter]
    fn path(&self) -> String {
        self.state.lock().unwrap().path.to_string_lossy().into_owned()
    }

    #[getter]
    fn url(&self) -> Option<String> {
        self.state.lock().unwrap().url.clone()
    }

    #[getter]
    fn saved(&self) -> bool {
        self.state.lock().unwrap().saved
    }

    /// Update the target filename before saving (used by custom filename callbacks).
    /// Always sanitized to block path separators and traversal sequences.
    fn _set_filename(&self, raw: &str) -> PyResult<String> {
        let mut safe = sanitize_original_filename(raw);
        if !self.data.extension.is_empty() && !safe.contains('.') {
            safe.push_str(&self.data.extension);
        }
        let mut guard = self.state.lock().unwrap();
        if guard.saved {
            return Err(PyValueError::new_err("cannot rename an already-saved file"));
        }
        guard.filename = safe.clone();
        Ok(safe)
    }

    /// Blocking move/save implementation executed off the event loop via `asyncio.to_thread`.
    #[pyo3(signature = (destination=None, filename=None))]
    fn _save_sync(&self, destination: Option<&str>, filename: Option<&str>) -> PyResult<String> {
        let (src_path, default_name, already_deleted) = {
            let guard = self.state.lock().unwrap();
            (
                guard.path.clone(),
                guard.filename.clone(),
                guard.deleted,
            )
        };
        if already_deleted || !src_path.exists() {
            return Err(PyFileNotFoundError::new_err(
                "uploaded file no longer exists on disk",
            ));
        }

        let (dest_dir, target_name) = resolve_save_target(
            destination,
            filename,
            self.data.default_destination.as_deref(),
            &default_name,
        )?;

        let final_path =
            safe_join_within(&dest_dir, &target_name).map_err(|e| PyValueError::new_err(e.to_string()))?;

        move_file_cross_device(&src_path, &final_path)
            .map_err(|e| PyOSError::new_err(format!("failed to save uploaded file: {e}")))?;

        // Disarm RAII temp-file deletion now that the file is moved to its final destination.
        self.data.guard.disarm();

        let url = compute_public_url(
            self.data.url_prefix.as_deref(),
            &dest_dir,
            &target_name,
        );

        let final_str = final_path.to_string_lossy().into_owned();
        let mut guard = self.state.lock().unwrap();
        guard.filename = target_name;
        guard.path = final_path;
        guard.url = Some(url);
        guard.saved = true;
        Ok(final_str)
    }

    /// Blocking delete implementation executed off the event loop via `asyncio.to_thread`.
    fn _delete_sync(&self) -> PyResult<bool> {
        let path = {
            let guard = self.state.lock().unwrap();
            if guard.deleted {
                return Ok(false);
            }
            guard.path.clone()
        };
        self.data.guard.disarm();
        let removed = if path.exists() {
            std::fs::remove_file(&path)
                .map_err(|e| PyOSError::new_err(format!("failed to delete file: {e}")))?;
            true
        } else {
            false
        };
        let mut guard = self.state.lock().unwrap();
        guard.deleted = true;
        Ok(removed)
    }

    /// Asynchronously save the streamed temp file to `destination` without blocking asyncio.
    #[pyo3(signature = (destination=None, filename=None))]
    fn save<'py>(
        slf: Py<Self>,
        py: Python<'py>,
        destination: Option<String>,
        filename: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let asyncio = py.import("asyncio")?;
        let save_method = slf.bind(py).getattr("_save_sync")?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("destination", destination)?;
        kwargs.set_item("filename", filename)?;
        asyncio.call_method("to_thread", (save_method,), Some(&kwargs))
    }

    /// Asynchronously delete the file from disk without blocking asyncio.
    fn delete<'py>(slf: Py<Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let asyncio = py.import("asyncio")?;
        let del_method = slf.bind(py).getattr("_delete_sync")?;
        asyncio.call_method1("to_thread", (del_method,))
    }

    fn __repr__(&self) -> String {
        let guard = self.state.lock().unwrap();
        format!(
            "<UploadedFile field={} filename={} size={} saved={}>",
            self.data.field_name, guard.filename, self.data.size, guard.saved
        )
    }
}

fn resolve_save_target(
    destination: Option<&str>,
    explicit_filename: Option<&str>,
    default_destination: Option<&Path>,
    default_filename: &str,
) -> PyResult<(PathBuf, String)> {
    let target_name_override = explicit_filename.map(sanitize_original_filename);

    let Some(dest_str) = destination else {
        let dir = default_destination
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| PathBuf::from("uploads"));
        let name = target_name_override.unwrap_or_else(|| default_filename.to_owned());
        return Ok((dir, name));
    };

    if dest_str.contains('\0') {
        return Err(PyValueError::new_err("destination must not contain null bytes"));
    }

    let dest_path = Path::new(dest_str);
    let looks_like_dir = dest_str.ends_with('/')
        || dest_str.ends_with('\\')
        || dest_path.is_dir()
        || target_name_override.is_some()
        || dest_path.extension().is_none();

    if looks_like_dir {
        let name = target_name_override.unwrap_or_else(|| default_filename.to_owned());
        Ok((dest_path.to_path_buf(), name))
    } else {
        let dir = dest_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let name = dest_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| PyValueError::new_err("invalid destination filename"))?;
        Ok((dir.to_path_buf(), name.to_owned()))
    }
}

fn move_file_cross_device(src: &Path, dst: &Path) -> std::io::Result<()> {
    if std::fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    // Cross-volume fallback (e.g. %TEMP% on C: -> uploads/ on I: on Windows).
    std::fs::copy(src, dst)?;
    let _ = std::fs::remove_file(src);
    Ok(())
}

fn compute_public_url(url_prefix: Option<&str>, dest_dir: &Path, filename: &str) -> String {
    let prefix = if let Some(p) = url_prefix {
        p.trim_end_matches('/').to_owned()
    } else if let Some(last) = dest_dir.file_name().and_then(|n| n.to_str()) {
        format!("/{last}")
    } else {
        "/uploads".to_owned()
    };
    if prefix.is_empty() {
        format!("/{filename}")
    } else {
        format!("{prefix}/{filename}")
    }
}
