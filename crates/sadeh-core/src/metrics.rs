use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

use http::header::CONTENT_TYPE;
use http::{HeaderValue, StatusCode};

use crate::http::CoreResponse;

/// Histogram upper bounds in milliseconds.
const BUCKET_BOUNDS_MS: &[f64] = &[1.0, 5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1000.0, 5000.0];
const BUCKET_COUNT: usize = 10;

/// Lock-free atomic metrics registry updated directly in Rust with zero allocations.
pub struct MetricsRegistry {
    requests_total: AtomicU64,
    errors_4xx: AtomicU64,
    errors_5xx: AtomicU64,
    in_flight: AtomicI64,
    bytes_sent_total: AtomicU64,
    duration_micros_sum: AtomicU64,
    buckets: [AtomicU64; BUCKET_COUNT],
    ws_connections_active: AtomicI64,
    ws_connections_total: AtomicU64,
}

impl Default for MetricsRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl MetricsRegistry {
    pub fn new() -> Self {
        Self {
            requests_total: AtomicU64::new(0),
            errors_4xx: AtomicU64::new(0),
            errors_5xx: AtomicU64::new(0),
            in_flight: AtomicI64::new(0),
            bytes_sent_total: AtomicU64::new(0),
            duration_micros_sum: AtomicU64::new(0),
            buckets: std::array::from_fn(|_| AtomicU64::new(0)),
            ws_connections_active: AtomicI64::new(0),
            ws_connections_total: AtomicU64::new(0),
        }
    }

    pub fn inc_in_flight(&self) {
        self.in_flight.fetch_add(1, Ordering::Relaxed);
    }

    pub fn dec_in_flight(&self) {
        self.in_flight.fetch_sub(1, Ordering::Relaxed);
    }

    pub fn record_response(&self, status: StatusCode, bytes_sent: u64, elapsed: Duration) {
        self.requests_total.fetch_add(1, Ordering::Relaxed);
        let code = status.as_u16();
        if (400..500).contains(&code) {
            self.errors_4xx.fetch_add(1, Ordering::Relaxed);
        } else if code >= 500 {
            self.errors_5xx.fetch_add(1, Ordering::Relaxed);
        }
        self.bytes_sent_total.fetch_add(bytes_sent, Ordering::Relaxed);
        let micros = elapsed.as_micros() as u64;
        self.duration_micros_sum.fetch_add(micros, Ordering::Relaxed);
        let ms = elapsed.as_secs_f64() * 1000.0;
        for (idx, bound) in BUCKET_BOUNDS_MS.iter().enumerate() {
            if ms <= *bound {
                self.buckets[idx].fetch_add(1, Ordering::Relaxed);
                break;
            }
        }
    }

    pub fn ws_opened(&self) {
        self.ws_connections_total.fetch_add(1, Ordering::Relaxed);
        self.ws_connections_active.fetch_add(1, Ordering::Relaxed);
    }

    pub fn ws_closed(&self) {
        self.ws_connections_active.fetch_sub(1, Ordering::Relaxed);
    }

    pub fn render_prometheus(&self) -> String {
        let total = self.requests_total.load(Ordering::Relaxed);
        let e4 = self.errors_4xx.load(Ordering::Relaxed);
        let e5 = self.errors_5xx.load(Ordering::Relaxed);
        let inflight = self.in_flight.load(Ordering::Relaxed).max(0);
        let bytes = self.bytes_sent_total.load(Ordering::Relaxed);
        let dur_ms = (self.duration_micros_sum.load(Ordering::Relaxed) as f64) / 1000.0;
        let ws_active = self.ws_connections_active.load(Ordering::Relaxed).max(0);
        let ws_total = self.ws_connections_total.load(Ordering::Relaxed);

        let mut out = String::with_capacity(1024);
        out.push_str("# HELP sadeh_requests_total Total HTTP requests handled.\n");
        out.push_str("# TYPE sadeh_requests_total counter\n");
        out.push_str(&format!("sadeh_requests_total {total}\n"));

        out.push_str("# HELP sadeh_errors_total Total HTTP 4xx/5xx responses.\n");
        out.push_str("# TYPE sadeh_errors_total counter\n");
        out.push_str(&format!("sadeh_errors_total{{class=\"4xx\"}} {e4}\n"));
        out.push_str(&format!("sadeh_errors_total{{class=\"5xx\"}} {e5}\n"));

        out.push_str("# HELP sadeh_requests_in_flight Current in-flight HTTP requests.\n");
        out.push_str("# TYPE sadeh_requests_in_flight gauge\n");
        out.push_str(&format!("sadeh_requests_in_flight {inflight}\n"));

        out.push_str("# HELP sadeh_response_bytes_total Total response body bytes sent.\n");
        out.push_str("# TYPE sadeh_response_bytes_total counter\n");
        out.push_str(&format!("sadeh_response_bytes_total {bytes}\n"));

        out.push_str("# HELP sadeh_request_duration_ms HTTP request latency histogram (ms).\n");
        out.push_str("# TYPE sadeh_request_duration_ms histogram\n");
        let mut cumulative = 0u64;
        for (idx, bound) in BUCKET_BOUNDS_MS.iter().enumerate() {
            cumulative += self.buckets[idx].load(Ordering::Relaxed);
            out.push_str(&format!(
                "sadeh_request_duration_ms_bucket{{le=\"{bound}\"}} {cumulative}\n"
            ));
        }
        out.push_str(&format!(
            "sadeh_request_duration_ms_bucket{{le=\"+Inf\"}} {total}\n"
        ));
        out.push_str(&format!("sadeh_request_duration_ms_sum {dur_ms:.3}\n"));
        out.push_str(&format!("sadeh_request_duration_ms_count {total}\n"));

        out.push_str("# HELP sadeh_websocket_connections_active Active WebSocket connections.\n");
        out.push_str("# TYPE sadeh_websocket_connections_active gauge\n");
        out.push_str(&format!("sadeh_websocket_connections_active {ws_active}\n"));

        out.push_str("# HELP sadeh_websocket_connections_total Total WebSocket connections accepted.\n");
        out.push_str("# TYPE sadeh_websocket_connections_total counter\n");
        out.push_str(&format!("sadeh_websocket_connections_total {ws_total}\n"));
        out
    }

    pub fn prometheus_response(&self) -> CoreResponse {
        let mut resp = CoreResponse::text(StatusCode::OK, self.render_prometheus());
        resp.headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
        );
        resp
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_counters_and_renders_prometheus() {
        let m = MetricsRegistry::new();
        m.inc_in_flight();
        m.record_response(StatusCode::OK, 128, Duration::from_millis(3));
        m.dec_in_flight();
        m.record_response(StatusCode::NOT_FOUND, 16, Duration::from_millis(12));
        m.ws_opened();
        let text = m.render_prometheus();
        assert!(text.contains("sadeh_requests_total 2"));
        assert!(text.contains("sadeh_errors_total{class=\"4xx\"} 1"));
        assert!(text.contains("sadeh_response_bytes_total 144"));
        assert!(text.contains("sadeh_websocket_connections_active 1"));
    }
}
