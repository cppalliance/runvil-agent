# Operating `runvil` (Agent Reference)

Load this file when running, debugging, stepping, or replaying Runvil `.md` prompts with `runvil`. For Runvil prompt syntax, Lua APIs, built-in Pack tools, and error semantics, load `LANGUAGE.md`.

## Mental Model

- A Runvil prompt is a Markdown file whose sections hold prose for the model and Lua blocks for control flow.
- Every external side effect (`Chat` model round, `ToolCall`, `Timer`, `store.*` operation, and tool VFS operation) passes through the Harness and can be recorded in a local SQLite journal (`.runvil/journal.db` by default).
- Every prompt starts with an empty in-memory `store` (isolated per `execute` child prompt). The journal captures every `store` and tool VFS operation so `inspect` and `--dump-store` can reconstruct every intermediate file at any point in a run (tool VFS materialization replays recorded mutating VFS ops onto a fresh memory VFS, so pre-existing untouched `--workdir` files are not included).
- Concurrent tasks and `tasks.fanout` arms have deterministic dot-separated task IDs: main walk is `0`, its children are `0.0`, `0.1`, `0.2`, nested children are `0.1.0`, `0.1.1`, etc.
- Debugging is stateless across processes: a breakpoint pauses the run and records the clean cutoff (`paused_at_seq`). `step`, `continue`, and `replay` start a fresh child run that replays earlier records from SQLite (zero LLM or tool re-execution) and switches to live execution at the cutoff.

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
runvil --help-model
runvil doc [TOPIC...] [PLUGIN_OPTIONS]
```

- `run` is optional; bare `runvil <PROMPT_FILE> [OPTIONS]` is identical to `runvil run <PROMPT_FILE> [OPTIONS]`.
- `login` and `auth` manage API keys and custom endpoints across all 16 built-in model providers (including `unsloth` and `runpod`), `brave`, `gateway`, and any number of user-defined custom endpoints (`~/.runvil/endpoints.toml`), storing secrets in the native OS keyring (Windows Credential Manager, macOS Keychain, or Linux Secret Service) with automatic AES-256-GCM fallback vault (`~/.runvil/credentials.vault.toml`) on headless SSH/Linux. Bare `runvil login` (or `runvil auth`) opens the local `127.0.0.1` browser console; `runvil login openrouter` kicks off 1-click PKCE minting; `status`, `set`, `remove`, `test`, and `add-endpoint` manage credentials and custom endpoints from the terminal.
- `--help-model` prints a compact model entry card combining core CLI commands with the Host's live help scope index (installed Packs, tool IDs, prelude availability, and approximate sizes).
- `doc [TOPIC...]` renders Markdown documentation directly from `runvil::Host::help`: omit topics for `index`, pass `all` for the full manual (Engine reference, every installed Pack's full tool JSON schemas, authoring notes, and prelude docs), or pass one or more scopes such as `engine`, `engine/language`, `engine/tools`, `engine/var`, `web`, `urls`, `lexical`, `runvil/std`, or `std/read`.
- `replay`, `step`, and `continue` read `<RUN_ID>`'s saved prompt path, arguments, and model from the journal. Pass `[PROMPT_FILE]`, `--input`, `--input-file`, or `--model` only to override them. Each creates a new self-contained child run (`parent_run_id = <RUN_ID>`) and leaves the parent run untouched.

## Recommended AI Prompt-Authoring & Debug Loop

**Always test mid-pipeline changes via `replay` on the real prompt file - never build synthetic or standalone harness `.md` files.** Copying sections into ad-hoc test prompts risks paraphrasing drift, mocked `var`/`store` mismatches, and broken relative paths, whereas `runvil replay <RUN_ID> <PROMPT_FILE> --until-before <Section>` replays earlier stages out of SQLite in milliseconds and runs the exact section in situ.

1. **Static check first (offline, instant, zero LLM calls):**
   ```text
   runvil <PROMPT_FILE> --check --error-format json
   ```
   Checks YAML front matter, markdown heading hierarchy, Lua syntax, `prompts:` includes, `uses:` plugins, and any supplied `--input` / `--input-file` schema.

2. **Run to a breakpoint and dump intermediate `store` + VFS files:**
   ```text
   runvil <PROMPT_FILE> --journal .runvil/journal.db --stop-after Step3 --dump-store ./snap
   ```
   Runs Steps 1-3 live, stops before Step 4 starts any effect, exits `0`, prints `paused: run 1 - ...` on stderr, and writes every store file to `./snap/store/<chain_id>/...` and tool VFS file to `./snap/vfs/...`.

3. **Audit what happened (timeline, events, effects, store files):**
   ```text
   runvil inspect 1 --journal .runvil/journal.db --json
   runvil inspect 1 --journal .runvil/journal.db --effects --events --json
   runvil inspect 1 --journal .runvil/journal.db --store
   ```
   Read `./snap/store/0/...` directly with file tools or inspect with `--store`, `--vfs`, `--task <TASK_ID>`, and `--at <SEQ>` (time-travel snapshot at any record offset).

4. **Edit the failing section (e.g. `## Step3`) and replay only earlier steps:**
   ```text
   runvil replay 1 --journal .runvil/journal.db --until-after Step2 --dump-store ./snap
   ```
   Replays Steps 1-2 from SQLite with zero LLM or tool re-execution, rebuilds `var` and `store` identically, and executes edited Step 3 onward live as `run 2`.

5. **Step one section or effect at a time, or continue to the end:**
   ```text
   runvil step 1 --journal .runvil/journal.db --dump-store ./snap
   runvil step 1 --effect --journal .runvil/journal.db
   runvil continue 2 --journal .runvil/journal.db --dump-store ./snap
   ```

6. **Debug one concurrent `tasks.fanout` arm:**
   ```text
   runvil <PROMPT_FILE> --journal .runvil/journal.db --stop-before Worker --task 0.1 --dump-store ./snap
   runvil inspect 1 --journal .runvil/journal.db --task 0.1 --events --effects --json
   ```

## Options Reference

### Prompt, Input, and Output (`run`, `replay`, `step`, `continue`)

| Flag | Meaning |
|---|---|
| `<PROMPT_FILE>`, `--prompt <PATH>` | Entry Runvil `.md` file. Optional on `replay`/`step`/`continue` (defaults to parent run's prompt). |
| `--input <TEXT>` | Inline string or JSON object. Valid JSON objects pass directly; any other text (including non-object JSON literals) maps to the sole required field if it is a string, else the sole declared property if it is a string, else (when `required` is empty) the `text` string property or the sole string property, else `text`. Conflicts with `--input-file`. |
| `--input-file <PATH>` | UTF-8 JSON object file, or `-` to read JSON from stdin. |
| `-o, --output <PATH>` | Write final prompt output atomically to `PATH` instead of stdout. |
| `--include-dir <DIR>`, `--prompts-dir <DIR>` | Repeatable directory searched for `prompts:` includes (after prompt dir, before `RUNVIL_INCLUDE_DIRS`). |
| `--workdir <DIR>` | Mount real directory `DIR` as `/` for tool calls. Omitted uses an isolated in-memory VFS. `store` is always isolated in memory. |
| `--check` | (`run` only) Validate prompt, includes, plugins, and input offline, then exit without opening a journal or calling a model. |
| `--timeout <SECONDS>` | Hard wall-clock timeout in seconds (positive integer; exits with code `4`). |
| `--no-keyring` | Skip OS keyring and encrypted vault credential lookups for this run (use only CLI flags and environment variables). |
| `--error-format <text\|json>` | Diagnostic format on stderr. Use `json` when parsing errors programmatically. |

### Model & Inference Routing

Priority order:

1. `--offline` - uses `OfflineBroker` (zero LLM calls; for model-free prompts).
2. Direct cloud provider - when `--model <provider>/<model>` (or `RUNVIL_MODEL`) matches a built-in provider and neither `--gateway-url` nor `RUNVIL_GATEWAY_URL` is set.
3. Explicit Gateway - `--gateway-url <URL>` (or `RUNVIL_GATEWAY_URL`), with `--gateway-key <KEY>` (or `RUNVIL_GATEWAY_API_KEY`; optional for loopback URLs, required for non-loopback).
4. Local Gateway discovery - reads `<home>/.runvil/run/gateway.json`.

Built-in direct provider prefixes and their API key environment variables:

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
| `runpod/<endpoint_id>/<model>` (or `runpod/<model>` with saved RunPod Base URL) | `RUNPOD_API_KEY` |
| `<custom-id>/<model>` (added via `runvil login` or `runvil auth add-endpoint`) | `RUNVIL_CUSTOM_<ID>_API_KEY` |

Direct cloud providers synthesize a single-model catalog entry (`context = 200,000`, `thinking = Never`), except `gemini/<model>` (and `google/<model>`), which advertises `context = 1,048,576`, `max_output = 65,536`, and `thinking = Switchable`. Both direct and Gateway model/catalog HTTP clients, as well as `web/search`, automatically retry transient pre-stream `429`, `502`, `503` (and `529`), and `504` responses with jittered backoff honoring `Retry-After`, `retry-after-ms`, and JSON `retryDelay` hints (up to `3` model retries `<= 65s` and `2` search retries `<= 10s`; hard/daily/monthly `429` quota lockouts fail fast).

### Plugins & Web Search

Built-in linked packs enabled by default: `runvil/std`, `runvil/web`, `runvil/urls`, `runvil/lexical`, `runvil/bash`. `web/search` runs either directly against Brave Search when `BRAVE_API_KEY` or `--brave-key` is set in direct provider mode (paced at `1.0` req/s by default, configurable via `--search-rps` / `RUNVIL_SEARCH_RPS`) or through a Runvil Gateway (keyed or keyless loopback; unpaced unless `--search-rps` / `RUNVIL_SEARCH_RPS` is set). `--offline` disables `web/search`.

| Flag | Meaning |
|---|---|
| `--brave-key <KEY>` | Brave Search API key for direct `web/search` when running without a Gateway (overrides `BRAVE_API_KEY`). |
| `--search-rps <RPS>` | Positive finite requests-per-second limit for `web/search` (overrides `RUNVIL_SEARCH_RPS`; default `1.0` req/s on direct Brave, unpaced on Gateway unless set; invalid values exit `2`). |
| `--plugins-dir <DIR>` | Repeatable directory searched for C-ABI shared-library plugins after the prompt directory. |
| `--plugin <PATH>` | Repeatable explicit allowlist file. Passing `--plugin` unconditionally disables built-ins and default search dirs (`prompt_dir`, user, system), while still scanning any `--plugins-dir` passed on the CLI. |
| `--no-user-plugins` | Skip `~/.runvil/plugins`. |
| `--no-system-plugins` | Skip system Runvil plugins directory. |
| `--no-default-plugins` | Skip user dir, system dir, and built-in linked plugins. |

### Journal, Breakpoints, Stepping, and Store Audit

| Flag | Meaning |
|---|---|
| `--journal <PATH>` | SQLite journal path (overrides `RUNVIL_JOURNAL`). Defaults to `.runvil/journal.db` whenever breakpoints, `--dump-store`, `replay`, `step`, `continue`, `runs`, or `inspect` are used. |
| `--stop-before <SECTION>` | Pause on live `section_started` for `SECTION` before any effect of `SECTION` runs. |
| `--stop-after <SECTION>` | Pause on live `section_finished` for `SECTION` before the next section's effects run. |
| `--step-section` | Pause after the first live `section_finished`. Default on `step`. |
| `--step-effect` | Pause right after the first live non-render, non-dropped effect answer (`Chat`, `ToolCall`, `Timer`, or `Vfs`). Alias `--effect` on `step`. |
| `--task <TASK_ID>` | Restrict `--stop-before`, `--stop-after`, `--step-section`, `--step-effect`, or `inspect` output to one task ID (e.g. `0` or `0.1`). |
| `--dump-store <DIR>` | Export all materialized stores (`<DIR>/store/<chain_id>/...`) and tool VFS files (`<DIR>/vfs/...`). Runs on completion, pause, and runtime error (runs silently on runtime error; skipped on `--timeout`/signal exit code `4` and on replay divergence or recorder errors). |
| `--trace [PATH]` | Stream redacted JSONL trace to `PATH`, or stderr if omitted or `-`. Works alongside `--journal` (replayed records nest `"replayed": true` inside `payload`: `{"replayed": true, "record": ...}`). |

Only one breakpoint flag (`--stop-before`, `--stop-after`, `--step-section`, `--step-effect`) may be set per invocation.

### Replay Cutoffs (`replay`, `step`, `continue`)

| Flag | Meaning |
|---|---|
| `--until-before <SECTION>` | Replay up to right before `SECTION` starts, then cut over to live. |
| `--until-after <SECTION>` | Replay through `SECTION` finishing, then cut over to live. |
| `--until-record <SEQ>` | Replay exact records `0..SEQ`, then cut over to live. |
| `--until-task <TASK_ID>` | Filter `--until-before` / `--until-after` to a specific task ID (independent of `--task` for live breakpoints). |
| `--occurrence <N>` | 1-based occurrence index when a section runs multiple times (default `1`). |

Only one cutoff flag (`--until-before`, `--until-after`, `--until-record`) may be set per invocation. If omitted, `replay`, `step`, and `continue` default to the parent run's `paused_at_seq` (or end of run).

### Inspection (`runs`, `inspect`)

| Command / Flag | Meaning |
|---|---|
| `runs [--journal <PATH>] [--json]` | List all recorded runs with `run_id`, `status` (`running`, `completed`, `paused`, `canceled`, `failed`), `parent_run_id`, `replayed_records`, `record_count`, `paused_at_seq`, `prompt`, and `model`. Never creates a missing journal file. |
| `inspect <RUN_ID>` | Default view shows run metadata (including a compact token/latency `usage:` summary when model calls occurred), per-section token/latency table, section timeline (`[start..end]`, `task`, `section`, `rounds`, `tools`, `store_writes`), and store/VFS file index with byte sizes. |
| `--usage` | Show the focused per-section token, cache hit %, reasoning, tool-call, and latency table plus `TOTAL` row (in `--json` mode, also includes all per-call entries under `usage.calls`). |
| `--top <N>` | Rank the top `N` individual `Chat` calls by `uncached_prompt_tokens + completion_tokens` (`usage.top_calls` in `--json` mode). |
| `--diff <BASE_RUN_ID>` | Compare grand-total and per-section token, cache hit, tool-call, and latency deltas against `BASE_RUN_ID` in the same journal (`diff` in `--json` mode). |
| `--events` | Include all recorded `Event` entries (text shows `seq`, `task`, event kind, `section`, and payload preview; `--json` emits `{seq, task_id, task_seq, kind: "event", effect_id, payload}` with event kind and `section` inside `payload`). |
| `--effects` | Include all recorded `Effect` and `Answer` entries, including model `metrics` (`usage` and `client` timings) on `Chat` `Answer` records. |
| `--store` | Include full UTF-8 contents of every reconstructed prompt store file. |
| `--vfs` | Include full UTF-8 contents of every reconstructed tool VFS file. |
| `--dump-store <DIR>` | Export materialized store and VFS files at `--at` (or end) to `DIR`. |
| `--at <SEQ>` | Truncate inspection, usage summary, and store/VFS materialization to records `0..SEQ` (time-travel audit). |
| `--task <TASK_ID>` | Filter `usage`, `timeline`, `--events`, and `--effects` to one task ID. |
| `--json` | Emit one redacted JSON document to stdout (including `usage` and optional `diff`). |

### Credentials & OS Keyring (`auth`)

Credential lookup precedence on live runs: `CLI flag` -> `Process environment variable` -> `OS Keyring` -> `Encrypted local vault (~/.runvil/credentials.vault.toml)` (disabled when `--no-keyring`, `--check`, or `--offline` is passed). In interactive TTY sessions (`--error-format text`), missing or HTTP `401`/`403` rejected provider keys offer to launch `runvil auth` pre-focused on the failing provider and retry automatically once saved.

| Command | Meaning |
|---|---|
| `login [<PROVIDER>] [--no-open]` | Launch the local `127.0.0.1` Runvil Credentials Console (optionally focused on `<PROVIDER>`, or starting 1-click PKCE when `<PROVIDER>` is `openrouter`). |
| `auth [ui] [--focus <PROVIDER>] [--no-open]` | Launch the local `127.0.0.1` Runvil Credentials Console in the system browser. |
| `auth status [--json]` | Show active keystore backend, source (`env`, `keyring`, `vault`, `unset`), and masked hints for all built-in and custom endpoints. |
| `auth set <PROVIDER> [--url <URL>] [--stdin] [--verify]` | Store or replace a key (and optional custom Base URL) via masked TTY prompt or `--stdin`. |
| `auth add-endpoint <ID> --url <URL> [--name <TITLE>] [--dialect <openai\|anthropic\|gemini>] [--stdin]` | Register or update a custom endpoint usable via `--model <ID>/<MODEL>` (you can register multiple RunPod, Unsloth, or vLLM endpoints). |
| `auth remove <PROVIDER>` | Delete a stored key (and custom endpoint entry when `<PROVIDER>` is user-defined). |
| `auth test [<PROVIDER>] [--json]` | Probe one or all configured credentials against their upstream endpoints. |
| `auth login openrouter [--no-open]` | Mint and save an `OPENROUTER_API_KEY` in one click via browser OAuth PKCE. |

## Environment Variables

- `RUNVIL_MODEL` - default `--model`
- `RUNVIL_GATEWAY_URL` - default `--gateway-url`
- `RUNVIL_GATEWAY_API_KEY` - default `--gateway-key` (always redacted from diagnostics, traces, and inspect output)
- `BRAVE_API_KEY` - default `--brave-key` for direct Brave `web/search` when running without a Gateway (always redacted from diagnostics, traces, and inspect output)
- `RUNVIL_SEARCH_RPS` - default `--search-rps` positive finite requests-per-second cap for `web/search` (invalid values exit `2`)
- `BRAVE_SEARCH_BASE_URL` - override Brave Search API base URL for direct `web/search` (default `https://api.search.brave.com/res/v1`)
- `<PROVIDER>_BASE_URL` (defined per entry in `providers.toml`, such as `GEMINI_BASE_URL`, `ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL`, `OPENROUTER_BASE_URL`, `MOONSHOT_BASE_URL`, `DASHSCOPE_BASE_URL`) - override a direct provider's default API base URL
- `RUNVIL_CREDENTIALS_DIR` - override the encrypted fallback vault directory (and use vault-only mode without touching the host OS keyring)
- `RUNVIL_JOURNAL` - default `--journal`
- `RUNVIL_INCLUDE_DIRS` - OS path-list of extra prompt include directories (searched after prompt dir and `--include-dir`)

## Exit Codes & Diagnostics

| Exit Code | Meaning |
|---|---|
| `0` | Success (completed run, `--check` passed, breakpoint `paused`, `runs`, or `inspect` succeeded). |
| `1` | Runtime error (Lua runtime error, tool failure, `model_required`, runtime `RequirementsUnmet` such as a `--model` absent from the catalog, unmet `models:` role requirement, or `uses: [user]`, journal I/O error, replay divergence). |
| `2` | Usage, parse, schema, or `--check` failure (invalid flags, invalid `--workdir`, missing journal file `journal.not_found` on `inspect`/`replay`/`step`/`continue`, YAML/Lua compile error, unsupported `runvil:` version, missing include, invalid `args`, parse-time `uses:` failure). |
| `3` | Gateway or direct provider configuration/auth/transport failure. |
| `4` | Run canceled by `--timeout`, `SIGINT`, or `SIGTERM`. |
| `5` | Plugin discovery or load failure. |

With `--error-format json`, stderr emits one JSON object (including `prose`, the sanitized model-facing summary from `runvil::Error::prose` for any calling model or automation):

```json
{
  "code": "lua.compile",
  "file": "pipeline.md",
  "line": 42,
  "column": 18,
  "message": "...",
  "prose": "...",
  "facts": {},
  "fix": "..."
}
```

## Notes for Automated Debugging

- **Keep stdout clean:** Final prompt text goes to stdout; `recorded: run <ID> (...)` (with compact call, uncached/cached input, output/reasoning token, and model-time totals when LLM calls occurred), `paused: run <ID> ...`, `dumped: <N> files to <DIR>` (on `run`/`replay`/`step`/`continue`; `inspect --dump-store` prints `dumped:` in its stdout report), warnings, and errors go to stderr.
- **Replay divergence:** If you edit a section *before* your `--until-*` cutoff, replay stops immediately with `replay diverged at record <N>` naming what the journal held vs. what the prompt produced, and marks the forked child run `failed` in `runs` (keeping the parent run intact) so subsequent `run` or `replay` commands proceed immediately. Move the cutoff earlier (before the edited section) and re-run `replay`.
- **Journal self-healing & forced-cancel cleanup:** Starting a new `run` checks `unfinished()` first and abandons any leftover `running` row from a prior interrupted invocation (printing a warning on stderr, or returning `journal.in_use` if another live `runvil` session holds `<journal>-lck`). Forced `--timeout`/signal aborts and recorder errors also mark the active run `failed` in SQLite so `journal.db` stays usable across interrupted or diverged runs.
- **Secrets are redacted everywhere:** Gateway keys, Brave Search keys, provider API keys, `Authorization` headers, `Bearer` tokens, and common API-key prefixes are scrubbed from stderr diagnostics, `--trace`, `runs`, and `inspect` output.
