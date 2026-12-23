<div align="center">

<img src="images/hero-ribbon.jpg" alt="Runvil - Deterministic Prompting Engine" width="100%">

# runvil

**The deterministic prompting engine for humans and coding agents.**

[![CI](https://github.com/cppalliance/runvil-agent/actions/workflows/ci.yml/badge.svg)](https://github.com/cppalliance/runvil-agent/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/cppalliance/runvil-agent?include_prereleases&color=0969da)](https://github.com/cppalliance/runvil-agent/releases)
[![Platforms](https://img.shields.io/badge/platforms-Linux%20%7C%20macOS%20%7C%20Windows-1f2328)](#install)
[![GitHub Action](https://img.shields.io/badge/GitHub%20Action-v0-2088FF?logo=githubactions&logoColor=white)](action.yml)
[![Docs](https://img.shields.io/badge/docs-runvil.org-d97706)](https://runvil.org)
[![License](https://img.shields.io/badge/license-BSL--1.0-blue.svg)](https://www.boost.org/LICENSE_1_0.txt)

</div>

Runvil pairs Markdown prose with sandboxed Lua 5.5 to turn agent prompts into fast, repeatable programs:

- **Deterministic prompting engine:** Prose drives model reasoning while Lua controls branching, parallel fan-out, tools, and state.
- **Time-travel debugging and rewind:** Record runs in SQLite (`--journal`), pause at breakpoints (`--stop-after`), inspect intermediate state (`inspect`), and prefix-replay (`replay`) downstream edits without re-running prior LLM or search calls.
- **Token optimization:** Built-in per-section token accounting, top-call attribution, run diffs, and deterministic Lua filtering cut wasted rounds.
- **Automated prompt engineering:** Instant static checks (`--check`), structured diagnostics (`--error-format json`), self-hosted docs, and a built-in localhost Streamable HTTP + `stdio` MCP server (`runvil serve`, `runvil mcp`, `runvil service install`) let coding agents write, run, and debug prompts autonomously while sharing rate-limit pacers across concurrent runs.

## Hello World

Save as `hello.md`:

````markdown
---
name: hello
description: Greet a caller using Markdown prose and Lua
runvil: 0
---

## Greet

Reply with a sharp one-line welcome.

```lua
return models.infer(prose .. "\n\nCaller: " .. (args.text or "world"))
```
````

```sh
runvil hello.md --model anthropic/claude-sonnet-4-6 --input "Ada"
```

## Install

One command installs `runvil` onto your `PATH` so both you and any coding agent can invoke it (`x86_64` and `arm64` on Linux, macOS, and Windows, verified with `SHA256SUMS`):

**macOS and Linux**

```sh
sh -c 'script="$(curl -fsSL https://raw.githubusercontent.com/cppalliance/runvil-agent/master/install.sh)" && sh -c "$script"'
```

**Windows (PowerShell)**

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/cppalliance/runvil-agent/master/install.ps1)))
```

<details>
<summary>GitHub Actions, release packages, and building from source</summary>

- **GitHub Actions (`action.yml`):**
  ```yaml
  - uses: cppalliance/runvil-agent@v0
  ```
- **Release packages (all 6 platforms):** Download `.tar.gz` and `.zip` archives plus `SHA256SUMS` from [GitHub Releases](https://github.com/cppalliance/runvil-agent/releases) for Linux (`x86_64`, `aarch64`), macOS (`arm64`, `x86_64`), and Windows (`x86_64`, `aarch64`).
- **Build from source (Rust 2024 / 1.95+):**
  ```sh
  cargo install --locked --git https://github.com/cppalliance/runvil-agent --bin runvil
  ```

</details>

<div align="center">
<img src="images/ribbon-artifacts.jpg" alt="Runvil Robotic Blacksmith Forge" width="100%">
</div>

## Explore and Docs

`runvil` ships live documentation directly inside the binary:

```sh
runvil --help-model   # Start exploring CLI workflows and live help scopes
runvil doc all        # Print the complete language, tool, and Pack manual
```

Full documentation and guides live at **[runvil.org](https://runvil.org)**.
