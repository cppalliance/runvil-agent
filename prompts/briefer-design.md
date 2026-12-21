# Runvil Briefer Design

Design guide for rewriting `tools-public/analysis/briefer.md` into `prompts/briefer.md` (with gitignored run artifacts in `prompts/_work/`).

We build and lock down one pipeline section (or cohesive group) at a time, testing live with `runvil-agent` (`gemini/gemini-4-hydrogen` + direct Brave `web/search`) before advancing.

## Goals & Constraints

- **Light on Lua, heavy on prose:** target 15-20% or fewer lines of Lua in the finished prompt. Keep domain rules, track prompts, categories, market-structure funnels, diagnostic criteria, editorial rules, and templates in Markdown prose, not Lua tables.
- **Prompt style conventions:** write section commentary as formatted Markdown above a blank-line-separated `---` thematic break (never HTML `<!-- -->` comments), leave step numbers out of `briefer.md` headings and Lua comments, and wrap Lua lines at `<= 96-100` columns at semantic stops so rendered code boxes never show horizontal scrollbars.
- **Structured output via `tools.adhoc` + `models.loop()` + `models.stop()`:** every structured stage records items through small, typed `tools.adhoc` tools and terminates cleanly via `models.stop()`, never by asking a model for raw JSON text and calling `json.decode`.
- **Public-web URL hygiene & citation integrity:** scrub every external source link through `urls.canonical` + `urls.is_public_web` (and `urls.dedup(..., { canonicalize = true, public_only = true, drop_invalid = true })`), handle balanced parentheses (`%b()`) in inline links, and verify every `record_evidence` URL against `known-urls.json` + live verification results so mistyped or hallucinated URLs cannot enter `evidence.md`.
- **Guidance discipline on every stage:** raw `var.guidance` is parsed once in `## Plan` into neutralized, stage-specific slices in `var.plan`. Every subsequent stage explicitly specifies which slice of `var.plan` it reads and what it is insulated from so user framing does not bias factual collection or diagnosis.
- **Stone-cold neutral evidence:** the Briefer pipeline is an amplifier. Anything in `evidence.md` gets multiplied by downstream diagnostic rules. `evidence.md` holds only concrete, dated, quantified, source-linked facts with zero evaluative adjectives or diagnostic jargon.
- **Model roles:** Explicit per-stage role routing (`fast` for Intake and Disambiguate, `default` for Plan and Research Scouts, `strong` for Evidence and downstream analytical stages, `creative` for final Brief prose). Works identically on single-model CLI hosts while routing automatically on multi-model Hosts.
- **Primary test subject:** `Bloomberg LP` (stress-tested across 15 diverse organizations spanning commercial, non-market, protocol, and public-authority structures).

## Pipeline Map

1. **Intake** (preamble): Split freeform `args.text` into `var.entity` and raw `var.guidance`. *(Built & verified)*
2. **Disambiguate** (`## Disambiguate` + `### Entity Types`): Light pre-search anchored on `{{ sys.when }}` to confirm canonical entity (`enum`-validated `entity_type` including `project`) and neutral baseline, or exit early on ambiguity. *(Built & verified)*
3. **Plan** (`## Plan`): Decompose raw `var.guidance` in a single multi-tool loop into neutralized slices in `var.plan` (search budgets, per-track focus, source hints, analytical hypotheses, writing notes). Skipped (0 LLM calls) when `var.guidance == ""`. *(Built & verified)*
4. **Research** (`## Research` + `### Tracks` + `### Scout`): 8-arm `tasks.fanout` (`tasks.concurrency(4)`) multi-search exploration with hard Lua caps (`min_s..max_s` searches, `<= 5` HTML fetches, `.pdf` rejection), writing disjoint `research-1.json` .. `research-8.json` files in `store` and combining them into `raw-research.md` + `known-urls.json`. *(Built & verified)*
5. **Evidence** (`## Evidence` + `### Categories` + `### Market Structures` + `### Operating Mechanisms`): Verify contradictions and single-source claims (hard-capped at `5` searches / `4` HTML fetches), classify `var.market_structure` and `var.operating_mechanism` through numbered first-match funnels with explicit `Test:` criteria, scrub and verify public URLs, and write the single self-contained `evidence.md` packet in `store`. *(Built & verified)*
6. **Theoretical Foundation** (`## Theoretical Foundation` + `### Gate`): *(Built & verified - strict header-only Evidence Firewall; over-generates 8-10 live-verified sector-plumbing and academic candidates, then gates to `<= 5` winners (`<= 50` total diagnostics, `<= 3` per cluster, zero `unclustered`) appended to `var.diagnostics` and `var.clusters`)*
7. **Diagnosis** (`## Diagnosis`): *(Placeholder - run per-rule inference over `evidence.md` + `var.plan.diagnosis_focus` via `tasks.fanout`)*
8. **Challenge & Enrichment** (`## Challenge`): *(Placeholder - adversarial Analyst stress-test, beneficiaries/dark influence, and directional trajectory)*
9. **Compounds** (`## Compounds`): *(Placeholder - discover and stress-test cross-finding compound interactions)*
10. **Synthesis** (`## Synthesis`): *(Placeholder - assemble writing packet: thesis, verdict/prognosis, dominant dynamic, predictions, counts; reads `var.plan.writing_notes`)*
11. **Brief** (`## Brief`): *(Placeholder - write final Brief per Editorial Spec and template; reads writing packet + `var.plan.writing_notes`)*

---

## Intake (Preamble)

- **Input:** `args.text` (single freeform string).
- **Guidance interaction:** Extracts raw `var.guidance` (explicit instructions, focus areas, files, URLs, comparisons, scope notes, ignoring polite filler) first, then extracts canonical proper name `var.entity` (preserving action-word names like `Jump Trading`).
- **Mechanics:** Loads `require("/Great Founder Theory")` into `var.clusters` and `var.diagnostics` at run start (fail-fast validation before any LLM call), then runs a single `set_intake` adhoc tool calling `models.stop()` (1 LLM round).

## Disambiguate (`## Disambiguate` -> `### Entity Types`)

- **Input:** `var.entity`, `var.guidance`, `{{ sys.when }}`.
- **Guidance interaction:** Uses `var.guidance` solely to disambiguate colliding entity names (for example, `"Mercury"` + `"fintech startup"` -> Mercury Technologies, whereas bare `"Mercury"` triggers ambiguity exit). Does not carry user framing into `var.identity`.
- **Mechanics:**
  - Allowed `entity_type` values (`company`, `institution`, `committee`, `foundation`, `project`, `market`, `industry`, `ecosystem`, `document`) live in `### Entity Types` and bind directly as a JSON Schema `enum` on `confirm_entity`.
  - Offers `web/search` plus two terminal adhoc tools (both calling `models.stop()`):
    - `confirm_entity({ canonical_name, entity_type, domain, summary })`: updates `var.entity` to `canonical_name` and stores `var.identity = { entity_type, domain, summary }` (newlines collapsed via `lib.clean_line`).
    - `report_ambiguity({ reason, candidates })`: sets `var.ambiguous` when multiple distinct entities match and `var.guidance` does not resolve which one (or when no real entity is found). If triggered, `## Disambiguate` returns the candidate report immediately and ends the run.

## Plan (`## Plan`)

- **Input:** `var.entity`, `var.identity`, `var.guidance`, and the 8 track descriptions from `/Research/Tracks`.
- **Guidance interaction:** Single gateway where raw `var.guidance` is sanitized and routed. Downstream stages do not read `var.guidance` directly.
  - **When `var.guidance == ""`:** Zero LLM calls. Initializes `var.plan` with default search budget (`min_searches = 3, max_searches = 5`) and empty overrides, then calls `jump("../Research")`.
  - **When `var.guidance ~= ""`:** Runs 1 `models.loop()` round offering 5 compact short-schema tools + `finish()` (`models.stop()`):
    1. `set_budget({ min_searches, max_searches })` - global per-track search budget (clamped to `1..12`, e.g. quick pass `2..3`, deep dive `6..10`).
    2. `focus_track({ track, focus, min_searches, max_searches })` - assigns a **neutral, falsifiable investigative question** to track `1..8` (only the 1-2 tracks where it belongs, preventing cross-arm pile-on) and sets that track's search budget.
    3. `add_source_hint({ kind, target, note })` - records explicit URLs or local workspace files named by the user.
    4. `add_analytic_focus({ stage, focus })` (`stage` in `"lenses"` or `"diagnosis"`) - neutral hypotheses or comparisons to test in `Lenses` or `Diagnosis` (never conclusions).
    5. `add_writing_note({ note })` - presentation, horizon, or scope notes reserved strictly for `Synthesis` and `Brief` so they do not bias research or diagnosis.

## Research (`## Research` -> `### Tracks` + `### Scout`)

- **Input:** `var.entity`, `var.identity`, `var.plan.min_searches`, `var.plan.max_searches`, `var.plan.tracks`, `var.plan.sources`, `{{ sys.when }}`.
- **Guidance interaction:** Each Scout `i` sees **only** `var.plan.tracks[tostring(i)]` (its neutralized focus and custom search budget, if any) plus `var.plan.sources` (on Track 8). Unrelated tracks receive zero user-guidance noise.
- **8 Structural Tracks (`### Tracks` Markdown list, mapped across all 45 diagnostic tests):**
  1. Identity, Founding, Mission & Actual Output
  2. Ownership, Governance, Leadership & Succession
  3. Economics, Pricing, Subsidies & Capital Stock
  4. Competitive Landscape, Switching Costs & Network Effects
  5. Internal Culture, Talent Pipeline & Information Flow
  6. Ecosystem, Supply Chain, Gatekeepers & Tech Disruption
  7. Regulation, Geopolitics & Physical Exposure
  8. Litigation, Enforcement, Controversies & User Sources
- **Mechanics:**
  - `tasks.concurrency(4)` + `tasks.fanout("Scout", tracks)` runs 4 concurrent scouts at a time across the 8 tracks.
  - Shared helpers in `## Lib` (`require("/Lib")`) wrap `web/search` and `web/fetch` with hard caps (`max_s` searches, `<= 5` HTML fetches, `max_chars = 12000`, `.pdf` URL rejection before HTTP dispatch, and `pcall` error handling).
  - `record_fact` canonicalizes `source_url` via `urls.canonical` and enforces `urls.is_public_web` before recording.
  - `finish()` checks `web.searches >= min_s` before calling `models.stop()`, forcing multi-step lead following.
  - Each arm writes its collected facts to `research-{{ sys.index }}.json` in `store`, and `## Research` combines them into `raw-research.md` (stripping redundant `- <site>` title stutters) plus `known-urls.json` for `## Evidence` verification.

## Evidence (`## Evidence` -> `### Categories` + `### Market Structures` + `### Operating Mechanisms`)

- **Input:** `raw-research.md` and `known-urls.json` in `store`, `var.entity`, `var.identity`, `{{ sys.when }}`.
- **Guidance interaction:** Insulated from `var.guidance` and `var.plan.writing_notes`. Evaluates all gathered facts purely on evidentiary verification and neutrality.
- **Mechanics:**
  - Domain taxonomies live in three child Markdown subsections under `## Evidence` and are parsed via `prompt.section` so zero domain lists are hardcoded in Lua:
    - `### Categories` (7 canonical categories, with Category 7 covering `Regulation, Litigation, Incidents & Geopolitics`).
    - `### Market Structures` (numbered first-match funnel `1..8`: `non_market`, `monopsony`, `oligopsony`, `monopoly`, `duopoly`, `oligopoly`, `monopolistic_competition`, `competitive`, each with a 1-sentence definition and yes/no `Test:`).
    - `### Operating Mechanisms` (numbered first-match funnel `1..4`: `government_controlled`, `franchise_licensed`, `two_sided_platform`, `none`, each with a 1-sentence definition and yes/no `Test:`).
  - Verification calls use `lib.offer_web(5, 4, known_urls)` (hard-capped at 5 searches and 4 HTML fetches, blocking `.pdf`, and dynamically registering every returned canonical URL into `known_urls`).
  - `record_evidence` parses inline links with Lua's balanced-parentheses matcher `%[([^%]]+)%](%b())`, scrubs via `urls.canonical` + `urls.is_public_web`, and rejects unobserved/mistyped URLs not present in `known_urls`.
  - `set_market_structure` enforces both Markdown-derived JSON Schema `enum`s and stores separate validated fields in `var` (`var.market_structure`, `var.structure_justification`, `var.operating_mechanism`, `var.mechanism_justification`, `var.overview`) so downstream Lua can branch directly with `if var.market_structure == ...` and `evidence.md` displays a fresh verified `Overview` instead of a stale Step-2 `Baseline`.
  - Assembles the single self-contained **`evidence.md`** file in `store` (header + 7 numbered category sections + deduplicated `## Source Log`).

## Great Founder Theory (`## Great Founder Theory` -> `### The Six Clusters` + `### Tests`)

- **Placement:** Sits at the very bottom of `briefer.md` (after `## Output` and `## Lib`) so the top-level walk stops at `## Output`'s `return` while readers scrolling to the bottom see the full 45-test battery immediately.
- **Mechanics:** Loaded once in the Preamble via `require("/Great Founder Theory")` into `var.clusters` (6 clusters with `name`, `tests`, `question`) and `var.diagnostics` (45 tests with `id`, `name`, `cluster`, `cite`, `when`, `how`, and optional `gap`). Enforces strict bidirectional cluster-to-test consistency assertions before any LLM call runs.
