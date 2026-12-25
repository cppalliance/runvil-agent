# `runvil` Command-Line Reference

## Subcommands

```text
runvil [run] <PROMPT_FILE> [OPTIONS]
runvil <replay|step|continue> <RUN_ID> [PROMPT_FILE] [OPTIONS]
runvil runs [--journal <PATH>] [--json]
runvil inspect <RUN_ID> [INSPECT_OPTIONS]
runvil <login|auth|models|serve|mcp|service> --help
runvil --help-model
runvil doc [TOPIC...] [PLUGIN_OPTIONS]
```

`runvil doc` lists installed topics. `--help-model` adds a worked example. Request `all`, `cli`, `engine`, a Pack (`std` or `runvil/std`) or one tool (`std/read`). Combine topics: `runvil doc engine/language engine/models`.

## Inspect a recording or run it again

`runs` and `inspect` need only the read-only journal. Repeat custom paths:

```sh
runvil runs --journal runs.db
runvil inspect 1 --journal runs.db --manifest --json
runvil inspect 1 --journal runs.db --source report.md
runvil inspect 1 --journal runs.db --rounds --tail 3
runvil inspect 1 --journal runs.db --details --from-seq 10 --limit 5
```

`replay`, `continue` and `step` **fork a child run** in a writable journal. Lua restarts, rebuilds stores and checks requests and events against the recorded prefix. Mismatches stop replay. The child reuses recorded answers through the cutoff, then runs live.

- Omit the prompt to reuse archived sources and input. Replay requires a complete setup and prefix, even for inspectable older journals.
- Pass `--prompt report.md` or a positional file to replace the entire graph, including in-place edits.
- A nonempty prefix pins the catalog, roles and route. To switch models use `--until-record 0`. This preserves seed, logical start and parent but repeats **all** work, including writes.

Resupply trusted Plugins for setup and preludes. Replay skips discovery, inference, renders and tool calls, restoring successful memory filesystem writes. After skipping an external Plugin call or render, Agent blocks live calls and renders across that Plugin's Packs because private state may differ. Bundled Plugins support continuation.

Live work checks endpoint identity and uses current credentials. An unanswered request at the cutoff can run live. `--offline` permits recorded answers, tools and writes. Repeat `--workdir` for live access to disk as it is now.

## Debug a prompt in stages

Suppose Prepare reads input, Format saves a draft and Publish writes it. Use a scratch directory, your IDs and the pause's `run.paused_at_seq` (here 16).

```sh
runvil report.md --input hi --check --error-format json
runvil report.md --input hi --offline --workdir . --stop-after Prepare
runvil step 1 --offline --workdir .
runvil inspect 2 --json
runvil inspect 2 --at 16 --store --events --effects
runvil continue 2 --offline --workdir .
```

Follow each child ID. The default cutoff is the parent's clean pause or end. `step` stops after the next live section; `step 2 --effect` targets the next live answer except renders and drops.

`--at 16` shows records 0 through 15, excluding later cleanup. Inspection can look inside calls. Breakpoints wait for safety across all tasks, even with `--task`. Unsafe cutoffs suggest alternatives. Check which writes would repeat.

After editing Format, replace `continue 2` with:

```sh
runvil replay 2 --prompt report.md --until-before Format --offline --workdir .
```

For failures, use `facts.run_id` and `facts.journal` from JSON diagnostics. `run.result` precedes any `--output` write failure.

## Prompt, Input, Output, and Execution Flags (`run`, `replay`, `step`, `continue`)

| Flag | Meaning |
|---|---|
| `<PROMPT_FILE>`, `--prompt <PATH>` | Entry `.md` file. |
| `--input <TEXT>` | JSON object or text for the sole string parameter or `text`. |
| `--input-file <PATH>` | Instead supply a UTF-8 JSON object from file or `-` (stdin). |
| `-o, --output <PATH>` | Atomic file output instead of stdout. |
| `--include-dir`, `--prompts-dir` | Repeatable paths between prompt directory and `RUNVIL_INCLUDE_DIRS`. |
| `--workdir <DIR>` | Mount as `/` instead of isolated memory. Lua `store` stays separate. |
| `--check` | `run` only. Offline validation of prompts, Plugins and supplied input before execution or journaling. Every linked prompt including the entry needs `runvil: 0`. |
| `--offline` | Block live inference. Fresh runs get an empty catalog. |
| `--model <NAME>` | Override `RUNVIL_MODEL` and stored `default` with `provider/model` or Gateway ID. |
| `--role <ROLE=MODEL>` | Repeatable, e.g. `--role strong=anthropic/claude-opus-4-6`. |
| `--no-keyring` | Use flags and environment only. |
| `--timeout <SECONDS>` | Request cancellation. Cleanup can take longer. |
| `--error-format <text\|json>` | Stderr diagnostics (default `text`). |

## Model Routing, Role Bindings, and `runvil models`

Run `runvil models --provider gemini` for live IDs. Bind `--model gemini/gemini-2.5-flash` directly. Roles can mix providers and share pacing per host and key. In `openrouter/google/model`, `openrouter` selects the endpoint and `google/model` names the model.

The Gateway is optional. After `--offline`, explicit `--gateway-url` or `RUNVIL_GATEWAY_URL` wins (key: `--gateway-key` or `RUNVIL_GATEWAY_API_KEY`). A saved Gateway beats saved direct roles. Local Gateway discovery via `~/.runvil/run/gateway.json` comes last.

Loopback requests can omit keys. Set `UNSLOTH_BASE_URL` to the API root (e.g. `http://127.0.0.1:9999/v1`) for another port or keyless discovery.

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

`runvil models [--provider <ID>] [--json]` queries configured providers. `runvil models role [--json]` lists stored bindings. Use `runvil models role fast gemini/gemini-2.5-flash` to save one. Replace the ID with `--clear` to inherit `default`, as unbound `strong`, `fast`, `small` and `creative` do.

### Reasoning and token limits

Check `runvil doc engine/models` for your binary. Core `04021488` supports `models.use("strong", {max_tokens = 8192})`. The following Lua options require newer Core help advertising `effort` and `thinking_budget`. Direct inference uses the selected deployment's profile. Gateway support depends on its own catalog and implementation.

```lua
local review = models.get("strong", {effort = "highest", max_tokens = 8192})
return models.infer(review, prose)
```

`get` leaves the current model unchanged; `use` switches it. Choose an exact `effort_levels` entry or `lowest`/`highest`. `review.effort` reports the resolved level, for example `high` for `highest` on Carbon. `default_effort` describes the active level when enabled, even if the model defaults to off.

For numeric routes, replace `effort` with a positive `thinking_budget` within `budget_range.min` and `.max` (inclusive). This requests reasoning tokens, not a fixed spend. Combine controls only where both work independently. `thinking = false` requires actual off. Role requirements still apply. Unknown capabilities can allow plain calls but block explicit controls.

`max_tokens` caps each generation, including reasoning where counted. Check `max_output` separately from `context`. With `context_kind = "shared"`, input plus reserved output must fit the window; `independent` limits apply separately. A local server can load a smaller window than the model supports. Discovery alone proves neither limits nor controls.

## Credentials & OS Keyring (`login`, `auth`)

Keys, roles and endpoints use the OS keyring or encrypted fallback `~/.runvil/credentials.vault.toml`.

| Command | Meaning |
|---|---|
| `login [PROVIDER] [--no-open]` | Local credentials console or OpenRouter OAuth. |
| `auth [ui] [--focus PROVIDER] [--no-open]` | Local browser console. |
| `auth status [--json]` | Backend, source and masked hints. |
| `auth set PROVIDER [--url URL] [--stdin] [--verify]` | Masked input or stdin. Verification tests the supplied or effective URL before saving changes. |
| `auth add-endpoint ID --url URL [--name TITLE] [--dialect openai\|anthropic\|gemini] [--stdin]` | Configure `--model ID/MODEL`. |
| `auth remove PROVIDER` | Remove key and any custom endpoint. |
| `auth test [PROVIDER] [--json]` | Probe model or search credentials. |
| `auth login openrouter [--no-open]` | Save an OAuth PKCE key. Ctrl+C exits `4`. |

## Plugins, Web Search, Journal, and Inspection

| Flag / Subcommand | Meaning |
|---|---|
| `--brave-key KEY`, `--search-rps RPS` | Direct search key and positive finite requests per second. |
| `--plugins-dir DIR`, `--plugin PATH` | Repeatable search directory or allowlist file replacing defaults and built-ins. |
| `--no-user-plugins`, `--no-system-plugins`, `--no-default-plugins` | Disable user, system or all defaults. |
| `--journal PATH` | Record in SQLite. Overrides `RUNVIL_JOURNAL`. Breakpoints, dumps and replay default to `.runvil/journal.db`; ordinary runs default to unrecorded. |
| `--stop-before SECTION`, `--stop-after SECTION`, `--step-section`, `--step-effect` | One live breakpoint, optionally restricted by `--task ID`. |
| `--until-before SECTION`, `--until-after SECTION`, `--until-record N` | Replay to a section (`--until-task ID`, `--occurrence N` starting at 1) or reuse the first N records. |
| `--dump-store DIR` | Export unredacted `store/<chain>/` and `vfs/` files. Also on `inspect`. |
| `--trace [PATH]` | Redacted JSONL to file or stderr (omitted or `-`). |

### Inspection options

- `--manifest` shows saved setup, catalog, roles and Plugins. Replay uses recorded profiles and choices. `--sources` previews prompts; `--source NAME` selects from `source_index`.
- `--rounds --json` shows tools and `request.binding`. `--details --json` pairs payloads with typed details and any raw exchanges. In recordings with reasoning controls, `payload.Chat` stores requested `effort` and `thinking_budget` alongside resolved `effective` settings. Compare `detail.Chat.binding.requested_options` with resolved `options` and the role constraint `required_thinking`. Older journals may omit these fields.
- For either view use `--from-seq N` (inclusive) and `--limit N` or `--tail N` (default 50, maximum 200). `--max-bytes N` bounds previews per field or payload (default 32768).
- `--usage`, `--top N`, `--diff RUN_ID`: section totals, costly calls and same-journal comparisons. `--events`, `--effects`: events and compact requests/answers. Filter with `--task ID` or `--at N` (exclusive).
- `--store`, `--vfs`: known UTF-8 files at finish or pause. `--at` rebuilds confirmed changes. Appending to unknown content can populate `manifest.vfs_unavailable`.

Protect journals, side files and exports. Sources, messages, tools and debug data can expose secrets beyond display redaction.

### Close and copy a journal

Let cancellation finish. After interruption keep the database, `-wal` and `-shm` together. Inspect before recording again: a fresh run marks a stale unfinished latest row failed.

`journal checkpoint pending` or `facts.checkpoint_pending` means committed data may still be in the WAL. End old reads, then retry `Journal::checkpoint` or `PRAGMA main.wal_checkpoint(TRUNCATE)` on the original. Copy the main file alone only after success (`0, 0, 0`) with writers idle. For live journals use SQLite's backup API. Verify with `runs` and `inspect`.

## MCP Server, `stdio` Bridge, and OS Service (`serve`, `mcp`, `service`)

`runvil serve` runs a foreground loopback daemon (`/mcp`, `/health`, `~/.runvil/run/daemon.json`). `runvil mcp` bridges stdio and discovers or starts it (`--url`, `--no-autostart`). Both take `--idle-timeout SECONDS`, `--port PORT`, `--search-rps RPS` and `--no-keyring`.

`runvil service install` accepts `--port`, `--search-rps` and `--no-keyring`, registers and starts a login service and prints client config. Use `service status`, `start`, `stop` or `uninstall`. Service commands accept `--json`.

CLI and MCP direct Web searches share pacing per Brave key including retries (default 1 RPS; flags override `RUNVIL_SEARCH_RPS`). Changing root or rate preserves pending waits. Keys resolve from flags, `BRAVE_API_KEY`, then saved credentials. Trusted Plugins receiving the resource can read it. Rotation affects new jobs. Live continuation uses current credentials and the recorded deployment and rate unless you override the rate. Change deployment at record zero.

Choose one `.cursor/mcp.json` configuration:

- **Always-on OS service (HTTP URL, 1 process total):**
  ```json
  { "mcpServers": { "runvil": { "url": "http://127.0.0.1:8190/mcp" } } }
  ```
- **On-demand auto-start (`stdio` bridge):**
  ```json
  { "mcpServers": { "runvil": { "command": "runvil", "args": ["mcp"] } } }
  ```

### Author and debug with MCP

1. Call `runvil_doc` for the index, then pass `{"topics":["engine/models"]}` or read `runvil://docs/engine/models`. Try `runvil://docs/model-card`, `runvil_models` and `runvil_check`.
2. Set `journal` on `runvil_run` to record. Required journals default to `RUNVIL_JOURNAL`, then workdir, prompt parent or daemon run directory. `:memory:` lasts one execution. Separate concurrent writers.
3. `wait_seconds: 0` returns immediately (default 25, max 120). Jobs survive disconnects. Poll `runvil_inspect` by `job_id`, even after `runvil_cancel`. Check `warnings` before shutdown.
4. Inspect by `journal` and `run_id`. Set `at` to `pause_seq` and choose `view`: `summary`, `usage`, `events`, `effects`, `manifest`, `sources`, `rounds` or `details`. Select with `source`, `tail`, `read_store` or `read_vfs`.
5. `runvil_replay` takes edits via `prompt` and cutoffs `until_before`, `until_after` or `until_seq` (0 repeats everything). `runvil_step` and `runvil_continue` fork at pause or end. Repeat `workdir` for disk access.

Resources include `runvil://docs/index`, `runvil://docs/{topic}` and `runvil://models/roles`. The server also supports MCP `tasks/get`, `tasks/result`, `tasks/cancel` and `tasks/list`.

## Environment Variables & Exit Codes

- `RUNVIL_MODEL`, `RUNVIL_GATEWAY_URL`, `RUNVIL_GATEWAY_API_KEY`, `BRAVE_API_KEY`, `RUNVIL_SEARCH_RPS`, `BRAVE_SEARCH_BASE_URL`, `<PROVIDER>_BASE_URL`, `RUNVIL_CREDENTIALS_DIR`, `RUNVIL_JOURNAL`, `RUNVIL_INCLUDE_DIRS`, `RUNVIL_SERVE_PORT`, `RUNVIL_RUN_DIR`.
- Exit codes: `0` success/paused, `1` runtime error, `2` CLI usage/parse/`--check` failure, `3` Gateway or provider auth/config/transport failure, `4` timeout or signal cancel, `5` plugin load failure.
