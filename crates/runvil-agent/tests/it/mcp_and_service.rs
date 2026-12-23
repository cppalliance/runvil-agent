//! End-to-end subprocess tests for `runvil mcp` (auto-starting a single
//! detached `runvil serve` daemon, strict LF stdio framing, daemon reuse
//! across bridges) and `runvil service status` / `stop`.

use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::process::Stdio;

use serde_json::{Value, json};
use tempfile::TempDir;

use crate::common::bin;

fn read_json_line(reader: &mut BufReader<std::process::ChildStdout>) -> Value {
    let mut line = String::new();
    let n = reader.read_line(&mut line).expect("read stdout line");
    assert!(n > 0, "unexpected EOF from `runvil mcp` stdout");
    assert!(
        line.ends_with('\n') && !line.ends_with("\r\n"),
        "expected strict LF-only JSON framing, got {line:?}"
    );
    serde_json::from_str(line.trim_end_matches('\n')).expect("valid JSON-RPC frame")
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end multi-process bridge + daemon lifecycle scenario"
)]
fn stdio_bridge_autostarts_single_daemon_reuses_it_and_stops_cleanly() {
    let temp = TempDir::new().unwrap();
    let run_dir = temp.path().join("run");
    let prompt = temp.path().join("hello.md");
    fs::write(
        &prompt,
        "---\nname: hello\ndescription: Hello\nrunvil: 0\n---\n\n\
         ## Greet\n\n```lua\nreturn 'MCP_HELLO:' .. tostring(args.text)\n```\n",
    )
    .unwrap();

    let mut bridge1 = bin()
        .args(["mcp", "--port", "0", "--no-keyring", "--idle-timeout", "60"])
        .env("RUNVIL_RUN_DIR", &run_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin1 = bridge1.stdin.take().unwrap();
    let mut stdout1 = BufReader::new(bridge1.stdout.take().unwrap());

    // 1. initialize -> tools/list -> runvil_doc -> runvil_check -> runvil_run -> runvil_inspect
    for msg in [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25"}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "runvil_doc", "arguments": {"topics": ["cli"]}}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "runvil_check", "arguments": {"prompt": prompt.to_string_lossy()}}}),
        json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "runvil_run", "arguments": {"prompt": prompt.to_string_lossy(), "input": "Ada", "offline": true, "wait_seconds": 10}}}),
    ] {
        writeln!(stdin1, "{msg}").unwrap();
        stdin1.flush().unwrap();
    }

    let r1 = read_json_line(&mut stdout1);
    assert_eq!(r1["id"], 1);
    assert_eq!(r1["result"]["protocolVersion"], "2025-11-25");

    let mut by_id = std::collections::BTreeMap::new();
    for _ in 0..4 {
        let frame = read_json_line(&mut stdout1);
        let id = frame["id"].as_i64().expect("id");
        by_id.insert(id, frame);
    }
    assert_eq!(by_id[&2]["result"]["tools"].as_array().unwrap().len(), 9);
    assert!(
        by_id[&3]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("runvil serve")
    );
    assert_eq!(by_id[&4]["result"]["structuredContent"]["ok"], true);
    assert_eq!(
        by_id[&5]["result"]["structuredContent"]["output"],
        "MCP_HELLO:Ada"
    );

    writeln!(
        stdin1,
        "{}",
        json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "runvil_inspect", "arguments": {}}})
    )
    .unwrap();
    stdin1.flush().unwrap();
    let r6 = read_json_line(&mut stdout1);
    assert_eq!(r6["id"], 6);
    assert!(
        !r6["result"]["structuredContent"]["jobs"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Close stdin -> bridge exits cleanly while detached daemon stays alive!
    drop(stdin1);
    assert_eq!(bridge1.wait().unwrap().code(), Some(0));

    let daemon_json: Value =
        serde_json::from_str(&fs::read_to_string(run_dir.join("daemon.json")).unwrap()).unwrap();
    let first_pid = daemon_json["pid"].as_u64().unwrap();

    // 2. Second `runvil mcp` reuses the EXACT same daemon PID!
    let mut bridge2 = bin()
        .args(["mcp", "--port", "0", "--no-keyring"])
        .env("RUNVIL_RUN_DIR", &run_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin2 = bridge2.stdin.take().unwrap();
    let mut stdout2 = BufReader::new(bridge2.stdout.take().unwrap());
    writeln!(
        stdin2,
        "{}",
        json!({"jsonrpc": "2.0", "id": 99, "method": "ping"})
    )
    .unwrap();
    stdin2.flush().unwrap();
    let pong = read_json_line(&mut stdout2);
    assert_eq!(pong["id"], 99);
    drop(stdin2);
    assert_eq!(bridge2.wait().unwrap().code(), Some(0));

    // 3. `runvil service status --json` sees the same running daemon PID.
    let status_out = bin()
        .args(["service", "status", "--json"])
        .env("RUNVIL_RUN_DIR", &run_dir)
        .output()
        .unwrap();
    assert_eq!(status_out.status.code(), Some(0));
    let status_val: Value =
        serde_json::from_str(&String::from_utf8(status_out.stdout).unwrap()).unwrap();
    assert_eq!(status_val["daemon"]["pid"], first_pid);

    // 4. `runvil service stop --json` stops the daemon cleanly and removes daemon.json.
    let stop_out = bin()
        .args(["service", "stop", "--json"])
        .env("RUNVIL_RUN_DIR", &run_dir)
        .output()
        .unwrap();
    assert_eq!(stop_out.status.code(), Some(0));
    let stop_val: Value =
        serde_json::from_str(&String::from_utf8(stop_out.stdout).unwrap()).unwrap();
    assert_eq!(stop_val["stopped"], true);
    assert!(!run_dir.join("daemon.json").exists());
}
