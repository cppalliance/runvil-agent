# Runvil Agent

Standalone CLI Host for running, checking, recording, replaying, and debugging Runvil prompts on top of `runvil-core`.

## Active Plan

Current work is tracked in `plan/2026-12-20-1-debug-replay-loop.plan.md` (switching to `current_thread`, integrating `runvil-journal`, and building the run/breakpoint/step/replay/inspect/store-audit loop). Read that file first after any context compaction to resume at the next unchecked step.

## Verification

Run before every commit:

- `cargo fmt --all --check`
- `CARGO_BUILD_WARNINGS=deny cargo clippy --all-targets --all-features`
- `cargo test --locked --all-targets --all-features`
