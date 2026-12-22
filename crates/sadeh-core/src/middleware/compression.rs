use std::io::{Cursor, Write};
use std::time::Instant;

use bytes::Bytes;
use flate2::write::GzEncoder;
use flate2::Compression;
use http::header::{
    ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, VARY,
};
use http::{HeaderMap, HeaderValue};

use crate::http::{CoreBody, CoreRequest, CoreResponse};
use crate::middleware::Middleware;

/// Supported compression encodings negotiated from `Accept-Encoding`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Brotli,
    Gzip,
}

impl Encoding {
    fn as_header_value(self) -> HeaderValue {
        match self {
            Encoding::Brotli => HeaderValue::from_static("br"),
            Encoding::Gzip => HeaderValue::from_static("gzip"),
        }
    }
}

/// Configuration for Rust-native Brotli and gzip response compression.
#[derive(Debug, Clone)]
pub struct CompressionConfig {
    /// Minimum response byte length before compressing.
    pub min_size: usize,
    /// Gzip level (`0..=9`, default `6`).
    pub level: u32,
    /// Enable gzip encoding (`Accept-Encoding: gzip`).
    pub enable_gzip: bool,
    /// Enable Brotli encoding (`Accept-Encoding: br`, preferred over gzip when tied).
    pub enable_brotli: bool,
    /// Brotli quality (`0..=11`, default `4` — balanced latency/ratio for HTTP).
    pub brotli_quality: u32,
}

impl Default for CompressionConfig {
    fn default() -> Self {
        Self {
            min_size: 1024,
            level: 6,
            enable_gzip: true,
            enable_brotli: true,
            brotli_quality: 4,
        }
    }
}

pub struct CompressionMiddleware {
    config: CompressionConfig,
}

impl CompressionMiddleware {
    pub fn new(config: CompressionConfig) -> Self {
        Self {
            config: CompressionConfig {
                min_size: config.min_size,
                level: config.level.min(9),
                enable_gzip: config.enable_gzip,
                enable_brotli: config.enable_brotli,
                brotli_quality: config.brotli_quality.min(11),
            },
        }
    }
}

impl Middleware for CompressionMiddleware {
    fn after(&self, req: &CoreRequest, resp: &mut CoreResponse, _started_at: Instant) {
        if resp.headers.contains_key(CONTENT_ENCODING) {
            return;
        }
        let Some(accept_enc) = req.headers.get(ACCEPT_ENCODING).and_then(|v| v.to_str().ok())
        else {
            return;
        };
        let Some(encoding) = select_encoding(
            accept_enc,
            self.config.enable_brotli,
            self.config.enable_gzip,
        ) else {
            return;
        };

        let ct = resp
            .headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !is_compressible_content_type(ct) {
            return;
        }

        let CoreBody::Full(ref raw) = resp.body else {
            // Preserve streaming for File and Channel bodies.
            return;
        };
        if raw.len() < self.config.min_size {
            return;
        }

        let compressed = match encoding {
            Encoding::Brotli => {
                let mut out = Vec::with_capacity(raw.len() / 2);
                let mut params = brotli::enc::BrotliEncoderParams::default();
                params.quality = self.config.brotli_quality as i32;
                let mut cursor = Cursor::new(raw.as_ref());
                if brotli::BrotliCompress(&mut cursor, &mut out, &params).is_err() {
                    return;
                }
                out
            }
            Encoding::Gzip => {
                let mut encoder = GzEncoder::new(
                    Vec::with_capacity(raw.len() / 2),
                    Compression::new(self.config.level),
                );
                if encoder.write_all(raw).is_err() {
                    return;
                }
                let Ok(out) = encoder.finish() else {
                    return;
                };
                out
            }
        };

        if compressed.len() >= raw.len() {
            // Never bloat responses when compression doesn't save bytes.
            return;
        }

        let new_len = compressed.len();
        resp.body = CoreBody::Full(Bytes::from(compressed));
        resp.headers
            .insert(CONTENT_ENCODING, encoding.as_header_value());
        if let Ok(cl) = HeaderValue::from_str(&new_len.to_string()) {
            resp.headers.insert(CONTENT_LENGTH, cl);
        }
        append_vary_encoding(&mut resp.headers);
    }

    fn copy_after_headers(&self, src: &HeaderMap, dst: &mut HeaderMap) {
        if let Some(val) = src.get(ACCEPT_ENCODING) {
            dst.insert(ACCEPT_ENCODING, val.clone());
        }
    }

    fn needs_after_headers(&self) -> bool {
        true
    }
}

/// Negotiate `br` vs `gzip` from `Accept-Encoding`, honoring `q` weights and `q=0` exclusions.
fn select_encoding(header: &str, enable_brotli: bool, enable_gzip: bool) -> Option<Encoding> {
    let mut br_q: Option<f32> = None;
    let mut gzip_q: Option<f32> = None;

    for raw_item in header.split(',') {
        let mut parts = raw_item.split(';');
        let Some(token) = parts.next().map(|s| s.trim().to_ascii_lowercase()) else {
            continue;
        };
        let mut q = 1.0f32;
        for param in parts {
            let p = param.trim();
            if let Some(val) = p.strip_prefix("q=").or_else(|| p.strip_prefix("Q=")) {
                if let Ok(parsed) = val.trim().parse::<f32>() {
                    q = parsed.clamp(0.0, 1.0);
                } else {
                    q = 0.0;
                }
            }
        }
        match token.as_str() {
            "br" => br_q = Some(q),
            "gzip" | "x-gzip" => gzip_q = Some(q),
            "*" => {
                if br_q.is_none() {
                    br_q = Some(q);
                }
                if gzip_q.is_none() {
                    gzip_q = Some(q);
                }
            }
            _ => {}
        }
    }

    let br_score = if enable_brotli {
        br_q.filter(|&q| q > 0.0)
    } else {
        None
    };
    let gzip_score = if enable_gzip {
        gzip_q.filter(|&q| q > 0.0)
    } else {
        None
    };

    match (br_score, gzip_score) {
        (Some(b), Some(g)) => {
            if b >= g {
                Some(Encoding::Brotli)
            } else {
                Some(Encoding::Gzip)
            }
        }
        (Some(_), None) => Some(Encoding::Brotli),
        (None, Some(_)) => Some(Encoding::Gzip),
        (None, None) => None,
    }
}

fn is_compressible_content_type(ct: &str) -> bool {
    if ct.is_empty() {
        return false;
    }
    let essence = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    essence.starts_with("text/")
        || essence == "application/json"
        || essence.ends_with("+json")
        || essence == "application/javascript"
        || essence == "application/xml"
        || essence.ends_with("+xml")
        || essence == "image/svg+xml"
}

fn append_vary_encoding(headers: &mut HeaderMap) {
    if let Some(existing) = headers.get(VARY).and_then(|v| v.to_str().ok()) {
        if existing
            .split(',')
            .any(|p| p.trim().eq_ignore_ascii_case("accept-encoding"))
        {
            return;
        }
        if let Ok(val) = HeaderValue::from_str(&format!("{existing}, Accept-Encoding")) {
            headers.insert(VARY, val);
        }
    } else {
        headers.insert(VARY, HeaderValue::from_static("Accept-Encoding"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::GzDecoder;
    use http::{Method, StatusCode, Uri, Version};
    use std::io::Read;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    fn make_req(accept_encoding: Option<&str>) -> CoreRequest {
        let mut headers = HeaderMap::new();
        if let Some(ae) = accept_encoding {
            headers.insert(ACCEPT_ENCODING, HeaderValue::from_str(ae).unwrap());
        }
        CoreRequest {
            method: Method::GET,
            uri: Uri::from_static("/data"),
            version: Version::HTTP_11,
            headers,
            body: Bytes::new(),
            parsed_body: None,
            files: Vec::new(),
            params: Default::default(),
            remote_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 12345),
            request_id: "req-1".to_owned(),
        }
    }

    #[test]
    fn negotiates_encoding_with_quality_values() {
        assert_eq!(select_encoding("gzip, deflate, br", true, true), Some(Encoding::Brotli));
        assert_eq!(select_encoding("br;q=0, gzip;q=0.8", true, true), Some(Encoding::Gzip));
        assert_eq!(select_encoding("br;q=0.5, gzip;q=0.9", true, true), Some(Encoding::Gzip));
        assert_eq!(select_encoding("br, gzip", false, true), Some(Encoding::Gzip));
        assert_eq!(select_encoding("br;q=0, gzip;q=0", true, true), None);
        assert_eq!(select_encoding("identity", true, true), None);
    }

    #[test]
    fn compresses_brotli_and_gzip_roundtrip() {
        let payload = "hello sadeh compression ".repeat(120);
        let mw = CompressionMiddleware::new(CompressionConfig::default());

        // Brotli preferred when both accepted
        let mut br_resp = CoreResponse::json_bytes(StatusCode::OK, payload.clone());
        mw.after(&make_req(Some("gzip, br")), &mut br_resp, Instant::now());
        assert_eq!(
            br_resp.headers.get(CONTENT_ENCODING).and_then(|v| v.to_str().ok()),
            Some("br")
        );
        let CoreBody::Full(br_bytes) = br_resp.body else {
            panic!("expected Full body");
        };
        assert!(br_bytes.len() < payload.len());
        let mut decoded_br = Vec::new();
        brotli::BrotliDecompress(&mut Cursor::new(br_bytes.as_ref()), &mut decoded_br).unwrap();
        assert_eq!(String::from_utf8(decoded_br).unwrap(), payload);

        // Gzip when only gzip accepted
        let mut gz_resp = CoreResponse::json_bytes(StatusCode::OK, payload.clone());
        mw.after(&make_req(Some("gzip")), &mut gz_resp, Instant::now());
        assert_eq!(
            gz_resp.headers.get(CONTENT_ENCODING).and_then(|v| v.to_str().ok()),
            Some("gzip")
        );
        let CoreBody::Full(gz_bytes) = gz_resp.body else {
            panic!("expected Full body");
        };
        let mut decoded_gz = String::new();
        GzDecoder::new(gz_bytes.as_ref()).read_to_string(&mut decoded_gz).unwrap();
        assert_eq!(decoded_gz, payload);
    }

    #[test]
    fn skips_small_responses() {
        let mw = CompressionMiddleware::new(CompressionConfig::default());
        let mut resp = CoreResponse::json_bytes(StatusCode::OK, r#"{"ok":true}"#);
        mw.after(&make_req(Some("br, gzip")), &mut resp, Instant::now());
        assert!(!resp.headers.contains_key(CONTENT_ENCODING));
    }
}
