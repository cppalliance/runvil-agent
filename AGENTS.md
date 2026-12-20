# Runvil Agent

Standalone CLI Host for running, checking, recording, replaying, and debugging Runvil prompts on top of `runvil-core`.

- For reading, writing, and debugging Runvil `.md` prompts (frontmatter, sections, Lua 5.5 sandbox, `models`/`messages`/`tools`/`store`/`tasks`, built-in Packs, and errors), load `LANGUAGE.md`.
- For operating `runvil-agent` (all subcommands, flags, breakpoints, prefix replay, store inspection, exit codes, and debugging workflows), load `CLI.md`.

## Verification

Run before every commit:

- `cargo fmt --all --check`
- `CARGO_BUILD_WARNINGS=deny cargo clippy --all-targets --all-features`
- `cargo test --locked --all-targets --all-features`
