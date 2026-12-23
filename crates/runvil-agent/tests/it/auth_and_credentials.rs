//! End-to-end integration tests for `runvil auth` subcommands, vault-backed
//! credential resolution, trace redaction of stored secrets, `--no-keyring`,
//! per-provider `url_env` overrides, and direct-provider HTTP 401 attribution.

use std::fs;
use std::io::Write as _;
use std::process::Stdio;

use serde_json::{Value, json};
use tempfile::TempDir;

use crate::common::{MockBraveServer, MockHttpServer, bin, http_ok_response, read_http_request};

#[test]
fn auth_set_status_test_and_remove_round_trip_with_masked_hints() {
    let temp = TempDir::new().unwrap();
    let creds_dir = temp.path().join("creds");
    let gemini_secret = "AIzaSyVaultStoredGeminiSecretKey7777";

    let mock_gemini = MockHttpServer::start(|mut stream| {
        let Some((headers, _)) = read_http_request(&mut stream) else {
            return;
        };
        if headers.contains("x-goog-api-key: AIzaSyVaultStoredGeminiSecretKey7777") {
            let body = r#"{"models":[{"name":"models/gemini-2.5-pro"}]}"#;
            let _ = stream.write_all(&http_ok_response("application/json", body));
        } else {
            let _ = stream.write_all(
                b"HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: 27\r\nConnection: close\r\n\r\n{\"error\":\"invalid api key\"}",
            );
        }
    });
    let gemini_base = format!("http://{}/v1beta", mock_gemini.addr());

    // 1. `runvil auth set google --stdin --verify`
    let mut child = bin()
        .args(["auth", "set", "google", "--stdin", "--verify"])
        .env("RUNVIL_CREDENTIALS_DIR", &creds_dir)
        .env("GEMINI_BASE_URL", &gemini_base)
        .env_remove("GEMINI_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(format!("{gemini_secret}\n").as_bytes())
        .unwrap();
    let set_out = child.wait_with_output().unwrap();
    assert_eq!(
        set_out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&set_out.stderr)
    );

    // 2. `runvil auth status --json` masks secret and reports `vault`
    let status_out = bin()
        .args(["auth", "status", "--json"])
        .env("RUNVIL_CREDENTIALS_DIR", &creds_dir)
        .env_remove("GEMINI_API_KEY")
        .output()
        .unwrap();
    assert_eq!(status_out.status.code(), Some(0));
    let status_raw = String::from_utf8(status_out.stdout).unwrap();
    assert!(
        !status_raw.contains(gemini_secret),
        "status JSON leaked raw secret: {status_raw}"
    );
    let status_json: Value = serde_json::from_str(&status_raw).unwrap();
    let gemini_row = status_json["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "gemini")
        .unwrap();
    assert_eq!(gemini_row["source"], json!("vault"));
    assert_eq!(gemini_row["hint"], json!("AIz…7777"));

    // 3. `runvil auth test gemini --json`
    let test_out = bin()
        .args(["auth", "test", "gemini", "--json"])
        .env("RUNVIL_CREDENTIALS_DIR", &creds_dir)
        .env("GEMINI_BASE_URL", &gemini_base)
        .env_remove("GEMINI_API_KEY")
        .output()
        .unwrap();
    assert_eq!(test_out.status.code(), Some(0));
    let test_json: Value =
        serde_json::from_str(&String::from_utf8(test_out.stdout).unwrap()).unwrap();
    assert_eq!(test_json[0]["outcome"]["status"], json!("valid"));

    // 4. `runvil auth remove gemini`
    let rm_out = bin()
        .args(["auth", "remove", "gemini"])
        .env("RUNVIL_CREDENTIALS_DIR", &creds_dir)
        .output()
        .unwrap();
    assert_eq!(rm_out.status.code(), Some(0));

    mock_gemini.stop();
}

#[test]
fn stored_credentials_power_direct_run_redact_trace_and_honor_no_keyring() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let creds_dir = dir.join("creds");
    let trace_path = dir.join("trace.jsonl");
    let stored_gemini = "AIzaSyStoredOnlySecretForRun8888";
    let stored_brave = "BSAStoredOnlyBraveSecretForRun6666";

    store_stdin_key(&creds_dir, "gemini", stored_gemini);
    store_stdin_key(&creds_dir, "brave", stored_brave);

    let brave_server = MockBraveServer::start();
    let search_prompt = dir.join("search_from_vault.md");
    fs::write(
        &search_prompt,
        "---\nname: s\ndescription: Search\nrunvil: 0\nuses: [web]\n---\n\n\
         ## Run\n\n```lua\n\
         log('echo: ' .. args.text)\n\
         local raw = tools.call('web/search', { query = 'vault check', count = 1 })\n\
         return json.decode(raw).results[1].title\n\
         ```\n",
    )
    .unwrap();

    let run_ok = bin()
        .arg(&search_prompt)
        .arg("--model")
        .arg("gemini/gemini-2.5-pro")
        .arg("--input")
        .arg(format!("leak={stored_gemini}:{stored_brave}"))
        .arg("--trace")
        .arg(&trace_path)
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .env("RUNVIL_CREDENTIALS_DIR", &creds_dir)
        .env("BRAVE_SEARCH_BASE_URL", brave_server.base_url())
        .env_remove("GEMINI_API_KEY")
        .env_remove("BRAVE_API_KEY")
        .env_remove("RUNVIL_GATEWAY_URL")
        .env_remove("RUNVIL_GATEWAY_API_KEY")
        .output()
        .unwrap();
    assert_eq!(
        run_ok.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run_ok.stderr)
    );
    assert_eq!(String::from_utf8(run_ok.stdout).unwrap(), "Rust & Lua\n");

    let trace = fs::read_to_string(&trace_path).unwrap();
    assert!(
        !trace.contains(stored_gemini),
        "trace leaked stored gemini key"
    );
    assert!(
        !trace.contains(stored_brave),
        "trace leaked stored brave key"
    );

    let no_kr = bin()
        .arg(&search_prompt)
        .arg("--model")
        .arg("gemini/gemini-2.5-pro")
        .arg("--no-keyring")
        .arg("--error-format")
        .arg("json")
        .env("RUNVIL_CREDENTIALS_DIR", &creds_dir)
        .env_remove("GEMINI_API_KEY")
        .env_remove("RUNVIL_GATEWAY_URL")
        .output()
        .unwrap();
    assert_eq!(no_kr.status.code(), Some(3));
    let no_kr_diag: Value =
        serde_json::from_str(&String::from_utf8(no_kr.stderr).unwrap()).unwrap();
    assert_eq!(no_kr_diag["code"], json!("provider.auth_failed"));
    assert!(no_kr_diag["fix"].as_str().unwrap().contains("runvil auth"));

    brave_server.stop();
}

#[test]
fn direct_provider_401_via_url_env_reports_provider_auth_failed_with_key_env() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let creds_dir = dir.join("creds");
    store_stdin_key(&creds_dir, "gemini", "AIzaSyExpiredGeminiKey0000");

    let reject_server = MockHttpServer::start(|mut stream| {
        let _ = read_http_request(&mut stream);
        let _ = stream.write_all(
            b"HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: 31\r\nConnection: close\r\n\r\n{\"error\":{\"message\":\"expired\"}}",
        );
    });
    let chat_prompt = dir.join("chat.md");
    fs::write(
        &chat_prompt,
        "---\nname: c\ndescription: Chat\nrunvil: 0\n---\n\n## Ask\n\n```lua\nreturn models.infer('hi')\n```\n",
    )
    .unwrap();

    let rejected = bin()
        .arg(&chat_prompt)
        .arg("--model")
        .arg("gemini/gemini-2.5-pro")
        .arg("--error-format")
        .arg("json")
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .env("RUNVIL_CREDENTIALS_DIR", &creds_dir)
        .env(
            "GEMINI_BASE_URL",
            format!("http://{}/v1beta", reject_server.addr()),
        )
        .env_remove("GEMINI_API_KEY")
        .env_remove("RUNVIL_GATEWAY_URL")
        .output()
        .unwrap();
    assert_eq!(rejected.status.code(), Some(3));
    let rej_diag: Value =
        serde_json::from_str(&String::from_utf8(rejected.stderr).unwrap()).unwrap();
    assert_eq!(rej_diag["code"], json!("provider.auth_failed"));
    assert!(
        rej_diag["fix"].as_str().unwrap().contains("GEMINI_API_KEY"),
        "{rej_diag}"
    );

    reject_server.stop();
}

#[test]
fn multiple_custom_endpoints_and_unsloth_route_live_completions_from_store() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let creds_dir = dir.join("creds");

    let sse_server_1 = MockHttpServer::start(|mut stream| {
        let Some((headers, _)) = read_http_request(&mut stream) else {
            return;
        };
        assert!(headers.contains("authorization: Bearer rpa_custom_ep1_secret"));
        let sse = "data: {\"id\":\"1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"from-ep-1\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let _ = stream.write_all(&http_ok_response("text/event-stream", sse));
    });
    let sse_server_2 = MockHttpServer::start(|mut stream| {
        let Some((headers, _)) = read_http_request(&mut stream) else {
            return;
        };
        assert!(headers.contains("authorization: Bearer sk-unsloth-ep2-secret"));
        let sse = "data: {\"id\":\"2\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"from-ep-2\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"2\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let _ = stream.write_all(&http_ok_response("text/event-stream", sse));
    });

    for (id, url, key) in [
        (
            "runpod-alpha",
            format!("http://{}/v1", sse_server_1.addr()),
            "rpa_custom_ep1_secret",
        ),
        (
            "unsloth-beta",
            format!("http://{}/v1", sse_server_2.addr()),
            "sk-unsloth-ep2-secret",
        ),
    ] {
        let mut child = bin()
            .args(["auth", "add-endpoint", id, "--url", &url, "--stdin"])
            .env("RUNVIL_CREDENTIALS_DIR", &creds_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(format!("{key}\n").as_bytes())
            .unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(0));
    }

    let prompt = dir.join("ask.md");
    fs::write(
        &prompt,
        "---\nname: ask\ndescription: Ask\nrunvil: 0\n---\n\n## Go\n\n```lua\nreturn models.infer('ping')\n```\n",
    )
    .unwrap();

    for (model_slug, expected) in [
        ("runpod-alpha/qwen-72b", "from-ep-1\n"),
        ("unsloth-beta/gemma-27b", "from-ep-2\n"),
    ] {
        let out = bin()
            .arg(&prompt)
            .arg("--model")
            .arg(model_slug)
            .arg("--no-user-plugins")
            .arg("--no-system-plugins")
            .env("RUNVIL_CREDENTIALS_DIR", &creds_dir)
            .env_remove("RUNVIL_GATEWAY_URL")
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8(out.stdout).unwrap(), expected);
    }

    sse_server_1.stop();
    sse_server_2.stop();
}

fn add_test_endpoint(creds_dir: &std::path::Path, id: &str, url: &str, key: &str) {
    let mut child = bin()
        .args(["auth", "add-endpoint", id, "--url", url, "--stdin"])
        .env("RUNVIL_CREDENTIALS_DIR", creds_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(format!("{key}\n").as_bytes())
        .unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(0));
}

#[test]
fn doc_cli_renders_as_builtin_pack() {
    let doc_out = bin()
        .args(["doc", "cli", "--no-user-plugins", "--no-system-plugins"])
        .output()
        .unwrap();
    assert_eq!(doc_out.status.code(), Some(0));
    let doc_text = String::from_utf8(doc_out.stdout).unwrap();
    assert!(doc_text.contains("# `runvil/cli`"), "{doc_text}");
    assert!(doc_text.contains("--role <ROLE=MODEL>"), "{doc_text}");
}

#[test]
fn multi_provider_roles_and_models_available_run_in_one_prompt() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let creds_dir = dir.join("creds");

    let strong_srv = MockHttpServer::start(|mut stream| {
        let Some((headers, _)) = read_http_request(&mut stream) else {
            return;
        };
        if headers.starts_with("GET /v1/models") {
            let body = r#"{"data":[{"id":"opus-strong"}]}"#;
            let _ = stream.write_all(&http_ok_response("application/json", body));
        } else {
            let sse = "data: {\"id\":\"1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"STRONG_OK\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
            let _ = stream.write_all(&http_ok_response("text/event-stream", sse));
        }
    });
    let fast_srv = MockHttpServer::start(|mut stream| {
        let Some(_) = read_http_request(&mut stream) else {
            return;
        };
        let sse = "data: {\"id\":\"2\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"FAST_OK\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"2\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let _ = stream.write_all(&http_ok_response("text/event-stream", sse));
    });

    add_test_endpoint(
        &creds_dir,
        "ep-strong",
        &format!("http://{}/v1", strong_srv.addr()),
        "sk-strong-111",
    );
    add_test_endpoint(
        &creds_dir,
        "ep-fast",
        &format!("http://{}/v1", fast_srv.addr()),
        "sk-fast-222",
    );

    // Also bind `creative` to a provider whose key is unconfigured ("openai/gpt-5")
    // and verify that an unused stored role does not break the run!
    for (role, slug) in [
        ("default", "ep-fast/flash-1"),
        ("strong", "ep-strong/opus-strong"),
        ("fast", "ep-fast/flash-1"),
        ("creative", "openai/gpt-5"),
    ] {
        let set_role = bin()
            .args(["models", "role", role, slug])
            .env("RUNVIL_CREDENTIALS_DIR", &creds_dir)
            .output()
            .unwrap();
        assert_eq!(set_role.status.code(), Some(0));
    }

    let list_models = bin()
        .args(["models", "--provider", "ep-strong", "--json"])
        .env("RUNVIL_CREDENTIALS_DIR", &creds_dir)
        .output()
        .unwrap();
    assert_eq!(list_models.status.code(), Some(0));
    let listed: Value =
        serde_json::from_str(&String::from_utf8(list_models.stdout).unwrap()).unwrap();
    assert_eq!(
        listed[0]["models"][0]["slug"],
        json!("ep-strong/opus-strong")
    );

    let prompt = dir.join("multi_role.md");
    fs::write(
        &prompt,
        "---\nname: mr\ndescription: Multi-role\nrunvil: 0\n---\n\n\
         ## Step\n\n```lua\n\
         local avail = models.available('chat')\n\
         assert(#avail == 2, 'expected 2 available models, got ' .. tostring(#avail))\n\
         local a = models.infer(models.get('strong'), 'q1')\n\
         local b = models.infer(models.get('fast'), 'q2')\n\
         return a .. '+' .. b\n\
         ```\n",
    )
    .unwrap();

    let run_out = bin()
        .arg(&prompt)
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .env("RUNVIL_CREDENTIALS_DIR", &creds_dir)
        .env_remove("RUNVIL_GATEWAY_URL")
        .env_remove("RUNVIL_MODEL")
        .output()
        .unwrap();
    assert_eq!(
        run_out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    assert_eq!(
        String::from_utf8(run_out.stdout).unwrap(),
        "STRONG_OK+FAST_OK\n"
    );

    strong_srv.stop();
    fast_srv.stop();
}

fn store_stdin_key(creds_dir: &std::path::Path, provider: &str, secret: &str) {
    let mut child = bin()
        .args(["auth", "set", provider, "--stdin"])
        .env("RUNVIL_CREDENTIALS_DIR", creds_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(format!("{secret}\n").as_bytes())
        .unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(0));
}
