use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto;
use hyper_util::server::graceful::GracefulShutdown;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

use crate::config::ServerConfig;
use crate::error::SadehError;
use crate::handler::HandlerAdapter;
use crate::metrics::MetricsRegistry;
use crate::middleware::MiddlewareStack;
use crate::router::RouteTable;
use crate::server::service::{handle_http_request, ServerContext};
use crate::server::shutdown::ShutdownController;
use crate::ws::WsHub;

/// Bind a TCP listener using the validated [`ServerConfig`].
pub async fn bind(config: &ServerConfig) -> Result<(TcpListener, SocketAddr), SadehError> {
    config.validate()?;
    let addr = format!("{}:{}", config.host, config.port);
    let listener = TcpListener::bind(&addr)
        .await
        .map_err(|e| SadehError::bind_failed(format!("failed to bind {addr}: {e}")))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| SadehError::bind_failed(format!("failed to read local_addr: {e}")))?;
    Ok((listener, local_addr))
}

/// Run the server loop without native middleware or WebSocket routes.
pub async fn serve<A: HandlerAdapter>(
    listener: TcpListener,
    config: Arc<ServerConfig>,
    router: Arc<RouteTable>,
    adapter: Arc<A>,
    shutdown: ShutdownController,
) -> Result<(), SadehError> {
    serve_with_middleware(
        listener,
        config,
        router,
        Arc::new(MiddlewareStack::new()),
        adapter,
        shutdown,
    )
    .await
}

/// Run the server loop with native middleware (no WebSocket routes).
pub async fn serve_with_middleware<A: HandlerAdapter>(
    listener: TcpListener,
    config: Arc<ServerConfig>,
    router: Arc<RouteTable>,
    middleware: Arc<MiddlewareStack>,
    adapter: Arc<A>,
    shutdown: ShutdownController,
) -> Result<(), SadehError> {
    let empty_ws = Arc::new(RouteTable::build(&[])?);
    serve_full(
        listener,
        config,
        router,
        empty_ws,
        middleware,
        Arc::new(MetricsRegistry::new()),
        Arc::new(WsHub::new()),
        adapter,
        shutdown,
    )
    .await
}

/// Run the full Hyper HTTP/1.1 + HTTP/2 + WebSocket upgrade accept loop
/// until `shutdown` is triggered, then drain in-flight connections.
#[allow(clippy::too_many_arguments)]
pub async fn serve_full<A: HandlerAdapter>(
    listener: TcpListener,
    config: Arc<ServerConfig>,
    router: Arc<RouteTable>,
    ws_router: Arc<RouteTable>,
    middleware: Arc<MiddlewareStack>,
    metrics: Arc<MetricsRegistry>,
    ws_hub: Arc<WsHub>,
    adapter: Arc<A>,
    shutdown: ShutdownController,
) -> Result<(), SadehError> {
    let conn_semaphore = Arc::new(Semaphore::new(config.max_connections));
    let graceful = GracefulShutdown::new();
    let mut shutdown_rx = shutdown.subscribe();
    let shutdown_timeout = config.shutdown_timeout;
    let ctx = Arc::new(ServerContext {
        config,
        router,
        ws_router,
        middleware,
        metrics,
        ws_hub,
        adapter,
    });

    loop {
        tokio::select! {
            biased;
            _ = shutdown_rx.changed() => {
                if shutdown.is_triggered() {
                    break;
                }
            }
            accepted = listener.accept() => {
                let (stream, remote_addr) = match accepted {
                    Ok(pair) => pair,
                    Err(err) => {
                        eprintln!("[sadeh] accept error: {err}");
                        continue;
                    }
                };

                // Enable TCP_NODELAY for low-latency small HTTP responses.
                let _ = stream.set_nodelay(true);

                let permit = match Arc::clone(&conn_semaphore).try_acquire_owned() {
                    Ok(permit) => permit,
                    Err(_) => {
                        drop(stream);
                        continue;
                    }
                };

                let ctx_conn = Arc::clone(&ctx);
                let io = TokioIo::new(stream);
                let watcher = graceful.watcher();

                tokio::spawn(async move {
                    let keep_alive = ctx_conn.config.keep_alive;
                    let header_read_timeout = ctx_conn.config.header_read_timeout;
                    let mut builder = auto::Builder::new(TokioExecutor::new());
                    builder
                        .http1()
                        .keep_alive(keep_alive)
                        .timer(TokioTimer::new())
                        .header_read_timeout(header_read_timeout);

                    let service = service_fn(move |req| {
                        let ctx_req = Arc::clone(&ctx_conn);
                        async move {
                            let resp = handle_http_request(req, remote_addr, ctx_req).await;
                            Ok::<_, Infallible>(resp)
                        }
                    });

                    let conn = builder.serve_connection_with_upgrades(io, service);
                    if let Err(err) = watcher.watch(conn).await {
                        let msg = err.to_string();
                        if !msg.contains("incomplete message")
                            && !msg.contains("connection closed")
                            && !msg.contains("read header from client timeout")
                        {
                            eprintln!("[sadeh] connection error from {remote_addr}: {msg}");
                        }
                    }
                    drop(permit);
                });
            }
        }
    }

    let _ = tokio::time::timeout(shutdown_timeout, graceful.shutdown()).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::time::Duration;

    use http::StatusCode;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use super::*;
    use crate::handler::HandlerId;
    use crate::http::{CoreRequest, CoreResponse};
    use crate::router::{HttpMethod, RouteSpec};

    struct TestAdapter;

    impl HandlerAdapter for TestAdapter {
        fn call(
            &self,
            handler_id: HandlerId,
            request: CoreRequest,
        ) -> Pin<Box<dyn Future<Output = Result<CoreResponse, SadehError>> + Send + 'static>>
        {
            Box::pin(async move {
                match handler_id.0 {
                    1 => Ok(CoreResponse::json_bytes(
                        StatusCode::OK,
                        br#"{"ok":true}"#.as_slice(),
                    )),
                    2 => {
                        let id = request
                            .params
                            .iter()
                            .find(|(k, _)| k.as_ref() == "id")
                            .map(|(_, v)| v.as_str())
                            .unwrap_or("");
                        Ok(CoreResponse::text(StatusCode::OK, format!("user:{id}")))
                    }
                    3 => Ok(CoreResponse::text(StatusCode::CREATED, request.body)),
                    _ => Err(SadehError::internal("unknown test handler")),
                }
            })
        }
    }

    async fn send_raw(addr: SocketAddr, raw: &str) -> String {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(raw.as_bytes()).await.unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).await.unwrap();
        out
    }

    #[tokio::test]
    async fn serves_routes_head_fallback_405_413_and_shuts_down() {
        let mut cfg = ServerConfig::default();
        cfg.port = 0;
        cfg.max_body_bytes = 16;
        cfg.shutdown_timeout = Duration::from_secs(2);
        let cfg = Arc::new(cfg);

        let routes = vec![
            RouteSpec {
                method: HttpMethod::Get,
                path: "/health".into(),
                handler_id: HandlerId(1),
                upload_config: None,
            },
            RouteSpec {
                method: HttpMethod::Get,
                path: "/users/:id".into(),
                handler_id: HandlerId(2),
                upload_config: None,
            },
            RouteSpec {
                method: HttpMethod::Post,
                path: "/echo".into(),
                handler_id: HandlerId(3),
                upload_config: None,
            },
        ];
        let router = Arc::new(RouteTable::build(&routes).unwrap());
        let (listener, addr) = bind(&cfg).await.unwrap();
        let shutdown = ShutdownController::new();
        let server_task = tokio::spawn(serve(
            listener,
            Arc::clone(&cfg),
            router,
            Arc::new(TestAdapter),
            shutdown.clone(),
        ));

        let health = send_raw(
            addr,
            "GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(health.starts_with("HTTP/1.1 200 OK"), "got: {health}");
        assert!(health.contains("{\"ok\":true}"));
        assert!(health.to_ascii_lowercase().contains("x-request-id:"));

        let head = send_raw(
            addr,
            "HEAD /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 200 OK"), "got: {head}");
        assert!(head.to_ascii_lowercase().contains("content-length: 11"), "got: {head}");
        assert!(!head.contains("{\"ok\":true}"), "HEAD must not include body: {head}");

        let user = send_raw(
            addr,
            "GET /users/42 HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(user.ends_with("user:42"), "got: {user}");

        let mna = send_raw(
            addr,
            "DELETE /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(mna.starts_with("HTTP/1.1 405 Method Not Allowed"), "got: {mna}");
        assert!(mna.to_ascii_lowercase().contains("allow: get, head"), "got: {mna}");

        let big_body = "x".repeat(32);
        let too_large = send_raw(
            addr,
            &format!(
                "POST /echo HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                big_body.len(),
                big_body
            ),
        )
        .await;
        assert!(too_large.starts_with("HTTP/1.1 413 Payload Too Large"), "got: {too_large}");

        let not_found = send_raw(
            addr,
            "GET /missing HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(not_found.starts_with("HTTP/1.1 404 Not Found"), "got: {not_found}");

        shutdown.trigger();
        server_task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn rust_middleware_handles_cors_preflight_json_and_form_parsing() {
        use crate::middleware::{
            CorsConfig, CorsMiddleware, JsonParserConfig, JsonParserMiddleware, ParsedBody,
            UrlEncodedConfig, UrlEncodedMiddleware,
        };

        struct InspectAdapter;

        impl HandlerAdapter for InspectAdapter {
            fn call(
                &self,
                _handler_id: HandlerId,
                request: CoreRequest,
            ) -> Pin<Box<dyn Future<Output = Result<CoreResponse, SadehError>> + Send + 'static>>
            {
                Box::pin(async move {
                    let msg = match request.parsed_body {
                        Some(ParsedBody::Json(v)) => format!("json:{v}"),
                        Some(ParsedBody::Form(pairs)) => format!("form:{}", pairs.len()),
                        None => "none".to_owned(),
                    };
                    Ok(CoreResponse::text(StatusCode::OK, msg))
                })
            }
        }

        let mut cfg = ServerConfig::default();
        cfg.port = 0;
        let cfg = Arc::new(cfg);

        let routes = vec![RouteSpec {
            method: HttpMethod::Post,
            path: "/api/submit".into(),
            handler_id: HandlerId(1),
            upload_config: None,
        }];
        let router = Arc::new(RouteTable::build(&routes).unwrap());

        let mut mw_stack = MiddlewareStack::new();
        mw_stack.push(
            "/api",
            Arc::new(
                CorsMiddleware::new(CorsConfig {
                    origins: vec!["https://client.local".to_owned()],
                    ..CorsConfig::default()
                })
                .unwrap(),
            ),
        );
        mw_stack.push(
            "/api",
            Arc::new(JsonParserMiddleware::new(JsonParserConfig {
                limit: 32,
                strict: true,
            })),
        );
        mw_stack.push(
            "/api",
            Arc::new(UrlEncodedMiddleware::new(UrlEncodedConfig::default())),
        );

        let (listener, addr) = bind(&cfg).await.unwrap();
        let shutdown = ShutdownController::new();
        let task = tokio::spawn(serve_with_middleware(
            listener,
            cfg,
            router,
            Arc::new(mw_stack),
            Arc::new(InspectAdapter),
            shutdown.clone(),
        ));

        // OPTIONS preflight short-circuits in Rust with 204 before routing.
        let preflight = send_raw(
            addr,
            "OPTIONS /api/submit HTTP/1.1\r\nHost: localhost\r\nOrigin: https://client.local\r\nAccess-Control-Request-Method: POST\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(preflight.starts_with("HTTP/1.1 204 No Content"), "got: {preflight}");
        assert!(preflight.to_ascii_lowercase().contains("access-control-allow-origin: https://client.local"));

        // Invalid JSON fails fast in Rust with 400.
        let bad_json = send_raw(
            addr,
            "POST /api/submit HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 4\r\nOrigin: https://client.local\r\nConnection: close\r\n\r\n{bad",
        )
        .await;
        assert!(bad_json.starts_with("HTTP/1.1 400 Bad Request"), "got: {bad_json}");
        assert!(bad_json.to_ascii_lowercase().contains("access-control-allow-origin: https://client.local"));

        // Strict JSON rejects top-level primitive.
        let prim_json = send_raw(
            addr,
            "POST /api/submit HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 3\r\nConnection: close\r\n\r\n123",
        )
        .await;
        assert!(prim_json.starts_with("HTTP/1.1 400 Bad Request"), "got: {prim_json}");

        // Valid JSON passes pre-parsed into handler.
        let ok_json = send_raw(
            addr,
            "POST /api/submit HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 7\r\nConnection: close\r\n\r\n{\"a\":1}",
        )
        .await;
        assert!(ok_json.ends_with("json:{\"a\":1}"), "got: {ok_json}");

        // JSON parser limit returns 413.
        let big = format!("{{\"x\":\"{}\"}}", "a".repeat(40));
        let too_big = send_raw(
            addr,
            &format!(
                "POST /api/submit HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                big.len(),
                big
            ),
        )
        .await;
        assert!(too_big.starts_with("HTTP/1.1 413 Payload Too Large"), "got: {too_big}");

        // Form URL-encoded parsed in Rust.
        let ok_form = send_raw(
            addr,
            "POST /api/submit HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: 17\r\nConnection: close\r\n\r\nname=Arshia&age=1",
        )
        .await;
        assert!(ok_form.ends_with("form:2"), "got: {ok_form}");

        shutdown.trigger();
        task.await.unwrap().unwrap();
    }
}
