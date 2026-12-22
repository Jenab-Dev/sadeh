use std::path::{Component, Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE,
    CONTENT_TYPE, ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED, RANGE,
};
use http::{HeaderMap, HeaderValue, Method, StatusCode};

use crate::error::SadehError;
use crate::http::response::DEFAULT_FILE_CHUNK_SIZE;
use crate::http::{CoreBody, CoreRequest, CoreResponse};
use crate::middleware::{path_matches_prefix, Middleware, MiddlewareAction, MiddlewarePhase};

/// Policy for serving hidden files beginning with `.` (e.g. `.env`, `.git`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DotfilesPolicy {
    Deny,
    Ignore,
    Allow,
}

impl DotfilesPolicy {
    pub fn parse(raw: &str) -> Result<Self, SadehError> {
        match raw.to_ascii_lowercase().as_str() {
            "deny" => Ok(Self::Deny),
            "ignore" => Ok(Self::Ignore),
            "allow" => Ok(Self::Allow),
            other => Err(SadehError::config(format!(
                "unsupported dotfiles policy '{other}' (expected 'deny', 'ignore', or 'allow')"
            ))),
        }
    }
}

/// Configuration for Rust-native static file serving middleware.
#[derive(Debug, Clone)]
pub struct StaticConfig {
    pub root: PathBuf,
    pub index: Option<String>,
    pub cache_control: Option<String>,
    pub etag: bool,
    pub last_modified: bool,
    pub dotfiles: DotfilesPolicy,
}

impl StaticConfig {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            index: Some("index.html".to_owned()),
            cache_control: Some("public, max-age=3600".to_owned()),
            etag: true,
            last_modified: true,
            dotfiles: DotfilesPolicy::Deny,
        }
    }
}

/// Options shared by `StaticMiddleware`, `res.send_file`, and `res.download`.
#[derive(Debug, Clone)]
pub struct FileResponseOptions {
    pub cache_control: Option<String>,
    pub etag: bool,
    pub last_modified: bool,
    pub download_filename: Option<String>,
}

impl Default for FileResponseOptions {
    fn default() -> Self {
        Self {
            cache_control: None,
            etag: true,
            last_modified: true,
            download_filename: None,
        }
    }
}

pub struct StaticMiddleware {
    mount_prefix: String,
    canon_root: PathBuf,
    config: StaticConfig,
}

impl StaticMiddleware {
    pub fn new(mount_prefix: impl Into<String>, config: StaticConfig) -> Result<Self, SadehError> {
        let mut prefix = mount_prefix.into();
        if prefix.is_empty() {
            prefix.push('/');
        } else if !prefix.starts_with('/') {
            prefix.insert(0, '/');
        }
        while prefix.len() > 1 && prefix.ends_with('/') {
            prefix.pop();
        }
        let canon_root = std::fs::canonicalize(&config.root).map_err(|e| {
            SadehError::config(format!(
                "static root directory '{}' is invalid: {e}",
                config.root.display()
            ))
        })?;
        if !canon_root.is_dir() {
            return Err(SadehError::config(format!(
                "static root '{}' is not a directory",
                config.root.display()
            )));
        }
        Ok(Self {
            mount_prefix: prefix,
            canon_root,
            config,
        })
    }
}

impl Middleware for StaticMiddleware {
    fn phase(&self) -> MiddlewarePhase {
        MiddlewarePhase::PreRoute
    }

    fn before(&self, req: &mut CoreRequest) -> MiddlewareAction {
        if req.method != Method::GET && req.method != Method::HEAD {
            return MiddlewareAction::Continue;
        }
        let path = req.path();
        if !path_matches_prefix(path, &self.mount_prefix) {
            return MiddlewareAction::Continue;
        }

        let rel = if self.mount_prefix == "/" {
            path.strip_prefix('/').unwrap_or(path)
        } else {
            path.strip_prefix(&self.mount_prefix)
                .unwrap_or("")
                .trim_start_matches('/')
        };

        let resolved = match resolve_safe_path(&self.canon_root, rel, self.config.dotfiles) {
            Ok(Some(p)) => p,
            Ok(None) => return MiddlewareAction::Continue,
            Err(status) => {
                let msg = if status == StatusCode::FORBIDDEN {
                    "Forbidden"
                } else {
                    "Bad Request"
                };
                return MiddlewareAction::Respond(CoreResponse::error_json(status, msg));
            }
        };

        let target = if resolved.is_dir() {
            let Some(index_name) = &self.config.index else {
                return MiddlewareAction::Continue;
            };
            let idx = resolved.join(index_name);
            let Ok(canon_idx) = std::fs::canonicalize(&idx) else {
                return MiddlewareAction::Continue;
            };
            if !canon_idx.starts_with(&self.canon_root) || !canon_idx.is_file() {
                return MiddlewareAction::Continue;
            }
            canon_idx
        } else if resolved.is_file() {
            resolved
        } else {
            return MiddlewareAction::Continue;
        };

        let opts = FileResponseOptions {
            cache_control: self.config.cache_control.clone(),
            etag: self.config.etag,
            last_modified: self.config.last_modified,
            download_filename: None,
        };

        match build_file_response(&target, &req.headers, &opts) {
            Ok(resp) => MiddlewareAction::Respond(resp),
            Err(_) => MiddlewareAction::Continue,
        }
    }

    fn after(&self, _req: &CoreRequest, _resp: &mut CoreResponse, _started_at: Instant) {}
}

/// Resolve a URL-relative path safely inside `canon_root`, rejecting traversal,
/// encoded separators, null bytes, symlinks escaping root, and dotfiles per policy.
pub fn resolve_safe_path(
    canon_root: &Path,
    raw_rel: &str,
    dotfiles: DotfilesPolicy,
) -> Result<Option<PathBuf>, StatusCode> {
    if raw_rel.contains('\0') || raw_rel.contains('\\') {
        return Err(StatusCode::FORBIDDEN);
    }
    let lower = raw_rel.to_ascii_lowercase();
    if lower.contains("%00") || lower.contains("%5c") || lower.contains("%2f") {
        return Err(StatusCode::FORBIDDEN);
    }

    let mut path = canon_root.to_path_buf();
    for seg in raw_rel.split('/') {
        if seg.is_empty() {
            continue;
        }
        let decoded = percent_decode_strict(seg).map_err(|_| StatusCode::BAD_REQUEST)?;
        if decoded.contains('\0') || decoded.contains('/') || decoded.contains('\\') {
            return Err(StatusCode::FORBIDDEN);
        }
        if decoded == "." || decoded == ".." {
            return Err(StatusCode::FORBIDDEN);
        }
        if decoded.starts_with('.') {
            match dotfiles {
                DotfilesPolicy::Deny => return Err(StatusCode::FORBIDDEN),
                DotfilesPolicy::Ignore => return Ok(None),
                DotfilesPolicy::Allow => {}
            }
        }
        let mut comps = Path::new(&decoded).components();
        match (comps.next(), comps.next()) {
            (Some(Component::Normal(c)), None) => path.push(c),
            _ => return Err(StatusCode::FORBIDDEN),
        }
    }

    let Ok(canon_target) = std::fs::canonicalize(&path) else {
        return Ok(None);
    };
    if !canon_target.starts_with(canon_root) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(Some(canon_target))
}

/// Build a streaming HTTP response for a local file with MIME detection, `ETag`,
/// `Last-Modified`, conditional `304`, optional `Range` (`206`/`416`), and
/// optional `Content-Disposition: attachment`.
pub fn build_file_response(
    path: &Path,
    req_headers: &HeaderMap,
    opts: &FileResponseOptions,
) -> Result<CoreResponse, SadehError> {
    let std_file = std::fs::File::open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            SadehError::new(crate::error::ErrorKind::NotFound, "File not found")
        } else {
            SadehError::internal(format!("failed to open file '{}': {e}", path.display()))
        }
    })?;
    let meta = std_file
        .metadata()
        .map_err(|e| SadehError::internal(format!("failed to stat file: {e}")))?;
    if !meta.is_file() {
        return Err(SadehError::new(
            crate::error::ErrorKind::NotFound,
            "Requested path is not a regular file",
        ));
    }

    let total_len = meta.len();
    let modified = meta.modified().ok();
    let mut headers = HeaderMap::new();

    let mime = guess_content_type(path);
    if let Ok(val) = HeaderValue::from_str(&mime) {
        headers.insert(CONTENT_TYPE, val);
    }
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));

    if let Some(cc) = &opts.cache_control {
        if let Ok(val) = HeaderValue::from_str(cc) {
            headers.insert(CACHE_CONTROL, val);
        }
    }

    if let Some(dl_name) = &opts.download_filename {
        let safe_name = crate::uploads::sanitize_original_filename(dl_name);
        if let Ok(val) = HeaderValue::from_str(&format!("attachment; filename=\"{safe_name}\"")) {
            headers.insert(CONTENT_DISPOSITION, val);
        }
    }

    let etag_val = if opts.etag {
        let mtime_nanos = modified
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tag = format!("W/\"{total_len:x}-{mtime_nanos:x}\"");
        if let Ok(hv) = HeaderValue::from_str(&tag) {
            headers.insert(ETAG, hv);
        }
        Some(tag)
    } else {
        None
    };

    let last_mod_str = if opts.last_modified {
        modified.map(|t| {
            let s = httpdate::fmt_http_date(t);
            if let Ok(hv) = HeaderValue::from_str(&s) {
                headers.insert(LAST_MODIFIED, hv);
            }
            (t, s)
        })
    } else {
        None
    };

    // Conditional requests: If-None-Match takes precedence over If-Modified-Since (RFC 9110).
    if let (Some(tag), Some(inm)) = (
        etag_val.as_deref(),
        req_headers.get(IF_NONE_MATCH).and_then(|v| v.to_str().ok()),
    ) {
        if etag_matches(inm, tag) {
            return Ok(CoreResponse::new(
                StatusCode::NOT_MODIFIED,
                headers,
                CoreBody::Empty,
            ));
        }
    } else if let (Some((mtime, _)), Some(ims)) = (
        last_mod_str.as_ref(),
        req_headers
            .get(IF_MODIFIED_SINCE)
            .and_then(|v| v.to_str().ok()),
    ) {
        if let Ok(ims_time) = httpdate::parse_http_date(ims) {
            // HTTP dates have 1-second resolution.
            let mtime_secs = truncate_to_seconds(*mtime);
            if mtime_secs <= ims_time {
                return Ok(CoreResponse::new(
                    StatusCode::NOT_MODIFIED,
                    headers,
                    CoreBody::Empty,
                ));
            }
        }
    }

    // Handle single-range and multi-range byte requests (`Range: bytes=0-9, 20-29`).
    if let Some(range_hdr) = req_headers.get(RANGE).and_then(|v| v.to_str().ok()) {
        match parse_byte_ranges_checked(range_hdr, total_len) {
            RangeParseResult::Single((start, end)) => {
                use std::io::{Seek, SeekFrom};
                let mut f = std_file;
                f.seek(SeekFrom::Start(start))
                    .map_err(|e| SadehError::internal(format!("file seek failed: {e}")))?;
                let slice_len = end - start + 1;
                if let Ok(cr) =
                    HeaderValue::from_str(&format!("bytes {start}-{end}/{total_len}"))
                {
                    headers.insert(CONTENT_RANGE, cr);
                }
                if let Ok(cl) = HeaderValue::from_str(&slice_len.to_string()) {
                    headers.insert(CONTENT_LENGTH, cl);
                }
                return Ok(CoreResponse::new(
                    StatusCode::PARTIAL_CONTENT,
                    headers,
                    CoreBody::File {
                        file: tokio::fs::File::from_std(f),
                        len: slice_len,
                        chunk_size: DEFAULT_FILE_CHUNK_SIZE,
                    },
                ));
            }
            RangeParseResult::Multi(ranges) => {
                let boundary = crate::security::random_token_hex(12)?;
                let part_headers: Vec<Vec<u8>> = ranges
                    .iter()
                    .enumerate()
                    .map(|(idx, (start, end))| {
                        let prefix = if idx == 0 { "" } else { "\r\n" };
                        format!(
                            "{prefix}--{boundary}\r\nContent-Type: {mime}\r\nContent-Range: bytes {start}-{end}/{total_len}\r\n\r\n"
                        )
                        .into_bytes()
                    })
                    .collect();
                let epilogue = format!("\r\n--{boundary}--\r\n").into_bytes();

                let mut total_body_len: u64 = epilogue.len() as u64;
                for (hdr, (start, end)) in part_headers.iter().zip(ranges.iter()) {
                    total_body_len += hdr.len() as u64 + (end - start + 1);
                }

                if let Ok(ct) =
                    HeaderValue::from_str(&format!("multipart/byteranges; boundary={boundary}"))
                {
                    headers.insert(CONTENT_TYPE, ct);
                }
                if let Ok(cl) = HeaderValue::from_str(&total_body_len.to_string()) {
                    headers.insert(CONTENT_LENGTH, cl);
                }

                let (tx, rx) = tokio::sync::mpsc::channel(8);
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncSeekExt};
                    let mut file = tokio::fs::File::from_std(std_file);
                    let mut buf = vec![0u8; DEFAULT_FILE_CHUNK_SIZE];
                    for (hdr, (start, end)) in part_headers.into_iter().zip(ranges.into_iter()) {
                        if tx.send(Ok(bytes::Bytes::from(hdr))).await.is_err() {
                            return;
                        }
                        if let Err(err) = file.seek(std::io::SeekFrom::Start(start)).await {
                            let _ = tx.send(Err(err)).await;
                            return;
                        }
                        let mut remaining = end - start + 1;
                        while remaining > 0 {
                            let want = (remaining as usize).min(buf.len());
                            match file.read(&mut buf[..want]).await {
                                Ok(0) => break,
                                Ok(n) => {
                                    remaining -= n as u64;
                                    if tx
                                        .send(Ok(bytes::Bytes::copy_from_slice(&buf[..n])))
                                        .await
                                        .is_err()
                                    {
                                        return;
                                    }
                                }
                                Err(err) => {
                                    let _ = tx.send(Err(err)).await;
                                    return;
                                }
                            }
                        }
                    }
                    let _ = tx.send(Ok(bytes::Bytes::from(epilogue))).await;
                });

                return Ok(CoreResponse::new(
                    StatusCode::PARTIAL_CONTENT,
                    headers,
                    CoreBody::Channel(rx),
                ));
            }
            RangeParseResult::TooMany => {
                // Standard DoS guard: serve full representation when excessive ranges are requested.
            }
            RangeParseResult::Invalid => {
                if let Ok(cr) = HeaderValue::from_str(&format!("bytes */{total_len}")) {
                    headers.insert(CONTENT_RANGE, cr);
                }
                return Ok(CoreResponse::new(
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    headers,
                    CoreBody::Empty,
                ));
            }
        }
    }

    if let Ok(cl) = HeaderValue::from_str(&total_len.to_string()) {
        headers.insert(CONTENT_LENGTH, cl);
    }

    Ok(CoreResponse::new(
        StatusCode::OK,
        headers,
        CoreBody::File {
            file: tokio::fs::File::from_std(std_file),
            len: total_len,
            chunk_size: DEFAULT_FILE_CHUNK_SIZE,
        },
    ))
}

fn guess_content_type(path: &Path) -> String {
    let guess = mime_guess::from_path(path).first_or_octet_stream();
    let essence = guess.essence_str();
    if essence.starts_with("text/")
        || essence == "application/json"
        || essence == "application/javascript"
        || essence == "application/xml"
    {
        format!("{essence}; charset=utf-8")
    } else {
        essence.to_owned()
    }
}

fn etag_matches(header_value: &str, target: &str) -> bool {
    let target_norm = target.strip_prefix("W/").unwrap_or(target);
    header_value.split(',').any(|item| {
        let trimmed = item.trim();
        if trimmed == "*" {
            return true;
        }
        let norm = trimmed.strip_prefix("W/").unwrap_or(trimmed);
        norm == target_norm
    })
}

fn truncate_to_seconds(t: SystemTime) -> SystemTime {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => UNIX_EPOCH + std::time::Duration::from_secs(d.as_secs()),
        Err(_) => t,
    }
}

const MAX_BYTE_RANGES: usize = 32;

enum RangeParseResult {
    Single((u64, u64)),
    Multi(Vec<(u64, u64)>),
    TooMany,
    Invalid,
}

fn parse_one_range_spec(raw: &str, total_len: u64) -> Option<(u64, u64)> {
    let (start_s, end_s) = raw.split_once('-')?;
    let start_s = start_s.trim();
    let end_s = end_s.trim();

    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total_len.saturating_sub(suffix);
        Some((start, total_len - 1))
    } else {
        let start: u64 = start_s.parse().ok()?;
        if start >= total_len {
            return None;
        }
        let end = if end_s.is_empty() {
            total_len - 1
        } else {
            let parsed: u64 = end_s.parse().ok()?;
            if parsed < start {
                return None;
            }
            parsed.min(total_len - 1)
        };
        Some((start, end))
    }
}

/// Parse one or more HTTP byte ranges (`bytes=0-9, 20-29`, `bytes=-10`, `bytes=50-`).
pub fn parse_byte_ranges(header: &str, total_len: u64) -> Option<Vec<(u64, u64)>> {
    match parse_byte_ranges_checked(header, total_len) {
        RangeParseResult::Single(r) => Some(vec![r]),
        RangeParseResult::Multi(rs) => Some(rs),
        RangeParseResult::TooMany | RangeParseResult::Invalid => None,
    }
}

fn parse_byte_ranges_checked(header: &str, total_len: u64) -> RangeParseResult {
    if total_len == 0 {
        return RangeParseResult::Invalid;
    }
    let Some(spec) = header.trim().strip_prefix("bytes=") else {
        return RangeParseResult::Invalid;
    };
    let mut ranges = Vec::new();
    for part in spec.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            return RangeParseResult::Invalid;
        }
        if ranges.len() >= MAX_BYTE_RANGES {
            return RangeParseResult::TooMany;
        }
        match parse_one_range_spec(trimmed, total_len) {
            Some(r) => ranges.push(r),
            None => return RangeParseResult::Invalid,
        }
    }
    match ranges.len() {
        0 => RangeParseResult::Invalid,
        1 => RangeParseResult::Single(ranges[0]),
        _ => RangeParseResult::Multi(ranges),
    }
}

/// Parse a single HTTP byte range (`bytes=start-end`, `bytes=start-`, `bytes=-suffix`).
pub fn parse_single_range(header: &str, total_len: u64) -> Option<(u64, u64)> {
    if total_len == 0 {
        return None;
    }
    let spec = header.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    parse_one_range_spec(spec, total_len)
}

fn percent_decode_strict(input: &str) -> Result<String, ()> {
    if !input.contains('%') {
        return Ok(input.to_owned());
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(());
            }
            let h = hex_val(bytes[i + 1]).ok_or(())?;
            let l = hex_val(bytes[i + 2]).ok_or(())?;
            out.push((h << 4) | l);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| ())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_byte_ranges_correctly() {
        assert_eq!(parse_single_range("bytes=0-9", 100), Some((0, 9)));
        assert_eq!(parse_single_range("bytes=50-", 100), Some((50, 99)));
        assert_eq!(parse_single_range("bytes=-20", 100), Some((80, 99)));
        assert_eq!(parse_single_range("bytes=0-500", 100), Some((0, 99)));
        assert_eq!(parse_single_range("bytes=100-120", 100), None);
        assert_eq!(parse_single_range("bytes=50-10", 100), None);
        assert_eq!(parse_single_range("bytes=0-0", 0), None);
        assert_eq!(
            parse_byte_ranges("bytes=0-3, 10-13, -2", 20),
            Some(vec![(0, 3), (10, 13), (18, 19)])
        );
        assert_eq!(parse_byte_ranges("bytes=0-3, 99-100", 20), None);
    }

    #[tokio::test]
    async fn serves_multipart_byteranges_response() {
        use http_body_util::BodyExt;
        let dir = std::env::temp_dir().join("sadeh_multirange_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("alpha.txt");
        std::fs::write(&file_path, "abcdefghijklmnopqrstuvwxyz").unwrap();

        let mut req_headers = HeaderMap::new();
        req_headers.insert(RANGE, HeaderValue::from_static("bytes=0-2, 23-25"));
        let resp = build_file_response(&file_path, &req_headers, &FileResponseOptions::default()).unwrap();
        assert_eq!(resp.status, StatusCode::PARTIAL_CONTENT);
        let ct = resp.headers.get(CONTENT_TYPE).unwrap().to_str().unwrap().to_owned();
        assert!(ct.starts_with("multipart/byteranges; boundary="), "got {ct}");
        let expected_len: usize = resp.headers.get(CONTENT_LENGTH).unwrap().to_str().unwrap().parse().unwrap();
        assert!(!resp.headers.contains_key(CONTENT_RANGE));

        let collected = resp.body.into_hyper_body().collect().await.unwrap().to_bytes();
        assert_eq!(collected.len(), expected_len);
        let body_str = String::from_utf8(collected.to_vec()).unwrap();
        assert!(body_str.contains("Content-Range: bytes 0-2/26\r\n\r\nabc"));
        assert!(body_str.contains("Content-Range: bytes 23-25/26\r\n\r\nxyz"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_paths_safely_and_blocks_traversal_and_dotfiles() {
        let dir = std::env::temp_dir().join("sadeh_static_test_root");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("hello.txt"), "hello").unwrap();
        std::fs::write(dir.join(".env"), "SECRET=1").unwrap();
        let canon = std::fs::canonicalize(&dir).unwrap();

        assert!(resolve_safe_path(&canon, "hello.txt", DotfilesPolicy::Deny)
            .unwrap()
            .is_some());
        assert_eq!(
            resolve_safe_path(&canon, "../etc/passwd", DotfilesPolicy::Deny),
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            resolve_safe_path(&canon, "%2e%2e/secret", DotfilesPolicy::Deny),
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            resolve_safe_path(&canon, "a%2fb", DotfilesPolicy::Deny),
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            resolve_safe_path(&canon, ".env", DotfilesPolicy::Deny),
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            resolve_safe_path(&canon, ".env", DotfilesPolicy::Ignore),
            Ok(None)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
