---
name: Runvil Agent Debug, Replay, and Store Audit Loop
status: in_progress
---

# Runvil Agent Debug, Replay, and Store Audit Loop (`runvil-agent`)

This file is the durable instruction and progress record across context compactions. Update the checklist below after every tested commit.

## Goal

Turn `runvil-agent` into a complete, debuggable Host for authoring and iterating on Runvil prompts (including AI-driven translation of multi-step prompts into Runvil):

1. Switch `runvil-agent` from `rt-multi-thread` to `current_thread` (`tokio` `rt` feature) so single-prompt runs do not spin up a worker thread per CPU core.
2. Integrate `runvil-journal` from `runvil-core` so runs can be recorded to a SQLite journal (defaulting to a local journal path when debugging/stepping/replaying, or explicitly via `--journal <PATH>`).
3. Support breakpoints and stepping:
   - `--stop-before <SECTION>` / `--stop-after <SECTION>` (with optional `--task <TASK_ID>` filter for concurrent fanout arms)
   - `--step-section` / `--step-effect`
   - `runvil-agent step <RUN_ID> [PROMPT_FILE]` (replay up to pause point, execute one more section or effect live, save, exit)
   - `runvil-agent continue <RUN_ID> [PROMPT_FILE]` (replay up to pause point, run live to next breakpoint or end)
4. Support prefix replay after prompt edits:
   - `runvil-agent replay <RUN_ID> [PROMPT_FILE] --until-before <SECTION> | --until-after <SECTION> | --until-record <SEQ>`
   - Replays earlier steps from SQLite with zero LLM/tool re-execution, then cuts over to live execution for the edited step and later steps.
5. Support full run auditing and intermediate file inspection:
   - `--dump-store <DIR>` to materialize every prompt store (`store/<chain_id>/...`) and tool VFS (`vfs/...`) to disk after a run or breakpoint.
   - `runvil-agent runs [--journal <PATH>] [--json]` to list recorded runs with status, prompt, record count, and parent run.
   - `runvil-agent inspect <RUN_ID> [--journal <PATH>] [--events] [--effects] [--store] [--vfs] [--dump-store <DIR>] [--at <SEQ>] [--json]` to inspect timeline, events, effects, answers, errors, and materialized store/VFS files at any point in a run.

## Guardrails and Rules

- Follow the Rust rulebook (`tools-public/rulebooks/rust-rulebook.md`).
- Never include local drive or workstation paths in repo files or commit messages.
- Preserve existing `runvil-agent <PROMPT_FILE> [OPTIONS]` CLI behavior and all existing integration tests in `tests/cli.rs`.
- Stay on `master` (no topical branches).
- Create individual, tested commits per step.
- Note on `runvil-core` dependency: while `runvil-core` commits are local, `Cargo.toml` references the sibling `../runvil-core/...` crates by relative path; update to pinned git revisions once `runvil-core` is pushed.

## Verification Commands (`runvil-agent`)

Run before every commit:

```powershell
cargo fmt --all --check
$env:CARGO_BUILD_WARNINGS = "deny"; cargo clippy --all-targets --all-features
cargo test --locked --all-targets --all-features
```

## Steps and Progress

- [x] **Step 1 (Plan)**: Add this plan file and `AGENTS.md`.
- [x] **Step 2 (`current_thread` runtime + `runvil-journal` dependency)**: Switch `tokio` from `rt-multi-thread` to `rt` (`#[tokio::main(flavor = "current_thread")]`) and wire `runvil-journal` from `../runvil-core` into `Cargo.toml`.
- [ ] **Step 3 (Journal recording, breakpoints, and `--dump-store` on `run`)**: Wire `runvil-journal` into `runner.rs` (preserving `--trace` redaction via observer, C-ABI + built-in plugin wrapping via `Session::wrap_packs`, `--journal`, `--stop-before`, `--stop-after`, `--task`, `--step-section`, `--step-effect`, `--dump-store`).
- [ ] **Step 4 (`replay`, `step`, `continue`, `runs`, `inspect` subcommands)**: Extend `cli.rs`, `main.rs`, and add focused `inspect.rs` / `journal.rs` modules implementing the full write -> run-to-step-N -> inspect-trace-and-store -> edit -> replay-prefix-and-continue loop, with both human-readable text and `--json` output.
- [ ] **Step 5 (End-to-end integration tests)**: Add comprehensive integration tests in `tests/cli.rs` exercising:
  - Multi-step pipeline stopping after step 2, dumping and auditing `store` files, editing step 3, replaying steps 1-2 with zero re-execution (proven via an HTTP mock/counting broker or side-effect counter) and running step 3+ live.
  - Stepping section-by-section (`step`) and continuing (`continue`).
  - Fanout arm breakpoint (`--stop-before Worker --task 0.1`).
  - `runs` and `inspect` (`--events`, `--effects`, `--store`, `--at <SEQ>`, `--json`).
  - Verify all checks pass and mark this plan `status: completed`.
