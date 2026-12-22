# Runvil Architecture: Decoupling the Gateway, Supporting Modern Integrations, and Extracting Live Speech

- **Audience:** Engineering colleagues and program leadership across `runvil-harness`, `runvil-gateway`, `runvil-workshop`, and `runvil-agent`
- **Scope:** Extension architecture (VS Code vs. declarative MCP plugins), headless agent authentication, standalone cloud inference for `runvil-agent`, Jinja template boundaries, and standalone live speech-to-text extraction with pinned asset management
- **Status:** Architecture analysis and execution proposal

## 1. Executive Summary and Ranked Decisions

Right now, too many of Runvil's core capabilities sit inside the `runvil-gateway` server process. That works well on a developer desktop running `runvil-workshop`, where a background daemon is invisible, yet it creates real friction everywhere else. A headless CLI run of `runvil-agent` in GitHub Actions currently needs a running Gateway just to translate requests for Anthropic or Gemini. Meanwhile, as we plan integrations like Slack and live dictation across both `runvil-workshop` and browser apps like Talktron, we need clear boundaries so we do not duplicate code across apps, bloat `runvil-harness`, or sink months into the wrong extension model.

The organizing principle across every topic below is simple: **move shared capabilities (cloud LLM dialect translation, live speech-to-text, and pinned speech asset downloads) into lean, reusable Rust crates, keep `runvil-harness` small and deterministic, and shift `runvil-gateway` from a mandatory proxy daemon to a high-value optional hub.**

Here are the five architectural decisions in priority order, each with a confidence level and a concrete definition of done:

1. **Decouple `runvil-agent` from mandatory `runvil-gateway` by moving cloud provider translation into `gateway-client`** *(Confidence: high - `InferenceBroker` in `runvil-harness` and zero-dependency `gateway-providers` in `runvil-gateway-v2` already match this exact seam).*
   - **Why first:** Unblocks single-binary CI and GitHub Actions adoption immediately by removing the need to boot a second server process just to call Claude or Gemini.
   - **Definition of done:** `runvil-agent` runs a prompt directly against Anthropic, OpenAI, or Gemini with a single API key environment variable and zero Gateway process, while `runvil-gateway` reuses the exact same translator crate on its backend.
2. **Skip native VS Code extension hosting in `runvil-workshop`; adopt declarative MCP plugin packages (`/install` + OAuth 2.1)** *(Confidence: high - emulating a Node.js Extension Host inside Tauri is a multi-quarter sink, while modern Slack/Linear/GitHub integrations are plain Git repos of JSON and Markdown).*
   - **Why second:** Gives Workshop users polished one-command integrations (Slack icon, browser login, bundled skills) across an entire ecosystem of existing plugin repos without writing custom per-service plumbing or touching `runvil-harness`.
   - **Definition of done:** Workshop parses a standard plugin repo (`.cursor-plugin/plugin.json` or `.mcp.json` plus `skills/`), renders its icon and connection state natively, and completes browser OAuth 2.1 with PKCE against `https://mcp.slack.com/mcp`.
3. **Support four clean authentication paths for headless `runvil-agent`, culminating in a Gateway MCP OAuth proxy** *(Confidence: high - covers interactive CLI, desktop pairing, CI secrets, and zero-config remote agents with one coherent token model).*
   - **Why third:** Headless agents run outside desktop webviews, so OAuth integrations need deterministic non-browser workflows for local terminals, CI runners, and shared Gateway hubs.
   - **Definition of done:** `runvil-agent` authenticates to remote MCP servers via one-time CLI login, shared local credentials from Workshop, pre-provisioned `Authorization: Bearer` secrets in CI, or an authenticated `runvil-gateway` MCP proxy.
4. **Keep `runvil-gateway` focused on four capabilities a client library cannot replace** *(Confidence: high - avoids turning the Gateway into either a mandatory bottleneck or a hollow passthrough).*
   - **Why fourth:** Clarifies the Gateway's permanent product identity: local `llama-server` plus GPU pools and Jinja chat templates, centralized secret storage, MCP OAuth proxying, and multi-client/web serving (including browser apps like Talktron).
   - **Definition of done:** Gateway keeps its standard `/v1` OpenAI-compatible API, local model pipeline, and settings UI, while dropping its role as a mandatory middleman for standalone cloud CLI runs.
5. **Extract the live speech-to-text pipeline (`gateway-speech`) into a standalone `runvil-speech` crate paired with a pinned `runvil-speech-assets` manager** *(Confidence: high - `gateway-speech` already depends only on `gateway-platform`, and separating assets from the engine keeps core tests fast and avoids bundling weights in installers).*
   - **Why fifth:** Lets both `runvil-gateway` (serving browser apps like Talktron over `/v1/realtime` WebSockets) and `runvil-workshop` (for standalone local dictation) link the exact same rolling-window algorithm and share one `~/.runvil/speech/` asset folder.
   - **Definition of done:** Both `runvil-gateway` and `runvil-workshop` link `runvil-speech`, while `runvil-speech-assets` downloads, SHA-256 verifies, and safely upgrades pinned `whisper.cpp` binaries and Whisper/Silero models in versioned directories.

### Target Architecture Overview

Every arrow below flows strictly top-to-bottom. Apps sit on top, shared Rust crates sit underneath so both standalone Hosts and the optional Gateway reuse the exact same logic, and `runvil-gateway` remains cleanly decoupled from `runvil-harness`.

```mermaid
flowchart TB
    subgraph apps [Apps and Clients]
        Agent[runvil-agent]
        Workshop[runvil-workshop]
        Talktron[Talktron Web]
    end

    subgraph runtime [Hosts and Optional Hub]
        Harness[runvil-harness]
        Gateway[runvil-gateway]
    end

    subgraph shared [Shared Crates]
        Client[gateway-client]
        Speech[runvil-speech]
        Assets[speech-assets]
    end

    subgraph targets [Models and Services]
        CloudLLM[Cloud LLMs]
        RemoteMCP[MCP Servers]
        LocalLLM[llama + Jinja]
        SpeechFiles[Pinned Models]
    end

    Agent --> Harness
    Workshop --> Harness
    Talktron -->|"WebSocket"| Gateway
    Harness -.->|"Optional /v1"| Gateway

    Harness -->|"InferenceBroker"| Client
    Gateway -->|"Provider dialect"| Client
    Workshop -->|"Local STT"| Speech
    Gateway -->|"WS /v1/realtime"| Speech
    Speech --> Assets

    Client -->|"Direct API"| CloudLLM
    Gateway -->|"OAuth proxy"| RemoteMCP
    Gateway -->|"Local models"| LocalLLM
    Assets -->|"SHA-256 fetch"| SpeechFiles
```

---

## 2. Integrations: Why Native VS Code Extensions Are a Trap and How `/install` Actually Works

A recurring question for `runvil-workshop` is whether we should support native VS Code extensions so users get Slack, language tooling, and third-party integrations out of the box. Examining how VS Code extensions work under the hood shows why emulating them inside a Tauri app is a bad trade, and why modern AI IDE integrations already moved past that model.

### How VS Code Extensions Work (Broad Strokes)

VS Code extensions are isolated plugins communicating over an asynchronous message bridge rather than running inside the editor UI:

- **Process isolation (the Extension Host):** VS Code's UI runs in an Electron renderer process, while extensions run inside a separate Node.js process called the Extension Host (or a Web Worker in `vscode.dev`). Extensions stay off the UI thread and never touch the DOM directly; every call goes through the `vscode` API as RPC messages between the Extension Host and the UI process.
- **Declarative manifest (`package.json`):** Before any JavaScript executes, VS Code reads `package.json` for two declarations: **Contribution Points** (static commands, menus, keybindings, settings, themes, grammars, sidebar views) and **Activation Events** (triggers such as `onLanguage:python`, `onCommand:myExt.doThing`, or `workspaceContains:Cargo.toml`).
- **Lazy activation:** Startup stays fast because VS Code populates menus and syntax rules from `package.json` first, and only imports the extension bundle to run `activate(context)` when an activation event fires. Extensions register implementations on `context.subscriptions` for cleanup on disable or shutdown.
- **Three common implementation patterns:**
  1. **Providers:** Extensions register demand-driven callbacks (`CompletionItemProvider`, `HoverProvider`, `DefinitionProvider`) invoked when a user types or hovers.
  2. **Language Servers (LSP):** Heavy language features (parsing, indexing, type checking) usually live in a separate native process (Rust, Go, C++) speaking the Language Server Protocol over stdin/stdout, with the VS Code extension acting as a thin client wrapper.
  3. **Webviews:** Custom UI surfaces run inside sandboxed iframes communicating with the extension over `postMessage`.

### Why Native VS Code Extension Support Is Wrong for `runvil-workshop`

`runvil-workshop` is built on Tauri (Rust backend + OS webview + `workshop-server`), while VS Code extensions depend on Electron's Node.js runtime and a massive, tightly coupled `vscode` API. Supporting them natively would force four multi-quarter investments:

1. **Shipping a Node.js Extension Host sidecar:** Packaging or discovering Node.js, parsing `package.json` manifests, handling lazy activation, loading CommonJS/ESM bundles, and managing crash isolation.
2. **Re-implementing the `vscode` API and RPC bridge:** Even everyday extensions (ESLint, Prettier, GitLens) call deep into `vscode.workspace`, `vscode.window`, `vscode.commands`, and `vscode.languages` (incremental text models, diagnostics, file watchers, output channels, quick picks, status bar items).
3. **Generic dynamic UI and Webview hosting:** Teaching Workshop's SPA to render arbitrary extension-contributed tree views, context menus, keybindings, and sandboxed iframe Webviews.
4. **Marketplace legal limits:** Microsoft's VS Code Marketplace Terms of Service restrict access to official Microsoft products, pushing third-party hosts onto Open VSX or manual `.vsix` installs.

**What to build instead for editor capabilities:** Each capability people want from VS Code extensions has a cleaner, standalone standard that skips the Extension Host entirely:

- **Language intelligence (autocomplete, go-to-definition, diagnostics):** Speak **LSP** directly between `workshop-server` and Workshop's UI. Language servers like `rust-analyzer` and `clangd` are standalone native binaries; wrapping them in a Node.js VS Code shim adds pure overhead.
- **Themes and syntax highlighting:** Load standard `.tmLanguage` grammars and VS Code theme JSON files directly in the frontend (via `vscode-textmate` or `shiki`).
- **Agent tools and external services:** Use **MCP** and Runvil's native Plugin system.

### Case Study: Traditional Slack Extension vs. Modern `/install slack`

Slack illustrates the shift clearly. A traditional Slack VS Code extension is actually lightweight compared to a language plugin - it stores an OAuth token in `context.secrets`, registers a `TreeDataProvider` for channels, adds commands and `showQuickPick` / `showInputBox` prompts, optionally opens a `WebviewPanel`, and calls Slack's Web API from Node.js. Even so, running it natively requires the Extension Host and `vscode` API shim.

By contrast, modern `/install slack` flows (such as Cursor's plugin install) skip extension runtimes completely. Inspecting the real package behind `/install slack` - [`slackapi/slack-skills-plugin`](https://github.com/slackapi/slack-skills-plugin) - shows it is a **plain Git repository** containing only declarative JSON and Markdown:

- **`.cursor-plugin/plugin.json`** (alongside `.claude-plugin/plugin.json` and `.codex-plugin/plugin.json` for cross-tool portability): declares `name`, `description`, `version`, `author`, `homepage`, `repository`, `mcpServers`, and `skills`.
- **`.cursor-mcp.json`**: declares the remote MCP server endpoint and OAuth client ID:

```json
{
  "mcpServers": {
    "slack": {
      "url": "https://mcp.slack.com/mcp",
      "auth": {
        "CLIENT_ID": "3660753192626.8903469228982"
      }
    }
  }
}
```

- **`skills/<name>/SKILL.md`**: Markdown instructions teaching the agent how to use the Slack MCP tools effectively (`slack-messaging`, `slack-search`, `block-kit`, `slack-api`, `slack-cli`, `slack-docs`).
- **`commands/*.md`**: reusable slash-command prompt templates (`channel-digest.md`, `standup.md`, `summarize-channel.md`).

The polished Slack application icon and connection badge users see in the IDE come from the Host UI reading the plugin's manifest metadata natively, rather than from a Webview or VS Code extension. Best of all, **we never write custom Slack integration code ourselves, and `runvil-harness` stays completely untouched** - Slack's hosted MCP server owns the Slack API surface, and `plugin-mcp` speaks standard MCP.

### What Runvil Needs to Support the Whole Plugin Ecosystem

Because the package format is declarative JSON plus Markdown pointing at standard MCP endpoints, adopting this layout lets Runvil install Slack, Linear, Sentry, GitHub, and future vendor plugin repos out of the box. Three pieces cover the entire feature, cleanly split between Rust backend work and Workshop frontend work:

1. **MCP OAuth 2.1 with PKCE (Rust - `plugin-mcp` / `workshop-server`):** When `plugin-mcp` hits a remote MCP server returning `401` / `WWW-Authenticate`, surface a `needsAuth` status. `workshop-server` generates the PKCE authorization URL, asks Tauri to open the user's default browser, spins up a temporary loopback callback listener (`http://127.0.0.1:<port>/callback`), exchanges the code for tokens, and stores them securely in the OS keychain (or encrypted state).
2. **Plugin manifest loader and `/install` command (Rust - `workshop-server`):** Clone or fetch a Git plugin repo, parse `.cursor-plugin/plugin.json` (or `.mcp.json`), register the MCP server entry, and expose the repo's `skills/` and `commands/` markdown files as agent prompt resources.
3. **Integrations UI panel (TypeScript/SPA - `crates/workshop/ui`):** Render each installed plugin's icon, display name, and live connection state (`connected`, `needsAuth`, `error`), with a one-click Connect button that kicks off the browser OAuth flow.

---

## 3. Headless Authentication for `runvil-agent`

Desktop OAuth with a browser popup works smoothly in `runvil-workshop`, whereas `runvil-agent` is a headless CLI binary running in terminals, Docker containers, remote servers, and GitHub Actions. Supporting remote MCP servers like Slack in `runvil-agent` requires four tiered authentication paths, matching the ergonomics engineers already expect from `gh auth login` and `aws sso login`:

1. **One-time interactive CLI login (developer terminal):** A command such as `runvil mcp auth slack` initiates OAuth Device Flow (displaying a short verification code and URL usable from any device's browser) or a temporary loopback redirect, then saves the access and refresh tokens locally. Subsequent `runvil-agent` runs stay completely headless and refresh tokens automatically.
2. **Shared local credential store (desktop + CLI pairing):** When `workshop-server` and `runvil-agent` read and write the same local credential store (OS keychain or `~/.runvil/credentials.json`), authenticating Slack once inside `runvil-workshop` immediately unlocks Slack tools for `runvil-agent` on that machine.
3. **Pre-provisioned bearer token (CI, Docker, and GitHub Actions):** For unattended automation, `plugin-mcp` accepts an explicit `Authorization: Bearer <token>` from an environment variable or mounted secret file, bypassing interactive OAuth completely.
4. **Gateway MCP OAuth proxy (teams and multi-agent hubs):** When `runvil-gateway` acts as an MCP proxy, the user logs into Slack once through Workshop or Gateway's web/CLI settings. `runvil-gateway` stores and refreshes the OAuth tokens centrally, and every headless `runvil-agent` connected to that Gateway inherits authenticated Slack access with zero local browser setup or token files.

---

## 4. Decoupling `runvil-agent` from Mandatory `runvil-gateway`

### How the Four Pieces Fit Together Today

For anyone stepping into the Runvil workspace for the first time, four components divide the work:

1. **`runvil-harness` (the core runtime):** Steps prompts, manages conversations, executes tool loops, and records runs. Whenever a run needs a model reply, it calls a single trait - `InferenceBroker` in `runvil-harness/crates/harness-internal/runner/src/performers.rs` (`models`, `supports_streaming`, `chat`) - and delegates all networking to the caller.
2. **Hosts (`runvil-workshop` and `runvil-agent`):** The user-facing binaries that embed `runvil-harness` and supply an `InferenceBroker`. `runvil-workshop` is the Tauri desktop app; `runvil-agent` is the headless CLI runner.
3. **`cppalliance/gateway-client` (the HTTP client library):** Sends HTTP requests to an OpenAI-shaped `/v1/chat/completions` endpoint and validates completions through `gateway-types`. Inside `runvil-harness`, `crates/harness-gateway-client/src/lib.rs` is a thin ~170-line adapter (`GatewayBroker`, `provide_gateway_resources`, `TokioTimer`) connecting `gateway-client` to `InferenceBroker`.
4. **`runvil-gateway` (the background server):** Exposes an OpenAI-shaped `/v1` API on the front, translates requests to Anthropic, Gemini, OpenAI, or local `llama-server` models on the back, and stores API keys in one place.

### The Failure Mode: Mandatory Proxy Friction in CI

Look at `runvil-agent/src/runner.rs` today (`resolve_gateway`, `GatewayBroker`, `KeylessGatewayBroker`): aside from `OfflineBroker` for model-free runs, `runvil-agent` only speaks OpenAI's `/v1/chat/completions` protocol. Because all Anthropic and Gemini request/stream translation lives inside `runvil-gateway`, a user trying to run `runvil-agent` against Claude or Gemini in GitHub Actions faces a painful two-executable workflow:

1. Download and configure `runvil-gateway` (`gateway.toml` and bearer auth).
2. Boot `runvil-gateway` as a background daemon and wait for its port to become ready.
3. Run `runvil-agent` pointed at that local daemon just to execute one prompt.

That friction kills standalone CLI adoption. If an engineer cannot drop `runvil-agent` into a CI job with `ANTHROPIC_API_KEY` or `GEMINI_API_KEY` and run a prompt in a single command, they will reach for a simpler tool.

### The Root-Cause Fix: Move Provider Translation Into the Shared Client Crate

Instead of stacking proxy scripts or shipping a mini-gateway wrapper around `runvil-agent`, we can fix the crate boundary directly. The codebase is already halfway there: in `runvil-gateway-v2/crates/gateway-providers/src/lib.rs`, the provider dialect translators (`anthropic.rs`, `gemini.rs`, `translate.rs`, `sse.rs`, `web_search.rs`) are already factored into a clean, zero-dependency Layer 0 crate free of async runtimes and HTTP clients.

The target split keeps every dependency acyclic and prevents code duplication:

- **Shared provider and HTTP layer (outside `runvil-harness`):** Move the pure dialect translators (`gateway-providers`) into `cppalliance/gateway-client` (or a standalone crate both depend on) and teach `gateway-client` to call Anthropic, Gemini, OpenAI-compatible endpoints, and Runvil Gateway directly.
- **`runvil-gateway` reuses the exact same translator crate:** Gateway's backend forwards cloud requests through the same translation code without ever depending on `runvil-harness` or duplicating dialect logic.
- **`runvil-harness` stays lean and deterministic:** Keep only the thin `InferenceBroker` adapter in `runvil-harness` (either extending `crates/harness-gateway-client` or adding a sibling crate beside it). Every completion still flows through the validating constructors in `gateway-types` and maps cleanly into `runvil::Error`. Deterministic replay (`run-journal`, `OfflineBroker`) and the Engine remain untouched.
- **`runvil-agent` runs standalone by default:** When a direct provider key (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`) is configured, `runvil-agent` uses the direct broker with zero background daemon. When `RUNVIL_GATEWAY_URL` or local `gateway.json` discovery is configured, it uses `GatewayBroker` against the Gateway's `/v1` API.

### Clearing Up a Common Misconception: What Jinja Templates Actually Do

Jinja chat templates are sometimes grouped mentally with cloud provider translation, which makes decoupling sound harder than it is. In reality, **cloud APIs never use Jinja templates**:

- **Cloud providers (OpenAI, Anthropic, Gemini)** accept structured JSON arrays of `messages` and `tools`. Their own servers render those turns into model tokens internally.
- **Local open-weight models (`llama-server` running Llama, Qwen, or Gemma)** expect a single flat string formatted with the exact special marker tokens used during training (for example, `<|im_start|>user` for Qwen or `<start_of_turn>user` for Gemma, along with each model family's tool-call grammar).
- **Jinja templates** (embedded in GGUF model files or bundled beside them, validated with `minijinja` in `runvil-gateway`) translate structured JSON `messages` and `tools` into that flat prompt string strictly for local `llama-server` inference.

Because standalone `runvil-agent` talking to cloud APIs only needs JSON dialect translation, Jinja stays strictly inside `runvil-gateway`'s local-model pipeline.

### Why `runvil-gateway` Remains Essential (Do Not Turn It Into a Dumb Passthrough)

Making `runvil-gateway` opt-in for cloud CLI runs does **not** make the Gateway obsolete. Turning Gateway into a bare passthrough would throw away four capabilities that an in-process client library cannot replace:

1. **Local models and speech:** Managing `llama-server` child processes, GPU pools, Jinja chat templates, and local Whisper speech pipelines.
2. **Centralized secret vault:** Holding cloud API keys in one vault outside agent processes and sandboxes, so `runvil-workshop` and multiple local agents share one configuration.
3. **MCP OAuth proxy:** Storing and refreshing OAuth tokens for services like Slack so headless agents stay zero-config.
4. **Multi-client hub and browser access:** Serving the browser settings page, dominion admission queues, model discovery across machines, and standard HTTP/WebSocket endpoints for web apps that cannot link Rust crates.

In short, `runvil-gateway` stops being a mandatory tax on simple CI scripts and becomes a clean optional hub when you want local inference, centralized secrets, or shared team infrastructure.

---

## 5. Speech-to-Text Extraction (`runvil-speech`) and Pinned Asset Management

### Demystifying Speech-to-Text: Zero Llama, Zero Jinja

Just like Jinja templates only apply to local text LLMs, Runvil's speech-to-text pipeline is completely independent of `llama-server`. It runs through dynamically loaded `whisper.cpp` (`libloading` FFI) paired with two or three small model files:

1. **Silero VAD (~1-2 MB):** Voice Activity Detection. Classifies incoming audio chunks as active speech versus silence or pauses.
2. **Interim Whisper model (small, fast):** Decodes rolling slices of recent audio repeatedly while a person is mid-sentence so live words appear on screen immediately.
3. **Final Whisper model (optional larger model, or reuses the interim file):** As implemented in `runvil-gateway-v2/crates/gateway-speech/src/backend.rs`, runs when Silero detects a pause or sentence end to lock in the clean final transcript.

How the pipeline flows end to end:

1. Raw microphone PCM audio streams into the rolling buffer.
2. **Silero VAD** detects speech onset and pauses (`segment/`).
3. Runvil's custom **rolling-window and agreement algorithm** (`take/`) feeds overlapping audio slices to the **Interim Whisper** worker, compares consecutive hypotheses, and decides which prefix words are stable versus still subject to revision.
4. On pause or finalization, the algorithm dispatches the full utterance to the **Final Whisper** worker and publishes the finalized text.

### Why Extracting `runvil-speech` Wins for Both `runvil-workshop` and Talktron

In `runvil-gateway-v2/crates/gateway-speech`, this entire engine is already shaped like a deep module: ~11,750 lines of `whisper.cpp` FFI, Silero VAD, rolling-window agreement, and OpenAI Realtime session state hidden behind an 11-item facade depending only on `gateway-platform`.

Extracting it into a standalone `runvil-speech` crate serves both native desktop apps and web apps with one codebase:

- **`runvil-gateway` links `runvil-speech` for web and remote clients:** Browser apps like **Talktron** (where users speak directly to models from a web page) cannot link Rust crates or load native `whisper.cpp` binaries locally. Having `runvil-gateway` expose `runvil-speech` behind `/v1/realtime` WebSockets lets Talktron stream raw microphone audio once and receive live-revising transcripts back.
- **`runvil-workshop` links the exact same `runvil-speech` crate directly:** Desktop users get built-in local dictation even when `runvil-gateway` is stopped, and can also point at a remote Gateway endpoint when one is configured.

### Critical Boundary Rule: Keep the Rolling Loop Co-Located With Whisper

One tempting shortcut is to run the custom rolling-window algorithm inside `runvil-workshop` while calling `runvil-gateway` over HTTP (`/v1/audio/transcriptions`) for each interim Whisper decode. **Do not split those two halves across the network.** Three concrete engineering constraints make that split fail:

1. **Repeated PCM re-uploads:** Inside `gateway-speech`, each interim decode passes a zero-copy slice of PCM audio in RAM directly to the `whisper.cpp` worker thread every few hundred milliseconds. Crossing HTTP forces Workshop to serialize and re-upload overlapping multi-second audio buffers on every tick, adding latency over a LAN and multiplying bills against paid cloud transcription APIs.
2. **Tight coupling to VAD and word timestamps:** The algorithm depends on Silero VAD for segmentation alongside Whisper's word-level timestamps and prompt conditioning (`backend-words`, `backend-prompt`). Splitting them forces Workshop to ship its own VAD while forcing the Gateway's HTTP route to expose internal Whisper word timings.
3. **Browser clients lose the live algorithm:** Keeping `runvil-speech` linkable inside Gateway ensures Talktron and other non-Rust clients get the full live-revising algorithm over a single WebSocket stream.

**Invariant:** Keep Silero VAD, the rolling-window state machine, and the Whisper decoder co-located in the same process - either all three inside `runvil-gateway` or all three inside `runvil-workshop`, linked from the same `runvil-speech` crate behind clean `Decoder` and `SpeechDetector` traits.

### Pinned Asset and Update Manager (`runvil-speech-assets`)

Bundling `whisper.cpp` shared libraries and Whisper/Silero weights inside Workshop or Gateway installers would bloat every release, and duplicating download, checksum, and upgrade logic across both repos would immediately drift.

Pair `runvil-speech` with a small sibling crate (`runvil-speech-assets`) that owns local file lifecycle over one shared default directory (`~/.runvil/speech/`):

- **`status(dir)`** - reports what is installed (`whisper` runtime, Silero VAD, interim/final models), what is missing, and current version tags.
- **`ensure(dir, on_progress)`** - downloads missing pinned artifacts matching the host OS/architecture target triple, verifies SHA-256 digests, unpacks safely, and streams progress events for Workshop's UI or Gateway's settings page.
- **`check_update(dir)`** - queries a pinned rolling release manifest URL (the same stable-URL pattern `runvil-cloud-providers` already uses for `cloud-provider-models.json`) and notifies the Host when a newer `whisper.cpp` build or model is available.
- **`upgrade(dir, on_progress)`** - downloads and verifies the new version into a fresh versioned subdirectory and updates the active pointer.

Three operational invariants make this clean across platforms:

1. **Windows DLL locking safety:** Because `libloading` holds `whisper.dll` open in memory, Windows refuses in-place overwrites. Storing runtimes in versioned folders (`~/.runvil/speech/whisper/<version>/`) lets `upgrade` stage and verify the new binary cleanly while the active session finishes, then switch on speech runtime reload or next launch.
2. **Single download per machine:** Defaulting both `runvil-workshop` and `runvil-gateway` to `~/.runvil/speech/` means users who install both apps download `whisper.cpp` and the models once.
3. **Pure engine tests stay fast and offline:** Keeping `reqwest` and archive unpacking inside `runvil-speech-assets` (separate from `runvil-speech`) keeps the core speech engine crate lean, fast to compile, and completely deterministic under unit and replay tests.

---

## 6. Ownership Boundaries, Parallel Tracks, Non-Goals, and Open Decisions

### Ownership Matrix by Repository

Each repository keeps one clear domain responsibility with zero circular dependencies:

- **`cppalliance/gateway-client`:** Owns the pure provider dialect translators (moved from `gateway-providers`), shared validated response/error types (`gateway-types`), and direct HTTP clients for Anthropic, Gemini, OpenAI-compatible APIs, and Runvil Gateway.
- **`runvil-harness`:** Owns the Engine, Harness, `InferenceBroker` trait, deterministic replay (`run-journal`), `plugin-mcp` (plus OAuth 2.1 transport plumbing), and the thin `harness-gateway-client` adapter over `gateway-client`. Stays free of UI logic, custom SaaS integrations, Whisper FFI, and cloud dialect translation.
- **`runvil-agent`:** Owns the standalone headless CLI, broker selection (direct provider keys vs. Gateway URL/discovery vs. `OfflineBroker`), and headless MCP auth commands (`runvil mcp auth`, shared credential reads, CI bearer token env vars).
- **`runvil-gateway` / `runvil-gateway-v2`:** Owns the optional local/shared server hub - `llama-server` + GPU pools + Jinja chat templates, centralized API key vault, MCP OAuth proxy, settings UI, and `/v1/realtime` WebSocket serving for Talktron and remote clients (linking `gateway-client`, `runvil-speech`, and `runvil-speech-assets`).
- **`runvil-workshop`:** Owns the Tauri desktop shell, `workshop-server` (browser OAuth handoff, `/install` plugin manifest loader, native LSP integration), and the `crates/workshop/ui` SPA (plugin icons, connection badges, Connect buttons, and speech download progress bars).
- **`runvil-speech` + `runvil-speech-assets`:** Owns the standalone live speech-to-text engine (`whisper.cpp` FFI, Silero VAD, rolling-window agreement algorithm) and the separate pinned asset downloader/updater over `~/.runvil/speech/`.

### Sequenced, Parallelizable Execution Tracks

Three independent workstreams can execute in parallel without blocking one another, keeping pure Rust systems work cleanly separated from Workshop frontend UI work:

- **Track A - Standalone Cloud Inference for `runvil-agent` (Highest Priority, Pure Rust Systems):**
  1. Move `gateway-providers` into `cppalliance/gateway-client` and add direct Anthropic/Gemini HTTP broker support.
  2. Wire the thin `InferenceBroker` adapter in `runvil-harness` (`crates/harness-gateway-client` or sibling crate).
  3. Update `runvil-agent/src/runner.rs` to select direct cloud providers from env vars/flags without requiring a Gateway, and switch `runvil-gateway-v2` to reuse the shared translator crate.
  - *What slips if delayed:* Single-binary GitHub Actions and headless CI adoption stay blocked behind multi-process Gateway setup.
- **Track B - Declarative `/install` MCP Plugins and OAuth 2.1 (Parallel, Split Rust vs. UI):**
  1. *Rust backend:* Implement MCP OAuth 2.1 with PKCE in `plugin-mcp` / `workshop-server` (loopback callback + keychain storage) and a declarative manifest loader for `.cursor-plugin/plugin.json` / `.mcp.json` + `skills/`.
  2. *Workshop SPA (frontend):* Build the Integrations panel rendering plugin icons, names, connection states (`connected`, `needsAuth`, `error`), and one-click Connect.
  3. *Headless & Gateway follow-on:* Add CLI `runvil mcp auth` + shared credential reads in `runvil-agent`, then add MCP OAuth proxying in `runvil-gateway`.
  - *What slips if delayed:* Polished one-command Slack/Linear/Sentry onboarding in Workshop and zero-config OAuth for headless agents.
- **Track C - Speech Extraction and Asset Manager (Parallel, Pure Rust Systems + Thin UI Hookup):**
  1. *Rust systems:* Extract `gateway-speech` from `runvil-gateway-v2` into standalone `runvil-speech` (preserving its 11-item facade and fast offline tests).
  2. *Rust systems:* Build `runvil-speech-assets` (`status`, `ensure`, `check_update`, `upgrade` with SHA-256 verification and versioned directories under `~/.runvil/speech/`).
  3. *Integration:* Link both crates into `runvil-gateway` (unblocking Talktron WebSocket dictation) and `runvil-workshop` (unblocking standalone desktop dictation), with Workshop's SPA wiring download progress bars independently.
  - *What slips if delayed:* Standalone Workshop dictation and Talktron's live-revising speech endpoint remain tied to Gateway-only binaries or duplicated download code.

### Explicit Non-Goals (What We Are Cutting to Protect Focus)

- **Native VS Code Extension Host in `runvil-workshop`:** Dropped. Use native LSP for language features, TextMate/Shiki for themes/grammars, and declarative MCP plugins for SaaS tools.
- **Custom per-vendor integration code inside `runvil-harness`:** Dropped. Slack, Linear, and similar services speak standard MCP; the Harness stays focused on stepping prompts deterministically.
- **Splitting rolling-window STT from Whisper across HTTP:** Dropped. VAD, the rolling buffer, and Whisper always run in the same process.
- **Bundling `whisper.cpp` binaries or model weights inside installers:** Dropped. Downloaded on demand from pinned, SHA-256-verified releases into `~/.runvil/speech/`.

### Concrete Decisions Needed to Unblock Execution

1. **Harness adapter placement:** Extend existing `runvil-harness/crates/harness-gateway-client` to expose the direct cloud brokers alongside `GatewayBroker`, or add a sibling crate (e.g., `crates/harness-inference`)?
   - *Recommendation:* Extend `harness-gateway-client` (or rename it once direct providers land) rather than adding a second adapter over the same `gateway-client` crate *(Confidence: medium - keeps the workspace crate count minimal, though a sibling crate is cleaner if we want `GatewayBroker` strictly separated from direct cloud brokers).*
2. **Speech crate repository home:** Publish `runvil-speech` and `runvil-speech-assets` in their own repository (matching `gateway-client` and `runvil-plugin-api`), or host them inside `runvil-gateway-v2` and point `runvil-workshop` at that git rev?
   - *Recommendation:* Give `runvil-speech` + `runvil-speech-assets` a dedicated repository *(Confidence: high - keeps `runvil-workshop`'s Cargo graph completely decoupled from the Gateway server workspace).*
3. **First landing target for MCP OAuth 2.1:** Land interactive OAuth in `workshop-server` first (fastest path to `/install slack` in Workshop) or in `runvil-gateway` first (fastest path to shared team/headless proxying)?
   - *Recommendation:* Land the core OAuth 2.1 PKCE state machine in a shared helper (or `plugin-mcp`), wire `workshop-server` first for immediate desktop polish, and reuse the exact same token/refresh logic inside `runvil-gateway`'s MCP proxy immediately after *(Confidence: high - avoids building OAuth twice while shipping user-visible Workshop value first).*
4. **Speech release manifest hosting:** Publish the pinned `whisper.cpp` + model manifest using the same rolling GitHub release pattern that `runvil-cloud-providers` uses for `cloud-provider-models.json`?
   - *Recommendation:* Yes, reuse the exact same stable-URL rolling release + SHA-256 verification pattern *(Confidence: high - proven in `runvil-cloud-providers` with zero extra infrastructure).*

*2026-12-19 07:55 - gemini-4-neon*




