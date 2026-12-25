//! The CLI and headless views must read only the standalone recording.

use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use agent_host::{InspectKind, InspectQuery, Redactor, inspect_run_json, list_runs_json};
use runvil::harness::{Record, RecordKind, RunId};
use runvil_client::{
    Block, BlockKind, CallMetrics, InferenceResponse, Message, Role, StopReason, Usage,
    gateway_protocol,
};
use runvil_journal::{Journal, StoredRecord};
use serde_json::{Value, json};
use tempfile::TempDir;

#[expect(
    dead_code,
    clippy::unwrap_used,
    reason = "only the loopback server from the shared CLI test fixtures is needed here"
)]
mod common;

fn cli(dir: &Path, args: &[&str]) -> Command {
    let mut command = common::bin();
    command
        .current_dir(dir)
        .env_remove("RUNVIL_INCLUDE_DIRS")
        .env_remove("RUNVIL_MODEL")
        .env_remove("RUNVIL_GATEWAY_URL")
        .env_remove("RUNVIL_GATEWAY_API_KEY")
        .env_remove("BRAVE_API_KEY")
        .env("RUNVIL_CREDENTIALS_DIR", dir.join("credentials"))
        .args(args)
        .args(["--journal", "archive.db"]);
    command
}

fn inspect(dir: &Path, args: &[&str]) -> Value {
    let mut cmd = vec!["inspect", "1", "--json"];
    cmd.extend_from_slice(args);
    serde_json::from_str(&stdout(dir, &cmd)).unwrap_or_else(|err| panic!("{err}"))
}

// Hold the second response while another CLI process reads the live WAL.
fn two_round_gateway() -> (common::MockHttpServer, Receiver<()>, Sender<()>) {
    let (waiting, ready) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let calls = AtomicUsize::new(0);
    let gateway = common::MockHttpServer::start(move |mut stream| {
        let Some((header, body)) = common::read_http_request(&mut stream) else {
            return;
        };
        let response = if header.starts_with("GET /v1/models") {
            let models = json!({
                "object": "list",
                "data": [{"id": "mock-model", "object": "model", "kind": "chat",
                          "description": "typed-binding-only", "context": 32768, "thinking": "never"}]
            });
            common::http_ok_response("application/json", &models.to_string())
        } else {
            assert!(header.starts_with("POST /v1/infer "));
            let request = gateway_protocol::decode_request(&body)
                .unwrap_or_else(|err| panic!("invalid Gateway request: {err}"));
            assert_eq!(request.model().name(), "mock-model");
            if calls.fetch_add(1, Ordering::SeqCst) == 1 {
                let _ = waiting.send(());
                let _ = resume.recv_timeout(Duration::from_secs(20));
            }
            let blocks = vec![
                Block::new(BlockKind::Reasoning {
                    text: Some("private-reasoning".into()),
                }),
                Block::text("private-reply"),
            ];
            let reply = InferenceResponse::new(
                "mock-model",
                vec![Message::new(Role::Assistant, blocks)],
                StopReason::Stop,
            )
            .unwrap_or_else(|err| panic!("invalid Gateway reply: {err}"))
            .with_metrics(CallMetrics::new().with_usage(Some(Usage::new(120, 30, 150))));
            common::gateway_reply(&reply)
        };
        let _ = stream.write_all(&response);
    });
    (gateway, ready, release)
}

#[tokio::test]
async fn cli_rounds_preserve_aliases_and_avoid_sidecar_leaks_live_and_standalone() {
    let original = TempDir::new().unwrap();
    let archive = TempDir::new().unwrap();
    let prompt = "---\nname: chat\ndescription: Two model roles\nrunvil: 0\nuses: [web]\n---\n\n\
                  ## Chat\n\n```lua\n\
                  tools.offer('web/search')\nmessages:user('first-private-message')\nmodels.loop()\n\
                  models.use('strong', {max_tokens=64})\nmessages:user('second-private-message')\n\
                  models.loop()\nreturn 'ok'\n```\n";
    fs::write(original.path().join("chat.md"), prompt).unwrap();
    let (gateway, ready, release) = two_round_gateway();
    let run = cli(
        original.path(),
        &[
            "chat.md",
            "--gateway-url",
            &format!("http://{}/v1", gateway.addr()),
            "--role",
            "strong=mock-model",
            "--no-user-plugins",
            "--no-system-plugins",
            "--no-keyring",
        ],
    )
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    let live = ready.recv_timeout(Duration::from_secs(15)).ok().map(|()| {
        let summary = inspect(original.path(), &[]);
        let snapshot = inspect(
            original.path(),
            &["--manifest", "--sources", "--details", "--rounds"],
        );
        (summary, snapshot)
    });
    let _ = release.send(());
    let output = run.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    gateway.stop();
    let (summary, snapshot) = live.expect("second request reached the gateway");
    assert_eq!(summary["run"]["status"], "running");
    assert_eq!(snapshot["manifest"]["ready"], true);
    assert_eq!(snapshot["sources"]["chat.md"], prompt);
    assert!(
        snapshot["details"]
            .to_string()
            .contains("first-private-message")
    );
    assert_eq!(snapshot["rounds"]["records"][0]["alias"], "default");
    let saved = inspect(
        original.path(),
        &["--rounds", "--details", "--manifest", "--sources"],
    );
    fs::copy(
        original.path().join("archive.db"),
        archive.path().join("archive.db"),
    )
    .unwrap();
    original.close().unwrap();
    let dir = archive.path();
    let archived = inspect(dir, &["--rounds", "--details", "--manifest", "--sources"]);
    assert_eq!(archived, saved);
    check_rounds(dir, &archived["rounds"]);
    let redactor = Redactor::default();
    let mut query = InspectQuery::summary(RunId::from_raw(1), Some(dir.join("archive.db")));
    let headless = inspect_run_json(&query, &redactor).await.unwrap();
    for view in [
        summary.to_string(),
        headless.to_string(),
        stdout(dir, &["inspect", "1"]),
        stdout(dir, &["inspect", "1", "--json"]),
        stdout(dir, &["runs", "--json"]),
    ] {
        check_summary(&view);
    }
    for kind in [InspectKind::Effects, InspectKind::Events] {
        query.kind = kind;
        let compact = inspect_run_json(&query, &redactor)
            .await
            .unwrap()
            .to_string();
        assert!(!compact.contains("typed-binding-only"));
        assert!(!compact.contains("private-reasoning"));
    }
    query.kind = InspectKind::Rounds;
    assert_eq!(
        inspect_run_json(&query, &redactor).await.unwrap()["rounds"],
        archived["rounds"]
    );
}

fn check_summary(view: &str) {
    for marker in [
        "typed-binding-only",
        "private-message",
        "private-reasoning",
        "private-reply",
        "frozen_tools",
    ] {
        assert!(!view.contains(marker), "unexpected {marker} in {view}");
    }
}

fn check_rounds(dir: &Path, rounds: &Value) {
    assert_eq!(rounds["returned"], 2);
    let second = &rounds["records"][1];
    assert_eq!(second["alias"], "strong");
    let request = &second["request"];
    assert_eq!(request["binding"]["alias"], "strong");
    assert_eq!(request["binding"]["id"]["name"], "mock-model");
    assert_eq!(request["binding"]["options"]["max_tokens"], 64);
    assert_eq!(
        request["binding"]["render_info"]["description"],
        "typed-binding-only"
    );
    assert!(request["tools"][0]["input_schema"].is_object());
    assert!(request["frozen_tools"]["static_set"].is_array());
    assert!(!rounds.to_string().contains("private-message"));
    let compact = inspect(dir, &["--effects"]);
    assert!(!compact.to_string().contains("typed-binding-only"));
    assert!(!compact.to_string().contains("private-reasoning"));
    let both = inspect(dir, &["--events", "--details"]);
    assert!(both["details"].to_string().contains("private-reasoning"));
    assert!(both["events"].to_string().contains("thinking"));
    assert!(!both["events"].to_string().contains("private-reasoning"));
    assert!(!stdout(dir, &["inspect", "1", "--events"]).contains("private-reasoning"));
    let seq = second["seq"].to_string();
    let detail = inspect(dir, &["--details", "--from-seq", &seq, "--limit", "1"]);
    assert_eq!(detail["details"]["records"][0]["detail"]["Chat"], *request);
    assert_eq!(
        inspect(dir, &["--rounds", "--tail", "1"])["rounds"]["records"][0],
        *second
    );
    let small = inspect(
        dir,
        &[
            "--rounds",
            "--manifest",
            "--details",
            "--from-seq",
            &seq,
            "--limit",
            "1",
            "--max-bytes",
            "8",
        ],
    );
    for field in [
        &small["manifest"]["models"],
        &small["rounds"]["records"][0]["request"]["binding"],
        &small["details"]["records"][0]["payload"],
        &small["details"]["records"][0]["detail"],
    ] {
        assert_eq!(field["truncated"], true, "{field}");
        assert!(
            field["preview"]
                .as_str()
                .is_some_and(|text| text.len() <= 8)
        );
    }
    let human = stdout(dir, &["inspect", "1", "--rounds", "--tail", "1"]);
    assert!(human.contains("strong") && human.contains("typed-binding-only"));
    assert!(!human.contains("private-message"));
}

#[tokio::test]
async fn summary_redacts_serialized_keys_and_complete_tokens_before_previewing() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    fs::write(
        dir.join("args.md"),
        "---\nname: inputs\ndescription: Return a long string\nrunvil: 0\nargs:\n  type: object\n  additionalProperties: true\n---\n\n\
         ## Return\n\n```lua\nreturn string.rep('a', 230) .. ' sk-example-partial-at-preview-limit'\n```\n",
    ).unwrap();
    let input = r#"{"api_key":"synthetic-private-value","nested":{"access_token":"plain-sentinel"},"public":"retained"}"#;
    stdout(
        dir,
        &[
            "args.md",
            "--offline",
            "--no-default-plugins",
            "--no-keyring",
            "--input",
            input,
        ],
    );
    let redactor = Redactor::default();
    let db = dir.join("archive.db");
    let query = InspectQuery::summary(RunId::from_raw(1), Some(db.clone()));
    let runs = list_runs_json(Some(&db), &redactor).await.unwrap();
    let headless = inspect_run_json(&query, &redactor).await.unwrap();
    let listed: Value = serde_json::from_str(&stdout(dir, &["runs", "--json"])).unwrap();
    let summary = inspect(dir, &[]);
    for row in [&runs[0], &headless["run"], &listed[0], &summary["run"]] {
        let args: Value = serde_json::from_str(row["args"].as_str().unwrap()).unwrap();
        assert_eq!(args["public"], "retained");
        assert_eq!(args["api_key"], "[REDACTED]");
        assert_eq!(args["nested"]["access_token"], "[REDACTED]");
        assert!(!row["result"].as_str().unwrap().contains("sk-example"));
    }
    let text = stdout(dir, &["inspect", "1"]);
    assert!(!text.contains("sk-exa"));
}

#[test]
fn compact_debug_events_keep_sequence_metadata_without_wire_bodies() {
    let mut events: Vec<_> = ["request", "response", "thinking"].into_iter().map(|kind| {
        let mut row = chat("0", 1, None);
        row.record.kind = RecordKind::Event;
        row.record.payload = match kind {
            "thinking" => json!({"kind":kind,"round":1,"text":"private"}),
            _ => json!({"kind":kind,"round":1,"body":{"messages":["private"]},"reasoning_content":"private"}),
        };
        row
    }).collect();
    InspectQuery::compact_events(&mut events);
    for event in events {
        assert_eq!(event.record.payload["round"], 1);
        assert!(!event.record.payload.to_string().contains("private"));
    }
}

fn stdout(dir: &Path, args: &[&str]) -> String {
    let result = cli(dir, args)
        .output()
        .unwrap_or_else(|err| panic!("{err}"));
    assert!(
        result.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap_or_else(|err| panic!("{err}"))
}

#[test]
fn cli_detail_windows_cap_record_counts_and_honor_exclusive_cutoffs() {
    let archive = TempDir::new().unwrap();
    let dir = archive.path();
    fs::write(
        dir.join("many.md"),
        "---\nname: many\ndescription: Many file operations\nrunvil: 0\n---\n\n\
         ## Save\n\n```lua\nfor i=1,110 do store.write('draft', tostring(i)) end\nreturn 'ok'\n```\n",
    ).unwrap();
    stdout(
        dir,
        &[
            "many.md",
            "--offline",
            "--no-default-plugins",
            "--no-keyring",
        ],
    );
    let default = inspect(dir, &["--details"]);
    assert_eq!(default["details"]["returned"], 50);
    assert_eq!(default["details"]["next_from_seq"], 50);
    let capped = inspect(dir, &["--details", "--limit", "10000"]);
    assert_eq!(capped["details"]["returned"], 200);
    assert_eq!(capped["details"]["next_from_seq"], 200);
    let tail = inspect(dir, &["--details", "--at", "210", "--tail", "10000"]);
    assert_eq!(tail["details"]["returned"], 200);
    assert_eq!(tail["details"]["records"][0]["seq"], 10);
    assert_eq!(tail["details"]["records"][199]["seq"], 209);
    assert_eq!(tail["details"]["has_more"], false);
    assert_eq!(tail["details"]["next_from_seq"], Value::Null);
}

#[tokio::test]
async fn standalone_inspection_is_read_only_and_large_sources_are_opt_in() {
    let original = TempDir::new().unwrap();
    let archive = TempDir::new().unwrap();
    let dir = archive.path();
    let db = dir.join("archive.db");
    let entry = "---\nname: app\ndescription: Save a note\nrunvil: 0\nprompts: [unused.md]\n---\n\n\
                 ## Save\n\n```lua\nstore.write('note.md', 'draft')\nreturn 'ok'\n```\n";
    let unused = format!(
        "\u{feff}---\r\nname: unused\ndescription: Linked only\r\nrunvil: 0\n---\r\n\n\
         ## Unused\n\nprivate-source {} \t\r\n",
        "é".repeat(20_000)
    );
    fs::write(original.path().join("app.md"), entry).unwrap();
    fs::write(original.path().join("unused.md"), &unused).unwrap();
    stdout(
        original.path(),
        &[
            "app.md",
            "--offline",
            "--no-default-plugins",
            "--no-keyring",
        ],
    );
    fs::copy(original.path().join("archive.db"), &db).unwrap();
    original.close().unwrap();
    let before = fs::read(&db).unwrap();
    let inspect = |args: &[&str]| inspect(dir, args);
    let summary = inspect(&[]);
    assert_eq!(summary["store_index"]["0"]["note.md"], 5);
    for key in ["manifest", "sources", "details", "rounds"] {
        assert!(summary.get(key).is_none());
    }
    let meta = inspect(&["--manifest"]);
    assert_eq!(meta["manifest"]["ready"], true);
    assert_eq!(meta["source_index"]["unused.md"], unused.len());
    assert!(!meta.to_string().contains("private-source"));
    let graph = inspect(&["--sources"]);
    assert_eq!(graph["sources"]["app.md"], entry);
    assert_eq!(graph["sources"]["unused.md"]["truncated"], true);
    let full = inspect(&[
        "--source",
        "unused.md",
        "--max-bytes",
        "65536",
        "--store",
        "--details",
        "--limit",
        "1",
    ]);
    assert_eq!(full["sources"], json!({"unused.md": unused}));
    assert_eq!(full["stores"]["0"]["note.md"]["text"], "draft");
    assert_eq!(full["details"]["returned"], 1);
    assert_eq!(full["details"]["next_from_seq"], 1);
    let early = inspect(&["--at", "0", "--store", "--rounds"]);
    assert_eq!(early["stores"], json!({}));
    assert_eq!(early["rounds"]["returned"], 0);
    let human = stdout(dir, &["inspect", "1", "--manifest", "--source", "app.md"]);
    assert!(human.contains("manifest:") && human.contains("## Save"));
    let missing = cli(dir, &["inspect", "1", "--source", "archive.db"])
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("inspect.source_not_found"));

    let redactor = Redactor::default();
    assert!(stdout(dir, &["runs"]).contains("run 1"));
    assert_eq!(
        list_runs_json(Some(&db), &redactor).await.unwrap()[0]["run_id"],
        1
    );
    let mut query = InspectQuery::summary(RunId::from_raw(1), Some(db.clone()));
    query.kind = InspectKind::Source("app.md".into());
    query.read_store = Some("0:note.md".into());
    let inspected = inspect_run_json(&query, &redactor).await.unwrap();
    assert_eq!(inspected["sources"]["app.md"], entry);
    assert_eq!(inspected["store_file"]["text"], "draft");
    query.kind = InspectKind::Source("unused.md".into());
    query.max_bytes = Some(2);
    let clipped = inspect_run_json(&query, &Redactor::new(["draft".into()]))
        .await
        .unwrap();
    assert_eq!(clipped["sources"]["unused.md"]["preview"], "");
    assert_eq!(clipped["store_file"]["text"], "[R");
    assert_eq!(fs::read(&db).unwrap(), before);
    assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
}

fn chat(task: &str, round: u32, detail: Option<Value>) -> StoredRecord {
    StoredRecord {
        record: Record {
            task_id: task.into(),
            task_seq: round,
            effect_id: Some(u64::from(round)),
            kind: RecordKind::Effect,
            payload: json!({"Chat": {"round": round, "alias": "fast", "tools": ["ask"],
                                   "messages": ["private conversation"]}}),
        },
        answer: detail,
    }
}

#[tokio::test]
async fn windowed_rounds_and_details_preserve_legacy_and_redact_before_truncation() {
    let journal = Journal::open(Path::new(":memory:")).await.unwrap();
    let detail = json!({"Chat": {
        "binding": {"alias": "strong", "id": {"server": "local", "name": "m"}, "options": {"thinking": false}},
        "messages": ["private conversation"], "raw": {"request": "wire-body"},
        "tools": [{"name": "ask", "description": "secret-value"}],
        "frozen_tools": {"static_set": ["ask"], "dynamic_set": []}
    }});
    let answer = StoredRecord {
        record: Record {
            task_id: "0".into(),
            task_seq: 1,
            effect_id: Some(1),
            kind: RecordKind::Answer,
            payload: json!({"Chat": {"Ok": {"model": "m"}}}),
        },
        answer: Some(json!({"Ok": {"api_key": "sensitive", "reply": "secret-value"}})),
    };
    let mut records = [
        chat("0.1", 0, None),
        chat("0", 1, Some(detail)),
        answer,
        chat("0", 2, None),
    ];
    records[1].record.payload["Chat"]
        .as_object_mut()
        .unwrap()
        .remove("alias");
    let redactor = Redactor::new(["secret-value".into()]);
    let mut query = InspectQuery::summary(RunId::from_raw(1), None);
    query.task = Some("0".into());
    query.limit = Some(1);
    let views = [InspectKind::Rounds, InspectKind::Details];
    let page = query
        .archive_fields(&journal, &records, &views, &redactor)
        .await
        .unwrap();
    assert_eq!(page["rounds"]["total_records"], 2);
    assert_eq!(page["rounds"]["next_from_seq"], 2);
    let round = &page["rounds"]["records"][0];
    assert_eq!(round["seq"], 1);
    assert_eq!(round["alias"], "strong");
    assert_eq!(round["request"]["binding"]["id"]["server"], "local");
    assert_eq!(round["request"]["tools"][0]["description"], "[REDACTED]");
    assert_eq!(round["request"]["frozen_tools"]["static_set"][0], "ask");
    assert!(!round.to_string().contains("private conversation"));
    assert!(!round.to_string().contains("wire-body"));
    assert_eq!(
        page["details"]["records"][0]["detail"]["Chat"]["raw"]["request"],
        "wire-body"
    );
    assert_eq!(
        page["details"]["records"][0]["payload"]["Chat"]["messages"][0],
        "private conversation"
    );

    query.from_seq = Some(2);
    query.at = Some(3);
    let next = query
        .archive_fields(&journal, &records, &views, &redactor)
        .await
        .unwrap();
    assert_eq!(next["rounds"]["returned"], 0);
    let saved = &next["details"]["records"][0]["detail"]["Ok"];
    assert_eq!(saved["api_key"], "[REDACTED]");
    assert_eq!(saved["reply"], "[REDACTED]");
    query.at = None;
    query.tail = Some(1);
    query.max_bytes = Some(8);
    let tail = query
        .archive_fields(&journal, &records, &views, &redactor)
        .await
        .unwrap();
    let legacy = &tail["rounds"]["records"][0];
    assert_eq!(legacy["seq"], 3);
    assert_eq!(legacy["request"], Value::Null);
    assert_eq!(legacy["alias"], "fast");
    assert_eq!(legacy["tools"], json!(["ask"]));
    assert_eq!(tail["details"]["records"][0]["payload"]["truncated"], true);
}

#[tokio::test]
async fn explicit_cutoffs_check_file_history_instead_of_silently_returning_empty_outputs() {
    let journal = Journal::open(Path::new(":memory:")).await.unwrap();
    let records = [Record {
        task_id: "0".into(),
        task_seq: 0,
        kind: RecordKind::Effect,
        effect_id: Some(1),
        payload: json!({"Vfs": {"store": "0"}}),
    }];
    let mut query = InspectQuery::summary(RunId::from_raw(1), None);
    query.at = Some(0);
    assert!(
        query
            .files(&journal, &records)
            .await
            .unwrap()
            .stores
            .is_empty()
    );
    query.at = Some(1);
    let err = query.files(&journal, &records).await.unwrap_err();
    assert_eq!(err.code(), "journal.read_failed");
}
