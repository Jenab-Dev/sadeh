use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyDict;
use sadeh_core::middleware::{
    BodyLimitConfig, BodyLimitPostMiddleware, BodyLimitPreMiddleware, CompressionConfig,
    CompressionMiddleware, CorsConfig, CorsMiddleware, IpFilterConfig, IpFilterMiddleware,
    JsonParserConfig, JsonParserMiddleware, LoggerConfig, LoggerFormat, LoggerMiddleware,
    MiddlewareStack, RateLimitConfig, RateLimitMiddleware, SecurityHeadersConfig,
    SecurityHeadersMiddleware, UrlEncodedConfig, UrlEncodedMiddleware,
};
use sadeh_core::{
    bind, serve_full, DotfilesPolicy, FilenameStrategy, HandlerId, HttpMethod, MetricsRegistry,
    RouteSpec, RouteTable, ServerConfig, ShutdownController, StaticConfig, StaticMiddleware,
    UploadConfig, UploadFieldRule, WsHub,
};

use crate::adapter::{PyCallable, PyHandlerAdapter, PyMiddlewareEntry};
use crate::runtime::AsyncBridge;

struct RouteRegistration {
    method: HttpMethod,
    path: String,
    handlers: Vec<(Py<PyAny>, bool)>,
    upload_config: Option<Arc<UploadConfig>>,
}

struct PyMwRegistration {
    prefix: String,
    handler: Py<PyAny>,
    is_async: bool,
}

enum NativeMwSpec {
    Cors { prefix: String, config: CorsConfig },
    JsonParser { prefix: String, config: JsonParserConfig },
    UrlEncoded { prefix: String, config: UrlEncodedConfig },
    Logger { prefix: String, config: LoggerConfig },
    Static { prefix: String, config: StaticConfig },
    SecurityHeaders { prefix: String, config: SecurityHeadersConfig },
    RateLimit { prefix: String, config: RateLimitConfig },
    Compress { prefix: String, config: CompressionConfig },
    IpFilter { prefix: String, config: IpFilterConfig },
    BodyLimit { prefix: String, config: BodyLimitConfig },
}

/// Handle returned by `NativeApp.start_background()` for embedded servers and tests.
#[pyclass(name = "ServerHandle", frozen)]
pub struct ServerHandle {
    addr: SocketAddr,
    shutdown: ShutdownController,
    thread: Mutex<Option<JoinHandle<Result<(), String>>>>,
}

#[pymethods]
impl ServerHandle {
    #[getter]
    fn host(&self) -> String {
        self.addr.ip().to_string()
    }

    #[getter]
    fn port(&self) -> u16 {
        self.addr.port()
    }

    #[getter]
    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn shutdown(&self, py: Python<'_>) -> PyResult<()> {
        self.shutdown.trigger();
        let handle = self.thread.lock().unwrap().take();
        if let Some(join_handle) = handle {
            // Release Python thread state while waiting for Tokio + asyncio threads to finish.
            let joined = py.detach(|| join_handle.join());
            match joined {
                Ok(Ok(())) => Ok(()),
                Ok(Err(msg)) => Err(PyRuntimeError::new_err(msg)),
                Err(_) => Err(PyRuntimeError::new_err(
                    "server thread panicked during shutdown",
                )),
            }
        } else {
            Ok(())
        }
    }

    fn __repr__(&self) -> String {
        format!("<ServerHandle url={}>", self.url())
    }
}

struct WsRegistration {
    path: String,
    handler: Py<PyAny>,
    auth: Option<(Py<PyAny>, bool)>,
}

/// Native Rust backing object for `sadeh.App`.
#[pyclass(name = "NativeApp")]
pub struct NativeApp {
    config: ServerConfig,
    routes: Vec<RouteRegistration>,
    ws_routes: Vec<WsRegistration>,
    native_middlewares: Vec<NativeMwSpec>,
    py_middlewares: Vec<PyMwRegistration>,
    error_handler: Option<(Py<PyAny>, bool)>,
}

#[pymethods]
impl NativeApp {
    #[new]
    #[pyo3(signature = (
        max_connections=4096,
        max_body_bytes=10485760,
        request_timeout=30.0,
        header_read_timeout=10.0,
        keep_alive=true,
        shutdown_timeout=10.0,
        enable_request_id=true,
        trust_proxy=false,
        metrics_path=None,
        ws_heartbeat_interval=30.0
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        max_connections: usize,
        max_body_bytes: usize,
        request_timeout: f64,
        header_read_timeout: f64,
        keep_alive: bool,
        shutdown_timeout: f64,
        enable_request_id: bool,
        trust_proxy: bool,
        metrics_path: Option<String>,
        ws_heartbeat_interval: Option<f64>,
    ) -> PyResult<Self> {
        let ws_hb = match ws_heartbeat_interval {
            Some(secs) => Some(secs_to_duration(secs, "ws_heartbeat_interval")?),
            None => None,
        };
        let config = ServerConfig {
            max_connections,
            max_body_bytes,
            request_timeout: secs_to_duration(request_timeout, "request_timeout")?,
            header_read_timeout: Some(secs_to_duration(
                header_read_timeout,
                "header_read_timeout",
            )?),
            keep_alive,
            shutdown_timeout: secs_to_duration(shutdown_timeout, "shutdown_timeout")?,
            enable_request_id,
            trust_proxy,
            metrics_path,
            ws_heartbeat_interval: ws_hb,
            ..ServerConfig::default()
        };
        config
            .validate()
            .map_err(|e| PyValueError::new_err(e.to_string()))?;

        Ok(Self {
            config,
            routes: Vec::new(),
            ws_routes: Vec::new(),
            native_middlewares: Vec::new(),
            py_middlewares: Vec::new(),
            error_handler: None,
        })
    }

    #[pyo3(signature = (path, handler, auth=None, auth_is_async=false))]
    fn add_websocket(
        &mut self,
        path: &str,
        handler: Bound<'_, PyAny>,
        auth: Option<Bound<'_, PyAny>>,
        auth_is_async: bool,
    ) -> PyResult<()> {
        if !handler.is_callable() {
            return Err(PyValueError::new_err("WebSocket handler must be callable"));
        }
        let stored_auth = match auth {
            Some(cb) => {
                if !cb.is_callable() {
                    return Err(PyValueError::new_err("WebSocket auth callback must be callable"));
                }
                Some((cb.unbind(), auth_is_async))
            }
            None => None,
        };
        self.ws_routes.push(WsRegistration {
            path: path.to_string(),
            handler: handler.unbind(),
            auth: stored_auth,
        });
        Ok(())
    }

    fn add_route(
        &mut self,
        method: &str,
        path: &str,
        handler: Bound<'_, PyAny>,
        is_async: bool,
    ) -> PyResult<()> {
        self.add_route_chain(method, path, vec![(handler, is_async)], None)
    }

    #[pyo3(signature = (method, path, handlers, upload_options=None))]
    fn add_route_chain(
        &mut self,
        method: &str,
        path: &str,
        handlers: Vec<(Bound<'_, PyAny>, bool)>,
        upload_options: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        let parsed =
            HttpMethod::parse(method).map_err(|e| PyValueError::new_err(e.to_string()))?;
        if handlers.is_empty() {
            return Err(PyValueError::new_err(
                "route must have at least one handler",
            ));
        }
        let mut stored = Vec::with_capacity(handlers.len());
        for (h, is_async) in handlers {
            if !h.is_callable() {
                return Err(PyValueError::new_err("route handler must be callable"));
            }
            stored.push((h.unbind(), is_async));
        }
        let upload_config = match upload_options {
            Some(opts) => Some(Arc::new(parse_upload_config(opts)?)),
            None => None,
        };
        self.routes.push(RouteRegistration {
            method: parsed,
            path: path.to_string(),
            handlers: stored,
            upload_config,
        });
        Ok(())
    }

    fn add_py_middleware(
        &mut self,
        prefix: &str,
        handler: Bound<'_, PyAny>,
        is_async: bool,
    ) -> PyResult<()> {
        if !handler.is_callable() {
            return Err(PyValueError::new_err("middleware must be callable"));
        }
        self.py_middlewares.push(PyMwRegistration {
            prefix: prefix.to_string(),
            handler: handler.unbind(),
            is_async,
        });
        Ok(())
    }

    fn add_native_middleware(
        &mut self,
        kind: &str,
        prefix: &str,
        options: &Bound<'_, PyDict>,
    ) -> PyResult<()> {
        let spec = match kind {
            "cors" => {
                let mut cfg = CorsConfig::default();
                if let Some(v) = options.get_item("origins")? {
                    cfg.origins = v.extract::<Vec<String>>()?;
                }
                if let Some(v) = options.get_item("methods")? {
                    cfg.methods = v.extract::<Vec<String>>()?;
                }
                if let Some(v) = options.get_item("allowed_headers")? {
                    cfg.allowed_headers = v.extract::<Vec<String>>()?;
                }
                if let Some(v) = options.get_item("expose_headers")? {
                    cfg.expose_headers = v.extract::<Vec<String>>()?;
                }
                if let Some(v) = options.get_item("allow_credentials")? {
                    cfg.allow_credentials = v.extract::<bool>()?;
                }
                if let Some(v) = options.get_item("max_age")? {
                    cfg.max_age = if v.is_none() {
                        None
                    } else {
                        Some(v.extract::<u64>()?)
                    };
                }
                // Validate eagerly at registration time.
                cfg.validate()
                    .map_err(|e| PyValueError::new_err(e.to_string()))?;
                NativeMwSpec::Cors {
                    prefix: prefix.to_string(),
                    config: cfg,
                }
            }
            "json_parser" => {
                let mut cfg = JsonParserConfig::default();
                if let Some(v) = options.get_item("limit")? {
                    cfg.limit = v.extract::<usize>()?;
                }
                if let Some(v) = options.get_item("strict")? {
                    cfg.strict = v.extract::<bool>()?;
                }
                NativeMwSpec::JsonParser {
                    prefix: prefix.to_string(),
                    config: cfg,
                }
            }
            "urlencoded" => {
                let mut cfg = UrlEncodedConfig::default();
                if let Some(v) = options.get_item("limit")? {
                    cfg.limit = v.extract::<usize>()?;
                }
                if let Some(v) = options.get_item("max_fields")? {
                    cfg.max_fields = v.extract::<usize>()?;
                }
                NativeMwSpec::UrlEncoded {
                    prefix: prefix.to_string(),
                    config: cfg,
                }
            }
            "logger" => {
                let mut cfg = LoggerConfig::default();
                if let Some(v) = options.get_item("format")? {
                    let fmt_str = v.extract::<String>()?;
                    cfg.format = LoggerFormat::parse(&fmt_str)
                        .map_err(|e| PyValueError::new_err(e.to_string()))?;
                }
                if let Some(v) = options.get_item("skip_paths")? {
                    cfg.skip_paths = v.extract::<Vec<String>>()?;
                }
                NativeMwSpec::Logger {
                    prefix: prefix.to_string(),
                    config: cfg,
                }
            }
            "static" => {
                let root = options
                    .get_item("root")?
                    .ok_or_else(|| PyValueError::new_err("static middleware requires 'root'"))?
                    .extract::<String>()?;
                let mut cfg = StaticConfig::new(root);
                if let Some(v) = options.get_item("index")? {
                    cfg.index = if v.is_none() {
                        None
                    } else {
                        Some(v.extract::<String>()?)
                    };
                }
                if let Some(v) = options.get_item("cache_control")? {
                    cfg.cache_control = if v.is_none() {
                        None
                    } else {
                        Some(v.extract::<String>()?)
                    };
                }
                if let Some(v) = options.get_item("etag")? {
                    cfg.etag = v.extract::<bool>()?;
                }
                if let Some(v) = options.get_item("last_modified")? {
                    cfg.last_modified = v.extract::<bool>()?;
                }
                if let Some(v) = options.get_item("dotfiles")? {
                    let raw = v.extract::<String>()?;
                    cfg.dotfiles = DotfilesPolicy::parse(&raw)
                        .map_err(|e| PyValueError::new_err(e.to_string()))?;
                }
                // Validate root directory eagerly at registration time.
                let _ = StaticMiddleware::new(prefix, cfg.clone())
                    .map_err(|e| PyValueError::new_err(e.to_string()))?;
                NativeMwSpec::Static {
                    prefix: prefix.to_string(),
                    config: cfg,
                }
            }
            "security_headers" => {
                let mut cfg = SecurityHeadersConfig::default();
                if let Some(v) = options.get_item("content_type_options")? {
                    cfg.content_type_options = v.extract::<bool>()?;
                }
                if let Some(v) = options.get_item("frame_options")? {
                    cfg.frame_options = if v.is_none() { None } else { Some(v.extract::<String>()?) };
                }
                if let Some(v) = options.get_item("referrer_policy")? {
                    cfg.referrer_policy = if v.is_none() { None } else { Some(v.extract::<String>()?) };
                }
                if let Some(v) = options.get_item("dns_prefetch_control")? {
                    cfg.dns_prefetch_control = if v.is_none() { None } else { Some(v.extract::<String>()?) };
                }
                if let Some(v) = options.get_item("content_security_policy")? {
                    cfg.content_security_policy = if v.is_none() { None } else { Some(v.extract::<String>()?) };
                }
                if let Some(v) = options.get_item("permissions_policy")? {
                    cfg.permissions_policy = if v.is_none() { None } else { Some(v.extract::<String>()?) };
                }
                if let Some(v) = options.get_item("hsts_max_age")? {
                    cfg.hsts_max_age = if v.is_none() { None } else { Some(v.extract::<u64>()?) };
                }
                if let Some(v) = options.get_item("hsts_include_subdomains")? {
                    cfg.hsts_include_subdomains = v.extract::<bool>()?;
                }
                let _ = SecurityHeadersMiddleware::new(cfg.clone())
                    .map_err(|e| PyValueError::new_err(e.to_string()))?;
                NativeMwSpec::SecurityHeaders {
                    prefix: prefix.to_string(),
                    config: cfg,
                }
            }
            "rate_limit" => {
                let mut cfg = RateLimitConfig::default();
                if let Some(v) = options.get_item("max_requests")? {
                    cfg.max_requests = v.extract::<u64>()?;
                }
                if let Some(v) = options.get_item("window_secs")? {
                    cfg.window = secs_to_duration(v.extract::<f64>()?, "window")?;
                }
                if let Some(v) = options.get_item("key_header")? {
                    cfg.key_header = if v.is_none() { None } else { Some(v.extract::<String>()?) };
                }
                if let Some(v) = options.get_item("max_tracked_keys")? {
                    cfg.max_tracked_keys = v.extract::<usize>()?;
                }
                if let Some(v) = options.get_item("message")? {
                    cfg.message = v.extract::<String>()?;
                }
                let _ = RateLimitMiddleware::new(cfg.clone())
                    .map_err(|e| PyValueError::new_err(e.to_string()))?;
                NativeMwSpec::RateLimit {
                    prefix: prefix.to_string(),
                    config: cfg,
                }
            }
            "compress" => {
                let mut cfg = CompressionConfig::default();
                if let Some(v) = options.get_item("min_size")? {
                    cfg.min_size = v.extract::<usize>()?;
                }
                if let Some(v) = options.get_item("level")? {
                    cfg.level = v.extract::<u32>()?;
                }
                if let Some(v) = options.get_item("enable_gzip")? {
                    cfg.enable_gzip = v.extract::<bool>()?;
                }
                if let Some(v) = options.get_item("enable_brotli")? {
                    cfg.enable_brotli = v.extract::<bool>()?;
                }
                if let Some(v) = options.get_item("brotli_quality")? {
                    cfg.brotli_quality = v.extract::<u32>()?;
                }
                NativeMwSpec::Compress {
                    prefix: prefix.to_string(),
                    config: cfg,
                }
            }
            "ip_filter" => {
                let mut cfg = IpFilterConfig::default();
                if let Some(v) = options.get_item("allow")? {
                    cfg.allow = v.extract::<Vec<String>>()?;
                }
                if let Some(v) = options.get_item("deny")? {
                    cfg.deny = v.extract::<Vec<String>>()?;
                }
                let _ = IpFilterMiddleware::new(cfg.clone())
                    .map_err(|e| PyValueError::new_err(e.to_string()))?;
                NativeMwSpec::IpFilter {
                    prefix: prefix.to_string(),
                    config: cfg,
                }
            }
            "body_limit" => {
                let limit = options
                    .get_item("limit")?
                    .ok_or_else(|| PyValueError::new_err("body_limit requires 'limit'"))?
                    .extract::<usize>()?;
                NativeMwSpec::BodyLimit {
                    prefix: prefix.to_string(),
                    config: BodyLimitConfig { limit },
                }
            }
            other => {
                return Err(PyValueError::new_err(format!(
                    "unknown native middleware kind: {other}"
                )));
            }
        };
        self.native_middlewares.push(spec);
        Ok(())
    }

    fn set_error_handler(&mut self, handler: Bound<'_, PyAny>, is_async: bool) -> PyResult<()> {
        if !handler.is_callable() {
            return Err(PyValueError::new_err("error handler must be callable"));
        }
        self.error_handler = Some((handler.unbind(), is_async));
        Ok(())
    }

    #[pyo3(signature = (host="127.0.0.1", port=3000))]
    fn listen(&self, py: Python<'_>, host: &str, port: u16) -> PyResult<()> {
        let (
            config,
            router,
            ws_router,
            native_mw,
            route_chains,
            ws_handlers,
            ws_auths,
            py_mw,
            err_handler,
            has_async,
        ) = self.prepare(py, host, port)?;
        let bridge = if has_async {
            Some(Arc::new(
                py.detach(AsyncBridge::start)
                    .map_err(|e| PyRuntimeError::new_err(e.to_string()))?,
            ))
        } else {
            None
        };
        let adapter = Arc::new(PyHandlerAdapter::new(
            route_chains,
            ws_handlers,
            ws_auths,
            py_mw,
            err_handler,
            bridge.as_ref().map(Arc::clone),
        ));
        let metrics = Arc::new(MetricsRegistry::new());
        let ws_hub = Arc::new(WsHub::new());
        let shutdown = ShutdownController::new();

        let result = py.detach(|| -> Result<(), String> {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("failed to build Tokio runtime: {e}"))?;

            let run_res = rt.block_on(async move {
                let (listener, local_addr) = bind(&config).await.map_err(|e| e.to_string())?;
                println!("Sadeh listening on http://{local_addr}");

                let sig_shutdown = shutdown.clone();
                tokio::spawn(async move {
                    wait_for_shutdown_signal().await;
                    sig_shutdown.trigger();
                });

                serve_full(
                    listener,
                    Arc::new(config),
                    router,
                    ws_router,
                    native_mw,
                    metrics,
                    ws_hub,
                    adapter,
                    shutdown,
                )
                .await
                .map_err(|e| e.to_string())
            });

            if let Some(mut b) = bridge.and_then(|arc| Arc::try_unwrap(arc).ok()) {
                b.shutdown();
            }
            run_res
        });

        result.map_err(PyRuntimeError::new_err)
    }

    #[pyo3(signature = (host="127.0.0.1", port=3000))]
    fn start_background(
        &self,
        py: Python<'_>,
        host: &str,
        port: u16,
    ) -> PyResult<ServerHandle> {
        let (
            config,
            router,
            ws_router,
            native_mw,
            route_chains,
            ws_handlers,
            ws_auths,
            py_mw,
            err_handler,
            has_async,
        ) = self.prepare(py, host, port)?;
        let bridge = if has_async {
            Some(Arc::new(
                py.detach(AsyncBridge::start)
                    .map_err(|e| PyRuntimeError::new_err(e.to_string()))?,
            ))
        } else {
            None
        };
        let adapter = Arc::new(PyHandlerAdapter::new(
            route_chains,
            ws_handlers,
            ws_auths,
            py_mw,
            err_handler,
            bridge.as_ref().map(Arc::clone),
        ));
        let metrics = Arc::new(MetricsRegistry::new());
        let ws_hub = Arc::new(WsHub::new());
        let shutdown = ShutdownController::new();
        let thread_shutdown = shutdown.clone();

        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<SocketAddr, String>>(1);

        let join_handle = thread::Builder::new()
            .name("sadeh-server".to_string())
            .spawn(move || -> Result<(), String> {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| format!("failed to build Tokio runtime: {e}"))?;

                let run_res = rt.block_on(async move {
                    let (listener, local_addr) = match bind(&config).await {
                        Ok(pair) => pair,
                        Err(e) => {
                            let _ = ready_tx.send(Err(e.to_string()));
                            return Err(e.to_string());
                        }
                    };
                    if ready_tx.send(Ok(local_addr)).is_err() {
                        return Ok(());
                    }
                    serve_full(
                        listener,
                        Arc::new(config),
                        router,
                        ws_router,
                        native_mw,
                        metrics,
                        ws_hub,
                        adapter,
                        thread_shutdown,
                    )
                    .await
                    .map_err(|e| e.to_string())
                });

                if let Some(mut b) = bridge.and_then(|arc| Arc::try_unwrap(arc).ok()) {
                    b.shutdown();
                }
                run_res
            })
            .map_err(|e| PyRuntimeError::new_err(format!("failed to spawn server thread: {e}")))?;

        match ready_rx.recv() {
            Ok(Ok(addr)) => Ok(ServerHandle {
                addr,
                shutdown,
                thread: Mutex::new(Some(join_handle)),
            }),
            Ok(Err(msg)) => {
                let _ = py.detach(|| join_handle.join());
                Err(PyRuntimeError::new_err(msg))
            }
            Err(_) => {
                let _ = py.detach(|| join_handle.join());
                Err(PyRuntimeError::new_err(
                    "server thread exited before binding socket",
                ))
            }
        }
    }
}

impl NativeApp {
    #[allow(clippy::type_complexity)]
    fn prepare(
        &self,
        py: Python<'_>,
        host: &str,
        port: u16,
    ) -> PyResult<(
        ServerConfig,
        Arc<RouteTable>,
        Arc<RouteTable>,
        Arc<MiddlewareStack>,
        Vec<Vec<PyCallable>>,
        Vec<Py<PyAny>>,
        Vec<Option<PyCallable>>,
        Vec<PyMiddlewareEntry>,
        Option<PyCallable>,
        bool,
    )> {
        let mut config = self.config.clone();
        config.host = host.to_string();
        config.port = port;
        config
            .validate()
            .map_err(|e| PyValueError::new_err(e.to_string()))?;

        let mut mw_stack = MiddlewareStack::new();
        for spec in &self.native_middlewares {
            match spec {
                NativeMwSpec::Cors { prefix, config } => {
                    let mw = CorsMiddleware::new(config.clone())
                        .map_err(|e| PyValueError::new_err(e.to_string()))?;
                    mw_stack.push(prefix.clone(), Arc::new(mw));
                }
                NativeMwSpec::JsonParser { prefix, config } => {
                    mw_stack.push(prefix.clone(), Arc::new(JsonParserMiddleware::new(config.clone())));
                }
                NativeMwSpec::UrlEncoded { prefix, config } => {
                    mw_stack.push(prefix.clone(), Arc::new(UrlEncodedMiddleware::new(config.clone())));
                }
                NativeMwSpec::Logger { prefix, config } => {
                    mw_stack.push(prefix.clone(), Arc::new(LoggerMiddleware::new(config.clone())));
                }
                NativeMwSpec::Static { prefix, config } => {
                    let mw = StaticMiddleware::new(prefix.clone(), config.clone())
                        .map_err(|e| PyValueError::new_err(e.to_string()))?;
                    mw_stack.push(prefix.clone(), Arc::new(mw));
                }
                NativeMwSpec::SecurityHeaders { prefix, config } => {
                    let mw = SecurityHeadersMiddleware::new(config.clone())
                        .map_err(|e| PyValueError::new_err(e.to_string()))?;
                    mw_stack.push(prefix.clone(), Arc::new(mw));
                }
                NativeMwSpec::RateLimit { prefix, config } => {
                    let mw = RateLimitMiddleware::new(config.clone())
                        .map_err(|e| PyValueError::new_err(e.to_string()))?;
                    mw_stack.push(prefix.clone(), Arc::new(mw));
                }
                NativeMwSpec::Compress { prefix, config } => {
                    mw_stack.push(
                        prefix.clone(),
                        Arc::new(CompressionMiddleware::new(config.clone())),
                    );
                }
                NativeMwSpec::IpFilter { prefix, config } => {
                    let mw = IpFilterMiddleware::new(config.clone())
                        .map_err(|e| PyValueError::new_err(e.to_string()))?;
                    mw_stack.push(prefix.clone(), Arc::new(mw));
                }
                NativeMwSpec::BodyLimit { prefix, config } => {
                    mw_stack.push(
                        prefix.clone(),
                        Arc::new(BodyLimitPreMiddleware::new(config.clone())),
                    );
                    mw_stack.push(
                        prefix.clone(),
                        Arc::new(BodyLimitPostMiddleware::new(config.clone())),
                    );
                }
            }
        }

        let mut specs = Vec::with_capacity(self.routes.len());
        let mut route_chains = Vec::with_capacity(self.routes.len());
        let mut has_async = false;

        for (idx, reg) in self.routes.iter().enumerate() {
            specs.push(RouteSpec {
                method: reg.method,
                path: reg.path.clone(),
                handler_id: HandlerId(idx),
                upload_config: reg.upload_config.as_ref().map(Arc::clone),
            });
            let mut chain = Vec::with_capacity(reg.handlers.len());
            for (h, is_async) in &reg.handlers {
                if *is_async {
                    has_async = true;
                }
                chain.push(PyCallable {
                    callback: h.clone_ref(py),
                    is_async: *is_async,
                });
            }
            route_chains.push(chain);
        }

        let mut py_mw = Vec::with_capacity(self.py_middlewares.len());
        for entry in &self.py_middlewares {
            if entry.is_async {
                has_async = true;
            }
            py_mw.push(PyMiddlewareEntry {
                prefix: entry.prefix.clone(),
                callable: PyCallable {
                    callback: entry.handler.clone_ref(py),
                    is_async: entry.is_async,
                },
            });
        }

        let err_handler = self.error_handler.as_ref().map(|(h, is_async)| {
            if *is_async {
                has_async = true;
            }
            PyCallable {
                callback: h.clone_ref(py),
                is_async: *is_async,
            }
        });

        let mut ws_specs = Vec::with_capacity(self.ws_routes.len());
        let mut ws_handlers = Vec::with_capacity(self.ws_routes.len());
        let mut ws_auths = Vec::with_capacity(self.ws_routes.len());
        for (idx, reg) in self.ws_routes.iter().enumerate() {
            has_async = true;
            ws_specs.push(RouteSpec {
                method: HttpMethod::Get,
                path: reg.path.clone(),
                handler_id: HandlerId(idx),
                upload_config: None,
            });
            ws_handlers.push(reg.handler.clone_ref(py));
            ws_auths.push(reg.auth.as_ref().map(|(cb, is_async)| PyCallable {
                callback: cb.clone_ref(py),
                is_async: *is_async,
            }));
        }

        let router =
            RouteTable::build(&specs).map_err(|e| PyValueError::new_err(e.to_string()))?;
        let ws_router =
            RouteTable::build(&ws_specs).map_err(|e| PyValueError::new_err(e.to_string()))?;

        Ok((
            config,
            Arc::new(router),
            Arc::new(ws_router),
            Arc::new(mw_stack),
            route_chains,
            ws_handlers,
            ws_auths,
            py_mw,
            err_handler,
            has_async,
        ))
    }
}

fn parse_upload_config(options: &Bound<'_, PyDict>) -> PyResult<UploadConfig> {
    let mut cfg = UploadConfig::default();

    if let Some(v) = options.get_item("fields")? {
        let field_dicts = v.extract::<Vec<Bound<'_, PyDict>>>()?;
        let mut rules = Vec::with_capacity(field_dicts.len());
        for fd in field_dicts {
            let name = fd
                .get_item("name")?
                .ok_or_else(|| PyValueError::new_err("upload field rule requires 'name'"))?
                .extract::<String>()?;
            let max_count = match fd.get_item("max_count")? {
                Some(mc) => mc.extract::<usize>()?,
                None => 1,
            };
            rules.push(UploadFieldRule { name, max_count });
        }
        cfg.fields = rules;
    }

    if let Some(v) = options.get_item("max_file_size")? {
        cfg.max_file_size = v.extract::<u64>()?;
    }
    if let Some(v) = options.get_item("max_total_size")? {
        cfg.max_total_size = v.extract::<u64>()?;
    }
    if let Some(v) = options.get_item("max_files")? {
        cfg.max_files = v.extract::<usize>()?;
    }
    if let Some(v) = options.get_item("allowed_types")? {
        if !v.is_none() {
            cfg.allowed_types = v
                .extract::<Vec<String>>()?
                .into_iter()
                .map(|s| s.trim().to_ascii_lowercase())
                .collect();
        }
    }
    if let Some(v) = options.get_item("allowed_extensions")? {
        if !v.is_none() {
            cfg.allowed_extensions = v
                .extract::<Vec<String>>()?
                .into_iter()
                .map(|s| {
                    let t = s.trim().to_ascii_lowercase();
                    if t.starts_with('.') {
                        t
                    } else {
                        format!(".{t}")
                    }
                })
                .collect();
        }
    }
    if let Some(v) = options.get_item("temp_dir")? {
        if !v.is_none() {
            cfg.temp_dir = PathBuf::from(v.extract::<String>()?);
        }
    }
    if let Some(v) = options.get_item("destination")? {
        if !v.is_none() {
            cfg.destination = Some(PathBuf::from(v.extract::<String>()?));
        }
    }
    if let Some(v) = options.get_item("filename_strategy")? {
        let strat = v.extract::<String>()?;
        cfg.filename_strategy = match strat.as_str() {
            "secure" => FilenameStrategy::Secure,
            "original" => FilenameStrategy::Original,
            other => {
                return Err(PyValueError::new_err(format!(
                    "unsupported filename strategy '{other}' (expected 'secure', 'original', or callable)"
                )));
            }
        };
    }
    if let Some(v) = options.get_item("url_prefix")? {
        if !v.is_none() {
            cfg.url_prefix = Some(v.extract::<String>()?);
        }
    }
    if let Some(v) = options.get_item("required")? {
        cfg.required = v.extract::<bool>()?;
    }
    Ok(cfg)
}

fn secs_to_duration(secs: f64, field: &str) -> PyResult<Duration> {
    if !secs.is_finite() || secs <= 0.0 {
        return Err(PyValueError::new_err(format!(
            "{field} must be a positive finite number of seconds"
        )));
    }
    Ok(Duration::from_secs_f64(secs))
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
