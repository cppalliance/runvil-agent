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
fn model_help_matches_cli_mcp_tool_and_resources() {
    let temp = TempDir::new().unwrap();
    let mut bridge = bin()
        .args(["mcp", "--port", "0", "--no-keyring", "--idle-timeout", "20"])
        .env("RUNVIL_RUN_DIR", temp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = bridge.stdin.take().unwrap();
    let mut stdout = BufReader::new(bridge.stdout.take().unwrap());
    let initialize = json!({"jsonrpc":"2.0", "id":1, "method":"initialize", "params":{"protocolVersion":"2025-11-25"}});
    writeln!(stdin, "{initialize}").unwrap();
    let initialized = json!({"jsonrpc":"2.0", "method":"notifications/initialized"});
    writeln!(stdin, "{initialized}").unwrap();
    stdin.flush().unwrap();
    assert_eq!(read_json_line(&mut stdout)["id"], 1);
    let mut id = 1;
    let mut request = |method: &str, params: Value| {
        id += 1;
        let frame = json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params});
        writeln!(stdin, "{frame}").unwrap();
        stdin.flush().unwrap();
        let response = read_json_line(&mut stdout);
        assert_eq!(response["id"], id);
        assert!(response.get("error").is_none(), "{response}");
        response
    };
    // Compare the linked Engine's rendered topic, not a copy of sibling Markdown.
    for topic in ["index", "engine/models", "cli", "std/read", "all"] {
        let topics = if topic == "index" {
            vec![]
        } else {
            vec![topic]
        };
        let cli = bin().arg("doc").args(&topics).output().unwrap();
        assert!(cli.status.success(), "{cli:?}");
        let markdown = String::from_utf8(cli.stdout).unwrap();
        match topic {
            "index" => assert!(markdown.contains("`engine/models`")),
            "cli" => assert!(markdown.contains("`runvil doc engine/models`")),
            "engine/models" => assert!(markdown.starts_with("# `engine/models`")),
            "all" => assert_eq!(markdown.matches("## `engine/models`\n").count(), 1),
            _ => {}
        }
        let tool = request(
            "tools/call",
            json!({"name":"runvil_doc", "arguments":{"topics":topics}}),
        );
        let resource = request(
            "resources/read",
            json!({"uri":format!("runvil://docs/{topic}")}),
        );
        let text = tool["result"]["content"][0]["text"].as_str().unwrap();
        assert_eq!(tool["result"]["structuredContent"]["markdown"], text);
        assert_eq!(resource["result"]["contents"][0]["text"], text);
        // The CLI terminates stdout with a newline if the renderer omitted it.
        assert_eq!(
            markdown.strip_suffix('\n').unwrap(),
            text.strip_suffix('\n').unwrap_or(text),
            "{topic}"
        );
    }
    drop(stdin);
    assert!(bridge.wait().unwrap().success());
    let stopped = bin()
        .args(["service", "stop", "--json"])
        .env("RUNVIL_RUN_DIR", temp.path())
        .output()
        .unwrap();
    assert!(stopped.status.success());
}

#[test]
fn mcp_reports_the_journal_used_for_a_store_dump() {
    check_implicit_recording(false);
}

#[test]
fn mcp_reports_the_journal_configured_on_the_daemon() {
    check_implicit_recording(true);
}

fn check_implicit_recording(from_env: bool) {
    let temp = TempDir::new().unwrap();
    let run_dir = temp.path().join("run");
    let workdir = temp.path().join("work");
    fs::create_dir(&workdir).unwrap();
    fs::write(
        workdir.join("hello.md"),
        "---\nname: hello\ndescription: Hello\nrunvil: 0\n---\n\n## Greet\n\n```lua\nreturn 'hello'\n```\n",
    ).unwrap();
    let mut command = bin();
    command
        .current_dir(temp.path())
        .args(["mcp", "--port", "0", "--no-keyring", "--idle-timeout", "20"])
        .env("RUNVIL_RUN_DIR", &run_dir)
        .env_remove("RUNVIL_JOURNAL")
        .env("RUNVIL_GATEWAY_API_KEY", "private-test-marker")
        .env("RUNPOD_API_KEY", "extra-test-marker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut args =
        json!({"workdir": workdir, "prompt": "hello.md", "offline": true, "wait_seconds": 10});
    let expected = if from_env {
        let db = temp.path().join("env.db");
        command.env("RUNVIL_JOURNAL", &db);
        db
    } else {
        args["dump_store"] = json!("dump");
        workdir.join(".runvil").join("journal.db")
    };
    let mut bridge = command.spawn().unwrap();
    let mut stdin = bridge.stdin.take().unwrap();
    let mut stdout = BufReader::new(bridge.stdout.take().unwrap());
    for frame in [
        json!({"jsonrpc":"2.0", "id":1, "method":"initialize", "params":{"protocolVersion":"2025-11-25"}}),
        json!({"jsonrpc":"2.0", "method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0", "id":2, "method":"tools/call", "params":{"name":"runvil_run", "arguments":args}}),
    ] {
        writeln!(stdin, "{frame}").unwrap();
    }
    stdin.flush().unwrap();
    let response = loop {
        let msg = read_json_line(&mut stdout);
        if msg["id"] == 2 {
            break msg;
        }
    };
    let replay = json!({"jsonrpc":"2.0", "id":3, "method":"tools/call", "params":{
        "name":"runvil_replay", "arguments":{"run_id":1, "workdir":workdir, "offline":true, "wait_seconds":10}
    }});
    writeln!(stdin, "{replay}").unwrap();
    stdin.flush().unwrap();
    let replayed = read_json_line(&mut stdout);
    fs::write(workdir.join("extra-test-marker.md"),
        "---\nname: fail\ndescription: Error\nrunvil: 0\n---\n\n## private-test-marker\n\n```lua\nerror(string.rep('x', 10000))\n```\n").unwrap();
    let failure = json!({"jsonrpc":"2.0", "id":4, "method":"tools/call", "params":{
        "name":"runvil_run", "arguments":{"prompt":"extra-test-marker.md","journal":expected,"workdir":workdir,"offline":true,"wait_seconds":10}
    }});
    writeln!(stdin, "{failure}").unwrap();
    stdin.flush().unwrap();
    let failed = read_json_line(&mut stdout);
    drop(stdin);
    let exit = bridge.wait().unwrap();
    let stopped = bin()
        .args(["service", "stop", "--json"])
        .env("RUNVIL_RUN_DIR", &run_dir)
        .output()
        .unwrap();
    assert!(exit.success() && stopped.status.success());
    let payload = &response["result"]["structuredContent"];
    assert_eq!(payload["run_id"], 1, "{response}");
    assert_eq!(payload["journal"], json!(expected), "{response}");
    assert!(expected.is_file());
    assert!(payload.get("note").is_none(), "{response}");
    let child = &replayed["result"]["structuredContent"];
    assert_eq!(child["journal"], json!(expected), "{replayed}");
    assert_eq!(child["run_id"], 2, "{replayed}");
    assert_eq!(child["output"], "hello", "{replayed}");
    assert_eq!(failed["result"]["isError"], true);
    let error = &failed["result"]["structuredContent"];
    assert_eq!(error["status"], "failed", "{failed}");
    assert_eq!(error["run_id"], 3, "{failed}");
    assert_eq!(error["diagnostic"]["facts"]["run_id"], 3);
    assert_eq!(error["journal"], json!(expected));
    assert!(error["job_id"].is_string());
    assert!(!failed.to_string().contains("private-test-marker"));
    assert!(!failed.to_string().contains("extra-test-marker"));
    let text = failed["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("recorded: run 3") && text.contains(&*expected.to_string_lossy()),
        "{text}"
    );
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
    let tools = by_id[&2]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 9);
    for name in [
        "runvil_run",
        "runvil_replay",
        "runvil_step",
        "runvil_continue",
    ] {
        let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
        assert_eq!(
            tool["inputSchema"]["properties"]["offline"]["type"],
            "boolean"
        );
    }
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
