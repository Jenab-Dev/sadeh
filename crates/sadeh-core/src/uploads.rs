use std::collections::HashMap;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures_core::Stream;
use http::header::CONTENT_TYPE;
use http::HeaderMap;
use http_body::Body;
use hyper::body::Incoming;
use multer::Multipart;
use tokio::io::AsyncWriteExt;

use crate::error::{ErrorKind, SadehError};

/// Strategy for naming stored uploaded files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilenameStrategy {
    /// OS CSPRNG hex name preserving only the validated lowercase extension.
    Secure,
    /// Sanitized original filename stripped of path separators and control chars.
    Original,
}

/// Allowed upload field rule.
#[derive(Debug, Clone)]
pub struct UploadFieldRule {
    pub name: String,
    pub max_count: usize,
}

/// Route-level streaming multipart upload configuration.
#[derive(Debug, Clone)]
pub struct UploadConfig {
    pub fields: Vec<UploadFieldRule>,
    pub max_file_size: u64,
    pub max_total_size: u64,
    pub max_files: usize,
    pub max_text_fields: usize,
    pub max_text_field_size: usize,
    pub allowed_types: Vec<String>,
    pub allowed_extensions: Vec<String>,
    pub temp_dir: PathBuf,
    pub destination: Option<PathBuf>,
    pub filename_strategy: FilenameStrategy,
    pub url_prefix: Option<String>,
    pub required: bool,
}

impl Default for UploadConfig {
    fn default() -> Self {
        Self {
            fields: Vec::new(),
            max_file_size: 10 * 1024 * 1024,
            max_total_size: 50 * 1024 * 1024,
            max_files: 10,
            max_text_fields: 100,
            max_text_field_size: 1024 * 1024,
            allowed_types: Vec::new(),
            allowed_extensions: Vec::new(),
            temp_dir: std::env::temp_dir().join("sadeh_uploads"),
            destination: None,
            filename_strategy: FilenameStrategy::Secure,
            url_prefix: None,
            required: false,
        }
    }
}

/// RAII cleanup guard that deletes unsaved temporary upload files on drop.
#[derive(Debug)]
pub struct TempFileGuard {
    path: PathBuf,
    active: AtomicBool,
}

impl TempFileGuard {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            active: AtomicBool::new(true),
        }
    }

    pub fn disarm(&self) {
        self.active.store(false, Ordering::Release);
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.active.load(Ordering::Acquire) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Metadata and temp-file handle for a single streamed upload.
#[derive(Debug, Clone)]
pub struct UploadedFileData {
    pub field_name: String,
    pub filename: String,
    pub original_filename: String,
    pub content_type: String,
    pub size: u64,
    pub extension: String,
    pub temp_path: PathBuf,
    pub guard: Arc<TempFileGuard>,
    pub default_destination: Option<PathBuf>,
    pub url_prefix: Option<String>,
}

/// Lightweight `futures_core::Stream` adapter over Hyper's `Incoming` body
/// so `multer` parses directly off the socket without buffering the whole upload.
struct IncomingByteStream(Incoming);

impl Stream for IncomingByteStream {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            match Pin::new(&mut self.0).poll_frame(cx) {
                Poll::Ready(Some(Ok(frame))) => {
                    if let Ok(data) = frame.into_data() {
                        if !data.is_empty() {
                            return Poll::Ready(Some(Ok(data)));
                        }
                    }
                }
                Poll::Ready(Some(Err(err))) => {
                    return Poll::Ready(Some(Err(io::Error::other(err.to_string()))));
                }
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

/// Stream a `multipart/form-data` request body directly into temporary files on disk.
///
/// Guarantees automatic cleanup of every partial or completed temp file if validation
/// fails or if the caller drops the returned `TempFileGuard`s without saving.
pub async fn parse_multipart_stream(
    incoming: Incoming,
    headers: &HeaderMap,
    config: &UploadConfig,
) -> Result<(Vec<UploadedFileData>, Vec<(String, String)>), SadehError> {
    let ct = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    let is_multipart = ct
        .split(';')
        .next()
        .is_some_and(|m| m.trim().eq_ignore_ascii_case("multipart/form-data"));

    if !is_multipart {
        if config.required {
            return Err(SadehError::bad_request(
                "Expected multipart/form-data request for upload endpoint",
            ));
        }
        return Ok((Vec::new(), Vec::new()));
    }

    let boundary = multer::parse_boundary(ct)
        .map_err(|e| SadehError::bad_request(format!("Invalid multipart boundary: {e}")))?;

    tokio::fs::create_dir_all(&config.temp_dir)
        .await
        .map_err(|e| SadehError::internal(format!("failed to create upload temp dir: {e}")))?;

    let stream = IncomingByteStream(incoming);
    let mut multipart = Multipart::new(stream, boundary);

    let mut files: Vec<UploadedFileData> = Vec::new();
    let mut text_fields: Vec<(String, String)> = Vec::new();
    let mut field_counts: HashMap<String, usize> = HashMap::new();
    let mut total_bytes: u64 = 0;

    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(map_multer_error)?
    {
        let field_name = field
            .name()
            .unwrap_or("")
            .to_owned();

        if let Some(raw_filename) = field.file_name().map(ToOwned::to_owned) {
            // Validate field rule & counts before creating any temp file.
            if !config.fields.is_empty() {
                let Some(rule) = config.fields.iter().find(|r| r.name == field_name) else {
                    return Err(SadehError::bad_request(format!(
                        "Unexpected upload file field '{field_name}'"
                    )));
                };
                let count = field_counts.entry(field_name.clone()).or_insert(0);
                if *count >= rule.max_count {
                    return Err(SadehError::bad_request(format!(
                        "Field '{field_name}' exceeded max_count of {}",
                        rule.max_count
                    )));
                }
                *count += 1;
            }
            if files.len() >= config.max_files {
                return Err(SadehError::bad_request(format!(
                    "Upload exceeded max_files limit of {}",
                    config.max_files
                )));
            }

            let original_filename = sanitize_original_filename(&raw_filename);
            let extension = extract_extension(&original_filename);

            if !config.allowed_extensions.is_empty()
                && !config
                    .allowed_extensions
                    .iter()
                    .any(|ext| ext == &extension)
            {
                return Err(SadehError::new(
                    ErrorKind::UnsupportedMediaType,
                    format!("File extension '{extension}' is not allowed"),
                ));
            }

            let content_type = field
                .content_type()
                .map(|m| m.essence_str().to_ascii_lowercase())
                .unwrap_or_else(|| "application/octet-stream".to_owned());

            if !config.allowed_types.is_empty()
                && !mime_allowed(&content_type, &config.allowed_types)
            {
                return Err(SadehError::new(
                    ErrorKind::UnsupportedMediaType,
                    format!("File MIME type '{content_type}' is not allowed"),
                ));
            }

            let stored_name = match config.filename_strategy {
                FilenameStrategy::Secure => generate_secure_filename(&extension)?,
                FilenameStrategy::Original => original_filename.clone(),
            };

            let temp_name = format!("tmp-{}", generate_secure_filename(&extension)?);
            let temp_path = config.temp_dir.join(temp_name);
            let guard = Arc::new(TempFileGuard::new(temp_path.clone()));

            let mut out_file = tokio::fs::File::create(&temp_path)
                .await
                .map_err(|e| SadehError::internal(format!("failed to create temp upload file: {e}")))?;

            let mut file_size: u64 = 0;
            while let Some(chunk) = field.chunk().await.map_err(map_multer_error)? {
                file_size = file_size.saturating_add(chunk.len() as u64);
                total_bytes = total_bytes.saturating_add(chunk.len() as u64);
                if file_size > config.max_file_size {
                    return Err(SadehError::payload_too_large(format!(
                        "Uploaded file '{original_filename}' exceeds max_size of {} bytes",
                        config.max_file_size
                    )));
                }
                if total_bytes > config.max_total_size {
                    return Err(SadehError::payload_too_large(format!(
                        "Total upload size exceeds max_total_size of {} bytes",
                        config.max_total_size
                    )));
                }
                out_file
                    .write_all(&chunk)
                    .await
                    .map_err(|e| SadehError::internal(format!("failed writing temp upload: {e}")))?;
            }
            out_file
                .flush()
                .await
                .map_err(|e| SadehError::internal(format!("failed flushing temp upload: {e}")))?;
            drop(out_file);

            files.push(UploadedFileData {
                field_name,
                filename: stored_name,
                original_filename,
                content_type,
                size: file_size,
                extension,
                temp_path,
                guard,
                default_destination: config.destination.clone(),
                url_prefix: config.url_prefix.clone(),
            });
        } else {
            // Regular text field alongside uploaded files.
            if text_fields.len() >= config.max_text_fields {
                return Err(SadehError::bad_request(format!(
                    "Multipart form exceeded max_text_fields limit of {}",
                    config.max_text_fields
                )));
            }
            let mut buf = Vec::new();
            while let Some(chunk) = field.chunk().await.map_err(map_multer_error)? {
                if buf.len() + chunk.len() > config.max_text_field_size {
                    return Err(SadehError::payload_too_large(format!(
                        "Text field '{field_name}' exceeds max size"
                    )));
                }
                buf.extend_from_slice(&chunk);
            }
            let val = String::from_utf8(buf)
                .map_err(|_| SadehError::bad_request("Multipart text field must be valid UTF-8"))?;
            text_fields.push((field_name, val));
        }
    }

    if config.required && files.is_empty() {
        return Err(SadehError::bad_request("At least one uploaded file is required"));
    }

    Ok((files, text_fields))
}

fn map_multer_error(err: multer::Error) -> SadehError {
    SadehError::bad_request(format!("Malformed multipart request: {err}"))
}

fn mime_allowed(mime: &str, allowed: &[String]) -> bool {
    allowed.iter().any(|pattern| {
        if pattern == "*/*" {
            return true;
        }
        if let Some(prefix) = pattern.strip_suffix("/*") {
            return mime.starts_with(prefix) && mime[prefix.len()..].starts_with('/');
        }
        mime == pattern
    })
}

/// Sanitize a client-supplied filename against path traversal, control chars,
/// and Windows reserved device names.
pub fn sanitize_original_filename(raw: &str) -> String {
    // Take only the final segment across both POSIX and Windows separators.
    let tail = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = tail
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '\0' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() || trimmed == ".." {
        return "file".to_owned();
    }
    let stem = trimmed.split('.').next().unwrap_or("").to_ascii_uppercase();
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
        "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&stem.as_str()) {
        return format!("_{trimmed}");
    }
    trimmed.to_owned()
}

pub fn extract_extension(filename: &str) -> String {
    match filename.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() && ext.len() <= 16 => {
            if ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
                format!(".{}", ext.to_ascii_lowercase())
            } else {
                String::new()
            }
        }
        _ => String::new(),
    }
}

/// Generate a cryptographically random hex filename using OS CSPRNG (`getrandom`).
pub fn generate_secure_filename(extension: &str) -> Result<String, SadehError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|e| SadehError::internal(format!("OS randomness failure: {e}")))?;
    let mut out = String::with_capacity(32 + extension.len());
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    if !extension.is_empty() {
        out.push_str(extension);
    }
    Ok(out)
}

/// Safely join a single filename component inside `base_dir`, blocking traversal
/// and escaping symlinks.
pub fn safe_join_within(base_dir: &Path, filename: &str) -> Result<PathBuf, SadehError> {
    let mut components = Path::new(filename).components();
    let single = match (components.next(), components.next()) {
        (Some(Component::Normal(c)), None) => c,
        _ => {
            return Err(SadehError::bad_request(format!(
                "Invalid destination filename '{filename}'"
            )));
        }
    };
    std::fs::create_dir_all(base_dir)
        .map_err(|e| SadehError::internal(format!("failed to create upload dir: {e}")))?;
    let canon_base = std::fs::canonicalize(base_dir)
        .map_err(|e| SadehError::internal(format!("failed to resolve upload dir: {e}")))?;
    let candidate = canon_base.join(single);
    if !candidate.starts_with(&canon_base) {
        return Err(SadehError::bad_request("Destination path escapes upload directory"));
    }
    Ok(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_traversal_and_reserved_names() {
        assert_eq!(sanitize_original_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_original_filename(r"C:\fakepath\photo.PNG"), "photo.PNG");
        assert_eq!(sanitize_original_filename("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_original_filename("...\0\r\n"), "file");
        assert_eq!(extract_extension("photo.PNG"), ".png");
        assert_eq!(extract_extension("noext"), "");
    }

    #[test]
    fn generates_unique_csprng_filenames() {
        let a = generate_secure_filename(".png").unwrap();
        let b = generate_secure_filename(".png").unwrap();
        assert_ne!(a, b);
        assert!(a.ends_with(".png"));
        assert_eq!(a.len(), 36);
    }

    #[test]
    fn safe_join_blocks_traversal() {
        let tmp = std::env::temp_dir().join("sadeh_upload_test_safe_join");
        assert!(safe_join_within(&tmp, "../evil.exe").is_err());
        assert!(safe_join_within(&tmp, "sub/file.png").is_err());
        let ok = safe_join_within(&tmp, "avatar.png").unwrap();
        assert!(ok.ends_with("avatar.png"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mime_matching_supports_exact_and_wildcard() {
        let allowed = vec!["image/*".to_owned(), "application/pdf".to_owned()];
        assert!(mime_allowed("image/jpeg", &allowed));
        assert!(mime_allowed("application/pdf", &allowed));
        assert!(!mime_allowed("text/html", &allowed));
        assert!(!mime_allowed("imageevil/png", &allowed));
    }
}
