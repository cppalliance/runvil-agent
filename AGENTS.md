# Runvil Agent

Standalone CLI Host workspace for running, checking, recording, replaying, and debugging Runvil `.md` prompts on top of `runvil-core`.

- For reading, writing, and debugging Runvil `.md` prompts (frontmatter, sections, Lua 5.5 sandbox, `models`/`messages`/`tools`/`store`/`tasks`, built-in Packs, and errors), run `runvil doc engine` (or `runvil doc all`).
- For operating `runvil` (all subcommands, flags, breakpoints, prefix replay, store inspection, credentials, roles, exit codes, and debugging workflows), load `docs/cli.md` or run `runvil doc cli` (`runvil --help-model` prints the entry card from `docs/model-card.md`).
- Documentation sync rule: whenever CLI flags, subcommands, exit codes, or workflows change in `crates/runvil-agent`, update `docs/cli.md` and `docs/model-card.md` in the same change.

## Workspace Structure & Rules

The repository is a Cargo workspace (`members = ["crates/*"]`, `resolver = "3"`) enforced by `crates/build-checks`:

- `crates/agent-auth`: cross-platform credential store (`providers.toml` catalog, OS native keyring + owner-only AES-256-GCM fallback vault, live HTTP key probes, OpenRouter OAuth PKCE minting, and the local `127.0.0.1` Runvil Credentials Console). Depends on zero workspace crates and forbids `clap`.
- `crates/agent-host`: headless execution host (prompt/plugin discovery, input `args` validation, `Redactor`, JSONL `TraceRecorder`, provider/Gateway/Brave routing, and single-open SQLite journal session). Exposes a pure single-item `pub use` facade in `src/lib.rs`, depends on zero workspace crates, and forbids `clap`.
- `crates/runvil-agent`: binary-only CLI shell (`src/main.rs` with private `auth_cmd`, `cli`, `diagnostics`, and `inspect` modules, zero `src/lib.rs` surface). Sole crate permitted to depend on `agent-auth`, `agent-host`, and `clap`; plugins stay quarantined inside `agent-host`.
- `crates/build-checks`: structural `#[test]` suite verifying the dependency matrix, `agent-host/src/lib.rs` facade shape, `[lints] workspace = true` inheritance, `//! ## Invariants` headers, and type-size limits (**25** inherent methods and **12** named fields, apart from documented CLI flag tables in `ALLOWED`). Functions stay within **100** lines and **7** arguments (`clippy.toml`).

## Verification

Run before every commit:

- `cargo fmt --all --check`
- `CARGO_BUILD_WARNINGS=deny cargo clippy --locked --workspace --all-targets --all-features -- -D warnings`
- `cargo test --locked --workspace --all-targets --all-features`
- `RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --no-deps --all-features --document-private-items`
- `cargo deny check`
