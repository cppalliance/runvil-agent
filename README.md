# runvil-agent

Standalone CLI Host for running, checking, recording, replaying, and debugging [Runvil](LANGUAGE.md) `.md` prompts on top of `runvil-core`.

## Highlights

- Runs Markdown + Lua 5.5 Runvil prompts directly from the command line, with static offline validation (`--check`).
- Routes model inference to `--offline`, direct cloud providers (`--model <provider>/<model>` with standard API key env vars), an explicit Runvil Gateway (`--gateway-url`), or a local Gateway (`~/.runvil/run/gateway.json`).
- Ships five built-in Packs (`runvil/std`, `runvil/web`, `runvil/urls`, `runvil/lexical`, `runvil/bash`) and discovers external C-ABI plugins.
- Supports direct Brave Search (`BRAVE_API_KEY` / `--brave-key`) or Gateway-backed `web/search` with configurable rate limiting (`--search-rps`).
- Records every model round, tool call, timer, `store`, and VFS side effect in a local SQLite journal (`.runvil/journal.db`), enabling section/effect breakpoints, time-travel inspection (`runs`, `inspect`), store dumps (`--dump-store`), and zero-re-execution prefix replay (`replay`, `step`, `continue`).
- Streams secret-redacted JSONL traces (`--trace`) and structured JSON diagnostics (`--error-format json`).

## Installation

### macOS and Linux

```sh
sh -c 'script="$(curl -fsSL https://raw.githubusercontent.com/cppalliance/runvil-agent/master/install.sh)" && sh -c "$script"'
```

Supported targets are Linux (`x86_64`, `aarch64`, glibc 2.35 or newer) and macOS (`arm64`, `x86_64`).
The installer adds the install directory to your shell profile for new shells (set `RUNVIL_NO_MODIFY_PATH=1` to skip profile edits, or export `ZDOTDIR` when using a custom Zsh config directory) and prints the `export PATH=...` command for the current shell.
Set `RUNVIL_AGENT_VERSION` to pin a release tag (defaults to `latest`) and `RUNVIL_INSTALL_DIR` to change the destination directory (defaults to `$HOME/.local/bin`).

### Windows (PowerShell)

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/cppalliance/runvil-agent/master/install.ps1)))
```

Supported targets are Windows (`x86_64`, `arm64`, falling back to `x86_64` on older releases without an ARM64 archive).
Pass `-Version`, `-InstallDir` (defaults to `$env:LOCALAPPDATA\Runvil\bin`), `-Target`, or `-NoModifyPath` directly after the scriptblock, or set `RUNVIL_AGENT_VERSION`, `RUNVIL_INSTALL_DIR`, and `RUNVIL_TARGET` in the environment.

### GitHub Actions

Install a verified prebuilt binary onto `PATH` without building from source:

```yaml
- uses: cppalliance/runvil-agent@v0
  with:
    version: latest
```

The moving major tag `@v0` tracks the latest compatible `v0` action wrapper, while `version` defaults to `latest` across all published releases independently of the action ref.
Pin an exact release tag for both (for example `@v0.2.0` and `version: v0.2.0`) for reproducible workflows.
The action also exposes `steps.<id>.outputs.binary-path` with the absolute path to the installed binary.

Example pull-request code review prompt (`.github/prompts/review.md`):

````markdown
---
name: review
description: Review a pull request diff for bugs, security issues, and regressions
runvil: 0
args:
  type: object
  required: [diff]
  properties:
    diff:
      type: string
      description: Unified git diff to review
---

# Pull Request Code Review

## Review

Review the following unified diff for bugs, security issues, and regressions.
Report concrete findings with file paths and line numbers, or state that no issues were found.

```lua
return models.infer(prose .. "\n\n" .. untrusted(args.diff))
```
````

Example pull-request code review workflow writing the review to the job summary (skips fork and Dependabot pull requests and missing credentials because GitHub withholds repository secrets in those contexts):

```yaml
name: Code Review

on:
  pull_request:

jobs:
  review:
    if: github.event.pull_request.head.repo.full_name == github.repository && github.actor != 'dependabot[bot]'
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with:
          fetch-depth: 0
      - uses: cppalliance/runvil-agent@v0
      - name: Run review prompt
        shell: bash
        env:
          ANTHROPIC_API_KEY: ${{ secrets.ANTHROPIC_API_KEY }}
          BASE_SHA: ${{ github.event.pull_request.base.sha }}
          RUNVIL_MODEL: ${{ vars.RUNVIL_MODEL || 'anthropic/claude-sonnet-4-6' }}
        run: |
          set -euo pipefail
          if [ -z "${ANTHROPIC_API_KEY:-}" ]; then
            echo "ANTHROPIC_API_KEY is unavailable; skipping review." >> "$GITHUB_STEP_SUMMARY"
            exit 0
          fi
          work_dir="$(mktemp -d)"
          trap 'rm -rf "$work_dir"' EXIT
          prompt_file="${work_dir}/review.md"
          diff_file="${work_dir}/diff.patch"
          if ! git cat-file -e "${BASE_SHA}:.github/prompts/review.md" 2>/dev/null; then
            echo "Review prompt not present on base commit; skipping." >> "$GITHUB_STEP_SUMMARY"
            exit 0
          fi
          git show "${BASE_SHA}:.github/prompts/review.md" > "$prompt_file"
          git diff "${BASE_SHA}...HEAD" > "$diff_file"
          if [ ! -s "$diff_file" ]; then
            echo "No diff to review." >> "$GITHUB_STEP_SUMMARY"
            exit 0
          fi
          diff_bytes="$(wc -c < "$diff_file" | tr -d '[:space:]')"
          if [ "$diff_bytes" -gt 262144 ]; then
            echo "Diff is ${diff_bytes} bytes (limit: 262144 bytes); skipping automated review." >> "$GITHUB_STEP_SUMMARY"
            exit 0
          fi
          jq -Rs '{diff: .}' < "$diff_file" | \
            runvil-agent "$prompt_file" \
              --model "${RUNVIL_MODEL}" \
              --input-file - \
              -o "${work_dir}/result.md"
          cat "${work_dir}/result.md" >> "$GITHUB_STEP_SUMMARY"
```

#### Releasing and Marketplace Publishing

1. Push a stable release tag formatted as `vMAJOR.MINOR.PATCH` (SemVer without leading zeroes or `+` build metadata, for example `v0.2.0`) and wait for `.github/workflows/release.yml` to build and publish all platform archives, installers, `BUILD_COMMIT`, and `SHA256SUMS`.
2. Note that prerelease tags (`vMAJOR.MINOR.PATCH-PRERELEASE`) do not update GitHub's `latest` release or the moving major tag (`@v0`), so publish a stable release before advertising the default `latest` / `@v0` installation commands (prereleases require setting `RUNVIL_AGENT_VERSION` or the action's `version` input explicitly).
3. Edit the published release in the GitHub UI and enable **Publish this Action to the GitHub Marketplace**.
4. Do not create or publish a release from the Marketplace UI before the Release workflow finishes, because published releases are treated as immutable and will not be overwritten.
5. Protect versioned release tags (`v*.*.*`) against force-updates and deletion with a GitHub tag ruleset so release tags remain immutable after push.

### Build from Source

Requires a Rust toolchain supporting Rust 2024 edition.

```sh
cargo build --locked --release
```

The compiled binary is written to `target/release/runvil-agent`.

## Quick Start

Validate a prompt offline (checks front matter, headings, Lua syntax, includes, plugins, and optional input schema):

```sh
runvil-agent prompts/briefer.md --check
```

Run a model-free prompt offline:

```sh
runvil-agent my-prompt.md --offline --input "hello"
```

Run against a direct cloud provider (for example Anthropic, OpenAI, Gemini, OpenRouter, xAI, DeepSeek, Groq, Mistral, Cohere, Qwen, Moonshot, MiniMax, NVIDIA, or StepFun):

```sh
export ANTHROPIC_API_KEY=...
runvil-agent prompts/briefer.md \
  --model anthropic/claude-sonnet-4-6 \
  --input "Alphabet Inc." \
  -o report.md
```

Add direct Brave Search when running without a Gateway:

```sh
export BRAVE_API_KEY=...
runvil-agent prompts/briefer.md \
  --model anthropic/claude-sonnet-4-6 \
  --search-rps 1 \
  --input "Alphabet Inc."
```

Run through an explicit Runvil Gateway (or omit `--gateway-url` to auto-discover `~/.runvil/run/gateway.json`):

```sh
runvil-agent prompts/briefer.md \
  --gateway-url http://127.0.0.1:8080 \
  --input "Alphabet Inc."
```

## Debug, Inspect, and Replay Workflow

Record a run and pause after a section while exporting intermediate `store` and VFS files:

```sh
runvil-agent prompts/briefer.md \
  --journal .runvil/journal.db \
  --stop-after Step2 \
  --dump-store ./snap
```

List recorded runs and inspect timeline, events, effects, or materialized files:

```sh
runvil-agent runs --journal .runvil/journal.db
runvil-agent inspect 1 --journal .runvil/journal.db --effects --events --json
runvil-agent inspect 1 --journal .runvil/journal.db --store
```

Edit a later section of the prompt, then replay earlier records from SQLite without re-calling the LLM or tools:

```sh
runvil-agent replay 1 --journal .runvil/journal.db --until-after Step2 --dump-store ./snap
runvil-agent step 1 --journal .runvil/journal.db
runvil-agent continue 2 --journal .runvil/journal.db
```

## Exit Codes

| Code | Meaning                                                                                                    |
| ---- | ---------------------------------------------------------------------------------------------------------- |
| `0`  | Completed run, `--check` passed, breakpoint paused, or `runs`/`inspect` succeeded.                         |
| `1`  | Runtime error (Lua error, tool failure, unmet runtime requirements, journal I/O error, replay divergence). |
| `2`  | Usage, parse, schema, or `--check` failure.                                                                |
| `3`  | Gateway or direct provider configuration, auth, or transport failure.                                      |
| `4`  | Canceled by `--timeout`, `SIGINT`, or `SIGTERM`.                                                           |
| `5`  | Plugin discovery or load failure.                                                                          |

## Documentation

- [`CLI.md`](CLI.md): Complete reference for all subcommands, flags, model routing, breakpoints, replay cutoffs, environment variables, and JSON diagnostics.
- [`LANGUAGE.md`](LANGUAGE.md): Runvil `.md` prompt language specification, Lua 5.5 sandbox APIs, built-in Packs, and error codes.
- [`prompts/briefer.md`](prompts/briefer.md): Example multi-stage Runvil prompt shipped and statically checked in tests.
- [`AGENTS.md`](AGENTS.md): Repository guidance and verification commands.
