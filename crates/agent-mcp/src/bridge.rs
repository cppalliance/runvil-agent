//! Lightweight `stdio`-to-Streamable-HTTP MCP bridge (`runvil mcp`).
//!
//! Branches early in `main()` without loading plugins or Lua VMs: discovers or
//! auto-starts the single `runvil serve` daemon via `agent-service`, forwards
//! NDJSON frames concurrently over a `TCP_NODELAY` keep-alive HTTP/1.1 client,
//! streams SSE events live back to `stdout` as strict LF-only JSON, and exits
//! cleanly on `stdin` EOF without canceling detached daemon jobs.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use agent_service::{DEFAULT_PORT, ServiceConfig, ensure_running, read_live_daemon, run_dir};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::task::JoinSet;

use crate::error::McpError;
use crate::protocol::{jsonrpc_error, serialize_json_safe};

const EOF_DRAIN_BUDGET: Duration = Duration::from_millis(1_500);

/// Configuration for [`run_stdio_bridge`].
#[derive(Debug, Clone)]
pub struct BridgeOptions {
    /// Explicit daemon MCP URL (`http://127.0.0.1:8190/mcp`); bypasses discovery.
    pub url: Option<String>,
    /// Preferred port if auto-starting `runvil serve` (default `8190`).
    pub port: u16,
    /// When `true`, fail instead of auto-starting `runvil serve`.
    pub no_autostart: bool,
    /// Idle shutdown timeout passed to an auto-started `runvil serve` (default 1800s).
    pub idle_timeout_secs: Option<u64>,
    /// Optional default Brave Search RPS limit passed when auto-starting.
    pub search_rps: Option<f64>,
    /// Optional `--no-keyring` flag passed when auto-starting.
    pub no_keyring: bool,
    /// Optional override for `daemon.json` run directory.
    pub run_dir: Option<PathBuf>,
}

impl Default for BridgeOptions {
    fn default() -> Self {
        Self {
            url: None,
            port: DEFAULT_PORT,
            no_autostart: false,
            idle_timeout_secs: Some(1_800),
            search_rps: None,
            no_keyring: false,
            run_dir: None,
        }
    }
}

/// Runs the `stdio` JSON-RPC 2.0 bridge against `runvil serve` until `stdin`
/// closes (EOF).
///
/// # Errors
/// Returns [`McpError`] if daemon resolution/auto-start or HTTP client creation
/// fails.
pub async fn run_stdio_bridge(options: BridgeOptions) -> Result<(), McpError> {
    let mcp_url = resolve_target_url(&options).await?;

    let client = reqwest::Client::builder()
        .tcp_nodelay(true)
        .no_proxy()
        .pool_max_idle_per_host(8)
        .build()?;

    let session_id: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let stdout = Arc::new(tokio::sync::Mutex::new(tokio::io::stdout()));
    let mut reader = BufReader::new(tokio::io::stdin());
    let mut line = String::new();
    let mut tasks = JoinSet::new();

    loop {
        line.clear();
        let read = reader.read_line(&mut line).await?;
        if read == 0 {
            break;
        }
        let cleaned = line
            .trim_start_matches('\u{feff}')
            .trim_end_matches(['\r', '\n'])
            .trim();
        if cleaned.is_empty() {
            continue;
        }

        let parsed: Value = match serde_json::from_str(cleaned) {
            Ok(v) => v,
            Err(err) => {
                let frame = jsonrpc_error(Value::Null, -32700, &format!("invalid JSON: {err}"));
                write_stdout_frame(&stdout, &frame).await;
                continue;
            }
        };

        let is_init = parsed.get("method").and_then(Value::as_str) == Some("initialize");
        if is_init {
            // Execute `initialize` inline so `Mcp-Session-Id` is captured before
            // subsequent pipelined requests run.
            forward_one(&client, &mcp_url, parsed, &session_id, &stdout).await;
            continue;
        }

        let client_c = client.clone();
        let url_c = mcp_url.clone();
        let sid_c = Arc::clone(&session_id);
        let out_c = Arc::clone(&stdout);
        tasks.spawn(async move {
            forward_one(&client_c, &url_c, parsed, &sid_c, &out_c).await;
        });

        while tasks.try_join_next().is_some() {}
    }

    // Drain quick in-flight RPCs briefly without hanging on shutdown; detached
    // prompt jobs inside `runvil serve` continue running independently.
    let _ = tokio::time::timeout(EOF_DRAIN_BUDGET, async {
        while tasks.join_next().await.is_some() {}
    })
    .await;

    Ok(())
}

async fn resolve_target_url(options: &BridgeOptions) -> Result<String, McpError> {
    if let Some(ref explicit) = options.url {
        let trimmed = explicit.trim();
        if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
            return Err(McpError::Config(format!(
                "invalid MCP URL `{trimmed}` (expected http:// or https://)"
            )));
        }
        return Ok(trimmed.to_owned());
    }

    let dir = options.run_dir.clone().unwrap_or_else(run_dir);
    if options.no_autostart {
        let Some((info, _health)) = read_live_daemon(&dir).await? else {
            return Err(McpError::Config(String::from(
                "no live `runvil serve` daemon found (start one with `runvil serve` or omit `--no-autostart`)",
            )));
        };
        return Ok(info.mcp_url());
    }

    let cfg = ServiceConfig {
        port: options.port,
        idle_timeout_secs: options.idle_timeout_secs,
        search_rps: options.search_rps,
        no_keyring: options.no_keyring,
        run_dir: Some(dir),
        exe_path: None,
    };
    let info = ensure_running(&cfg).await?;
    Ok(info.mcp_url())
}

async fn forward_one(
    client: &reqwest::Client,
    mcp_url: &str,
    request: Value,
    session_id: &Arc<Mutex<Option<String>>>,
    stdout: &Arc<tokio::sync::Mutex<tokio::io::Stdout>>,
) {
    let req_id = request.get("id").cloned();
    let current_sid = session_id
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let body = serialize_json_safe(&request);

    let mut req = client
        .post(mcp_url)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(body);
    if let Some(ref sid) = current_sid {
        req = req.header("mcp-session-id", sid);
    }

    let resp = match req.send().await {
        Ok(r) => r,
        Err(err) => {
            if let Some(id) = req_id {
                let frame = jsonrpc_error(id, -32000, &format!("daemon unreachable: {err}"));
                write_stdout_frame(stdout, &frame).await;
            }
            return;
        }
    };

    if let Some(new_sid) = resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
    {
        let mut guard = session_id.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = Some(new_sid);
    }

    let status = resp.status().as_u16();
    if status == 202 || status == 204 {
        return;
    }

    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    if content_type.starts_with("text/event-stream") {
        forward_sse_stream(resp, req_id, stdout).await;
        return;
    }

    match resp.text().await {
        Ok(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return;
            }
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                write_stdout_frame(stdout, &val).await;
            } else if let Some(id) = req_id {
                let frame = jsonrpc_error(
                    id,
                    -32000,
                    &format!("daemon returned HTTP {status}: {trimmed}"),
                );
                write_stdout_frame(stdout, &frame).await;
            }
        }
        Err(err) => {
            if let Some(id) = req_id {
                let frame =
                    jsonrpc_error(id, -32000, &format!("failed reading daemon reply: {err}"));
                write_stdout_frame(stdout, &frame).await;
            }
        }
    }
}

async fn forward_sse_stream(
    mut resp: reqwest::Response,
    req_id: Option<Value>,
    stdout: &Arc<tokio::sync::Mutex<tokio::io::Stdout>>,
) {
    let mut buf = String::new();
    let mut data_lines: Vec<String> = Vec::new();
    let mut saw_final_response = false;
    let mut stream_err: Option<String> = None;

    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                buf.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(pos) = buf.find('\n') {
                    let raw_line = buf[..pos].trim_end_matches('\r').to_owned();
                    buf.drain(..=pos);
                    if raw_line.is_empty() {
                        if !data_lines.is_empty() {
                            let joined = data_lines.join("\n");
                            data_lines.clear();
                            if let Ok(val) = serde_json::from_str::<Value>(&joined) {
                                if req_id.is_some() && val.get("id") == req_id.as_ref() {
                                    saw_final_response = true;
                                }
                                write_stdout_frame(stdout, &val).await;
                            }
                        }
                    } else if let Some(rest) = raw_line.strip_prefix("data:") {
                        data_lines.push(rest.trim_start().to_owned());
                    }
                }
            }
            Ok(None) => break,
            Err(err) => {
                stream_err = Some(err.to_string());
                break;
            }
        }
    }
    if !data_lines.is_empty() {
        let joined = data_lines.join("\n");
        if let Ok(val) = serde_json::from_str::<Value>(&joined) {
            if req_id.is_some() && val.get("id") == req_id.as_ref() {
                saw_final_response = true;
            }
            write_stdout_frame(stdout, &val).await;
        }
    }
    if !saw_final_response && let Some(id) = req_id {
        let detail = stream_err.map_or_else(
            || String::from("daemon SSE stream closed before returning a response"),
            |err| format!("daemon SSE stream interrupted: {err}"),
        );
        let frame = jsonrpc_error(id, -32000, &detail);
        write_stdout_frame(stdout, &frame).await;
    }
}

async fn write_stdout_frame(stdout: &Arc<tokio::sync::Mutex<tokio::io::Stdout>>, value: &Value) {
    let mut line = serialize_json_safe(value);
    line.push('\n');
    let mut guard = stdout.lock().await;
    let _ = guard.write_all(line.as_bytes()).await;
    let _ = guard.flush().await;
}
