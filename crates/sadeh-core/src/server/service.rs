use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;
use http::header::{HeaderName, HeaderValue, ALLOW};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Limited};
use hyper::body::Incoming;

use crate::config::ServerConfig;
use crate::handler::{DispatchTarget, HandlerAdapter};
use crate::http::{
    generate_request_id, validate_request_id, CoreBody, CoreRequest, CoreResponse, HyperBody,
};
use crate::metrics::MetricsRegistry;
use crate::middleware::{MiddlewarePhase, MiddlewareStack, ParsedBody};
use crate::router::{MatchResult, RouteTable};
use crate::uploads::parse_multipart_stream;
use crate::ws::{create_ws_channels, run_ws_pump, WsHub, WsSession};

static X_REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

struct InFlightGuard(Arc<MetricsRegistry>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.dec_in_flight();
    }
}

/// Shared immutable server state passed into every Hyper connection task.
pub struct ServerContext<A: HandlerAdapter> {
    pub config: Arc<ServerConfig>,
    pub router: Arc<RouteTable>,
    pub ws_router: Arc<RouteTable>,
    pub middleware: Arc<MiddlewareStack>,
    pub metrics: Arc<MetricsRegistry>,
    pub ws_hub: Arc<WsHub>,
    pub adapter: Arc<A>,
}

/// Full request pipeline executed for every incoming Hyper request (including WS upgrades).
pub async fn handle_http_request<A: HandlerAdapter>(
    mut req: Request<Incoming>,
    remote_addr: SocketAddr,
    ctx: Arc<ServerContext<A>>,
) -> Response<HyperBody> {
    let started_at = Instant::now();
    ctx.metrics.inc_in_flight();
    let _in_flight_guard = InFlightGuard(Arc::clone(&ctx.metrics));

    let request_id = if ctx.config.enable_request_id {
        req.headers()
            .get(&X_REQUEST_ID)
            .and_then(|v| v.to_str().ok())
            .and_then(validate_request_id)
            .map(ToOwned::to_owned)
            .unwrap_or_else(generate_request_id)
    } else {
        String::new()
    };

    // 0. Rust-native Prometheus metrics endpoint (zero Python crossing).
    if let Some(metrics_path) = ctx.config.metrics_path.as_deref() {
        if req.uri().path() == metrics_path
            && (req.method() == Method::GET || req.method() == Method::HEAD)
        {
            let resp = ctx.metrics.prometheus_response();
            let is_head = req.method() == Method::HEAD;
            return finalize_response(
                resp,
                ctx.config.enable_request_id,
                &request_id,
                is_head,
                &ctx.metrics,
                started_at,
            );
        }
    }

    // 0b. RFC 6455 WebSocket upgrade handling (with optional pre-handshake HTTP 401 auth).
    if hyper_tungstenite::is_upgrade_request(&req) {
        if let MatchResult::Matched {
            handler_id, params, ..
        } = ctx.ws_router.resolve(&Method::GET, req.uri().path())
        {
            let auth_user = if ctx.adapter.has_ws_auth(handler_id) {
                let auth_req = CoreRequest {
                    method: req.method().clone(),
                    uri: req.uri().clone(),
                    version: req.version(),
                    headers: req.headers().clone(),
                    body: Bytes::new(),
                    parsed_body: None,
                    files: Vec::new(),
                    params: params.clone(),
                    remote_addr,
                    request_id: request_id.clone(),
                };
                match tokio::time::timeout(
                    ctx.config.request_timeout,
                    ctx.adapter.check_ws_auth(handler_id, auth_req),
                )
                .await
                {
                    Ok(Ok(Some(user_json))) => Some(user_json),
                    Ok(Ok(None)) => {
                        let resp = CoreResponse::error_json(
                            StatusCode::UNAUTHORIZED,
                            "Unauthorized",
                        );
                        return finalize_response(
                            resp,
                            ctx.config.enable_request_id,
                            &request_id,
                            false,
                            &ctx.metrics,
                            started_at,
                        );
                    }
                    Ok(Err(err)) => {
                        eprintln!(
                            "[sadeh] ws auth error (request_id={request_id}): {err}"
                        );
                        let resp = CoreResponse::error_json(
                            err.status_code(),
                            "Unauthorized",
                        );
                        return finalize_response(
                            resp,
                            ctx.config.enable_request_id,
                            &request_id,
                            false,
                            &ctx.metrics,
                            started_at,
                        );
                    }
                    Err(_) => {
                        let resp = CoreResponse::error_json(
                            StatusCode::GATEWAY_TIMEOUT,
                            "Authentication timed out",
                        );
                        return finalize_response(
                            resp,
                            ctx.config.enable_request_id,
                            &request_id,
                            false,
                            &ctx.metrics,
                            started_at,
                        );
                    }
                }
            } else {
                None
            };

            let ws_req = CoreRequest {
                method: req.method().clone(),
                uri: req.uri().clone(),
                version: req.version(),
                headers: req.headers().clone(),
                body: Bytes::new(),
                parsed_body: None,
                files: Vec::new(),
                params,
                remote_addr,
                request_id: request_id.clone(),
            };
            match hyper_tungstenite::upgrade(&mut req, None) {
                Ok((upgrade_resp, websocket)) => {
                    let (conn_id, out_tx, out_rx, in_tx, in_rx) = create_ws_channels(&ctx.ws_hub);
                    let hub = Arc::clone(&ctx.ws_hub);
                    let metrics = Arc::clone(&ctx.metrics);
                    let hb = ctx.config.ws_heartbeat_interval;
                    tokio::spawn(run_ws_pump(
                        websocket, conn_id, hub, metrics, out_rx, in_tx, hb,
                    ));
                    ctx.adapter.call_ws(
                        handler_id,
                        WsSession {
                            id: conn_id,
                            request: ws_req,
                            outbound: out_tx,
                            inbound: in_rx,
                            hub: Arc::clone(&ctx.ws_hub),
                            auth_user,
                        },
                    );
                    let (mut parts, _) = upgrade_resp.into_parts();
                    if ctx.config.enable_request_id && !request_id.is_empty() {
                        if let Ok(val) = HeaderValue::from_str(&request_id) {
                            parts.headers.insert(X_REQUEST_ID.clone(), val);
                        }
                    }
                    ctx.metrics
                        .record_response(parts.status, 0, started_at.elapsed());
                    return Response::from_parts(parts, CoreBody::Empty.into_hyper_body());
                }
                Err(err) => {
                    let resp = CoreResponse::error_json(
                        StatusCode::BAD_REQUEST,
                        &format!("WebSocket upgrade failed: {err}"),
                    );
                    return finalize_response(
                        resp,
                        ctx.config.enable_request_id,
                        &request_id,
                        false,
                        &ctx.metrics,
                        started_at,
                    );
                }
            }
        }
    }

    let (parts, incoming_body) = req.into_parts();
    let is_head = parts.method == Method::HEAD;
    let mut core_req = CoreRequest {
        method: parts.method,
        uri: parts.uri,
        version: parts.version,
        headers: parts.headers,
        body: Bytes::new(),
        parsed_body: None,
        files: Vec::new(),
        params: Default::default(),
        remote_addr,
        request_id: request_id.clone(),
    };

    // 1. Pre-route native middleware (CORS preflight, static files, rate limit, IP filter, body limit).
    if let Some(mut resp) = ctx
        .middleware
        .run_phase(MiddlewarePhase::PreRoute, &mut core_req)
    {
        ctx.middleware.run_after(&core_req, &mut resp, started_at);
        return finalize_response(
            resp,
            ctx.config.enable_request_id,
            &request_id,
            is_head,
            &ctx.metrics,
            started_at,
        );
    }

    // 2. Route resolution.
    let (route_handler, fallback_target, strip_body, upload_config) =
        match ctx.router.resolve(&core_req.method, core_req.uri.path()) {
            MatchResult::Matched {
                handler_id,
                params,
                strip_body,
                upload_config,
            } => {
                core_req.params = params;
                (Some(handler_id), None, strip_body || is_head, upload_config)
            }
            MatchResult::MethodNotAllowed { allowed_mask } => {
                if !ctx.adapter.has_middleware_for(core_req.path()) {
                    let mut resp = CoreResponse::error_json(
                        StatusCode::METHOD_NOT_ALLOWED,
                        "Method Not Allowed",
                    );
                    if let Ok(val) = HeaderValue::from_str(&allowed_mask.to_allow_header()) {
                        resp.headers.insert(ALLOW, val);
                    }
                    ctx.middleware.run_after(&core_req, &mut resp, started_at);
                    return finalize_response(
                        resp,
                        ctx.config.enable_request_id,
                        &request_id,
                        is_head,
                        &ctx.metrics,
                        started_at,
                    );
                }
                (
                    None,
                    Some(DispatchTarget::MethodNotAllowed(allowed_mask)),
                    is_head,
                    None,
                )
            }
            MatchResult::NotFound => {
                if !ctx.adapter.has_middleware_for(core_req.path()) {
                    let mut resp = CoreResponse::error_json(StatusCode::NOT_FOUND, "Not Found");
                    ctx.middleware.run_after(&core_req, &mut resp, started_at);
                    return finalize_response(
                        resp,
                        ctx.config.enable_request_id,
                        &request_id,
                        is_head,
                        &ctx.metrics,
                        started_at,
                    );
                }
                (None, Some(DispatchTarget::NotFound), is_head, None)
            }
        };

    // 3. Body handling: stream multipart uploads directly to temp files on disk,
    //    or collect non-upload bodies with `config.max_body_bytes` bound.
    if let Some(ucfg) = upload_config {
        match parse_multipart_stream(incoming_body, &core_req.headers, &ucfg).await {
            Ok((files, text_fields)) => {
                core_req.files = files;
                if !text_fields.is_empty() {
                    core_req.parsed_body = Some(ParsedBody::Form(text_fields));
                }
            }
            Err(err) => {
                let mut resp = CoreResponse::error_json(err.status_code(), err.message());
                ctx.middleware.run_after(&core_req, &mut resp, started_at);
                return finalize_response(
                    resp,
                    ctx.config.enable_request_id,
                    &request_id,
                    strip_body,
                    &ctx.metrics,
                    started_at,
                );
            }
        }
    } else {
        let collected = match Limited::new(incoming_body, ctx.config.max_body_bytes)
            .collect()
            .await
        {
            Ok(c) => c.to_bytes(),
            Err(_) => {
                let mut resp = CoreResponse::error_json(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Request body exceeds max_body_bytes limit",
                );
                ctx.middleware.run_after(&core_req, &mut resp, started_at);
                return finalize_response(
                    resp,
                    ctx.config.enable_request_id,
                    &request_id,
                    strip_body,
                    &ctx.metrics,
                    started_at,
                );
            }
        };
        core_req.body = collected;
    }

    // 4. Post-body native middleware (body limit, JSON / URL-encoded parsers).
    if let Some(mut resp) = ctx
        .middleware
        .run_phase(MiddlewarePhase::PostBody, &mut core_req)
    {
        ctx.middleware.run_after(&core_req, &mut resp, started_at);
        return finalize_response(
            resp,
            ctx.config.enable_request_id,
            &request_id,
            strip_body,
            &ctx.metrics,
            started_at,
        );
    }

    let after_req = if !ctx.middleware.is_empty() {
        let headers = ctx.middleware.copy_after_headers(&core_req.headers);
        Some(CoreRequest {
            method: core_req.method.clone(),
            uri: core_req.uri.clone(),
            version: core_req.version,
            headers,
            body: Bytes::new(),
            parsed_body: None,
            files: Vec::new(),
            params: Default::default(),
            remote_addr: core_req.remote_addr,
            request_id: core_req.request_id.clone(),
        })
    } else {
        None
    };

    // 5. Execute route handler (or runtime fallback middleware chain for 404/405).
    let fut = if let Some(handler_id) = route_handler {
        ctx.adapter.call(handler_id, core_req)
    } else if let Some(target) = fallback_target {
        match ctx.adapter.call_fallback(target, core_req) {
            Some(f) => f,
            None => {
                let mut resp = match target {
                    DispatchTarget::NotFound => {
                        CoreResponse::error_json(StatusCode::NOT_FOUND, "Not Found")
                    }
                    DispatchTarget::MethodNotAllowed(mask) => {
                        let mut r = CoreResponse::error_json(
                            StatusCode::METHOD_NOT_ALLOWED,
                            "Method Not Allowed",
                        );
                        if let Ok(val) = HeaderValue::from_str(&mask.to_allow_header()) {
                            r.headers.insert(ALLOW, val);
                        }
                        r
                    }
                };
                if let Some(meta) = &after_req {
                    ctx.middleware.run_after(meta, &mut resp, started_at);
                }
                return finalize_response(
                    resp,
                    ctx.config.enable_request_id,
                    &request_id,
                    false,
                    &ctx.metrics,
                    started_at,
                );
            }
        }
    } else {
        unreachable!("either route_handler or fallback_target must be set")
    };

    let mut resp = match tokio::time::timeout(ctx.config.request_timeout, fut).await {
        Ok(Ok(r)) => r,
        Ok(Err(err)) => {
            eprintln!("[sadeh] handler error (request_id={request_id}): {err}");
            CoreResponse::error_json(err.status_code(), "Internal Server Error")
        }
        Err(_) => CoreResponse::error_json(StatusCode::GATEWAY_TIMEOUT, "Request timed out"),
    };

    // 6. Reverse-order native `after` middleware (compression, security headers, CORS, logger).
    if let Some(meta) = &after_req {
        ctx.middleware.run_after(meta, &mut resp, started_at);
    }

    finalize_response(
        resp,
        ctx.config.enable_request_id,
        &request_id,
        strip_body,
        &ctx.metrics,
        started_at,
    )
}

fn finalize_response(
    mut core_resp: CoreResponse,
    enable_request_id: bool,
    request_id: &str,
    strip_body: bool,
    metrics: &MetricsRegistry,
    started_at: Instant,
) -> Response<HyperBody> {
    if enable_request_id && !request_id.is_empty() && !core_resp.headers.contains_key(&X_REQUEST_ID)
    {
        if let Ok(val) = HeaderValue::from_str(request_id) {
            core_resp.headers.insert(X_REQUEST_ID.clone(), val);
        }
    }

    if strip_body {
        core_resp.strip_body_preserve_length();
    }

    let bytes_sent = core_resp.body.len_hint().unwrap_or(0);
    metrics.record_response(core_resp.status, bytes_sent, started_at.elapsed());

    let mut response = Response::new(core_resp.body.into_hyper_body());
    *response.status_mut() = core_resp.status;
    *response.headers_mut() = core_resp.headers;
    response
}
