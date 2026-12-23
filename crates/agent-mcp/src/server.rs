//! Localhost `127.0.0.1` `hyper` 1.x Streamable HTTP MCP server with
//! `TCP_NODELAY`, DNS-rebinding guards, live-reloading Brave Search proxy,
//! `daemon.json` publication, and active-job-safe idle shutdown.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_host::SharedRuntime;
use agent_service::{
    DEFAULT_PORT, DaemonInfo, current_build_id, remove_daemon_file, run_dir, write_daemon_file,
};
use bytes::Bytes;
use http::header::{ALLOW, AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, HOST, ORIGIN};
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt as _, Full, combinators::BoxBody};
use hyper::body::{Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use hyper_util::server::graceful::GracefulShutdown;
use runvil_client::{SearchRequest, SecretString};
use serde_json::{Value, json};
use subtle::ConstantTimeEq as _;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};

use crate::error::McpError;
use crate::jobs::{JobRegistry, ProgressFrame};
use crate::protocol::{
    LATEST_PROTOCOL_VERSION, RpcReply, SessionStore, dispatch_rpc, extract_progress_token,
    is_streaming_tool_call, is_supported_protocol_version, jsonrpc_error, progress_notification,
    serialize_json_safe,
};
use crate::search_proxy::SearchProxy;
use crate::tools::ToolContext;

const MAX_POST_BODY_BYTES: usize = 4 * 1024 * 1024;
const SSE_CHANNEL_CAPACITY: usize = 16;
const SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const GRACEFUL_DRAIN_DEADLINE: Duration = Duration::from_secs(5);
const IDLE_CHECK_INTERVAL: Duration = Duration::from_secs(2);

type RespBody = BoxBody<Bytes, Infallible>;

/// Configuration options for [`serve`] and [`start_server`].
#[derive(Debug, Clone)]
pub struct ServeOptions {
    /// Loopback port on `127.0.0.1` (`0` selects an ephemeral port).
    pub port: u16,
    /// Optional idle shutdown window (seconds) once `active_jobs == 0`.
    pub idle_timeout_secs: Option<u64>,
    /// Optional default global Brave Search RPS limit across all concurrent runs.
    pub search_rps: Option<f64>,
    /// Disable OS keyring / encrypted vault credential reads.
    pub no_keyring: bool,
    /// Optional directory for `daemon.json` (defaults to [`agent_service::run_dir`]).
    pub run_dir: Option<PathBuf>,
    /// Optional isolated vault-only credentials directory (mainly for tests).
    pub credentials_dir: Option<PathBuf>,
    /// Whether to write and clean up `daemon.json` (default `true`).
    pub publish_daemon_file: bool,
}

impl Default for ServeOptions {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            idle_timeout_secs: None,
            search_rps: None,
            no_keyring: false,
            run_dir: None,
            credentials_dir: None,
            publish_daemon_file: true,
        }
    }
}

/// Handle to a running loopback MCP HTTP daemon returned by [`start_server`].
#[derive(Debug)]
pub struct ServerHandle {
    addr: SocketAddr,
    daemon_token: String,
    shutdown_tx: watch::Sender<bool>,
    join: tokio::task::JoinHandle<()>,
}

impl ServerHandle {
    /// Bound `127.0.0.1:<port>` socket address.
    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Base loopback URL (`http://127.0.0.1:<port>`).
    #[must_use]
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }

    /// MCP Streamable HTTP endpoint URL (`http://127.0.0.1:<port>/mcp`).
    #[must_use]
    pub fn mcp_url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.addr.port())
    }

    /// Bearer token recorded in `daemon.json` for `/internal/shutdown`.
    #[must_use]
    pub fn daemon_token(&self) -> &str {
        &self.daemon_token
    }

    /// Triggers graceful shutdown and waits for the server task to finish.
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.join.await;
    }

    /// Waits until the server exits on its own (shutdown signal or idle timeout).
    pub async fn wait(self) {
        let _ = self.join.await;
    }
}

struct DaemonState {
    port: u16,
    started_at: Instant,
    build_id: String,
    daemon_token: String,
    search_token: String,
    sessions: Arc<SessionStore>,
    tools: Arc<ToolContext>,
    search_proxy: Arc<SearchProxy>,
    last_activity_secs: AtomicU64,
    shutdown_tx: watch::Sender<bool>,
}

impl DaemonState {
    fn touch(&self) {
        let elapsed = self.started_at.elapsed().as_secs();
        self.last_activity_secs.store(elapsed, Ordering::Relaxed);
    }

    fn idle_secs(&self) -> u64 {
        let now = self.started_at.elapsed().as_secs();
        let last = self.last_activity_secs.load(Ordering::Relaxed);
        now.saturating_sub(last)
    }
}

/// Starts the loopback MCP HTTP daemon in the background and returns its
/// [`ServerHandle`].
///
/// # Errors
/// Returns [`McpError`] if binding `127.0.0.1:<port>` or writing `daemon.json`
/// fails.
pub async fn start_server(options: ServeOptions) -> Result<ServerHandle, McpError> {
    if let Some(rps) = options.search_rps {
        runvil_client::RateLimit::per_second(rps).map_err(|err| McpError::Config(err.message))?;
    }

    let listener = TcpListener::bind(("127.0.0.1", options.port)).await?;
    let addr = listener.local_addr()?;
    let port = addr.port();

    let daemon_token = random_hex(24);
    let search_token = random_hex(24);
    let build_id = current_build_id();

    let search_secret =
        SecretString::new(search_token.clone()).map_err(|err| McpError::Config(err.message))?;
    let proxy_url = format!("http://127.0.0.1:{port}/internal/web_search");
    let runtime = SharedRuntime::new().with_direct_web_search_proxy(proxy_url, search_secret);
    let jobs = JobRegistry::new();
    let tools = Arc::new(ToolContext {
        runtime,
        jobs,
        no_keyring: options.no_keyring,
        default_search_rps: options.search_rps,
        credentials_dir: options.credentials_dir.clone(),
    });
    let search_proxy = Arc::new(SearchProxy::new(
        options.search_rps,
        options.no_keyring,
        options.credentials_dir,
    ));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let state = Arc::new(DaemonState {
        port,
        started_at: Instant::now(),
        build_id: build_id.clone(),
        daemon_token: daemon_token.clone(),
        search_token,
        sessions: Arc::new(SessionStore::default()),
        tools,
        search_proxy,
        last_activity_secs: AtomicU64::new(0),
        shutdown_tx: shutdown_tx.clone(),
    });

    let daemon_dir = if options.publish_daemon_file {
        let dir = options.run_dir.clone().unwrap_or_else(run_dir);
        let info = DaemonInfo {
            port,
            pid: std::process::id(),
            token: daemon_token.clone(),
            version: String::from(env!("CARGO_PKG_VERSION")),
            build_id,
            started_at: unix_timestamp_string(),
        };
        write_daemon_file(&dir, &info)?;
        Some(dir)
    } else {
        None
    };

    let idle_secs = options.idle_timeout_secs;
    let join = tokio::spawn(run_accept_loop(
        listener,
        state,
        shutdown_rx,
        idle_secs,
        daemon_dir,
    ));

    Ok(ServerHandle {
        addr,
        daemon_token,
        shutdown_tx,
        join,
    })
}

/// Runs the loopback MCP HTTP daemon in the foreground until `Ctrl+C`,
/// `POST /internal/shutdown`, or optional `--idle-timeout` elapses.
///
/// # Errors
/// Returns [`McpError`] if binding or `daemon.json` publication fails.
pub async fn serve(options: ServeOptions) -> Result<(), McpError> {
    let handle = start_server(options).await?;
    eprintln!("Runvil MCP daemon listening at {}", handle.mcp_url());

    let shutdown_tx = handle.shutdown_tx.clone();
    let mut join = handle.join;
    tokio::select! {
        _ = &mut join => Ok(()),
        _ = tokio::signal::ctrl_c() => {
            eprintln!("\nShutting down Runvil MCP daemon...");
            let _ = shutdown_tx.send(true);
            let _ = join.await;
            Ok(())
        }
    }
}

async fn run_accept_loop(
    listener: TcpListener,
    state: Arc<DaemonState>,
    mut shutdown_rx: watch::Receiver<bool>,
    idle_timeout_secs: Option<u64>,
    daemon_dir: Option<PathBuf>,
) {
    let graceful = GracefulShutdown::new();
    let mut idle_tick = tokio::time::interval(IDLE_CHECK_INTERVAL);
    idle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            biased;
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = idle_tick.tick() => {
                if let Some(limit) = idle_timeout_secs
                    && state.tools.jobs.active_count() == 0
                    && state.idle_secs() >= limit
                {
                    break;
                }
            }
            accepted = listener.accept() => {
                let Ok((stream, _peer)) = accepted else {
                    continue;
                };
                // Eliminate 40ms Linux / 200ms Windows Nagle + Delayed ACK stalls.
                let _ = stream.set_nodelay(true);
                let io = TokioIo::new(stream);
                let st = Arc::clone(&state);
                let svc = service_fn(move |req| handle_http(req, Arc::clone(&st)));
                let conn = http1::Builder::new()
                    .keep_alive(true)
                    .serve_connection(io, svc);
                let fut = graceful.watch(conn);
                tokio::spawn(async move {
                    let _ = fut.await;
                });
            }
        }
    }

    drop(listener);
    let _ = tokio::time::timeout(GRACEFUL_DRAIN_DEADLINE, graceful.shutdown()).await;

    if let Some(dir) = daemon_dir {
        let _ = remove_daemon_file(&dir, Some(std::process::id()));
    }
}

async fn handle_http(
    req: Request<Incoming>,
    state: Arc<DaemonState>,
) -> Result<Response<RespBody>, Infallible> {
    state.touch();

    if !valid_loopback_host(req.headers(), state.port) {
        return Ok(empty_response(StatusCode::FORBIDDEN));
    }
    if !valid_loopback_origin(req.headers()) {
        return Ok(empty_response(StatusCode::FORBIDDEN));
    }

    let method = req.method().clone();
    let path = req.uri().path().to_owned();

    match (method, path.as_str()) {
        (Method::GET, "/health") => Ok(handle_health(&state)),
        (Method::GET, "/mcp" | "/mcp/") => {
            // Spec-compliant empty-body 405 (never emit a JSON-RPC body on 405).
            let mut resp = empty_response(StatusCode::METHOD_NOT_ALLOWED);
            resp.headers_mut()
                .insert(ALLOW, HeaderValue::from_static("POST, DELETE"));
            Ok(resp)
        }
        (Method::DELETE, "/mcp" | "/mcp/") => Ok(handle_mcp_delete(req.headers(), &state)),
        (Method::POST, "/mcp" | "/mcp/") => Ok(handle_mcp_post(req, &state).await),
        (Method::POST, "/internal/web_search") => Ok(handle_internal_search(req, &state).await),
        (Method::POST, "/internal/shutdown") => Ok(handle_internal_shutdown(req.headers(), &state)),
        _ => Ok(empty_response(StatusCode::NOT_FOUND)),
    }
}

fn handle_health(state: &DaemonState) -> Response<RespBody> {
    let payload = json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "build_id": state.build_id,
        "pid": std::process::id(),
        "active_jobs": state.tools.jobs.active_count(),
        "completed_jobs": state.tools.jobs.completed_count(),
        "uptime_secs": state.started_at.elapsed().as_secs(),
        "protocol_version": LATEST_PROTOCOL_VERSION,
    });
    json_response(StatusCode::OK, &payload, None)
}

fn handle_mcp_delete(headers: &HeaderMap, state: &DaemonState) -> Response<RespBody> {
    // Disconnecting a session tears down only session metadata; running
    // background jobs stay alive inside `JobRegistry`.
    if let Some(sid) = headers.get("mcp-session-id").and_then(|v| v.to_str().ok())
        && !state.sessions.remove(sid)
    {
        return empty_response(StatusCode::NOT_FOUND);
    }
    empty_response(StatusCode::NO_CONTENT)
}

async fn handle_mcp_post(req: Request<Incoming>, state: &Arc<DaemonState>) -> Response<RespBody> {
    if !valid_json_content_type(req.headers()) {
        return json_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            &json!({ "error": "expected Content-Type: application/json" }),
            None,
        );
    }

    if let Some(proto_hdr) = req
        .headers()
        .get("mcp-protocol-version")
        .and_then(|v| v.to_str().ok())
        && !is_supported_protocol_version(proto_hdr)
    {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": format!("unsupported MCP-Protocol-Version `{proto_hdr}`") }),
            None,
        );
    }

    let (wants_json, wants_sse) = parse_accept_headers(req.headers());
    if !wants_json && !wants_sse {
        return empty_response(StatusCode::NOT_ACCEPTABLE);
    }

    let session_id_hdr = req
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let session_version = session_id_hdr
        .as_deref()
        .and_then(|sid| state.sessions.get(sid))
        .map_or_else(
            || {
                req.headers()
                    .get("mcp-protocol-version")
                    .and_then(|v| v.to_str().ok())
                    .filter(|v| is_supported_protocol_version(v))
                    .unwrap_or("2025-03-26")
                    .to_owned()
            },
            |rec| rec.protocol_version,
        );

    let body_bytes = match read_bounded_body(req.into_body(), MAX_POST_BODY_BYTES).await {
        Ok(b) => b,
        Err(status) => return empty_response(status),
    };

    let parsed: Value = match serde_json::from_slice(&body_bytes) {
        Ok(v) => v,
        Err(err) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                &jsonrpc_error(Value::Null, -32700, &format!("invalid JSON: {err}")),
                None,
            );
        }
    };

    // Upgrade to SSE streaming ONLY when the client accepts `text/event-stream`,
    // supplied `_meta.progressToken`, and invoked a long-waiting tool.
    let progress_token = extract_progress_token(&parsed);
    if wants_sse
        && let Some(token) = progress_token
        && is_streaming_tool_call(&parsed)
    {
        return build_sse_tool_response(parsed, session_version, token, Arc::clone(state));
    }

    match dispatch_rpc(
        &parsed,
        &session_version,
        &state.sessions,
        &state.tools,
        None,
    )
    .await
    {
        RpcReply::Accepted => empty_response(StatusCode::ACCEPTED),
        RpcReply::Response {
            body,
            new_session_id,
        } => {
            if !wants_json && wants_sse {
                // Client (e.g. Anthropic remote proxy) sent `Accept: text/event-stream` only.
                single_event_sse_response(&body, new_session_id.as_deref())
            } else {
                json_response(StatusCode::OK, &body, new_session_id.as_deref())
            }
        }
    }
}

fn build_sse_tool_response(
    parsed: Value,
    session_version: String,
    token: Value,
    state: Arc<DaemonState>,
) -> Response<RespBody> {
    let (out_tx, out_rx) = mpsc::channel::<Bytes>(SSE_CHANNEL_CAPACITY);

    tokio::spawn(async move {
        let (prog_tx, mut prog_rx) = mpsc::channel::<ProgressFrame>(SSE_CHANNEL_CAPACITY);
        let sessions = Arc::clone(&state.sessions);
        let tools = Arc::clone(&state.tools);

        let rpc_fut = async move {
            let reply =
                dispatch_rpc(&parsed, &session_version, &sessions, &tools, Some(&prog_tx)).await;
            drop(prog_tx);
            reply
        };
        tokio::pin!(rpc_fut);

        let mut keepalive = tokio::time::interval(SSE_KEEPALIVE_INTERVAL);
        keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Consume the immediate first tick so keepalive fires after 15s.
        keepalive.tick().await;

        let final_reply = loop {
            tokio::select! {
                biased;
                reply = &mut rpc_fut => break reply,
                Some(frame) = prog_rx.recv() => {
                    let note = progress_notification(&token, &frame);
                    let chunk = format_sse_data(&note);
                    if out_tx.send(Bytes::from(chunk)).await.is_err() {
                        return;
                    }
                }
                _ = keepalive.tick() => {
                    // Standalone comment block strictly between complete events.
                    if out_tx.send(Bytes::from_static(b": keepalive\n\n")).await.is_err() {
                        return;
                    }
                }
            }
        };

        // Drain any remaining progress updates BEFORE emitting final response
        // so clients never see a progress frame after the JSON-RPC reply.
        while let Ok(frame) = prog_rx.try_recv() {
            let note = progress_notification(&token, &frame);
            if out_tx
                .send(Bytes::from(format_sse_data(&note)))
                .await
                .is_err()
            {
                return;
            }
        }

        if let RpcReply::Response { body, .. } = final_reply {
            let _ = out_tx.send(Bytes::from(format_sse_data(&body))).await;
        }
    });

    let body = ReceiverFrameStream { rx: out_rx }.boxed();
    let mut resp = Response::new(body);
    *resp.status_mut() = StatusCode::OK;
    let hdrs = resp.headers_mut();
    hdrs.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    hdrs.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    hdrs.insert("x-accel-buffering", HeaderValue::from_static("no"));
    resp
}

fn single_event_sse_response(body: &Value, session_id: Option<&str>) -> Response<RespBody> {
    let payload = format_sse_data(body);
    let mut resp = Response::new(Full::new(Bytes::from(payload)).boxed());
    *resp.status_mut() = StatusCode::OK;
    let hdrs = resp.headers_mut();
    hdrs.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    hdrs.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    hdrs.insert("x-accel-buffering", HeaderValue::from_static("no"));
    if let Some(sid) = session_id
        && let Ok(val) = HeaderValue::from_str(sid)
    {
        hdrs.insert("mcp-session-id", val);
    }
    resp
}

fn format_sse_data(value: &Value) -> String {
    let json_line = serialize_json_safe(value);
    format!("event: message\ndata: {json_line}\n\n")
}

async fn handle_internal_search(req: Request<Incoming>, state: &DaemonState) -> Response<RespBody> {
    if !valid_bearer(req.headers(), &state.search_token) {
        return empty_response(StatusCode::UNAUTHORIZED);
    }
    let body_bytes = match read_bounded_body(req.into_body(), 256 * 1024).await {
        Ok(b) => b,
        Err(status) => return empty_response(status),
    };
    let search_req: SearchRequest = match serde_json::from_slice(&body_bytes) {
        Ok(r) => r,
        Err(err) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                &json!({ "error": format!("invalid SearchRequest: {err}") }),
                None,
            );
        }
    };
    match state.search_proxy.execute(&search_req).await {
        Ok(results) => {
            let val = serde_json::to_value(results).unwrap_or_else(|_| json!({}));
            json_response(StatusCode::OK, &val, None)
        }
        Err((code, msg)) => {
            let status = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY);
            json_response(status, &json!({ "error": msg }), None)
        }
    }
}

fn handle_internal_shutdown(headers: &HeaderMap, state: &DaemonState) -> Response<RespBody> {
    if !valid_bearer(headers, &state.daemon_token) {
        return empty_response(StatusCode::UNAUTHORIZED);
    }
    let _ = state.shutdown_tx.send(true);
    json_response(StatusCode::OK, &json!({ "status": "shutting_down" }), None)
}

async fn read_bounded_body(mut body: Incoming, max_bytes: usize) -> Result<Vec<u8>, StatusCode> {
    let mut out = Vec::new();
    while let Some(next) = body.frame().await {
        let frame = next.map_err(|_| StatusCode::BAD_REQUEST)?;
        if let Ok(data) = frame.into_data() {
            if out.len().saturating_add(data.len()) > max_bytes {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            out.extend_from_slice(&data);
        }
    }
    Ok(out)
}

fn valid_bearer(headers: &HeaderMap, expected: &str) -> bool {
    let Some(raw) = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Some(token) = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
    else {
        return false;
    };
    constant_time_eq(token.trim().as_bytes(), expected.as_bytes())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

fn valid_loopback_host(headers: &HeaderMap, port: u16) -> bool {
    let Some(raw) = headers.get(HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let lower = raw.trim().to_ascii_lowercase();
    let expected_ip = format!("127.0.0.1:{port}");
    let expected_local = format!("localhost:{port}");
    let expected_v6 = format!("[::1]:{port}");
    lower == expected_ip
        || lower == expected_local
        || lower == expected_v6
        || lower == "127.0.0.1"
        || lower == "localhost"
        || lower == "[::1]"
}

fn valid_loopback_origin(headers: &HeaderMap) -> bool {
    let Some(raw) = headers.get(ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let lower = raw.trim().to_ascii_lowercase();
    if lower == "null" {
        return false;
    }
    let after_scheme = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"));
    let Some(rest) = after_scheme else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

fn valid_json_content_type(headers: &HeaderMap) -> bool {
    let Some(raw) = headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let essence = raw.split(';').next().unwrap_or("").trim();
    essence.eq_ignore_ascii_case("application/json")
}

/// Parses all `Accept` header lines case-insensitively, honoring `q=0`.
/// Returns `(accepts_json, accepts_sse)`. Missing `Accept` allows JSON.
fn parse_accept_headers(headers: &HeaderMap) -> (bool, bool) {
    let mut saw_any = false;
    let mut wants_json = false;
    let mut wants_sse = false;
    for val in headers.get_all(http::header::ACCEPT) {
        let Ok(text) = val.to_str() else {
            continue;
        };
        saw_any = true;
        for part in text.split(',') {
            let mut segments = part.split(';');
            let media = segments.next().unwrap_or("").trim().to_ascii_lowercase();
            let zero_q = segments.any(|param| {
                let p = param.trim().to_ascii_lowercase();
                p == "q=0" || p == "q=0.0" || p == "q=0.00" || p == "q=0.000"
            });
            if zero_q {
                continue;
            }
            match media.as_str() {
                "application/json" | "application/*" => wants_json = true,
                "text/event-stream" => wants_sse = true,
                "*/*" => {
                    wants_json = true;
                    wants_sse = true;
                }
                _ => {}
            }
        }
    }
    if !saw_any {
        return (true, false);
    }
    (wants_json, wants_sse)
}

fn json_response(status: StatusCode, body: &Value, session_id: Option<&str>) -> Response<RespBody> {
    let encoded = serialize_json_safe(body);
    let mut resp = Response::new(Full::new(Bytes::from(encoded)).boxed());
    *resp.status_mut() = status;
    let hdrs = resp.headers_mut();
    // Lowercase media type (Zed checks starts_with case-sensitively).
    hdrs.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Some(sid) = session_id
        && let Ok(val) = HeaderValue::from_str(sid)
    {
        hdrs.insert("mcp-session-id", val);
    }
    resp
}

fn empty_response(status: StatusCode) -> Response<RespBody> {
    let mut resp = Response::new(Full::new(Bytes::new()).boxed());
    *resp.status_mut() = status;
    resp
}

fn random_hex(num_bytes: usize) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(num_bytes * 2);
    for _ in 0..num_bytes {
        let byte: u8 = rand::random();
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn unix_timestamp_string() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format!("{secs}")
}

/// Minimal [`hyper::body::Body`] over a bounded `mpsc::Receiver<Bytes>` for
/// zero-buffering SSE chunks.
struct ReceiverFrameStream {
    rx: mpsc::Receiver<Bytes>,
}

impl hyper::body::Body for ReceiverFrameStream {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match self.rx.poll_recv(cx) {
            std::task::Poll::Ready(Some(chunk)) => {
                std::task::Poll::Ready(Some(Ok(Frame::data(chunk))))
            }
            std::task::Poll::Ready(None) => std::task::Poll::Ready(None),
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}
