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
- `runvil doc` lists the topics available with the installed Packs. Use `all` for the manual, `cli` for this reference, or `engine` for the language and all Lua globals.
- Request related topics together. For example, `runvil doc engine/language engine/tasks` covers prompt syntax and `tasks.fanout`. Use a Pack ID (`std`), a qualified name (`runvil/std`), or a single tool (`std/read`) for Pack documentation.

## Debug a prompt in stages

Suppose `report.md` has three sections. Prepare reads the input, Format saves a draft in `store`, and Publish uses `std/write`. Use a scratch directory and substitute your run IDs. In this example, the first inspection shows `run.paused_at_seq` is 16.

```sh
runvil report.md --input hi --check --error-format json
runvil report.md --input hi --offline --workdir . --stop-after Prepare
runvil step 1 --offline --workdir .
runvil inspect 2 --json
runvil inspect 2 --at 16 --store --events --effects
runvil continue 2 --offline --workdir .
```

- **Follow the run ID.** Each `step`, `continue` or `replay` creates a new run. The default cutoff is the parent's pause or, without a pause, its end. Two calls to `step 1` start at the same point. Use `step 2 --effect` to advance one effect from run 2.
- **Inspect the pause.** A journal can include later events. Pass `run.paused_at_seq` to `--at`. Here `--at 16` shows records 0 through 15. Use `--store` to print the draft or `--dump-store ./snap` to save it.
- **Keep the environment.** The prompt path and input default to the parent's. Repeat any custom `--journal` path on every command. Repeat `--workdir` for disk access. Without it, a successful write can exist only in memory. Recover the files with `runvil inspect 3 --vfs --dump-store ./snap` under `snap/vfs/`.
- **Keep model settings available.** Switching a Gateway run to `--offline` can fail catalog lookup even when every inference is recorded.

A recorded failure reports its run ID and journal path. In JSON diagnostics, look for `facts.run_id` and `facts.journal`. Use `runvil runs` with the same journal to find earlier runs.

For a failed run, `run.paused_at_seq` is null. Omit `--at` to see the final state. For example, if run 3 failed in Publish, inspect the stored text and the events leading up to the error before retrying.

```sh
runvil inspect 3 --events --effects --store
```

If the draft needs changes, edit Format before continuing. In place of `continue 2`, reuse Prepare and run from Format onward. Substitute `step` for `replay` to pause after the edited section.

```sh
runvil replay 2 --until-before Format --offline --workdir .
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
| `--check` | (`run` only) Validate the prompt, includes, plugins, and supplied input offline without opening a journal or executing the prompt. The entry file and every prompt reachable through `prompts:` must declare `runvil: 0`. |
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

Built-in direct provider prefixes (from `providers.toml` in `runvil-keys`):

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
| `auth set <PROVIDER> [--url <URL>] [--stdin] [--verify]` | Store a key from a masked prompt or stdin. Verification uses the supplied URL first, otherwise the provider's effective URL. A rejected probe leaves the saved key and URL unchanged. |
| `auth add-endpoint <ID> --url <URL> [--name <TITLE>] [--dialect <openai\|anthropic\|gemini>] [--stdin]` | Register or update a custom endpoint usable via `--model <ID>/<MODEL>`. |
| `auth remove <PROVIDER>` | Delete a stored key (and custom endpoint when user-defined). |
| `auth test [<PROVIDER>] [--json]` | Probe one or all configured credentials against their upstream `/models` or search endpoints. |
| `auth login openrouter [--no-open]` | Mint and save an `OPENROUTER_API_KEY` via browser OAuth PKCE. Ctrl+C while waiting for the callback exits with code `4`. |

## Plugins, Web Search, Journal, and Inspection

| Flag / Subcommand | Meaning |
|---|---|
| `--brave-key <KEY>` | Brave Search API key for direct `web/search` (overrides `BRAVE_API_KEY`). |
| `--search-rps <RPS>` | Positive finite requests-per-second cap for `web/search` (overrides `RUNVIL_SEARCH_RPS`). |
| `--plugins-dir <DIR>` | Repeatable directory searched for C-ABI shared-library plugins. |
| `--plugin <PATH>` | Explicit plugin allowlist file (disables default plugin search dirs and built-ins). |
| `--no-user-plugins`, `--no-system-plugins`, `--no-default-plugins` | Disable user, system, or all default plugins. |
| `--journal <PATH>` | Enable recording at this SQLite path. A plain run skips recording unless this flag or `RUNVIL_JOURNAL` is set. Breakpoints, store dumps and replay use a journal automatically, falling back to `.runvil/journal.db`. |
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

For Cursor's `.cursor/mcp.json` and other clients that accept `mcpServers` JSON, choose one configuration.

- **Always-on OS service (HTTP URL, 1 process total):**
  ```json
  { "mcpServers": { "runvil": { "url": "http://127.0.0.1:8190/mcp" } } }
  ```
- **On-demand auto-start (`stdio` bridge):**
  ```json
  { "mcpServers": { "runvil": { "command": "runvil", "args": ["mcp"] } } }
  ```

### Author and debug with MCP

1. Call `runvil_doc` without arguments for the index. Read `runvil://docs/model-card` for a first prompt. Check edits with `runvil_check`. Use `runvil_models` to inspect model choices.
2. Reuse the returned `journal` and `run_id` for replay. An explicit path overrides `RUNVIL_JOURNAL`. With neither set, a breakpoint or `dump_store` uses the workdir, then the prompt's parent, then the daemon run directory. A `:memory:` journal is temporary.
3. For a long job, set `wait_seconds` to 0 (default 25, maximum 120). If still running, poll `runvil_inspect` with `job_id` and `wait_seconds`. Disconnecting leaves the job running. Use `runvil_cancel` to stop it.
4. For a recording, pass the returned `journal` and `run_id` to `runvil_inspect`. Set `at` to the paused result's `pause_seq`. Check `failure`, request recent events with `view` and `tail`, or use `read_store` or `read_vfs` for one file.
5. After editing Format, use `runvil_replay` with `until_before` set to `Format`. For an unchanged pause, use `runvil_step` or `runvil_continue`. Follow each new run ID. Repeat `offline` to disable model calls and `workdir` to mount files on disk.

Resources include `runvil://docs/index`, `runvil://docs/{topic}` and `runvil://models/roles`. The server also supports MCP `tasks/get`, `tasks/result`, `tasks/cancel` and `tasks/list`.

## Environment Variables & Exit Codes

- `RUNVIL_MODEL`, `RUNVIL_GATEWAY_URL`, `RUNVIL_GATEWAY_API_KEY`, `BRAVE_API_KEY`, `RUNVIL_SEARCH_RPS`, `BRAVE_SEARCH_BASE_URL`, `<PROVIDER>_BASE_URL`, `RUNVIL_CREDENTIALS_DIR`, `RUNVIL_JOURNAL`, `RUNVIL_INCLUDE_DIRS`, `RUNVIL_SERVE_PORT`, `RUNVIL_RUN_DIR`.
- Exit codes: `0` success/paused, `1` runtime error, `2` CLI usage/parse/`--check` failure, `3` Gateway or provider auth/config/transport failure, `4` timeout or signal cancel, `5` plugin load failure.
