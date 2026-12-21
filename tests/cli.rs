use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use harness_client::TokioTimer;
use runvil::harness::OfflineBroker;
use runvil::{Harness, Host};
use runvil_journal::{Journal, Launch};
use serde_json::{Value, json};

static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[test]
fn check_broken_lua_prompt_reports_location_fix_and_json_format() {
    let dir = temp_dir("broken-lua");
    let prompt = dir.join("broken.md");
    fs::write(
        &prompt,
        "---\nname: broken\ndescription: Broken lua\nrunvil: 0\n---\n\n## Validate\n\n```lua\nif x == then return end\n```\n",
    )
    .unwrap();

    let text_out = bin().arg(&prompt).arg("--check").output().unwrap();
    assert_eq!(text_out.status.code(), Some(2));
    assert_eq!(String::from_utf8(text_out.stdout).unwrap(), "");
    let stderr = String::from_utf8(text_out.stderr).unwrap();
    assert!(stderr.contains("error[lua.compile]:"), "{stderr}");
    assert!(stderr.contains("--> "), "{stderr}");
    assert!(stderr.contains("= fix:"), "{stderr}");

    let json_out = bin()
        .arg(&prompt)
        .arg("--check")
        .arg("--error-format")
        .arg("json")
        .output()
        .unwrap();
    assert_eq!(json_out.status.code(), Some(2));
    assert_eq!(String::from_utf8(json_out.stdout).unwrap(), "");
    let diag = serde_json::from_str::<Value>(&String::from_utf8(json_out.stderr).unwrap()).unwrap();
    assert_eq!(diag["code"], json!("lua.compile"));
    assert_eq!(diag["file"], json!(prompt.to_string_lossy()));
    assert!(diag["line"].as_u64().unwrap() >= 1);
    assert!(diag["column"].as_u64().unwrap() >= 1);
    assert!(!diag["fix"].as_str().unwrap().is_empty());

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn check_and_run_multi_file_includes_and_missing_include_diagnostic() {
    let dir = temp_dir("includes");
    let entry_dir = dir.join("entry");
    let shared_dir = dir.join("shared");
    fs::create_dir_all(&entry_dir).unwrap();
    fs::create_dir_all(&shared_dir).unwrap();

    let main = entry_dir.join("main.md");
    fs::write(
        &main,
        "---\nname: main\ndescription: Main\nrunvil: 0\nprompts: [worker.md]\n---\n\n## Run\n\n```lua\nreturn execute('worker.md', { text = args.text })\n```\n",
    )
    .unwrap();

    let missing = bin()
        .arg(&main)
        .arg("--check")
        .arg("--error-format")
        .arg("json")
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(2));
    let missing_diag =
        serde_json::from_str::<Value>(&String::from_utf8(missing.stderr).unwrap()).unwrap();
    assert_eq!(missing_diag["code"], json!("prompt.missing_include"));
    assert!(missing_diag["facts"]["searched"].is_string());

    fs::write(
        shared_dir.join("worker.md"),
        "---\nname: worker\ndescription: Worker\nrunvil: 0\n---\n\n## Answer\n\n```lua\nreturn 'Hello ' .. args.text\n```\n",
    )
    .unwrap();

    let ok_check = bin()
        .arg(&main)
        .arg("--include-dir")
        .arg(&shared_dir)
        .arg("--check")
        .output()
        .unwrap();
    assert_eq!(ok_check.status.code(), Some(0));
    assert_eq!(String::from_utf8(ok_check.stdout).unwrap(), "");
    assert_eq!(
        String::from_utf8(ok_check.stderr).unwrap().trim(),
        "ok: main.md (1 included prompt, 4 plugins loaded)"
    );

    let ok_run = bin()
        .arg(&main)
        .arg("--include-dir")
        .arg(&shared_dir)
        .arg("--input")
        .arg("Alphabet Inc.")
        .arg("--offline")
        .output()
        .unwrap();
    assert_eq!(ok_run.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(ok_run.stdout).unwrap(),
        "Hello Alphabet Inc.\n"
    );
    assert_eq!(String::from_utf8(ok_run.stderr).unwrap(), "");

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn supports_stdin_json_atomic_output_and_redacted_trace() {
    let dir = temp_dir("stdin-trace");
    let prompt = dir.join("echo.md");
    fs::write(
        &prompt,
        "---\nname: echo\ndescription: Echo\nrunvil: 0\nargs:\n  type: object\n  properties:\n    company: { type: string }\n    note: { type: string }\n  required: [company, note]\n---\n\n## Run\n\n```lua\nlog('checking ' .. args.note)\nreturn '# ' .. args.company\n```\n",
    )
    .unwrap();

    let trace_path = dir.join("trace.jsonl");
    let output_path = dir.join("report.md");
    let dummy_secret = "sk-live-secret-token-999988887777";

    let mut child = bin()
        .arg(&prompt)
        .arg("--input-file")
        .arg("-")
        .arg("-o")
        .arg(&output_path)
        .arg("--trace")
        .arg(&trace_path)
        .arg("--offline")
        .env("RUNVIL_GATEWAY_API_KEY", dummy_secret)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(
            format!(r#"{{"company":"Alphabet Inc.","note":"Bearer {dummy_secret}"}}"#).as_bytes(),
        )
        .unwrap();

    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(0));
    assert_eq!(String::from_utf8(result.stdout).unwrap(), "");
    let stderr = String::from_utf8(result.stderr).unwrap();
    assert_eq!(stderr, "");
    assert_eq!(fs::read_to_string(&output_path).unwrap(), "# Alphabet Inc.");

    let trace_text = fs::read_to_string(&trace_path).unwrap();
    assert!(!trace_text.contains(dummy_secret), "{trace_text}");
    let records = trace_text
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert!(records.iter().any(|r| r["kind"] == json!("run_start")));
    assert!(records.iter().any(|r| r["kind"] == json!("lua_step")));
    assert_eq!(records.last().unwrap()["kind"], json!("run_end"));
    assert_eq!(
        records.last().unwrap()["payload"]["status"],
        json!("succeeded")
    );

    let stderr_trace = bin()
        .arg(&prompt)
        .arg("--input")
        .arg(r#"{"company":"Acme","note":"plain"}"#)
        .arg("--trace")
        .arg("--offline")
        .output()
        .unwrap();
    assert_eq!(stderr_trace.status.code(), Some(0));
    assert_eq!(String::from_utf8(stderr_trace.stdout).unwrap(), "# Acme\n");
    let stderr_lines = String::from_utf8(stderr_trace.stderr)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(stderr_lines.last().unwrap()["kind"], json!("run_end"));

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn plugin_allowlist_and_plugin_load_failures_enforce_exit_codes() {
    let dir = temp_dir("plugins");
    let empty_plugins = dir.join("empty-plugins");
    fs::create_dir_all(&empty_plugins).unwrap();

    let bash_prompt = dir.join("uses_bash.md");
    fs::write(
        &bash_prompt,
        "---\nname: uses_bash\ndescription: Uses bash\nrunvil: 0\nuses: [bash]\n---\n\n## Run\n\n```lua\nreturn 'ok'\n```\n",
    )
    .unwrap();

    let isolated = bin()
        .arg(&bash_prompt)
        .arg("--plugins-dir")
        .arg(&empty_plugins)
        .arg("--no-default-plugins")
        .arg("--check")
        .arg("--error-format")
        .arg("json")
        .output()
        .unwrap();
    assert_eq!(isolated.status.code(), Some(2));
    let isolated_diag =
        serde_json::from_str::<Value>(&String::from_utf8(isolated.stderr).unwrap()).unwrap();
    assert_eq!(isolated_diag["code"], json!("prompt.requirements_unmet"));
    assert_eq!(
        isolated_diag["facts"]["installed_packs"],
        json!(["runvil/subagents", "runvil/user"])
    );
    assert_eq!(
        isolated_diag["facts"]["searched_plugin_dirs"],
        json!([dir.to_string_lossy(), empty_plugins.to_string_lossy()])
    );

    let bad_plugin = bin()
        .arg(&bash_prompt)
        .arg("--plugin")
        .arg(dir.join("nonexistent.so"))
        .arg("--check")
        .arg("--error-format")
        .arg("json")
        .output()
        .unwrap();
    assert_eq!(bad_plugin.status.code(), Some(5));
    let bad_diag =
        serde_json::from_str::<Value>(&String::from_utf8(bad_plugin.stderr).unwrap()).unwrap();
    assert_eq!(bad_diag["code"], json!("plugin.load_failed"));

    let prompt_dir_plugin = dir.join(format!("broken.{}", env::consts::DLL_EXTENSION));
    fs::write(&prompt_dir_plugin, b"not a shared library").unwrap();
    let discovered_broken = bin()
        .arg(&bash_prompt)
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .arg("--check")
        .arg("--error-format")
        .arg("json")
        .output()
        .unwrap();
    assert_eq!(discovered_broken.status.code(), Some(5));
    let prompt_dir_diag =
        serde_json::from_str::<Value>(&String::from_utf8(discovered_broken.stderr).unwrap())
            .unwrap();
    assert_eq!(prompt_dir_diag["code"], json!("plugin.load_failed"));

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn gateway_auth_failure_exits_with_code_3_and_redacts_key() {
    let dir = temp_dir("gateway");
    let prompt = dir.join("p.md");
    fs::write(
        &prompt,
        "---\nname: p\ndescription: P\nrunvil: 0\n---\n\n## Run\n\n```lua\nreturn 'ok'\n```\n",
    )
    .unwrap();

    let missing_key = bin()
        .arg(&prompt)
        .arg("--gateway-url")
        .arg("https://gateway.example.com/v1")
        .arg("--error-format")
        .arg("json")
        .env_remove("RUNVIL_GATEWAY_API_KEY")
        .output()
        .unwrap();
    assert_eq!(missing_key.status.code(), Some(3));
    let diag =
        serde_json::from_str::<Value>(&String::from_utf8(missing_key.stderr).unwrap()).unwrap();
    assert_eq!(diag["code"], json!("gateway.auth_failed"));

    let dummy_key = "super-secret-cli-key-123456";
    let key_without_url = bin()
        .arg(&prompt)
        .arg("--gateway-key")
        .arg(dummy_key)
        .env_remove("RUNVIL_GATEWAY_URL")
        .env_remove("RUNVIL_GATEWAY_API_KEY")
        .output()
        .unwrap();
    assert_eq!(key_without_url.status.code(), Some(3));
    let stderr = String::from_utf8(key_without_url.stderr).unwrap();
    assert!(!stderr.contains(dummy_key), "{stderr}");

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn timeout_cancels_run_flushes_trace_and_exits_with_code_4() {
    let dir = temp_dir("timeout");
    let prompt = dir.join("slow.md");
    fs::write(
        &prompt,
        "---\nname: slow\ndescription: Sleeps\nrunvil: 0\nuses: [bash]\n---\n\n## Run\n\n```lua\nreturn tools.call('bash/shell', { command = 'sleep 5' })\n```\n",
    )
    .unwrap();
    let trace_path = dir.join("timeout.jsonl");

    let out = bin()
        .arg(&prompt)
        .arg("--offline")
        .arg("--timeout")
        .arg("1")
        .arg("--trace")
        .arg(&trace_path)
        .arg("--error-format")
        .arg("json")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4));
    let diag = serde_json::from_str::<Value>(&String::from_utf8(out.stderr).unwrap()).unwrap();
    assert_eq!(diag["code"], json!("run.timeout"));

    let trace_text = fs::read_to_string(&trace_path).unwrap();
    let records = trace_text
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(records.last().unwrap()["kind"], json!("run_end"));
    assert_eq!(
        records.last().unwrap()["payload"]["status"],
        json!("canceled")
    );

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn end_to_end_pipeline_stop_inspect_edit_and_prefix_replay_with_zero_llm_reexecution() {
    let dir = temp_dir("e2e-replay");
    let journal = dir.join("runs.db");
    let snap1 = dir.join("snap1");
    let snap2 = dir.join("snap2");
    let prompt = dir.join("pipeline.md");

    let initial_prompt = "\
---
name: pipeline
description: Four-step LLM pipeline
runvil: 0
---

## Step1

```lua
local r1 = models.infer('p1')
store.write('stage1.md', r1)
var.r1 = r1
```

## Step2

```lua
local r2 = models.infer('p2:' .. var.r1)
store.write('stage2.md', r2)
var.r2 = r2
```

## Step3

```lua
local r3 = models.infer('p3-old:' .. var.r2)
store.write('stage3.md', r3)
var.r3 = r3
```

## Step4

```lua
local r4 = models.infer('p4:' .. var.r3)
store.write('stage4.md', r4)
return store.read('stage1.md') .. '|' .. store.read('stage2.md') .. '|' .. store.read('stage3.md') .. '|' .. r4
```
";
    fs::write(&prompt, initial_prompt).unwrap();

    let server = MockGateway::start();

    // Phase 1: run through Step3 and pause before Step4, dumping store files.
    let run1 = bin()
        .arg(&prompt)
        .arg("--gateway-url")
        .arg(server.base_url())
        .arg("--journal")
        .arg(&journal)
        .arg("--stop-after")
        .arg("Step3")
        .arg("--dump-store")
        .arg(&snap1)
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .output()
        .unwrap();
    let stderr1 = String::from_utf8(run1.stderr).unwrap();
    assert_eq!(run1.status.code(), Some(0), "{stderr1}");
    assert!(stderr1.contains("paused: run 1"), "{stderr1}");
    assert!(stderr1.contains("Step3"), "{stderr1}");
    assert_eq!(server.chat_count(), 3);
    assert_eq!(
        fs::read_to_string(snap1.join("store/0/stage1.md")).unwrap(),
        "llm-1:p1"
    );
    assert_eq!(
        fs::read_to_string(snap1.join("store/0/stage2.md")).unwrap(),
        "llm-2:p2:llm-1:p1"
    );
    assert_eq!(
        fs::read_to_string(snap1.join("store/0/stage3.md")).unwrap(),
        "llm-3:p3-old:llm-2:p2:llm-1:p1"
    );
    assert!(!snap1.join("store/0/stage4.md").exists());

    // Phase 2: inspect run 1 in JSON mode with timeline, events, effects, and store contents.
    let inspected = bin()
        .arg("inspect")
        .arg("1")
        .arg("--journal")
        .arg(&journal)
        .arg("--events")
        .arg("--effects")
        .arg("--store")
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(inspected.status.code(), Some(0));
    let info =
        serde_json::from_str::<Value>(&String::from_utf8(inspected.stdout).unwrap()).unwrap();
    assert_eq!(info["run"]["status"], json!("paused"));
    assert_eq!(info["stores"]["0"]["stage1.md"]["text"], json!("llm-1:p1"));
    assert!(!info["events"].as_array().unwrap().is_empty());
    assert!(!info["effects"].as_array().unwrap().is_empty());

    // Phase 3: edit Step3 on disk and reset the HTTP server counter.
    let edited_prompt = initial_prompt.replace("p3-old:", "p3-FIXED:");
    fs::write(&prompt, edited_prompt).unwrap();
    server.reset_chat_count();

    // Phase 4: replay run 1 through Step2 (zero LLM calls for Steps 1 & 2) and run edited Step3 + Step4 live.
    let run2 = bin()
        .arg("replay")
        .arg("1")
        .arg("--journal")
        .arg(&journal)
        .arg("--until-after")
        .arg("Step2")
        .arg("--gateway-url")
        .arg(server.base_url())
        .arg("--dump-store")
        .arg(&snap2)
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .output()
        .unwrap();
    let stdout2 = String::from_utf8(run2.stdout).unwrap();
    let stderr2 = String::from_utf8(run2.stderr).unwrap();
    assert_eq!(run2.status.code(), Some(0), "{stderr2}");
    // Only Step3 (edited) and Step4 hit the live mock gateway (2 calls, not 4!).
    assert_eq!(server.chat_count(), 2);
    assert_eq!(
        stdout2.trim(),
        "llm-1:p1|llm-2:p2:llm-1:p1|llm-1:p3-FIXED:llm-2:p2:llm-1:p1|llm-2:p4:llm-1:p3-FIXED:llm-2:p2:llm-1:p1"
    );
    assert_eq!(
        fs::read_to_string(snap2.join("store/0/stage3.md")).unwrap(),
        "llm-1:p3-FIXED:llm-2:p2:llm-1:p1"
    );
    assert!(snap2.join("store/0/stage4.md").exists());

    // Phase 5: list runs in JSON mode.
    let runs = bin()
        .arg("runs")
        .arg("--journal")
        .arg(&journal)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(runs.status.code(), Some(0));
    let listed = serde_json::from_str::<Value>(&String::from_utf8(runs.stdout).unwrap()).unwrap();
    let arr = listed.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["status"], json!("paused"));
    assert_eq!(arr[1]["status"], json!("completed"));
    assert_eq!(arr[1]["parent_run_id"], json!(1));
    assert!(arr[1]["replayed_records"].as_u64().unwrap() > 0);

    server.stop();
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn end_to_end_step_and_continue_loop_across_processes() {
    let dir = temp_dir("e2e-step");
    let journal = dir.join("step.db");
    let snap = dir.join("snap");
    let prompt = dir.join("steps.md");

    fs::write(
        &prompt,
        "---\nname: steps\ndescription: Multi-step offline with bash plugin\nrunvil: 0\nuses: [bash]\n---\n\n\
         ## Step1\n\n```lua\nlocal a = tools.call('bash/shell', { command = 'printf one' })\nstore.write('a.md', a)\nvar.a = a\n```\n\n\
         ## Step2\n\n```lua\nlocal b = tools.call('bash/shell', { command = 'printf two' })\nstore.write('b.md', var.a .. '+' .. b)\nvar.b = store.read('b.md')\n```\n\n\
         ## Step3\n\n```lua\nstore.write('c.md', var.b .. '+three')\nreturn store.read('c.md')\n```\n",
    )
    .unwrap();

    // Run 1: step first section only.
    let s1 = bin()
        .arg("run")
        .arg(&prompt)
        .arg("--offline")
        .arg("--journal")
        .arg(&journal)
        .arg("--step-section")
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .output()
        .unwrap();
    let e1 = String::from_utf8(s1.stderr).unwrap();
    assert_eq!(s1.status.code(), Some(0), "{e1}");
    assert!(e1.contains("paused: run 1"), "{e1}");
    assert!(e1.contains("Step1"), "{e1}");

    // Run 2: step one more section (Step2).
    let s2 = bin()
        .arg("step")
        .arg("1")
        .arg("--offline")
        .arg("--journal")
        .arg(&journal)
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .output()
        .unwrap();
    let e2 = String::from_utf8(s2.stderr).unwrap();
    assert_eq!(s2.status.code(), Some(0), "{e2}");
    assert!(e2.contains("paused: run 2 (parent 1"), "{e2}");
    assert!(e2.contains("Step2"), "{e2}");

    // Run 3: continue to completion and dump store.
    let s3 = bin()
        .arg("continue")
        .arg("2")
        .arg("--offline")
        .arg("--journal")
        .arg(&journal)
        .arg("--dump-store")
        .arg(&snap)
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .output()
        .unwrap();
    let out3 = String::from_utf8(s3.stdout).unwrap();
    let e3 = String::from_utf8(s3.stderr).unwrap();
    assert_eq!(s3.status.code(), Some(0), "{e3}");
    assert!(out3.contains("one"), "{out3}");
    assert!(out3.contains("two"), "{out3}");
    assert!(out3.contains("three"), "{out3}");
    assert!(snap.join("store/0/a.md").exists());
    assert!(snap.join("store/0/b.md").exists());
    assert!(snap.join("store/0/c.md").exists());

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn end_to_end_fanout_task_breakpoint_and_time_travel_inspect() {
    let dir = temp_dir("e2e-fanout");
    let journal = dir.join("fanout.db");
    let prompt = dir.join("fan.md");

    fs::write(
        &prompt,
        "---\nname: fan\ndescription: Fanout breakpoint\nrunvil: 0\n---\n\n\
         ## Main\n\n```lua\nstore.write('before.md', 'ready')\nlocal res = tasks.fanout('../Worker', { 'x', 'y', 'z' })\nreturn tostring(#res)\n```\n\n\
         ## Worker\n\n```lua\nstore.write('item_' .. tostring(sys.index) .. '.md', item)\nreturn item\n```\n",
    )
    .unwrap();

    let paused = bin()
        .arg(&prompt)
        .arg("--offline")
        .arg("--journal")
        .arg(&journal)
        .arg("--stop-before")
        .arg("Worker")
        .arg("--task")
        .arg("0.1")
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .output()
        .unwrap();
    let stderr = String::from_utf8(paused.stderr).unwrap();
    assert_eq!(paused.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains("paused: run 1"), "{stderr}");
    assert!(stderr.contains("0.1"), "{stderr}");

    // Inspect filtered strictly to task 0.1.
    let task_view = bin()
        .arg("inspect")
        .arg("1")
        .arg("--journal")
        .arg(&journal)
        .arg("--task")
        .arg("0.1")
        .arg("--events")
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(task_view.status.code(), Some(0));
    let parsed =
        serde_json::from_str::<Value>(&String::from_utf8(task_view.stdout).unwrap()).unwrap();
    let events = parsed["events"].as_array().unwrap();
    assert!(!events.is_empty());
    assert!(events.iter().all(|ev| ev["task_id"] == json!("0.1")));

    // Time-travel inspect at record 1 (before before.md was written) has empty store.
    let early = bin()
        .arg("inspect")
        .arg("1")
        .arg("--journal")
        .arg(&journal)
        .arg("--at")
        .arg("1")
        .arg("--store")
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(early.status.code(), Some(0));
    let early_json =
        serde_json::from_str::<Value>(&String::from_utf8(early.stdout).unwrap()).unwrap();
    assert!(early_json["stores"].as_object().unwrap().is_empty());

    // Text inspect also succeeds cleanly.
    let text_view = bin()
        .arg("inspect")
        .arg("1")
        .arg("--journal")
        .arg(&journal)
        .output()
        .unwrap();
    assert_eq!(text_view.status.code(), Some(0));
    let text = String::from_utf8(text_view.stdout).unwrap();
    assert!(text.contains("run 1 [paused]"), "{text}");
    assert!(text.contains("before.md"), "{text}");

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn direct_provider_mode_runs_brave_web_search_redacts_key_and_validates_search_rps() {
    let dir = temp_dir("direct-brave-search");
    let prompt = dir.join("search.md");
    let trace_path = dir.join("trace.jsonl");
    let brave_secret = "BSA-direct-secret-brave-token-987654321";
    let gemini_secret = "AIzaSyDirectGeminiTestSecretKey123456";

    fs::write(
        &prompt,
        concat!(
            "---\n",
            "name: search\n",
            "description: Direct provider Brave search and Gemini catalog check\n",
            "runvil: 0\n",
            "uses: [web]\n",
            "models:\n",
            "  default: { min_context: 1000000, thinking: true }\n",
            "---\n\n",
            "## Run\n\n",
            "```lua\n",
            "local cur = models.current()\n",
            "assert(cur.context == 1048576, 'unexpected context: ' .. tostring(cur.context))\n",
            "assert(cur.max_output == 65536, 'unexpected max_output: ' .. tostring(cur.max_output))\n",
            "assert(cur.thinking == true, 'expected thinking=true')\n",
            "log('note: ' .. args.text)\n",
            "local raw = tools.call('web/search', { query = 'rust lua', count = 3 })\n",
            "local data = json.decode(raw)\n",
            "local hit = data.results[1]\n",
            "return data.query .. '|' .. hit.title .. '|' .. hit.url .. '|' .. hit.site_name .. '|' .. hit.extra_snippets[1]\n",
            "```\n",
        ),
    )
    .unwrap();

    let brave_server = MockBraveServer::start();

    let out = bin()
        .arg(&prompt)
        .arg("--model")
        .arg("gemini/gemini-2.5-pro")
        .arg("--brave-key")
        .arg(brave_secret)
        .arg("--search-rps")
        .arg("10")
        .arg("--input")
        .arg(format!("token={brave_secret}"))
        .arg("--trace")
        .arg(&trace_path)
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .env("GEMINI_API_KEY", gemini_secret)
        .env("BRAVE_API_KEY", "BSA-env-fallback-should-be-overridden")
        .env("BRAVE_SEARCH_BASE_URL", brave_server.base_url())
        .env_remove("RUNVIL_GATEWAY_URL")
        .env_remove("RUNVIL_GATEWAY_API_KEY")
        .output()
        .unwrap();

    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert_eq!(
        stdout,
        "rust lua|Rust & Lua|https://docs.example.com/guide?keep=1|Example Docs|Fast embeddable scripting\n"
    );

    let (seen_path, seen_token) = brave_server.last_request();
    assert!(seen_path.starts_with("/res/v1/web/search?"), "{seen_path}");
    assert!(seen_path.contains("q=rust+lua"), "{seen_path}");
    assert_eq!(seen_token, brave_secret);

    let trace_text = fs::read_to_string(&trace_path).unwrap();
    assert!(!trace_text.contains(brave_secret), "{trace_text}");
    assert!(!trace_text.contains(gemini_secret), "{trace_text}");

    // Without --brave-key or BRAVE_API_KEY, direct provider mode reports no web search.
    let no_key = bin()
        .arg(&prompt)
        .arg("--model")
        .arg("gemini/gemini-2.5-pro")
        .arg("--input")
        .arg("plain")
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .env("GEMINI_API_KEY", gemini_secret)
        .env_remove("BRAVE_API_KEY")
        .env_remove("RUNVIL_GATEWAY_URL")
        .env_remove("RUNVIL_GATEWAY_API_KEY")
        .output()
        .unwrap();
    assert_eq!(no_key.status.code(), Some(1));
    let no_key_err = String::from_utf8(no_key.stderr).unwrap();
    assert!(
        no_key_err.contains("web_search: the host offers no web search right now"),
        "{no_key_err}"
    );

    // Invalid --search-rps and RUNVIL_SEARCH_RPS fail cleanly with exit code 2.
    let bad_cli_rps = bin()
        .arg(&prompt)
        .arg("--search-rps")
        .arg("0")
        .arg("--error-format")
        .arg("json")
        .output()
        .unwrap();
    assert_eq!(bad_cli_rps.status.code(), Some(2));
    let bad_cli_diag =
        serde_json::from_str::<Value>(&String::from_utf8(bad_cli_rps.stderr).unwrap()).unwrap();
    assert_eq!(bad_cli_diag["code"], json!("cli.usage"));

    let bad_env_rps = bin()
        .arg(&prompt)
        .arg("--offline")
        .arg("--error-format")
        .arg("json")
        .env("RUNVIL_SEARCH_RPS", "abc")
        .output()
        .unwrap();
    assert_eq!(bad_env_rps.status.code(), Some(2));
    let bad_env_diag =
        serde_json::from_str::<Value>(&String::from_utf8(bad_env_rps.stderr).unwrap()).unwrap();
    assert_eq!(bad_env_diag["code"], json!("cli.invalid_env"));

    brave_server.stop();
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn keyless_loopback_gateway_supports_web_search_in_models_loop() {
    let dir = temp_dir("keyless-gateway-search");
    let prompt = dir.join("loop_search.md");
    fs::write(
        &prompt,
        "---\n\
         name: loop_search\n\
         description: Keyless loopback Gateway web_search inside models.loop\n\
         runvil: 0\n\
         uses: [web]\n\
         ---\n\n\
         ## Research\n\n\
         ```lua\n\
         tools.offer('web/search')\n\
         messages:user('need-web-search:runvil')\n\
         models.loop()\n\
         return messages[#messages].content\n\
         ```\n",
    )
    .unwrap();

    let server = MockGateway::start();
    let out = bin()
        .arg(&prompt)
        .arg("--gateway-url")
        .arg(server.base_url())
        .arg("--search-rps")
        .arg("20")
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .env_remove("RUNVIL_GATEWAY_API_KEY")
        .env_remove("BRAVE_API_KEY")
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert_eq!(
        stdout,
        "summary:https://runvil.dev/docs:Loopback Gateway Result\n"
    );
    assert_eq!(server.chat_count(), 2);
    assert_eq!(server.search_count(), 1);

    server.stop();
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn diverged_replay_marks_child_failed_and_allows_immediate_subsequent_run() {
    let dir = temp_dir("diverged-replay");
    let journal = dir.join("runs.db");
    let prompt = dir.join("pipe.md");

    fs::write(
        &prompt,
        "---\nname: pipe\ndescription: Two-step pipeline\nrunvil: 0\n---\n\n\
         ## Step1\n\n```lua\nstore.write('s1.md', 'orig-1')\n```\n\n\
         ## Step2\n\n```lua\nstore.write('s2.md', 'orig-2')\nreturn store.read('s1.md') .. '+' .. store.read('s2.md')\n```\n",
    )
    .unwrap();

    let run1 = bin()
        .arg(&prompt)
        .arg("--offline")
        .arg("--journal")
        .arg(&journal)
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .output()
        .unwrap();
    let stderr1 = String::from_utf8(run1.stderr).unwrap();
    assert_eq!(run1.status.code(), Some(0), "{stderr1}");
    assert_eq!(String::from_utf8(run1.stdout).unwrap(), "orig-1+orig-2\n");
    assert!(stderr1.contains("recorded: run 1"), "{stderr1}");

    // Edit Step1 before the --until-after Step1 cutoff so replay diverges.
    fs::write(
        &prompt,
        "---\nname: pipe\ndescription: Two-step pipeline\nrunvil: 0\n---\n\n\
         ## Step1\n\n```lua\nstore.write('s1.md', 'edited-1')\n```\n\n\
         ## Step2\n\n```lua\nstore.write('s2.md', 'orig-2')\nreturn store.read('s1.md') .. '+' .. store.read('s2.md')\n```\n",
    )
    .unwrap();

    let diverged = bin()
        .arg("replay")
        .arg("1")
        .arg("--until-after")
        .arg("Step1")
        .arg("--offline")
        .arg("--journal")
        .arg(&journal)
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .output()
        .unwrap();
    let div_stderr = String::from_utf8(diverged.stderr).unwrap();
    assert_eq!(diverged.status.code(), Some(1), "{div_stderr}");
    assert!(
        div_stderr.contains("replay diverged at record"),
        "{div_stderr}"
    );

    let runs_after_div = bin()
        .arg("runs")
        .arg("--journal")
        .arg(&journal)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(runs_after_div.status.code(), Some(0));
    let listed =
        serde_json::from_str::<Value>(&String::from_utf8(runs_after_div.stdout).unwrap()).unwrap();
    let arr = listed.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["run_id"], json!(1));
    assert_eq!(arr[0]["status"], json!("completed"));
    assert_eq!(arr[1]["run_id"], json!(2));
    assert_eq!(arr[1]["parent_run_id"], json!(1));
    assert_eq!(arr[1]["status"], json!("failed"));
    assert!(arr[1]["ended_at_ms"].is_i64());
    assert!(
        arr[1]["result"]
            .as_str()
            .unwrap()
            .contains("replay diverged"),
        "{}",
        arr[1]
    );

    // An immediate fresh `run` on the same `--journal` succeeds cleanly.
    let run3 = bin()
        .arg(&prompt)
        .arg("--offline")
        .arg("--journal")
        .arg(&journal)
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .output()
        .unwrap();
    let stderr3 = String::from_utf8(run3.stderr).unwrap();
    assert_eq!(run3.status.code(), Some(0), "{stderr3}");
    assert_eq!(String::from_utf8(run3.stdout).unwrap(), "edited-1+orig-2\n");
    assert!(!stderr3.contains("warning:"), "{stderr3}");
    assert!(stderr3.contains("recorded: run 3"), "{stderr3}");

    let runs_final = bin()
        .arg("runs")
        .arg("--journal")
        .arg(&journal)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(runs_final.status.code(), Some(0));
    let final_arr = serde_json::from_str::<Value>(&String::from_utf8(runs_final.stdout).unwrap())
        .unwrap()
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(final_arr.len(), 3);
    assert_eq!(final_arr[2]["run_id"], json!(3));
    assert_eq!(final_arr[2]["status"], json!("completed"));

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn stale_unfinished_run_and_forced_timeout_keep_journal_ready_while_live_lock_surfaces_in_use() {
    let dir = temp_dir("journal-self-heal");
    let journal = dir.join("heal.db");
    let ok_prompt = dir.join("ok.md");
    let slow_prompt = dir.join("slow.md");

    fs::write(
        &ok_prompt,
        "---\nname: ok\ndescription: Quick offline prompt\nrunvil: 0\n---\n\n## Run\n\n```lua\nreturn 'recovered-ok'\n```\n",
    )
    .unwrap();
    fs::write(
        &slow_prompt,
        "---\nname: slow\ndescription: Forced timeout prompt\nrunvil: 0\nuses: [bash]\n---\n\n## Run\n\n```lua\nreturn tools.call('bash/shell', { command = 'sleep 5' })\n```\n",
    )
    .unwrap();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let opened = Journal::open(&journal).await.unwrap();
        let session = opened.start(Launch {
            prompt: String::from("park.md"),
            args: String::from("{}"),
            model: None,
        });
        let finder: Arc<dyn runvil::PromptFinder> = Arc::new(|_: &str| {
            Ok(String::from(
                "---\nname: park\ndescription: Park\nrunvil: 0\n---\n\n## Wait\n\n```lua\nreturn tasks.receive()\n```\n",
            ))
        });
        let setup = session
            .setup(Arc::new(OfflineBroker), Arc::new(TokioTimer))
            .unwrap();
        let host = Host::builder(finder).build();
        let parsed = host.parse("park.md").unwrap();
        let harness = Harness::new(host, parsed, setup);
        session.bind_control(harness.control()).unwrap();
        let mut run_future = Box::pin(harness.run());

        tokio::select! {
            _ = &mut run_future => panic!("parked prompt should stay parked on tasks.receive()"),
            () = async {
                while session.run_id().is_none() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            } => {}
        }

        // Active live session still holds `<journal>-lck`, so concurrent `run` surfaces `journal.in_use`.
        let contended = bin()
            .arg(&ok_prompt)
            .arg("--offline")
            .arg("--journal")
            .arg(&journal)
            .arg("--no-user-plugins")
            .arg("--no-system-plugins")
            .arg("--error-format")
            .arg("json")
            .output()
            .unwrap();
        assert_eq!(contended.status.code(), Some(1));
        let contended_diag =
            serde_json::from_str::<Value>(&String::from_utf8(contended.stderr).unwrap()).unwrap();
        assert_eq!(contended_diag["code"], json!("journal.in_use"));
        assert!(
            contended_diag["message"]
                .as_str()
                .unwrap()
                .contains("another session writes to this journal"),
            "{contended_diag}"
        );

        // Dropping `run_future` releases `<journal>-lck` while keeping run 1 in `running` state.
        drop(run_future);
    });
    drop(rt);

    let stale_runs = bin()
        .arg("runs")
        .arg("--journal")
        .arg(&journal)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(stale_runs.status.code(), Some(0));
    let stale_arr = serde_json::from_str::<Value>(&String::from_utf8(stale_runs.stdout).unwrap())
        .unwrap()
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(stale_arr.len(), 1);
    assert_eq!(stale_arr[0]["status"], json!("running"));

    // Next `run` abandons stale run 1 with a stderr warning and records run 2 cleanly.
    let healed = bin()
        .arg(&ok_prompt)
        .arg("--offline")
        .arg("--journal")
        .arg(&journal)
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .output()
        .unwrap();
    let healed_err = String::from_utf8(healed.stderr).unwrap();
    assert_eq!(healed.status.code(), Some(0), "{healed_err}");
    assert_eq!(String::from_utf8(healed.stdout).unwrap(), "recovered-ok\n");
    assert!(
        healed_err
            .contains("warning: abandoned unfinished run 1 from a prior interrupted invocation"),
        "{healed_err}"
    );
    assert!(healed_err.contains("recorded: run 2"), "{healed_err}");

    // Forced `--timeout` on `--journal` marks run 3 ended so run 4 starts cleanly.
    let timed_out = bin()
        .arg(&slow_prompt)
        .arg("--offline")
        .arg("--timeout")
        .arg("1")
        .arg("--journal")
        .arg(&journal)
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .arg("--error-format")
        .arg("json")
        .output()
        .unwrap();
    assert_eq!(timed_out.status.code(), Some(4));
    let timeout_diag =
        serde_json::from_str::<Value>(&String::from_utf8(timed_out.stderr).unwrap()).unwrap();
    assert_eq!(timeout_diag["code"], json!("run.timeout"));

    let run4 = bin()
        .arg(&ok_prompt)
        .arg("--offline")
        .arg("--journal")
        .arg(&journal)
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .output()
        .unwrap();
    let run4_err = String::from_utf8(run4.stderr).unwrap();
    assert_eq!(run4.status.code(), Some(0), "{run4_err}");
    assert!(!run4_err.contains("warning:"), "{run4_err}");
    assert!(run4_err.contains("recorded: run 4"), "{run4_err}");

    let final_runs = bin()
        .arg("runs")
        .arg("--journal")
        .arg(&journal)
        .arg("--json")
        .output()
        .unwrap();
    let final_arr = serde_json::from_str::<Value>(&String::from_utf8(final_runs.stdout).unwrap())
        .unwrap()
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(final_arr.len(), 4);
    assert_eq!(final_arr[0]["status"], json!("failed"));
    assert_eq!(final_arr[1]["status"], json!("completed"));
    assert!(matches!(
        final_arr[2]["status"].as_str(),
        Some("failed" | "canceled")
    ));
    assert!(final_arr[2]["ended_at_ms"].is_i64());
    assert_eq!(final_arr[3]["status"], json!("completed"));

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn offline_prompt_uses_urls_canonical_and_dedup() {
    let dir = temp_dir("urls-canonical-dedup");
    let prompt = dir.join("urls_ops.md");

    fs::write(
        &prompt,
        concat!(
            "---\n",
            "name: urls_ops\n",
            "description: Exercise urls.canonical and urls.dedup in offline mode\n",
            "runvil: 0\n",
            "uses: [urls]\n",
            "---\n\n",
            "## Run\n\n",
            "```lua\n",
            "local c1 = assert(urls.canonical('HTTPS://ExAmPlE.com:443/a/b/../c?utm_source=news&fbclid=1&keep=yes&mc_eid=9#frag'))\n",
            "assert(c1 == 'https://example.com/a/c?keep=yes', c1)\n",
            "local c2 = assert(urls.canonical('http://EXAMPLE.COM:80#top'))\n",
            "assert(c2 == 'http://example.com/', c2)\n",
            "local bad, bad_err = urls.canonical('http://[::1')\n",
            "assert(bad == nil and type(bad_err) == 'string')\n",
            "\n",
            "local d1 = assert(urls.dedup({\n",
            "  'https://Example.com',\n",
            "  'https://example.com:443/?utm_medium=cpc&srsltid=2#sec',\n",
            "  'https://example.com/docs?id=1&gclid=abc',\n",
            "  'http://example.com:8080/docs?id=1',\n",
            "}))\n",
            "local d2 = assert(urls.dedup({\n",
            "  'https://Example.com/#a',\n",
            "  'https://example.com/#a',\n",
            "  'https://example.com/#b',\n",
            "}, false))\n",
            "local d3 = assert(urls.dedup({\n",
            "  'https://example.com',\n",
            "  'http://[::1',\n",
            "  'https://EXAMPLE.com/',\n",
            "}, { canonicalize = true, drop_invalid = true }))\n",
            "local d_bad, d_err = urls.dedup({ 'https://example.com', 'http://[::1' }, { canonicalize = true, drop_invalid = false })\n",
            "assert(d_bad == nil and d_err:find('index 2', 1, true) ~= nil, tostring(d_err))\n",
            "assert(urls.is_public_web('https://www.sec.gov/Archives/edgar') == true)\n",
            "assert(urls.is_public_web('http://169.254.169.254/latest/meta-data/') == false)\n",
            "assert(urls.is_public_web('https://0177.0.0.1/') == false)\n",
            "assert(urls.is_public_web('https://intranet.local/') == false)\n",
            "local d4 = assert(urls.dedup({\n",
            "  'https://www.sec.gov/edgar?utm_source=x#top',\n",
            "  'http://127.0.0.1:8080/admin',\n",
            "  'https://intranet.local/secret',\n",
            "  'https://WWW.SEC.GOV:443/edgar',\n",
            "}, { canonicalize = true, public_only = true, drop_invalid = true }))\n",
            "assert(#d4 == 1 and d4[1] == 'https://www.sec.gov/edgar', table.concat(d4, ','))\n",
            "return table.concat(d1, ',') .. '|' .. table.concat(d2, ',') .. '|' .. table.concat(d3, ',')\n",
            "```\n",
        ),
    )
    .unwrap();

    let out = bin()
        .arg(&prompt)
        .arg("--offline")
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert_eq!(stderr, "");
    assert_eq!(
        stdout,
        "https://example.com/,https://example.com/docs?id=1,http://example.com:8080/docs?id=1|https://example.com/#a,https://example.com/#b|https://example.com/\n"
    );

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn shipped_briefer_prompt_passes_static_check() {
    let prompt = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("prompts")
        .join("briefer.md");
    let out = bin()
        .arg(&prompt)
        .arg("--check")
        .arg("--input")
        .arg("Bloomberg LP")
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .output()
        .unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(0), "{stderr}");
}

#[test]
fn inspect_usage_top_diff_effects_metrics_and_recorded_footer_end_to_end() {
    let dir = temp_dir("inspect-usage-diff");
    let journal = dir.join("usage.db");
    let prompt = dir.join("fan_eval.md");

    let prompt_v1 = "\
---
name: fan_eval
description: Fanout plus synthesis with deterministic token usage
runvil: 0
uses: [urls]
---

## Gather

```lua
local _ = urls.canonical('https://example.com/path')
local res = tasks.fanout('../Worker', {
  'usage:2000:500:300:100:arm-a',
  'usage:5000:1000:900:600:arm-b',
  'usage:3000:2500:200:50:arm-c',
})
local parts = {}
for i, r in ipairs(res) do
  parts[i] = r.text
end
var.gathered = table.concat(parts, '|')
```

## Synthesis

```lua
return models.infer('usage:8000:0:1600:1000:synth-v1')
```

## Worker

```lua
return models.infer(item)
```
";
    fs::write(&prompt, prompt_v1).unwrap();

    let server = MockGateway::start();

    // Run 1: 3 Worker arms + 1 Synthesis = 4 calls.
    // Prompt: 2000 + 5000 + 3000 + 8000 = 18,000
    // Cached: 500 + 1000 + 2500 + 0 = 4,000 (22.2%)
    // Uncached: 1500 + 4000 + 500 + 8000 = 14,000
    // Out: 300 + 900 + 200 + 1600 = 3,000
    // Reasoning: 100 + 600 + 50 + 1000 = 1,750
    let run1 = bin()
        .arg(&prompt)
        .arg("--gateway-url")
        .arg(server.base_url())
        .arg("--journal")
        .arg(&journal)
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .env_remove("RUNVIL_GATEWAY_API_KEY")
        .output()
        .unwrap();
    let stderr1 = String::from_utf8(run1.stderr).unwrap();
    assert_eq!(run1.status.code(), Some(0), "{stderr1}");
    assert!(
        stderr1.contains(
            "recorded: run 1 (4 calls, 14,000 uncached + 4,000 cached in [22.2%], 3,000 out [1,750 reasoning],"
        ),
        "{stderr1}"
    );

    // Default `inspect 1` shows usage header + usage table + sections + files.
    let default_inspect = bin()
        .arg("inspect")
        .arg("1")
        .arg("--journal")
        .arg(&journal)
        .output()
        .unwrap();
    assert_eq!(default_inspect.status.code(), Some(0));
    let def_text = String::from_utf8(default_inspect.stdout).unwrap();
    assert!(def_text.contains("usage: 4 calls"), "{def_text}");
    assert!(def_text.contains("SECTION"), "{def_text}");
    assert!(def_text.contains("Worker"), "{def_text}");
    assert!(def_text.contains("Synthesis"), "{def_text}");
    assert!(def_text.contains("TOTAL"), "{def_text}");
    assert!(def_text.contains("sections:"), "{def_text}");

    // Focused `inspect 1 --usage --top 2` omits `sections:` / `files:` and ranks top 2 calls:
    // #1: Synthesis (8000 + 1600 = 9600), #2: arm-b (4000 + 900 = 4900).
    let usage_top = bin()
        .arg("inspect")
        .arg("1")
        .arg("--journal")
        .arg(&journal)
        .arg("--usage")
        .arg("--top")
        .arg("2")
        .output()
        .unwrap();
    assert_eq!(usage_top.status.code(), Some(0));
    let top_text = String::from_utf8(usage_top.stdout).unwrap();
    assert!(
        top_text.contains("top calls (top 2 of 4 by uncached_in + out):"),
        "{top_text}"
    );
    assert!(!top_text.contains("\nsections:"), "{top_text}");
    let (_, top_block) = top_text
        .split_once("top calls (top 2 of 4 by uncached_in + out):")
        .expect("top calls header present");
    let synth_pos = top_block.find("Synthesis").expect("Synthesis in top block");
    let worker_pos = top_block.find("0.1").expect("arm 0.1 in top block");
    assert!(synth_pos < worker_pos, "{top_text}");

    // `inspect 1 --effects --json` and text both include stored `metrics` (`usage` and `client`).
    let effects_json_out = bin()
        .arg("inspect")
        .arg("1")
        .arg("--journal")
        .arg(&journal)
        .arg("--effects")
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(effects_json_out.status.code(), Some(0));
    let eff_doc =
        serde_json::from_str::<Value>(&String::from_utf8(effects_json_out.stdout).unwrap())
            .unwrap();
    let chat_answers = eff_doc["effects"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == json!("answer") && e["payload"].get("Chat").is_some())
        .collect::<Vec<_>>();
    assert_eq!(chat_answers.len(), 4);
    for ans in &chat_answers {
        assert!(ans["metrics"]["usage"]["prompt_tokens"].as_u64().unwrap() > 0);
        assert!(ans["metrics"]["client"]["e2e_ms"].is_f64());
    }

    let effects_text_out = bin()
        .arg("inspect")
        .arg("1")
        .arg("--journal")
        .arg(&journal)
        .arg("--effects")
        .output()
        .unwrap();
    let eff_text = String::from_utf8(effects_text_out.stdout).unwrap();
    assert!(eff_text.contains("uncached_in=8,000"), "{eff_text}");
    assert!(eff_text.contains("reasoning=1,000"), "{eff_text}");

    // Edit Synthesis to cut uncached prompt tokens and add cached hit, then replay after Gather!
    let prompt_v2 = prompt_v1.replace(
        "usage:8000:0:1600:1000:synth-v1",
        "usage:6000:5000:600:250:synth-v2",
    );
    fs::write(&prompt, prompt_v2).unwrap();
    server.reset_chat_count();

    let run2 = bin()
        .arg("replay")
        .arg("1")
        .arg("--until-after")
        .arg("Gather")
        .arg("--gateway-url")
        .arg(server.base_url())
        .arg("--journal")
        .arg(&journal)
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .env_remove("RUNVIL_GATEWAY_API_KEY")
        .output()
        .unwrap();
    let stderr2 = String::from_utf8(run2.stderr).unwrap();
    assert_eq!(run2.status.code(), Some(0), "{stderr2}");
    assert_eq!(server.chat_count(), 1);
    // Run 2 totals:
    // Uncached: 1500 + 4000 + 500 + 1000 = 7,000 (delta vs Run 1: -7,000 (-50.0%))
    // Cached: 500 + 1000 + 2500 + 5000 = 9,000 (delta vs Run 1: +5,000 (+125.0%))
    // Out: 300 + 900 + 200 + 600 = 2,000 (delta vs Run 1: -1,000 (-33.3%))
    // Reasoning: 100 + 600 + 50 + 250 = 1,000 (delta vs Run 1: -750 (-42.9%))
    assert!(
        stderr2.contains(
            "recorded: run 2 (4 calls, 7,000 uncached + 9,000 cached in [56.2%], 2,000 out [1,000 reasoning],"
        ),
        "{stderr2}"
    );

    // `inspect 2 --usage --diff 1` text mode
    let diff_text_out = bin()
        .arg("inspect")
        .arg("2")
        .arg("--journal")
        .arg(&journal)
        .arg("--usage")
        .arg("--diff")
        .arg("1")
        .output()
        .unwrap();
    assert_eq!(diff_text_out.status.code(), Some(0));
    let diff_text = String::from_utf8(diff_text_out.stdout).unwrap();
    assert!(diff_text.contains("3 replayed, 1 live"), "{diff_text}");
    assert!(diff_text.contains("diff vs run 1:"), "{diff_text}");
    assert!(diff_text.contains("-7,000 (-50.0%)"), "{diff_text}");
    assert!(diff_text.contains("+5,000 (+125.0%)"), "{diff_text}");
    assert!(diff_text.contains("-1,000 (-33.3%)"), "{diff_text}");

    // `inspect 2 --usage --top 2 --diff 1 --json` structured JSON mode
    let diff_json_out = bin()
        .arg("inspect")
        .arg("2")
        .arg("--journal")
        .arg(&journal)
        .arg("--usage")
        .arg("--top")
        .arg("2")
        .arg("--diff")
        .arg("1")
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(diff_json_out.status.code(), Some(0));
    let jdoc =
        serde_json::from_str::<Value>(&String::from_utf8(diff_json_out.stdout).unwrap()).unwrap();
    assert_eq!(jdoc["usage"]["replayed_calls"], json!(3));
    assert_eq!(jdoc["usage"]["live_calls"], json!(1));
    assert_eq!(
        jdoc["usage"]["totals"]["uncached_prompt_tokens"],
        json!(7000)
    );
    assert_eq!(jdoc["usage"]["totals"]["cached_tokens"], json!(9000));
    assert_eq!(jdoc["usage"]["calls"].as_array().unwrap().len(), 4);
    assert_eq!(jdoc["usage"]["top_calls"].as_array().unwrap().len(), 2);
    assert_eq!(jdoc["diff"]["base_run_id"], json!(1));
    assert_eq!(
        jdoc["diff"]["totals"]["uncached_prompt_tokens_delta"],
        json!(-7000)
    );
    assert_eq!(jdoc["diff"]["totals"]["cached_tokens_delta"], json!(5000));
    assert_eq!(
        jdoc["diff"]["totals"]["completion_tokens_delta"],
        json!(-1000)
    );

    // Invalid `--top 0` exits with code 2 and `cli.usage`.
    let bad_top = bin()
        .arg("inspect")
        .arg("1")
        .arg("--journal")
        .arg(&journal)
        .arg("--top")
        .arg("0")
        .arg("--error-format")
        .arg("json")
        .output()
        .unwrap();
    assert_eq!(bad_top.status.code(), Some(2));
    let bad_diag =
        serde_json::from_str::<Value>(&String::from_utf8(bad_top.stderr).unwrap()).unwrap();
    assert_eq!(bad_diag["code"], json!("cli.usage"));

    server.stop();
    fs::remove_dir_all(dir).unwrap();
}

struct MockBraveServer {
    addr: std::net::SocketAddr,
    last: Arc<Mutex<(String, String)>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockBraveServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let last = Arc::new(Mutex::new((String::new(), String::new())));
        let stop = Arc::new(AtomicBool::new(false));

        let last_bg = Arc::clone(&last);
        let stop_bg = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            for stream in listener.incoming() {
                if stop_bg.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(stream) = stream {
                    handle_mock_brave_http(stream, &last_bg);
                }
            }
        });

        Self {
            addr,
            last,
            stop,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}/res/v1", self.addr)
    }

    fn last_request(&self) -> (String, String) {
        self.last.lock().unwrap().clone()
    }

    fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_http_request(stream: &mut TcpStream) -> Option<(String, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };

    let header_str = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let content_length = header_str
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);

    while buf.len() < header_end + content_length {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body_end = buf.len().min(header_end + content_length);
    Some((header_str, buf[header_end..body_end].to_vec()))
}

fn handle_mock_brave_http(mut stream: TcpStream, last: &Mutex<(String, String)>) {
    let Some((header_str, _)) = read_http_request(&mut stream) else {
        return;
    };
    let first_line = header_str.lines().next().unwrap_or("");
    let path = first_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("")
        .to_owned();
    let token = header_str
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("x-subscription-token")
                .then(|| v.trim().to_owned())
        })
        .unwrap_or_default();
    *last.lock().unwrap() = (path.clone(), token);

    if first_line.starts_with("GET /res/v1/web/search") {
        let json_body = json!({
            "web": {
                "results": [{
                    "title": "<b>Rust</b> &amp; Lua",
                    "url": "https://docs.example.com/guide?utm_source=ads&fbclid=999&keep=1",
                    "description": "Clean <i>description</i>",
                    "age": "2 days ago",
                    "profile": { "name": "Example Docs" },
                    "extra_snippets": ["Fast <em>embeddable</em> scripting"]
                }]
            }
        })
        .to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            json_body.len(),
            json_body
        );
        let _ = stream.write_all(resp.as_bytes());
        return;
    }

    let _ = stream
        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
}

struct MockGateway {
    addr: std::net::SocketAddr,
    chats: Arc<AtomicUsize>,
    searches: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockGateway {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let chats = Arc::new(AtomicUsize::new(0));
        let searches = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let chats_bg = Arc::clone(&chats);
        let searches_bg = Arc::clone(&searches);
        let stop_bg = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            for stream in listener.incoming() {
                if stop_bg.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(stream) = stream {
                    handle_mock_http(stream, &chats_bg, &searches_bg);
                }
            }
        });

        Self {
            addr,
            chats,
            searches,
            stop,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}/v1", self.addr)
    }

    fn chat_count(&self) -> usize {
        self.chats.load(Ordering::SeqCst)
    }

    fn search_count(&self) -> usize {
        self.searches.load(Ordering::SeqCst)
    }

    fn reset_chat_count(&self) {
        self.chats.store(0, Ordering::SeqCst);
    }

    fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_mock_http(mut stream: TcpStream, chats: &AtomicUsize, searches: &AtomicUsize) {
    let Some((header_str, body)) = read_http_request(&mut stream) else {
        return;
    };
    let first_line = header_str.lines().next().unwrap_or("");

    if first_line.starts_with("GET /v1/models") {
        let json_body = json!({
            "object": "list",
            "data": [{
                "id": "mock-model",
                "object": "model",
                "kind": "chat",
                "description": "Mock model",
                "context": 32768,
                "thinking": "never"
            }]
        })
        .to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            json_body.len(),
            json_body
        );
        let _ = stream.write_all(resp.as_bytes());
        return;
    }

    if first_line.starts_with("POST /v1/tools/web_search") {
        searches.fetch_add(1, Ordering::SeqCst);
        let req_json = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
        let query = req_json["query"].as_str().unwrap_or("unknown");
        let json_body = json!({
            "query": query,
            "results": [{
                "title": "Loopback Gateway Result",
                "url": "https://runvil.dev/docs",
                "description": "Keyless loopback search hit"
            }]
        })
        .to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            json_body.len(),
            json_body
        );
        let _ = stream.write_all(resp.as_bytes());
        return;
    }

    if first_line.starts_with("POST /v1/chat/completions") {
        let call_num = chats.fetch_add(1, Ordering::SeqCst) + 1;
        let req_json = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
        let last_msg = req_json["messages"].as_array().and_then(|msgs| msgs.last());
        let last_role = last_msg.and_then(|m| m["role"].as_str()).unwrap_or("");
        let last_text = last_msg.and_then(|m| m["content"].as_str()).unwrap_or("");

        if last_role == "user"
            && let Some(query) = last_text.strip_prefix("need-web-search:")
        {
            let args_json = json!({ "query": query }).to_string();
            let chunk1 = json!({
                "model": "mock-model",
                "choices": [{
                    "index": 0,
                    "delta": {
                        "tool_calls": [{
                            "index": 0,
                            "id": "call_ws_1",
                            "type": "function",
                            "function": {
                                "name": "web_search",
                                "arguments": args_json
                            }
                        }]
                    },
                    "finish_reason": null
                }]
            });
            let chunk2 = json!({
                "model": "mock-model",
                "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }]
            });
            let sse = format!("data: {chunk1}\n\ndata: {chunk2}\n\ndata: [DONE]\n\n");
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            let _ = stream.write_all(resp.as_bytes());
            return;
        }

        let (reply, usage_val) = if last_role == "tool" {
            let tool_json = serde_json::from_str::<Value>(last_text).unwrap_or(Value::Null);
            let hit = &tool_json["results"][0];
            let text = format!(
                "summary:{}:{}",
                hit["url"].as_str().unwrap_or(""),
                hit["title"].as_str().unwrap_or("")
            );
            (
                text,
                json!({
                    "prompt_tokens": 120,
                    "completion_tokens": 30,
                    "total_tokens": 150
                }),
            )
        } else if let Some(rest) = last_text.strip_prefix("usage:") {
            let parts = rest.splitn(5, ':').collect::<Vec<_>>();
            if parts.len() == 5 {
                let prompt_tok = parts[0].parse::<u32>().unwrap_or(100);
                let cached_tok = parts[1].parse::<u32>().unwrap_or(0);
                let comp_tok = parts[2].parse::<u32>().unwrap_or(20);
                let reas_tok = parts[3].parse::<u32>().unwrap_or(0);
                let tag = parts[4];
                let mut u = json!({
                    "prompt_tokens": prompt_tok,
                    "completion_tokens": comp_tok,
                    "total_tokens": prompt_tok + comp_tok,
                });
                if cached_tok > 0 {
                    u["prompt_tokens_details"] = json!({ "cached_tokens": cached_tok });
                }
                if reas_tok > 0 {
                    u["completion_tokens_details"] = json!({ "reasoning_tokens": reas_tok });
                }
                (format!("llm-{call_num}:{tag}"), u)
            } else {
                (
                    format!("llm-{call_num}:{last_text}"),
                    json!({ "prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120 }),
                )
            }
        } else {
            (
                format!("llm-{call_num}:{last_text}"),
                json!({ "prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120 }),
            )
        };
        let chunk1 = json!({
            "model": "mock-model",
            "choices": [{ "index": 0, "delta": { "content": reply }, "finish_reason": null }]
        });
        let chunk2 = json!({
            "model": "mock-model",
            "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }],
            "usage": usage_val
        });
        let sse = format!("data: {chunk1}\n\ndata: {chunk2}\n\ndata: [DONE]\n\n");
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            sse.len(),
            sse
        );
        let _ = stream.write_all(resp.as_bytes());
        return;
    }

    let _ = stream
        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
}

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_runvil-agent"))
}

fn temp_dir(label: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "runvil-agent-cli-{label}-{}-{id}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}
