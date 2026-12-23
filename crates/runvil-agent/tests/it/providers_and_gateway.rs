//! Integration tests for Gateway authentication, wall-clock run timeouts,
//! direct-provider Brave `web_search`, and keyless loopback Gateway search.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use tempfile::TempDir;

use crate::common::{MockBraveServer, MockGateway, bin};

#[test]
fn gateway_auth_failure_exits_with_code_3_and_redacts_key() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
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
        .arg("--no-keyring")
        .arg("--error-format")
        .arg("json")
        .env_remove("RUNVIL_GATEWAY_API_KEY")
        .output()
        .unwrap();
    assert_eq!(missing_key.status.code(), Some(3));
    let diag =
        serde_json::from_str::<Value>(&String::from_utf8(missing_key.stderr).unwrap()).unwrap();
    assert_eq!(diag["code"], json!("gateway.auth_failed"));
    assert!(!diag["prose"].as_str().unwrap().is_empty());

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
}

#[test]
fn timeout_cancels_run_flushes_trace_and_exits_with_code_4() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let prompt = dir.join("slow.md");
    fs::write(
        &prompt,
        "---\nname: slow\ndescription: Sleeps\nrunvil: 0\n---\n\n## Run\n\n```lua\nlocal t = tasks.spawn('Wait')\ntasks.join_any({ t }, { timeout = 5 })\ntasks.cancel(t)\nreturn 'done'\n```\n\n### Wait\n\n```lua\nreturn tasks.receive()\n```\n",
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
}

#[test]
fn direct_provider_mode_runs_brave_web_search_redacts_key_and_validates_search_rps() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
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

    assert_missing_brave_key_and_invalid_search_rps(&prompt, gemini_secret);
    brave_server.stop();
}

fn assert_missing_brave_key_and_invalid_search_rps(prompt: &Path, gemini_secret: &str) {
    // Omitting Brave credentials in direct provider mode rejects web search calls.
    let missing_brave = bin()
        .arg(prompt)
        .arg("--model")
        .arg("gemini/gemini-2.5-pro")
        .arg("--input")
        .arg("plain")
        .arg("--no-keyring")
        .arg("--no-user-plugins")
        .arg("--no-system-plugins")
        .env("GEMINI_API_KEY", gemini_secret)
        .env_remove("BRAVE_API_KEY")
        .env_remove("RUNVIL_GATEWAY_URL")
        .env_remove("RUNVIL_GATEWAY_API_KEY")
        .output()
        .unwrap();
    assert_eq!(missing_brave.status.code(), Some(1));
    let missing_err = String::from_utf8(missing_brave.stderr).unwrap();
    assert!(
        missing_err.contains("web_search: the host offers no web search right now"),
        "{missing_err}"
    );

    // Zero or non-numeric search rate limits exit with code 2.
    let zero_flag_out = bin()
        .arg(prompt)
        .arg("--search-rps")
        .arg("0")
        .arg("--error-format")
        .arg("json")
        .output()
        .unwrap();
    assert_eq!(zero_flag_out.status.code(), Some(2));
    let zero_flag_diag =
        serde_json::from_str::<Value>(&String::from_utf8(zero_flag_out.stderr).unwrap()).unwrap();
    assert_eq!(zero_flag_diag["code"], json!("cli.usage"));

    let invalid_env_out = bin()
        .arg(prompt)
        .arg("--offline")
        .arg("--error-format")
        .arg("json")
        .env("RUNVIL_SEARCH_RPS", "abc")
        .output()
        .unwrap();
    assert_eq!(invalid_env_out.status.code(), Some(2));
    let invalid_env_diag =
        serde_json::from_str::<Value>(&String::from_utf8(invalid_env_out.stderr).unwrap()).unwrap();
    assert_eq!(invalid_env_diag["code"], json!("cli.invalid_env"));
}

#[test]
fn keyless_loopback_gateway_supports_web_search_in_models_loop() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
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
}
