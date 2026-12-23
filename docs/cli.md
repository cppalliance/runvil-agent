# `runvil` Command-Line Reference

Standalone CLI Host for running, statically checking, recording, replaying, debugging, and configuring Runvil `.md` prompts.

## Subcommands

```text
runvil [run] <PROMPT_FILE> [OPTIONS]
runvil replay <RUN_ID> [PROMPT_FILE] [CUTOFF] [OPTIONS]
runvil step <RUN_ID> [PROMPT_FILE] [--effect] [OPTIONS]
runvil continue <RUN_ID> [PROMPT_FILE] [OPTIONS]
runvil runs [--journal <PATH>] [--json]
runvil inspect <RUN_ID> [INSPECT_OPTIONS]
runvil login [PROVIDER] [--no-open]
runvil auth [ui | status | set | remove | test | login | add-endpoint] [AUTH_OPTIONS]
runvil models [role [<ROLE> [<MODEL> | --clear]]] [--provider <ID>] [--json]
runvil serve [--port <PORT>] [--idle-timeout <SECONDS>] [--search-rps <RPS>] [--no-keyring]
runvil mcp [--url <URL>] [--port <PORT>] [--no-autostart] [--idle-timeout <SECONDS>] [--search-rps <RPS>] [--no-keyring]
runvil service <install | uninstall | status | start | stop> [--port <PORT>] [--search-rps <RPS>] [--no-keyring] [--json]
runvil --help-model
runvil doc [TOPIC...] [PLUGIN_OPTIONS]
```

- `run` is optional; bare `runvil <PROMPT_FILE> [OPTIONS]` is identical to `runvil run <PROMPT_FILE> [OPTIONS]`.
- `--help-model` prints the compact model entry card combined with the Host's live help scope index.
- `doc [TOPIC...]` renders Markdown documentation directly from `runvil::Host::help`: omit topics for `index`, pass `all` for the full manual, `cli` for this CLI reference, `engine` (`engine/language`, `engine/models`, `engine/tools`, etc.) for prompt language and Lua globals, or any Pack/tool scope (`urls`, `lexical`, `web`, `std/read`).

## Recommended Prompt-Authoring & Debug Loop

Always test mid-pipeline edits via `replay` on the real prompt file rather than building synthetic harness `.md` files:

1. **Static check first (offline, instant, zero LLM calls):**
   ```text
   runvil <PROMPT_FILE> --check --error-format json
   ```
2. **Run to a breakpoint and dump intermediate `store` + VFS files:**
   ```text
   runvil <PROMPT_FILE> --journal .runvil/journal.db --stop-after Step3 --dump-store ./snap
   ```
3. **Audit timeline, token usage, events, effects, and store files:**
   ```text
   runvil inspect 1 --journal .runvil/journal.db --usage --json
   runvil inspect 1 --journal .runvil/journal.db --effects --events --json
   ```
4. **Edit the target section and prefix-replay earlier stages from SQLite:**
   ```text
   runvil replay 1 --journal .runvil/journal.db --until-after Step2 --dump-store ./snap
   ```
5. **Step one section or effect at a time, or continue to completion:**
   ```text
   runvil step 1 --journal .runvil/journal.db
   runvil step 1 --effect --journal .runvil/journal.db
   runvil continue 2 --journal .runvil/journal.db
   ```

## Prompt, Input, Output, and Execution Flags (`run`, `replay`, `step`, `continue`)

| Flag | Meaning |
|---|---|
| `<PROMPT_FILE>`, `--prompt <PATH>` | Entry Runvil `.md` file. Optional on `replay`/`step`/`continue` (defaults to parent run's prompt). |
| `--input <TEXT>` | Inline string or JSON object. Valid JSON objects pass directly; plain text maps to the prompt's sole string parameter or `text`. Conflicts with `--input-file`. |
| `--input-file <PATH>` | UTF-8 JSON object file, or `-` to read JSON from stdin. |
| `-o, --output <PATH>` | Write final prompt output atomically to `PATH` instead of stdout. |
| `--include-dir <DIR>`, `--prompts-dir <DIR>` | Repeatable directory searched for `prompts:` includes (after prompt dir, before `RUNVIL_INCLUDE_DIRS`). |
| `--workdir <DIR>` | Mount real directory `DIR` as `/` for tool calls (default: isolated memory VFS). `store` is always isolated in memory. |
| `--check` | (`run` only) Validate prompt, includes, plugins, and input offline, then exit without opening a journal or calling a model. |
| `--offline` | Run prompt with `OfflineBroker` (zero LLM calls). |
| `--model <NAME>` | Default model binding (`<provider>/<model>` or Gateway model id; overrides `RUNVIL_MODEL` and stored `default` role). |
| `--role <ROLE=MODEL>` | Repeatable per-role override (`default`, `strong`, `small`, `fast`, `creative`), e.g. `--role strong=anthropic/claude-opus-4-6 --role fast=gemini/gemini-2.5-flash`. |
| `--no-keyring` | Skip OS keyring and encrypted vault lookups for this run (use only CLI flags and environment variables). |
| `--timeout <SECONDS>` | Hard wall-clock timeout in seconds (positive integer; exits with code `4`). |
| `--error-format <text\|json>` | Diagnostic format on stderr (`text` default or `json`). |

## Model Routing, Role Bindings, and `runvil models`

Routing priority order on live runs:

1. `--offline` - uses `OfflineBroker`.
2. Direct multi-provider mode - when neither `--gateway-url` nor `RUNVIL_GATEWAY_URL` is set, and `--model`, `--role`, `RUNVIL_MODEL`, or stored keyring roles name `<provider>/<model>` slugs. Multiple roles in a single run can target different providers simultaneously, with rate-limit pacing shared per `(service_host, api_key)` and isolated across distinct keys/providers.
3. Explicit Gateway - `--gateway-url <URL>` (or `RUNVIL_GATEWAY_URL`), with `--gateway-key <KEY>` (or `RUNVIL_GATEWAY_API_KEY`).
4. Local Gateway discovery - reads `<home>/.runvil/run/gateway.json`.

Built-in direct provider prefixes (`providers.toml`):

| Prefix | Env Var |
|---|---|
| `anthropic/<model>` | `ANTHROPIC_API_KEY` |
| `openai/<model>` | `OPENAI_API_KEY` |
| `gemini/<model>` (alias `google/<model>`) | `GEMINI_API_KEY` |
| `openrouter/<model>` | `OPENROUTER_API_KEY` |
| `xai/<model>` | `XAI_API_KEY` |
| `deepseek/<model>` | `DEEPSEEK_API_KEY` |
| `groq/<model>` | `GROQ_API_KEY` |
| `mistral/<model>` | `MISTRAL_API_KEY` |
| `cohere/<model>` | `COHERE_API_KEY` |
| `qwen/<model>` | `DASHSCOPE_API_KEY` |
| `moonshot/<model>` | `MOONSHOT_API_KEY` |
| `minimax/<model>` | `MINIMAX_API_KEY` |
| `nvidia/<model>` | `NVIDIA_API_KEY` |
| `stepfun/<model>` | `STEPFUN_API_KEY` |
| `unsloth/<model>` (aliases `unsloth-studio/`, `unsloth-desktop/`) | `UNSLOTH_STUDIO_AUTH_TOKEN` (`http://127.0.0.1:8888/v1` default) |
| `runpod/<endpoint_id>/<model>` (or `runpod/<model>` with saved Base URL) | `RUNPOD_API_KEY` |
| `<custom-id>/<model>` | `RUNVIL_CUSTOM_<ID>_API_KEY` |

Model discovery and role commands:

| Command | Meaning |
|---|---|
| `models [--provider <ID>] [--json]` | Query configured providers' `/models` endpoints live and list every available `<provider>/<model>` slug. |
| `models role [--json]` | Show stored role bindings (`default`, `strong`, `small`, `fast`, `creative`). |
| `models role <ROLE> <MODEL>` | Bind `<ROLE>` to `<PROVIDER>/<MODEL>` in the compressed OS keyring config. |
| `models role <ROLE> --clear` | Clear `<ROLE>` so it inherits `default`. |

## Credentials & OS Keyring (`login`, `auth`)

Credentials and role/endpoint settings store directly in the native OS keyring (Windows Credential Manager, macOS Keychain, or Linux Secret Service) with automatic `AES-256-GCM` fallback vault (`~/.runvil/credentials.vault.toml`) on headless SSH/Linux. Role bindings and custom endpoints are stored as a `[major, minor]` preset-dictionary raw-DEFLATE binary secret (`runvil:config`) with zero plaintext files in `$HOME`.

| Command | Meaning |
|---|---|
| `login [<PROVIDER>] [--no-open]` | Launch the local `127.0.0.1` Runvil Credentials & Roles Console (or 1-click PKCE when `<PROVIDER>` is `openrouter`). |
| `auth [ui] [--focus <PROVIDER>] [--no-open]` | Launch the local `127.0.0.1` browser console. |
| `auth status [--json]` | Show active keystore backend, source (`env`, `keyring`, `vault`, `unset`), and masked hints. |
| `auth set <PROVIDER> [--url <URL>] [--stdin] [--verify]` | Store or replace an API key (and optional Base URL) via masked TTY prompt or `--stdin`. |
| `auth add-endpoint <ID> --url <URL> [--name <TITLE>] [--dialect <openai\|anthropic\|gemini>] [--stdin]` | Register or update a custom endpoint usable via `--model <ID>/<MODEL>`. |
| `auth remove <PROVIDER>` | Delete a stored key (and custom endpoint when user-defined). |
| `auth test [<PROVIDER>] [--json]` | Probe one or all configured credentials against their upstream `/models` or search endpoints. |
| `auth login openrouter [--no-open]` | Mint and save an `OPENROUTER_API_KEY` in one click via browser OAuth PKCE. |

## Plugins, Web Search, Journal, and Inspection

| Flag / Subcommand | Meaning |
|---|---|
| `--brave-key <KEY>` | Brave Search API key for direct `web/search` (overrides `BRAVE_API_KEY`). |
| `--search-rps <RPS>` | Positive finite requests-per-second cap for `web/search` (overrides `RUNVIL_SEARCH_RPS`). |
| `--plugins-dir <DIR>` | Repeatable directory searched for C-ABI shared-library plugins. |
| `--plugin <PATH>` | Explicit plugin allowlist file (disables default plugin search dirs and built-ins). |
| `--no-user-plugins`, `--no-system-plugins`, `--no-default-plugins` | Disable user, system, or all default plugins. |
| `--journal <PATH>` | SQLite journal path (overrides `RUNVIL_JOURNAL`; default `.runvil/journal.db`). |
| `--stop-before <SECTION>`, `--stop-after <SECTION>`, `--step-section`, `--step-effect` | Pause run at section or effect boundary (`--task <TASK_ID>` restricts to one task). |
| `--until-before <SECTION>`, `--until-after <SECTION>`, `--until-record <SEQ>` | Replay cutoff on `replay`/`step`/`continue` (`--until-task <ID>`, `--occurrence <N>`). |
| `--dump-store <DIR>` | Export reconstructed `store` and tool VFS files to `DIR`. |
| `--trace [PATH]` | Stream redacted JSONL trace to `PATH` (or stderr if omitted or `-`). |
| `runs [--journal <PATH>] [--json]` | List recorded runs in the journal. |
| `inspect <RUN_ID> [--usage] [--top <N>] [--diff <BASE>] [--events] [--effects] [--store] [--vfs] [--at <SEQ>] [--task <ID>] [--json]` | Audit run timeline, token accounting, effects, and reconstructed files. |

## MCP Server, `stdio` Bridge, and OS Service (`serve`, `mcp`, `service`)

Runvil exposes a single-process localhost Streamable HTTP MCP daemon (`http://127.0.0.1:8190/mcp`) so multiple Cursor windows, Claude Code sessions, and concurrent prompt runs share one `TokenRatePacer` per `(service_host, api_key)` and one global Brave Search RPS queue. Multi-hour prompts (30m-2h+) run as detached background jobs inside `runvil serve` that survive client disconnects.

| Command | Meaning |
|---|---|
| `serve [--port <PORT>] [--idle-timeout <SECONDS>] [--search-rps <RPS>] [--no-keyring]` | Run the foreground `127.0.0.1` Streamable HTTP MCP daemon (`/mcp`, `/health`) and publish `<home>/.runvil/run/daemon.json`. |
| `mcp [--url <URL>] [--port <PORT>] [--no-autostart] [--idle-timeout <SECONDS>] [--search-rps <RPS>] [--no-keyring]` | Lightweight `stdio` MCP bridge that discovers or auto-starts a single detached `runvil serve` daemon and multiplexes JSON-RPC calls onto it. |
| `service install [--port <PORT>] [--search-rps <RPS>] [--no-keyring] [--json]` | Register `runvil serve` as an OS user logon service (Windows Task Scheduler `RunvilAgentServe`, macOS LaunchAgent, or Linux `systemd --user`), start it, and print a `.cursor/mcp.json` snippet. |
| `service status \| start \| stop \| uninstall [--json]` | Inspect service registration + live health, start/stop the background daemon, or remove the OS logon service. |

MCP client configuration (`.cursor/mcp.json`, Claude Code, or Codex CLI):

- **Always-on OS service (HTTP URL, 1 process total):**
  ```json
  { "mcpServers": { "runvil": { "url": "http://127.0.0.1:8190/mcp" } } }
  ```
- **On-demand auto-start (`stdio` bridge):**
  ```json
  { "mcpServers": { "runvil": { "command": "runvil", "args": ["mcp"] } } }
  ```

MCP tools (9) and resources (`runvil://`):

- Tools: `runvil_doc`, `runvil_check`, `runvil_run`, `runvil_replay`, `runvil_step`, `runvil_continue`, `runvil_inspect`, `runvil_cancel`, `runvil_models` (plus MCP `tasks/get`, `tasks/result`, `tasks/cancel`, `tasks/list`).
- Long-running workflow: `runvil_run`/`runvil_replay`/`runvil_step`/`runvil_continue` wait up to `wait_seconds` (default 25s, `0..=120`) inline and return `{ status: "running", job_id, progress }` if still running; poll live telemetry or wait for completion with `runvil_inspect(job_id, wait_seconds)`, probe recorded journal failures with automatic `failure` digest + windowed `events`/`effects` (`from_seq`, `limit`, `tail`) + single-file `read_store`/`read_vfs`, and stop a job explicitly with `runvil_cancel(job_id)`.
- Resources: `runvil://docs/index`, `runvil://docs/model-card`, `runvil://docs/{topic}`, `runvil://models/roles` (read-only; credentials stay write-only via `runvil login` / `runvil auth`).

## Environment Variables & Exit Codes

- `RUNVIL_MODEL`, `RUNVIL_GATEWAY_URL`, `RUNVIL_GATEWAY_API_KEY`, `BRAVE_API_KEY`, `RUNVIL_SEARCH_RPS`, `BRAVE_SEARCH_BASE_URL`, `<PROVIDER>_BASE_URL`, `RUNVIL_CREDENTIALS_DIR`, `RUNVIL_JOURNAL`, `RUNVIL_INCLUDE_DIRS`, `RUNVIL_SERVE_PORT`, `RUNVIL_RUN_DIR`.
- Exit codes: `0` success/paused, `1` runtime error, `2` CLI usage/parse/`--check` failure, `3` Gateway or provider auth/config/transport failure, `4` timeout or signal cancel, `5` plugin load failure.
