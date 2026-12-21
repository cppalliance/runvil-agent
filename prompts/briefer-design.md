# Runvil Briefer Design

Design guide for rewriting `tools-public/analysis/briefer.md` into `prompts/briefer.md` (with gitignored run artifacts in `prompts/_work/`).

We build and lock down one pipeline section (or cohesive group) at a time, testing live with `runvil-agent` (`gemini/gemini-4-hydrogen` + direct Brave `web/search`) before advancing.

## Goals & Constraints

- **Light on Lua, heavy on prose:** target 15-20% or fewer lines of Lua in the finished prompt. Keep domain rules, track prompts, categories, market-structure definitions, diagnostic criteria, editorial rules, and templates in Markdown prose, not Lua tables.
- **Prompt style conventions:** write section commentary as formatted Markdown above a blank-line-separated `---` thematic break (never HTML `<!-- -->` comments), and leave step numbers out of `briefer.md` headings and Lua comments so inserting or reordering sections does not create numbering churn.
- **Structured output via `tools.adhoc` + `models.loop()` + `models.stop()`:** every structured stage records items through small, typed `tools.adhoc` tools and terminates cleanly via `models.stop()`, never by asking a model for raw JSON text and calling `json.decode`.
- **Public-web URL hygiene:** scrub every external source link through `urls.canonical` + `urls.is_public_web` (and `urls.dedup(..., { canonicalize = true, public_only = true, drop_invalid = true })`) so private-network, loopback, metadata, reserved-TLD, or IP-literal URLs cannot enter recorded facts or output documents.
- **Guidance discipline on every stage:** raw `var.guidance` is parsed once in `## Plan` into neutralized, stage-specific slices in `var.plan`. Every subsequent stage explicitly specifies which slice of `var.plan` it reads and what it is insulated from so user framing does not bias factual collection or diagnosis.
- **Stone-cold neutral evidence:** the Briefer pipeline is an amplifier. Anything in `evidence.md` gets multiplied by downstream diagnostic rules. `evidence.md` holds only concrete, dated, quantified, source-linked facts with zero evaluative adjectives or diagnostic jargon.
- **Primary test subject:** `Bloomberg LP`.

## Pipeline Map

1. **Intake** (preamble): Split freeform `args.text` into `var.entity` and raw `var.guidance`. *(Built & verified)*
2. **Disambiguate** (`## Disambiguate`): Light pre-search to confirm canonical entity and ~120-200 word neutral baseline, or exit early on ambiguity. *(Built & verified)*
3. **Plan** (`## Plan`): Decompose raw `var.guidance` in a single multi-tool loop into neutralized slices in `var.plan` (search budgets, per-track focus, source hints, analytical hypotheses, writing notes). Skipped (0 LLM calls) when `var.guidance == ""`. *(Built & verified)*
4. **Research** (`## Research` + `### Tracks` + `### Scout`): 8-arm `tasks.fanout` (`tasks.concurrency(4)`) multi-search exploration (`3..5` searches per arm by default, adjusted by `var.plan`), writing disjoint `research-1.json` .. `research-8.json` files in `store` and combining them into `raw-research.md`. *(Built & verified)*
5. **Evidence** (`## Evidence` + `### Categories` + `### Market Structures`): Verify contradictions and single-source claims, classify `var.market_structure`, scrub and deduplicate public URLs, and write the single self-contained `evidence.md` packet in `store`. *(Built & verified)*
6. **Lenses** (`## Lenses`): *(On hold pending review - domain-specific diagnostic rules and academic frameworks/predictions; reads `evidence.md` + `var.market_structure` + `var.plan.lenses_focus`)*
7. **Diagnosis** (`## Diagnosis`): *(Placeholder - run per-rule inference over `evidence.md` + `var.plan.diagnosis_focus` via `tasks.fanout`)*
8. **Challenge & Enrichment** (`## Challenge`): *(Placeholder - adversarial Analyst stress-test, beneficiaries/dark influence, and directional trajectory)*
9. **Compounds** (`## Compounds`): *(Placeholder - discover and stress-test cross-finding compound interactions)*
10. **Synthesis** (`## Synthesis`): *(Placeholder - assemble writing packet: thesis, verdict/prognosis, dominant dynamic, predictions, counts; reads `var.plan.writing_notes`)*
11. **Brief** (`## Brief`): *(Placeholder - write final Brief per Editorial Spec and template; reads writing packet + `var.plan.writing_notes`)*

---

## Intake (Preamble)

- **Input:** `args.text` (single freeform string).
- **Guidance interaction:** Extracts raw `var.guidance` (explicit instructions, focus areas, files, URLs, comparisons, scope notes, ignoring polite filler) first, then extracts canonical proper name `var.entity` (preserving action-word names like `Jump Trading`).
- **Mechanics:** Single `set_intake` adhoc tool calling `models.stop()` (1 LLM round).

## Disambiguate (`## Disambiguate`)

- **Input:** `var.entity`, `var.guidance`.
- **Guidance interaction:** Uses `var.guidance` solely to disambiguate colliding entity names (for example, `"Mercury"` + `"fintech startup"` -> Mercury Technologies, whereas bare `"Mercury"` triggers ambiguity exit). Does not carry user framing into `var.identity`.
- **Mechanics:**
  - Offers `web/search` plus two terminal adhoc tools (both calling `models.stop()`):
    - `confirm_entity({ canonical_name, entity_type, domain, summary })`: updates `var.entity` to `canonical_name` and stores `var.identity = { entity_type, domain, summary }` (`summary` capped to 120-200 words of neutral identifying facts).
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

- **Input:** `var.entity`, `var.identity`, `var.plan.min_searches`, `var.plan.max_searches`, `var.plan.tracks`, `var.plan.sources`.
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
  - Each `### Scout` arm offers `web/search`, `web/fetch` (plus `std/read` and `std/glob` on Track 8 when `var.plan.sources` is non-empty), `record_fact({ claim, evidence, source_title, source_site, source_url })`, and `finish()`.
  - `record_fact` canonicalizes `source_url` via `urls.canonical` and enforces `urls.is_public_web` before recording.
  - **Enforced search budget (`min_s .. max_s`):** `finish()` checks `tools.stats.tools["web/search"] >= min_s` before calling `models.stop()`, forcing multi-step lead following rather than a single shallow query; prose instructs stopping search at `max_s`.
  - Each arm writes its collected facts to `research-{{ sys.index }}.json` in `store` (disjoint paths -> zero determinism conflicts), and `## Research` combines them into `raw-research.md` (`var.raw_fact_count`).

## Evidence (`## Evidence` -> `### Categories` + `### Market Structures`)

- **Input:** `raw-research.md` in `store`, `var.entity`, `var.identity`.
- **Guidance interaction:** Insulated from `var.guidance` and `var.plan.writing_notes`. Evaluates all gathered facts purely on evidentiary verification and neutrality.
- **Mechanics:**
  - Domain taxonomies (`### Categories` and `### Market Structures` with 1-sentence definitions per slug) live as child Markdown subsections under `## Evidence` and are read via `prompt.section` so zero domain lists are hardcoded in Lua.
  - Runs a verification & consolidation loop offering `web/search` and `web/fetch` (to resolve cross-scout contradictions, verify primary figures, or seek a second independent source for critical single-source claims), plus `record_evidence({ category, fact, single_source })`, `set_market_structure({ primary, secondary, summary })`, and `finish()` (`models.stop()`).
  - Rewrites and scrubs every inline markdown link in `record_evidence` via `urls.canonical` + `urls.is_public_web`, and deduplicates the Source Log via `urls.dedup(raw_urls, { canonicalize = true, public_only = true, drop_invalid = true })`.
  - Records `var.market_structure` (`primary`, optional hybrid `secondary`, and neutral `summary`) and assembles the single self-contained **`evidence.md`** file in `store` (header + 7 numbered category sections + deduplicated `## Source Log`).
