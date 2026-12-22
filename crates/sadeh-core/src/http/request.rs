use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http::{HeaderMap, Method, Uri, Version};
use smallvec::SmallVec;

use crate::middleware::ParsedBody;
use crate::uploads::UploadedFileData;

/// Up to 4 route parameters stay inline on the stack without heap allocation.
pub type Params = SmallVec<[(Arc<str>, String); 4]>;

/// Runtime-agnostic HTTP request handed to a [`crate::HandlerAdapter`].
#[derive(Debug, Clone)]
pub struct CoreRequest {
    pub method: Method,
    pub uri: Uri,
    pub version: Version,
    pub headers: HeaderMap,
    pub body: Bytes,
    pub parsed_body: Option<ParsedBody>,
    pub files: Vec<UploadedFileData>,
    pub params: Params,
    pub remote_addr: SocketAddr,
    pub request_id: String,
}

impl CoreRequest {
    pub fn path(&self) -> &str {
        self.uri.path()
    }

    pub fn query(&self) -> &str {
        self.uri.query().unwrap_or("")
    }

    pub fn url(&self) -> String {
        match self.uri.path_and_query() {
            Some(pq) => pq.as_str().to_string(),
            None => self.uri.path().to_string(),
        }
    }
}

static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(1);
static PROCESS_SEED: OnceLock<u64> = OnceLock::new();

fn process_seed() -> u64 {
    *PROCESS_SEED.get_or_init(|| {
        let state = RandomState::new();
        let mut hasher = state.build_hasher();
        hasher.write_u32(std::process::id());
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        hasher.write_u64(nanos);
        hasher.finish()
    })
}

/// Fast, zero-dependency 128-bit hex request ID (process seed + timestamp + counter).
/// Encodes directly into a stack buffer without `std::fmt` overhead.
pub fn generate_request_id() -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let seed = process_seed();
    let seq = REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let high = seed ^ nanos.rotate_left(17);
    let mut buf = [0u8; 32];
    for i in 0..8 {
        let bh = (high >> (56 - i * 8)) as usize;
        buf[i * 2] = HEX[(bh >> 4) & 0xF];
        buf[i * 2 + 1] = HEX[bh & 0xF];
        let bl = (seq >> (56 - i * 8)) as usize;
        buf[16 + i * 2] = HEX[(bl >> 4) & 0xF];
        buf[16 + i * 2 + 1] = HEX[bl & 0xF];
    }
    // SAFETY: `HEX` contains only ASCII digits and lowercase a-f.
    unsafe { String::from_utf8_unchecked(buf.to_vec()) }
}

/// Validate a client-supplied `x-request-id` header to prevent log/header injection.
pub fn validate_request_id(raw: &str) -> Option<&str> {
    if raw.is_empty() || raw.len() > 128 {
        return None;
    }
    if raw
        .bytes()
        .all(|b| b.is_ascii_graphic() || b == b'-' || b == b'_')
    {
        Some(raw)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_unique_hex_request_ids() {
        let a = generate_request_id();
        let b = generate_request_id();
        assert_ne!(a, b);
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn validates_incoming_request_id() {
        assert_eq!(validate_request_id("req-123_abc"), Some("req-123_abc"));
        assert_eq!(validate_request_id(""), None);
        assert_eq!(validate_request_id("bad\r\nid"), None);
        assert_eq!(validate_request_id("bad id"), None);
        let too_long = "a".repeat(129);
        assert_eq!(validate_request_id(&too_long), None);
    }
}
