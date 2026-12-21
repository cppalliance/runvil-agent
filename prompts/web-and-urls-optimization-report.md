# Web Search, Web Fetch, and URL Extraction Optimization Report

- **Date:** 2026-12-20
- **Baseline:** Bloomberg L.P. Run 1 (`runvil-agent/prompts/briefer.md`, 8 parallel research scouts + Disambiguate + Evidence)
- **Target Repositories:** `runvil-core`, `runvil-plugin-web`, `runvil-plugin-urls`, `runvil-agent`, `runvil-docs`, `runvil-gateway-v2`
- **Status:** Design and implementation specification (code untouched)

## 1. Executive Summary & Design Guardrails

Live measurements from the Bloomberg L.P. Run 1 baseline show that `web_search` and `web_fetch` inject **745.9 KB** of raw tool payloads across a single research run, which expands to **3,391.1 KB** of cumulative model input once multi-round conversation history is re-sent on each turn (**4.55x** weighted amplification). Almost all of the avoidable token cost sits in redundant search text (`extra_snippets` plus verbatim `description` overlap = **77.7%** of `web_search` bytes) and noisy inline article links (**10.4%-37.4%** of `web_fetch` article bytes, plus raw HTML infobox tables on Wikipedia).

This report specifies three independent, implementation-ready workstreams:

1. **Workstream 1 (`runvil-core` + optional Lua wrapper):** Mechanical trimming of `web/search` payloads via description-vs-snippet deduplication, clean boundary truncation, footnote and redundant `site_name` cleanup, rank-tiered snippet budgets, an optional `max_snippets` knob for lightweight discovery steps, and an optional prompt-side Markdown wrapper with per-scout URL deduplication. Simulated against Run 1's actual 47 calls, this cuts raw `web_search` volume by **47.9%-64.1%** (and cumulative re-sent search input from **2,509.4 KB** down to **~880-1,310 KB**).
2. **Workstream 2 (`runvil-plugin-web`):** Opt-in `strip_links` parameter on `web/fetch` that preserves the top-level `url:` provenance header while unwrapping inner `<a>` tags at the HTML DOM stage before Markdown rendering and before `max_chars` truncation. This recovers **10.4%-10.6%** of aggregate `web_fetch` body bytes (up to **34.9%-37.4%** on link-dense news and profile pages) and reclaims real article prose on truncated pages.
3. **Workstream 3 (`runvil-plugin-urls`):** Deterministic Rust `urls.extract(text [, opts])` function in the `urls` Lua prelude to replace fragile Lua pattern matching in `runvil-agent/prompts/briefer.md`, handle balanced parentheses in Wikipedia URLs, enforce `is_public_web` SSRF scrubbing, and support opt-in rewriting (`placeholder` with `{n}` and `{host}`, plus `strip_markdown_links`).

### Core Provenance Invariant: Keep Full Canonical URLs Visible in `web_search` and `raw-research.md`

We explicitly recommend **against** masking, stripping, or replacing URLs with opaque numbered placeholders (`url:1`, `url:14`) inside `web_search` results or `raw-research.md` (high confidence - preserves source authority judgment and prevents silent citation misattribution while forfeiting less than 7% of search bytes). Three concrete facts drive this guardrail:

- **URLs act as authority and recency signals:** Paths such as `sec.gov/newsroom/speeches-statements/...`, `amf-france.org/en/news-publications/...`, `ag.ny.gov/press-release/2026/...`, `fdic.gov/system/files/2024-09/...pdf`, and `bloomberg.com/company/press/...` immediately tell the model whether a claim comes from a primary regulator, a dated 2026 enforcement release, a self-published company disclosure, or a secondary SEO blog (`bluegamma.io`, `belitsoft.com`). `site_name` alone is frequently generic (`"Substack"`, `"Yahoo"`, `"Government"`).
- **Opaque IDs create silent index-swap bugs:** When a model emits `[SEC Order](url:15)` instead of `[SEC Order](url:14)`, the mistake passes every schema check and public-URL validator silently while binding the wrong source to a factual claim. Writing the canonical URL forces the slug to act as a semantic checksum during generation.
- **Tiny token payoff in `web_search`:** In Run 1, full `url` strings accounted for only **6.7%** (`33,221 B`) of `web_search` bytes, whereas `extra_snippets` (**67.1%**) and `description` (**10.6%**) accounted for **77.7%**. Removing URLs from search results throws away provenance for negligible savings.

Where URL removal *is* safe and productive:

- **Inside `web_fetch` article bodies (opt-in `strip_links = true`):** The page's own provenance sits intact in the top `url:` header, while inner navigation and cross-reference links inside the article prose add token noise without changing where the cited page came from.
- **Inside deterministic Lua verification (`urls.extract`):** Extracting, validating, canonicalizing, and scrubbing URLs that the model already wrote in prose (`record_evidence`) improves correctness with zero loss of model visibility.

---

## 2. Empirical Baseline Measurements (Bloomberg L.P. Run 1)

All measurements below come directly from replaying and inspecting Run 1 in the Bloomberg L.P. baseline journal (`66` completed model turns across 11 looping section entries: `Intake`, `Disambiguate`, `Evidence`, and 8 parallel `Scout` arms).

### 2.1 `web_search` Byte Anatomy

Run 1 executed **47 `web_search` calls** (`2` in `Disambiguate`, `5` in each of the 8 `Scout` tasks, and `5` verification searches in `Evidence`), returning **401 results** (`8.5` results/call) and **1,025 `extra_snippets`**, totaling **494,774 bytes (483.2 KB)** at an average of **10,527 bytes/call**.

| Component | Total Bytes | Share of Payload | Notes from Run 1 |
|---|---:|---:|---|
| `extra_snippets` (1,025 items) | 331,809 B | 67.1% | Currently capped at `3 x 600` chars across every rank `#1..#10` |
| `description` (401 items) | 52,358 B | 10.6% | `185/401` (**46.1%**, `24,368 B`) verbatim subset of `extra_snippets` |
| JSON framing & repeated keys | 41,657 B | 8.4% | Quotes, braces, keys (`"extra_snippets"`, `"description"`), escapes |
| `url` | 33,221 B | 6.7% | High provenance value; keep intact |
| `title` | 26,559 B | 5.4% | High discovery value; keep intact |
| `age` | 4,746 B | 1.0% | Useful recency cue; keep intact |
| `site_name` | 4,424 B | 0.9% | `300/401` (**74.8%**, `3,119 B`) duplicate host or title suffix |
| **Total** | **494,774 B (483.2 KB)** | **100.0%** | **10,527 B** average per call |

Additional structural waste measured across the 401 results:

| Waste Source | Count | Bytes | Share |
|---|---:|---:|---:|
| Results ranked `#6..#10` | 181 / 401 | 216,269 B (211.2 KB) | 44.1% of result JSON |
| Results ranked `#7..#10` | 144 / 401 | 168,243 B (164.3 KB) | 34.3% of result JSON |
| Results ranked `#4..#6` | 121 / 401 | 154,214 B (150.6 KB) | 31.4% of result JSON |
| Results ranked `#1..#3` | 136 / 401 | 168,243 B (164.3 KB) | 34.3% of result JSON |
| `description` already inside `extra_snippets` | 185 / 401 (46.1%) | 24,368 B (23.8 KB) | 4.9% raw (plus JSON key) |
| Within-same-task duplicate URLs | 20 / 401 (5.0%) | 26,726 B (26.1 KB) | 5.4% of result JSON |
| Within-same-task exact duplicate snippets | 49 / 1,025 (4.8%) | 13,722 B (13.4 KB) | 4.1% of snippet bytes |
| Snippets containing inline `[N]` footnotes | 63 / 1,025 (6.1%) | - | Citation noise (`[42][3]`) |
| Snippets hitting 600-char cap mid-word | 44 / 1,025 (4.3%) | - | Ends on alphanumeric mid-word |

*Note on narrower entities:* On a broad corporation like Bloomberg L.P., within-task URL repetition stays around `5.0%`. On narrower subjects (small foundations, protocols, or niche committees with sparse web coverage), sequential scout queries hit the same top pages far more frequently, increasing the value of per-scout `seen_urls` deduplication.

### 2.2 `web_fetch` Byte & Inner-Link Anatomy

Run 1 executed **50 `web_fetch` calls** across the 8 scouts and `Evidence`: **40 successes** (`39` via `readability`, `1` via `raw-html`, `0` `plain`) and **10 soft errors** (HTTP 403/404, unsupported content type, or network timeouts averaging `175 B` each). Total raw payload size was **268,977 bytes (262.7 KB)** (`5,380 B` average per call; `6,681 B` average per successful fetch), split into **5,436 B** of `url:`/`truncated:`/`extraction:` headers and **261,795 B (255.7 KB)** of rendered page bodies.

Using a balanced-bracket, balanced-parenthesis Markdown scanner (which handles nested brackets, `<...>` angle-bracketed destinations, quoted `"title"` attributes, and multiline anchors) across all 40 successful bodies:

| Metric | Measured Value | Share |
|---|---:|---:|
| Total inline Markdown links `[text](target)` | 383 | `360` `http`/`https`, `23` fragment/other |
| Edge-case Markdown link forms observed | `9` empty anchors, `5` with `"title"`, `4` nested brackets, `11` multiline | Proves naive regexes miss real pages |
| Inline Markdown images `![alt](url)` | 17 | `1,830 B` (`0.7%` of body) |
| Bytes saved collapsing `http`/`https` `[text](url)` -> `text` | **27,275 B (26.6 KB)** | **10.4%** of body (`10.1%` of all `web_fetch`) |
| Bytes saved collapsing ALL `[text](url)` -> `text` | **27,817 B (27.2 KB)** | **10.6%** of body (`10.3%` of all `web_fetch`) |
| Bytes saved collapsing ALL links + images | **29,647 B (29.0 KB)** | **11.3%** of body (`11.0%` of all `web_fetch`) |
| Bare `http(s)://` URLs remaining outside Markdown links | 146 | Largely inside Wikipedia's raw HTML infobox table |

Per-page link overhead is heavily skewed toward directory, profile, and fallback `raw-html` pages:

| Host (Run 1 Sample) | Extraction | Truncated | Body Bytes | Inline Links | Bytes Saved (`http(s)`) | Body Share Saved |
|---|---|---|---:|---:|---:|---:|
| `www.forbes.com` (x2 fetches) | `readability` | `false` | 9,724 B | 29 | 3,638 B | **37.4%** |
| `puck.news` | `raw-html` | `false` | 9,818 B | 88 (`85` http) | 3,422 B | **34.9%** |
| `baxtel.com` | `readability` | `true` | 12,000 B | 40 | 1,840 B | **15.3%** |
| `www.bloomberg.com` (Scout 4) | `readability` | `false` | 9,108 B | 4 | 1,281 B | **14.1%** |
| `pressgazette.co.uk` | `readability` | `true` | 12,000 B | 17 | 1,625 B | **13.5%** |
| `www.bluegamma.io` (x2 fetches) | `readability` | `false` | 9,580 B | 16 | 1,212 B | **12.7%** |
| `leaddev.com` | `readability` | `false` | 10,212 B | 16 | 1,222 B | **12.0%** |
| `londonstrategicedge.com` | `readability` | `false` | 4,086 B | 12 | 847 B | **20.7%** |
| `en.wikipedia.org` (x2 fetches) | `readability` | `true` | 12,000 B | 1 MD + 46 HTML `<a>` | 91 B MD (`~4 KB` HTML) | See finding below |

Two additional findings surfaced from inspecting the live `web_fetch` payloads:

1. **Wikipedia raw-HTML infobox passthrough (`en.wikipedia.org/wiki/Bloomberg_L.P.`):** `readabilityrs` serialized Wikipedia's `<table class="infobox ib-company vcard">` verbatim as **7,179 bytes of raw inline HTML** containing `46` `<a href="https://...">` tags and `4` `<img src="https://...">` tags before article prose began, eating 60% of the `max_chars = 12000` budget. Its lone Markdown link also used angle-bracketed syntax plus a title attribute and balanced parentheses: `[Bloomberg (disambiguation)](<https://en.wikipedia.org/wiki/Bloomberg_(disambiguation)> "Bloomberg (disambiguation)")`. Unwrapping `<a>` tags in the HTML DOM before Markdown conversion handles both cases cleanly.
2. **Duplicate fetches across tasks, zero within tasks:** Across the 40 successful fetches, there were **33 distinct URLs** and **0 within-task repeats**, while **6 URLs** were fetched redundantly by multiple tasks (`connect.neugroup.com` 3x; `en.wikipedia.org`, `bluegamma.io`, `forbes.com`, `cnbc.com`, and `ag.ny.gov` 2x each). Also, Forbes's page contained bare-URL anchors (`[https://www.forbes.com/...](https://www.forbes.com/...)`) where collapsing `[text](url)` -> `text` removes the duplicate half immediately.

### 2.3 Multi-Round Context Multiplier Math

Inside every `models.loop()` section entry, each tool result appended in turn `t` is re-sent in the prompt history for all remaining `(T - t)` model turns of that section entry. Measuring exact turn counts and arrival positions across Run 1 gives the true cumulative input amplification:

| Section Entry | Model Turns | `web_search` Calls | `web_search` Raw | `web_search` Cumulative | `web_fetch` Calls | `web_fetch` Raw | `web_fetch` Cumulative |
|---|---:|---:|---:|---:|---:|---:|---:|
| `Disambiguate` (`0`) | 3 | 2 | 8.6 KB | 14.7 KB | 0 | 0.0 KB | 0.0 KB |
| `Scout 1` (`0.0`) | 6 | 5 | 55.9 KB | 253.7 KB | 5 | 25.6 KB | 76.5 KB |
| `Scout 2` (`0.1`) | 8 | 5 | 62.6 KB | 389.6 KB | 5 | 26.6 KB | 93.5 KB |
| `Scout 3` (`0.2`) | 7 | 5 | 63.0 KB | 342.8 KB | 5 | 44.9 KB | 158.3 KB |
| `Scout 4` (`0.3`) | 9 | 5 | 56.9 KB | 410.9 KB | 8 | 35.6 KB | 147.9 KB |
| `Scout 5` (`0.4`) | 6 | 5 | 57.3 KB | 234.9 KB | 5 | 29.6 KB | 59.2 KB |
| `Scout 6` (`0.5`) | 6 | 5 | 59.4 KB | 263.2 KB | 6 | 28.1 KB | 72.6 KB |
| `Scout 7` (`0.6`) | 7 | 5 | 28.3 KB | 162.0 KB | 8 | 26.1 KB | 98.0 KB |
| `Scout 8` (`0.7`) | 6 | 5 | 65.9 KB | 285.6 KB | 5 | 24.4 KB | 66.7 KB |
| `Evidence` (`0`) | 7 | 5 | 25.3 KB | 152.0 KB | 3 | 21.8 KB | 109.1 KB |
| **Total (Run 1)** | **65** (+1 Intake) | **47** | **483.2 KB** | **2,509.4 KB (5.19x)** | **50** | **262.7 KB** | **881.8 KB (3.36x)** |

Because scouts run `web_search` in early turns (turns 1-3) and `web_fetch` in later turns (turns 3-6), **`web_search` has a 5.19x cumulative multiplier** (up to **7.22x** on 9-turn Scout 4) versus **3.36x** for `web_fetch`. Trimming `1 KB` from `web_search` eliminates roughly **5.2 KB** of cumulative input bytes across the run.

### 2.4 Cross-Scout URL Overlap: Echo-Chamber Warning vs. Primary Single-Arm Filings

Inspecting Run 1's eight scout output files (`research-1.json` through `research-8.json`: **88 raw facts** across **63 distinct canonical URLs**) demonstrates why cross-scout URL overlap (`arms >= 2`) must **never** be treated as a corroboration score:

- **Multi-arm URLs (`arms >= 2`, 8 of 63 distinct URLs):**
  - `arms = 3` (tracks 1, 2, 3): `https://en.wikipedia.org/wiki/Bloomberg_L.P.`
  - `arms = 3` (tracks 1, 4, 6): `https://connect.neugroup.com/public/blogs/bloomberg-terminals-how-much-more-youll-pay-next-year`
  - `arms = 2` (tracks 3, 6): `https://belitsoft.com/bloomberggpt`
  - `arms = 2` (tracks 1, 5): `https://www.bloomberg.com/company/values/tech-at-bloomberg/features/vlad-kliatchko/`
  - `arms = 2` (tracks 3, 4): `https://www.bluegamma.io/post/bloomberg-terminal-pricing`
  - `arms = 2` (tracks 7, 8): `https://www.cnbc.com/2023/01/23/sec-fines-bloomberg-5-million-for-disclosure-violations-on-fixed-income-prices.html`
  - `arms = 2` (tracks 3, 8): `https://www.datacenterdynamics.com/en/news/server-room-crash-takes-down-bloomberg-terminals/`
  - `arms = 2` (tracks 1, 2): `https://www.reuters.com/breakingviews/bloomberg-lp-names-vlad-kliatchko-ceo-top-level-overhaul-information-2023-08-21/`
- **Primary regulatory and official records (`arms = 1`):**
  - Track 7: `https://www.sec.gov/newsroom/speeches-statements/peirce-uyeda-statement-bloomberg-finance-012423`
  - Track 8: `https://www.amf-france.org/en/news-publications/news-releases/enforcement-committee-news-releases/amf-enforcement-committee-fines-bloomberg-lp-dissemination-false-information`
  - Track 8: `https://ag.ny.gov/press-release/2026/attorney-general-james-secures-500000-bloomberg-news-deceiving-consumers-about`
  - Track 4: `https://www.fdic.gov/system/files/2024-09/2024-financial-data-transparency-act-3064-af96-c-001.pdf`
  - Track 7: `https://www.opensecrets.org/federal-lobbying/clients/summary?id=D000031992`
  - Tracks 4-7: Official `bloomberg.com/company/press/...` disclosures (all `arms = 1`)

Because the 8 tracks are orthogonal, high-SEO overview articles and pricing blogs recur across 2-3 tracks while primary filings surface only in the specialist track assigned to regulation, litigation, or symbology. Treating `arms >= 2` as corroboration turns one secondary blog cited three times into false multi-source consensus (`single_source = false`) while down-weighting primary `sec.gov` and `ag.ny.gov` records.

Instead, when assembling `raw-research.md`, deterministic Lua metadata can tighten `## Evidence` at zero extra LLM cost:

1. **Deduplicated URL index with `[arms: 1,4,6]` echo warning:** Tell `## Evidence` that multiple arms pointing to the same canonical URL still equal `distinct_domains = 1`, requiring a second independent domain or primary filing before setting `single_source = false`.
2. **Host-domain grouping (`urls.parse(u).host`):** Surface genuine independent-domain convergence (for example, `semafor.com` in Track 2 and `forbes.com` in Track 3 both reporting the same equity stake) alongside cross-track numeric discrepancies to reconcile.
3. **Syndication and wire-reprint rule:** Explicitly state in `## Evidence` that syndicated copies of the same wire report (such as a Reuters dispatch reprinted on Yahoo Finance) count as one source rather than two independent domains.

---

## 3. Workstream 1: `web/search` Mechanical Trimming (`runvil-core` + Optional Prompt Wrapper)

### 3.1 Current Implementation & Gateway Contract Constraint

Direct Brave cleaning and filtering live in `runvil-core/crates-client/runvil-client/src/search/brave.rs`, while request/response types and Gateway transport live in `runvil-core/crates-client/runvil-client/src/search.rs`, and the JSON Schema offered to models lives in `runvil-plugin-web/crates/plugin-web/src/search.rs`:

- **Current caps (`brave.rs:24-44`):**
  - `DEFAULT_RESULT_COUNT = 10`, `BRAVE_MAX_COUNT = 20`, `MAX_PER_HOST = 2`
  - `MAX_TITLE_CHARS = 512`, `MAX_DESCRIPTION_CHARS = 2048`
  - `MAX_SNIPPETS = 3`, `MAX_SNIPPET_CHARS = 600`
  - `MAX_AGE_CHARS = 64`, `MAX_URL_CHARS = 2048`
- **Current query construction (`brave.rs:205-227`):** `execute_brave_search` unconditionally appends `extra_snippets=true` and requests `fetch_count = (prepared.count * 3).min(20)` so post-filters (`domain_matches`, `seen_urls`, `MAX_PER_HOST`) still yield `prepared.count` hits.
- **Current result cleaning (`brave.rs:422-499`, `577-583`):**
  - `clean_text(raw, limit)` strips HTML tags, collapses whitespace, decodes named/numeric entities, and slices via `.chars().take(limit)` without checking word or sentence boundaries.
  - `clean_hit(raw)` runs independently per hit (no knowledge of result rank), unconditionally retains both `description` and up to `3` `extra_snippets`, and populates `site_name` via `profile_site.or_else(|| Some(host_group.clone()))` even when it duplicates the URL's host or the title's trailing site suffix.
- **Gateway compatibility constraint (`runvil-gateway-v2/crates/gateway-providers/src/web_search.rs:14-38`):**
  - The Gateway `/v1/tools/web_search` endpoint enforces a strict 8-field allowlist (`query`, `count`, `freshness`, `country`, `search_lang`, `safesearch`, `include_domains`, `exclude_domains`) and currently uses larger response caps (`DESCRIPTION = 4096`, `SNIPPETS = 8`, `SNIPPET = 1024`).
  - Therefore, any new optional field added to `SearchRequest` (such as `max_snippets`) must be **excluded from the Gateway POST JSON body** (via a dedicated Gateway wire struct or `#[serde(skip_serializing)]` on the outbound Gateway serializer) until `runvil-gateway-v2` adopts the field natively, while applying the exact same client-side post-processing pass to `SearchResults` returned by **both** `execute_brave_search` and `search_gateway` in `runvil-core/crates-client/runvil-client/src/search.rs` (high confidence - guarantees zero breakage against existing deployed Gateways and immediately brings Gateway payloads under the same tight caps as direct Brave).

### 3.2 Mechanical Trimming Pipeline (`post_process_results`)

Move rank-aware snippet budgeting and text deduplication into a shared `post_process_results(results: &mut Vec<SearchResult>, max_snippets_override: Option<u32>)` pass called at the end of `clean_and_filter_results` (`brave.rs:422`) and after JSON validation in `search_gateway` (`search.rs:642`):

#### A. Description-vs-Snippet & Intra-Hit Snippet Deduplication (Zero Information Loss)

In Run 1, **185/401 results (46.1%)** repeated `description` verbatim inside `extra_snippets[0]`. Deduplicate each hit as follows **before** rank-tier trimming (or re-check after rank-tiering so a result with 0 surviving snippets always retains its `description`):

1. **Normalize probe strings for comparison only (keep original casing/punctuation in output):**
   - Strip trailing ellipsis noise: `.trim_end_matches(|c: char| matches!(c, '.' | '\u{2026}' | ' '))`.
   - Collapse internal ASCII whitespace and compare case-insensitively (or ASCII-lowercased).
   - Guard against tiny coincidental matches with a minimum probe length `MIN_OVERLAP_CHARS = 30`.
2. **Preserve the longest superset:**
   - First deduplicate `extra_snippets` against one another in order: drop snippet `j` if its normalized core (trimmed of trailing ellipsis, up to its first `60` chars or full length when `30..60`) appears as a substring inside an earlier kept snippet `i` whose length is `>=` snippet `j`'s length. If snippet `j` is strictly longer and contains kept snippet `i`, replace `i` with `j`.
   - Next compare `description` against the kept `extra_snippets` (the slice that will actually survive rank tiering!):
     - If `description`'s trimmed core (`>= 30` chars, probe = prefix up to `60` chars, verified by checking either full core containment or >=80% prefix match to avoid false drops when only the opening clause matches) is contained in any surviving snippet that is at least as long as `description`, set `description = String::new()`.
     - Conversely, if a surviving snippet's trimmed core is contained inside a longer `description`, drop that redundant snippet.
3. **Important edge case with rank tiering:** Never drop `description` against a snippet that rank tiering is about to discard! Compute each result's rank-capped `extra_snippets` slice **first** (or restore `description` whenever the final kept `extra_snippets` list is empty). Keep `"description": ""` serialized instead of adding `skip_serializing_if = "String::is_empty"` on `SearchResult.description`: both `runvil-plugin-web/crates/plugin-web/src/lib.rs:116` and `search.rs:299` document `title`, `url`, and `description` as always-present strings on every result, and dropping the redundant prose text already saves `23.8 KB` while keeping JSON key shape backwards-compatible for Lua callers that index `r.description` as a string (high confidence - avoids `nil` index surprises in downstream prompts).

#### B. Clean Boundary Truncation, Footnote Stripping, and Redundant `site_name` Omission

1. **Sentence/word-boundary truncation in `clean_text` (`brave.rs:577-583`):**
   - Replace `.chars().take(limit).collect()` with a helper `truncate_clean(text: &str, limit: usize) -> String`:
     - If `text.chars().count() <= limit`, return `text` unchanged.
     - Reserve 3 chars for `"..."` (`budget = limit.saturating_sub(3)`). Take the prefix of `budget` chars.
     - Prefer cutting after the last sentence terminator (`. `, `! `, `? `) occurring at `>= 65%` of `budget`.
     - Otherwise cut at the last ASCII whitespace occurring at `>= 70%` of `budget`, stripping trailing punctuation (`,`, `;`, `:`, `-`) and appending `"..."`.
     - Only hard-cut at `budget` when the tail contains one continuous unbroken token (such as a long URL or identifier).
2. **Inline footnote marker cleanup (`63/1,025` snippets in Run 1):**
   - Strip stacked wiki/academic footnote brackets matching `[N]` where `N` is `1..=4` ASCII digits (for example `[42][3]`, `[1]`), collapsing any resulting double spaces. Leave non-numeric brackets like `[sic]`, `[PDF]`, or `[Updated]` untouched.
   - Apply only to `description` and `extra_snippets` (never to `url` or `title`).
3. **Omit redundant `site_name` (`300/401` results = `74.8%` in Run 1):**
   - In `clean_hit` (`brave.rs:472-478`), stop falling back to `Some(host_group.clone())` when Brave omits `profile.name` - the model already sees `url`.
   - Even when `profile.name` is present, set `site_name = None` when its lowercased trimmed form equals:
     - `host_group` (for example `"bloomberg.com"`),
     - the primary DNS label of `host_group` (for example `"reuters"` for `reuters.com`, `"cnbc"` for `cnbc.com`), or
     - the trailing site suffix of `title` after `" - "`, `" | "`, or `" : "` (for example title `"Bloomberg L.P. - Wikipedia"` with `site_name = "Wikipedia"`).
   - Keep `site_name` only when it adds real attribution absent from both `url` and `title` (for example `"U.S. Securities and Exchange Commission"` on a terse subdomain or PDF title).

#### C. Rank-Tiered Snippet Budgeting & Optional `max_snippets` Parameter

In Run 1, ranks `#6..#10` consumed **44.1% (`211.2 KB`)** of result bytes while keeping the same `3 x 600`-char snippet cap as rank `#1`. Replace flat `MAX_SNIPPETS = 3` / `MAX_SNIPPET_CHARS = 600` with rank-tiered defaults (high confidence - largest single byte reduction with minimal fact loss):

| 1-Based Result Rank | Default Max Snippets | Per-Snippet Char Cap | Description Behavior |
|---|---:|---:|---|
| `#1..#3` | `2` | `480` | Deduplicated against kept snippets |
| `#4..#6` | `1` | `480` | Deduplicated against kept snippet |
| `#7..#20` | `0` | `0` | Always retained (capped at `MAX_DESCRIPTION_CHARS = 512`) |

Additionally, lower `MAX_DESCRIPTION_CHARS` from `2048` to `512` (Brave descriptions rarely exceed 250-350 chars; keeping a `2048`-char cap only lets anomalous scraped meta blocks bloat output).

Add an optional integer parameter **`max_snippets`** (`0..=3`, default omitted = rank-tiered policy above) to:

- `SearchRequest` in `runvil-core/crates-client/runvil-client/src/search.rs` (validated in `SearchRequest::validate`: `0..=MAX_SNIPPETS`)
- `ValidatedBraveQuery` in `brave.rs` (when `max_snippets == Some(0)`, omit `extra_snippets=true` from the outbound Brave query URL altogether so Brave skips snippet assembly!)
- `WebSearch::parameters_schema` in `runvil-plugin-web/crates/plugin-web/src/search.rs` (`"type": "integer", "minimum": 0, "maximum": 3`, description: `"Maximum extra snippets per result (0..=3). Pass 0 for lightweight title+description discovery. Omit for rank-tiered defaults."`)

When `max_snippets` is explicitly set to `k` (`0..=3`), every returned result gets `min(k, tier_cap)` when `k == 0` (always 0 snippets) or `k` snippets per result when `k > 0` so callers can explicitly request richer snippets (`max_snippets = 3`) or discovery-only hits (`max_snippets = 0`, ideal for `## Disambiguate`, cutting `Disambiguate` search payloads by **~70%**).

### 3.3 Optional Lua Thin Wrapper (`tools.adhoc` `search`) vs. Engine-Level Changes

Even after engine-level JSON trimming in `runvil-core`, two prompt-level inefficiencies remain:

1. **JSON syntax overhead:** Repeated keys (`"title"`, `"url"`, `"description"`, `"extra_snippets"`), quotes, brackets, and Unicode escapes (`\u0027`) consume **8.4%** of raw bytes and **~15-20%** of BPE tokens compared to plain Markdown bullets.
2. **Within-task duplicate URLs across sequential queries:** `web/search` is stateless across calls, so a scout running 5 sequential queries sees the same URLs return (`5.0%` of results / `5.4%` of bytes on Bloomberg L.P., and substantially higher on narrower entities).

A prompt like `runvil-agent/prompts/briefer.md` can optionally wrap `web/search` in a ~25-line `tools.adhoc` `search` tool inside `### Scout` without changing the `web/search` JSON wire contract:

```lua
local seen_urls = {}
tools.offer(tools.adhoc({
  name = "web_search",
  description = "Search the web (returns compact Markdown; deduplicates URLs already seen in this track)",
  parameters = {
    type = "object", additionalProperties = false, required = { "query" },
    properties = {
      query = { type = "string" },
      count = { type = "integer", minimum = 1, maximum = 10 },
      freshness = { type = "string", enum = { "pd", "pw", "pm", "py" } },
    },
  },
}, function(a)
  local req = { query = a.query, count = a.count or 6, freshness = a.freshness }
  local res = json.decode(tools.call("web/search", req))
  local out, skipped = {}, 0
  for i, r in ipairs(res.results or {}) do
    if seen_urls[r.url] then
      skipped = skipped + 1
    else
      seen_urls[r.url] = true
      local age = r.age and (" (" .. r.age .. ")") or ""
      local site = r.site_name and (" [" .. r.site_name .. "]") or ""
      out[#out + 1] = string.format("%d. [%s](%s)%s%s", i, r.title, r.url, site, age)
      if r.description and r.description ~= "" then out[#out + 1] = "   " .. r.description end
      for _, s in ipairs(r.extra_snippets or {}) do out[#out + 1] = "   " .. s end
    end
  end
  if skipped > 0 then out[#out + 1] = string.format("_(%d previously seen URL(s) omitted)_", skipped) end
  return #out > 0 and table.concat(out, "\n") or "No new results."
end))
```

*Important note on `tools.stats` in `briefer.md:254,262`:* Because `tools.call("web/search", req)` executes inside the adhoc handler, `tools.stats.tools["web/search"]` continues to increment accurately for the search-budget floor check.

| Dimension | Engine Trimming (`runvil-core`) | Prompt-Side Lua Wrapper (`briefer.md`) |
|---|---|---|
| Scope | Benefits every prompt and agent automatically | Only benefits prompts that opt in |
| Wire compatibility | Preserves JSON for Lua `tools.call("web/search", ...)` | Converts to Markdown only for model turns |
| Stateful dedup (`seen_urls`) | Stateless per call | Stateful per scout VM (zero cross-run state leak) |
| Maintenance surface | Single tested Rust pipeline | ~25 lines of Lua per prompt |

**Recommendation:** Land engine trimming in `runvil-core` first (high confidence - benefits all prompts with zero wire breakage), then layer the thin Lua wrapper in `briefer.md` if eval runs on narrower entities show high within-scout URL repetition (medium-high confidence - adds another ~15-20% BPE token cut on top of engine trimming).

### 3.4 Simulated Savings Against Run 1 (All 47 Calls)

Running the exact algorithm above over Run 1's actual 47 `web_search` payloads yields:

| Configuration | Raw Bytes (47 Calls) | Avg / Call | Byte Reduction | Est. Cumulative Input (`5.19x`) |
|---|---:|---:|---:|---:|
| Baseline (current `master` JSON) | 483.2 KB | 10,527 B | 0.0% | 2,509.4 KB |
| Step 1: Zero-loss dedup (`desc` vs `snippets`, redundant `site_name`, `[N]` strip) | 451.1 KB | 9,828 B | **-6.6%** | ~2,343 KB |
| Step 2a: Step 1 + rank-tiered snippets (`2/1/0` @ `480` chars) | 251.6 KB | 5,481 B | **-47.9%** | ~1,306 KB |
| Step 2b: Step 2a + `count = 6` default on follow-up queries | 202.2 KB | 4,405 B | **-58.1%** | ~1,049 KB |
| Step 3: Step 2b + compact Markdown + per-task `seen_urls` dedup | 173.4 KB | 3,778 B | **-64.1%** (~68-72% BPE tokens) | ~900 KB |
| Step 4: Discovery mode (`max_snippets = 0`, e.g. `Disambiguate`) | 142.0 KB | 3,094 B | **-70.6%** | - |

### 3.5 Unit Test Matrix (`runvil-core` & `runvil-plugin-web`)

Add tests to `runvil-core/crates-client/runvil-client/src/search-tests.rs` and `runvil-plugin-web/crates/plugin-web/src/search-tests.rs`:

1. **Description subset of snippet:** `description` ending in `"..."` or `"\u{2026}"` that matches a substring of `extra_snippets[0]` clears `description` to `""`.
2. **Snippet subset of description:** `extra_snippets[0]` shorter than and contained inside `description` is dropped while `description` stays.
3. **Snippet-vs-snippet overlap:** Duplicate or subset `extra_snippets[1]` is dropped; longer superset snippet replaces shorter earlier snippet.
4. **Rank-tier safety with dedup:** On rank `#7`, `extra_snippets` are trimmed to `0` and `description` is **preserved** even though `raw.extra_snippets[0]` originally contained `description`.
5. **Boundary truncation:** Text longer than `480` chars cuts on sentence boundary (`>= 65%`) or word boundary (`>= 70%`) with `"..."`, never slicing mid-word; multi-byte UTF-8 text stays valid.
6. **Footnote cleanup:** `[1]`, `[42][3]` stripped cleanly without leaving double spaces; `[PDF]` and `[sic]` preserved; `url` untouched.
7. **Redundant `site_name` omission:** `profile.name` omitted when matching `host_group`, DNS stem, or title suffix (`" - Wikipedia"`, `" | Reuters"`); non-redundant attribution (`"U.S. SEC"`) preserved; no fallback synthesis of `host_group` when `profile.name` is absent.
8. **`max_snippets = 0` behavior:** Direct Brave omits `extra_snippets=true` query param and returns empty `extra_snippets`; Gateway mode omits `max_snippets` from outbound POST JSON and strips returned `extra_snippets` client-side.
9. **Validation bounds:** `max_snippets = 4` or negative value rejected with `ErrorCode::ToolInvalidArguments` (`ToolErrorKind::InvalidArguments`).

---

## 4. Workstream 2: `web/fetch` Inner-Link Stripping (`runvil-plugin-web`)

### 4.1 Current Rendering Pipeline

In `runvil-plugin-web/crates/plugin-web/src/fetch.rs` and `response.rs`, every HTML fetch currently executes:

1. `WebFetch::call` (`fetch.rs:363-392`) parses `url`, `max_chars` (clamped to `DEFAULT_MAX_CHARS = 40_000`), and `raw` (default `false`), validates SSRF URL policy via `check_url`, and spawns `FetchClient::fetch`.
2. `FetchClient::fetch` (`fetch.rs:127-232`) sends GET with the caller's verbatim URL, cleans `final_url` via `runvil_client::clean_web_url(&mut final_url)`, routes by `Content-Type` (`Route::Html`, `Route::Plain { structured: true }`, or `Route::Plain { structured: false }`), and dispatches HTML rendering onto `spawn_blocking`.
3. `extract_html(html, Some(&base_url), raw, max_chars)` (`response.rs:176-236`):
   - Parses HTML into an `rcdom` tree via `parse(html)` (`htmd::HtmlToMarkdown::new().html_to_tree(html)`).
   - Computes `LinkBase::of(&document, page_url)` honoring `<base href>`.
   - On the `readability` path: runs `Readability::new(...).parse()`, calls `standardize_all(&article.content?, ...)`, parses that HTML fragment, runs `absolutize` (resolving every relative `<a href>` and `<img src>` to absolute `http`/`https` URLs), and renders Markdown via `readabilityrs::markdown::html_to_markdown(&content, &markdown_options)`.
   - On the `raw = true` or fallback path (`article_chars < 250`, or `article_chars < 3_000` and `< 20%` of the whole page while the whole page fits in `max_chars`): runs `absolutize` on `document` and renders via `whole_page(&html)` (`htmd::HtmlToMarkdown::builder().skip_tags(["script", "style"])`).
4. `FetchClient::fetch` (`fetch.rs:225-231`) calls `truncate_to_chars(&decoded, max_chars)` and prepends the trusted provenance header:
   ```text
   url: {final_url}
   truncated: {truncated}
   extraction: {readability|raw-html|plain}

   {text}
   ```

Notice how `absolutize` (`response.rs:306-354`) intentionally expands every relative `/wiki/...` or `/news/...` link into a full `https://...` URL so crawler models can follow links. When a research scout only wants to read facts from the page itself, that expansion multiplies link byte volume dramatically: **27,275 B (10.4%)** across all 40 successful Run 1 bodies, **34.9%-37.4%** on link-heavy sites (`puck.news`, `forbes.com`), and **46 raw `<a href>` tags** inside Wikipedia's passthrough infobox `<table>`.

### 4.2 Proposed Opt-In Parameter: `strip_links`

Add an optional boolean parameter **`strip_links`** (default **`false`**) to `WebFetch::parameters_schema` (`fetch.rs:331-354`) and `WebFetch::call` (`fetch.rs:363-392`):

```json
"strip_links": {
  "type": "boolean",
  "description": "Unwrap hyperlinks inside HTML pages so anchor text stays as plain text without target URLs. Keeps the top-level url: provenance header intact. Ignored for non-HTML responses. Defaults to false."
}
```

Add `parse_strip_links(args: &serde_json::Value) -> Result<bool, ToolError>` mirroring `parse_raw` (`fetch.rs:422-433`), rejecting non-boolean/non-null values with `ToolErrorKind::InvalidArguments` (`"web_fetch: strip_links must be a boolean"`). Pass `strip_links` into `FetchClient::fetch(url, max_chars, raw, strip_links)` and `extract_html(html, Some(&base_url), raw, strip_links, max_chars)`.

### 4.3 DOM-Level Unwrapping Algorithm (`response.rs`)

Perform link stripping on the parsed `markup5ever_rcdom::Handle` tree **inside `response.rs` before `htmd` / `html_to_markdown` rendering and before `truncate_to_chars`** (high confidence - handles Markdown links, nested brackets, angle-bracketed destinations, quoted titles, code blocks, and raw passthrough HTML tables like Wikipedia's infobox in one clean pass):

1. **Skip `<a href>` absolutization when `strip_links == true`:** In `absolutize`, only resolve `<img src>` (skipping `"a" => "href"` work entirely) when `strip_links` is enabled, or run `unwrap_anchors(&document)` prior to serialization.
2. **Iterative DOM transform `unwrap_anchors(root: &Handle)`:**
   - Walk the DOM iteratively (stack-based, matching `descendants` in `response.rs:359-366` so deeply nested HTML never overflows the call stack).
   - Process children in post-order (unwrap inner descendants first, then splice).
   - Whenever a child node of `parent` is an element with `name.local == "a"`:
     - Extract `anchor.children.borrow_mut().drain(..)` into a temporary `Vec<Handle>`.
     - For each lifted child, update its `parent` weak pointer (`child.parent.set(Some(Rc::downgrade(parent)))`) so the `rcdom` tree remains well-formed for `html5ever::serialize`.
     - Replace the `<a>` slot in `parent.children` with its lifted children in exact document order.
   - **Behavior on edge cases:**
     - **Nested formatting (`<a href="..."><strong>Revenue</strong> was <em>$12B</em></a>`):** Lifts `<strong>` and `<em>` intact; Markdown renders `**Revenue** was *$12B*` with zero broken brackets.
     - **Empty or icon-only anchors (`<a href="/"></a>`):** Lifts zero children, cleanly removing `[](https://puck.news/)` noise (`9` instances in Run 1).
     - **Image-wrapped anchors (`<a href="/full"><img alt="Chart" src="..."></a>`):** Lifts `<img>` intact (keeps alt text / image rendering without a nested `[![Chart](img)](link)` double-wrapper).
     - **Passthrough HTML tables (`<table>` in Wikipedia infoboxes):** Unwraps all 46 `<a href="https://...">` tags inside the infobox while preserving cell text and table structure, recovering several KB of `max_chars` budget before truncation hits.
     - **Code blocks (`<pre><code>`):** Literal Markdown syntax `[foo](bar)` inside `<code>` is text (not an `<a>` element), so it is never corrupted; an interactive `<a href="...">std::vec</a>` inside API doc code unwraps cleanly to `std::vec`.
     - **Reference-style Markdown links:** Neither `htmd` nor `readabilityrs` emits reference-style links when no `<a>` elements remain in the HTML input.
     - **Bare-URL anchor text (`<a href="https://www.forbes.com/...">https://www.forbes.com/...</a>`):** Unwrapping removes the duplicate `[...](url)` wrapper immediately, halving the byte cost without deleting visible text the page author placed on screen.
     - **Short-article fallback check (`response.rs:220-235`):** Running `unwrap_anchors` before rendering on both `article_markdown` and `render_whole_page` ensures `article_chars` and `page_chars` compare apples-to-apples (prose vs. prose instead of prose vs. nav link URLs) and ensures `truncate_to_chars(&decoded, max_chars)` fills the full `max_chars` window with actual article text instead of link URLs!
3. **Non-HTML responses (`Route::Plain`):**
   - Match `raw`'s existing contract: ignore `strip_links` on `application/json`, `application/xml`, and `text/plain` so structured payloads and source code are never mutated.
   - Optional enhancement: if `parsed_mime` is explicitly `text/markdown` (`subtype == "markdown"`), apply a Markdown link stripper skipping fenced code blocks and inline code spans, or leave `strip_links` strictly HTML-only in v1 (recommended: HTML-only in v1 matching `raw`, high confidence - zero risk of corrupting literal Markdown documentation or code snippets).
4. **Top-level provenance header stays untouched:** `url: {final_url}` is formatted from `response.url()` in `FetchClient::fetch` (`fetch.rs:229`), completely independent of `extract_html`, so page provenance is always preserved.

### 4.4 Risks, Why Opt-In Default Is Mandatory, and Expected Savings

- **Why `strip_links` MUST default to `false` (high confidence - protects link-following and crawler prompts):** Several `web/fetch` use cases explicitly depend on `absolutize`'s contract (documented in `response.rs:171-173`: *"so a model can fetch what the markdown links to"*): crawling documentation indexes, discovering PDF/filing download links on an investor-relations page, or following pagination links. Changing the default would silently break those prompts.
- **When prompts should pass `strip_links = true`:** Fact-extraction scouts (`briefer.md` `### Scout` and `## Evidence`) that discover URLs via `web_search` and fetch articles purely to extract figures, dates, and quotes. Prompt instructions can simply say: *"pass `max_chars = 12000` and `strip_links = true` unless you are fetching an index page to find outbound filing links."*
- **Expected savings on Run 1:**
  - Across non-truncated fetches: **10%-37% fewer bytes** per link-heavy page (`~27 KB` raw / `~90 KB` cumulative at `3.36x` multiplier, plus higher BPE token savings because URLs tokenize ~2x denser than English prose).
  - Across truncated fetches (`6` of `40` fetches in Run 1, including Wikipedia, Press Gazette, Baxtel, Belitsoft): **reclaims 900 to 4,000+ characters of real article prose** that previously fell past the `12,000`-char truncation cutoff!

### 4.5 Unit Test Matrix (`runvil-plugin-web`)

Add tests to `runvil-plugin-web/crates/plugin-web/src/response.rs` and `fetch/tests.rs`:

1. **Default unchanged (`strip_links = false`):** Existing `an_article_links_absolutely_to_what_it_names` and `a_raw_page_links_absolutely_to_what_it_names` behavior preserved verbatim.
2. **Readability mode with `strip_links = true`:** Relative and absolute `<a href>` inside `<article>` unwrap to plain text; nested `<strong>`/`<em>`/`<code>` inside `<a>` remain formatted; no `(https://...)` link targets appear in body.
3. **Raw HTML mode with `strip_links = true`:** Navigation and list links unwrap cleanly without breaking list structure.
4. **Empty anchors & image anchors:** `<a href="/"></a>` emits nothing; `<a href="/big"><img alt="Logo" src="/logo.png"></a>` keeps image with absolutized `src` and drops outer link wrapper.
5. **Passthrough HTML table (Wikipedia infobox regression):** Complex `<table>` containing `<a href="https://en.wikipedia.org/wiki/...">` unwraps every `<a>` inside `<td>`/`<th>` while preserving table text and structure.
6. **Code-block preservation:** `<pre><code>[keep](https://example.com)</code></pre>` retains its literal Markdown text verbatim when `strip_links = true`.
7. **Provenance header intact & truncation budget reclaimed:** `WebFetch::call` with `strip_links = true` still returns `url: https://...\ntruncated: ...\nextraction: ...`, and a link-heavy page exceeding `max_chars` returns more trailing prose when `strip_links = true` than when `false`.
8. **Argument validation & non-HTML pass-through:** `strip_links = "yes"` fails with `ToolErrorKind::InvalidArguments`; `application/json` and `text/plain` responses with `strip_links = true` return bodies byte-for-byte unchanged.

---

## 5. Workstream 3: `urls.extract(text [, opts])` (`runvil-plugin-urls`)

### 5.1 Motivation & Scope

Today, `runvil-agent/prompts/briefer.md:327-336` extracts citations inside `record_evidence` using a fragile Lua pattern:

```lua
local rewritten = ascii_dashes(a.fact):gsub("%[([^%]]+)%]%((https?://[^%s%)]+)%)", function(label, raw_u)
  local canon, err = urls.canonical(raw_u)
  ...
end)
```

That pattern breaks in three real-world ways:

1. **Balanced parentheses in Wikipedia and legal URLs:** `https://en.wikipedia.org/wiki/Mercury_(company)` truncates at the first `)`, producing a mangled URL and stray `)` in the rendered Evidence Packet.
2. **Bare URLs and angle-bracketed destinations:** Bare citations (`https://sec.gov/...`) or CommonMark `<https://en.wikipedia.org/wiki/Bloomberg_(disambiguation)>` links skip the regex completely, allowing unvalidated or non-public URLs to slip past `urls.is_public_web` into the output file.
3. **No single-pass prose scrubbing:** Callers that legitimately want to strip Markdown links from arbitrary fetched text or rewrite URLs with host-preserving placeholders have to maintain hand-rolled Lua string scanners.

Adding `urls.extract(text [, opts])` to `runvil-plugin-urls` puts RFC 3986 URL scanning, balanced delimiter handling, canonicalization, and `is_public_web` SSRF filtering into one deterministic Rust pass.

*Provenance guardrail reminder:* Use `urls.extract` in `briefer.md`'s `record_evidence` handler to **audit, canonicalize, and build the Source Log** from full URLs the model writes, and optionally on fetched page bodies - **do not** use it to hide URLs behind opaque `url:N` IDs inside `web_search` or `raw-research.md` (Section 1).

### 5.2 Proposed Lua API & Error Contract

Register `"extract"` in `runvil-plugin-urls/crates/plugin-urls/src/lua.rs:23-57` (updating table capacity hint from `lua.new_table(0, 8, false)` to `lua.new_table(0, 9, false)`):

```lua
local found, rewritten = urls.extract(text [, opts])
```

#### Return Values

- **Return 1 (`found`):** Marked `string[]` Lua sequence (`lua.new_table(hint, 0, true)`, `1`-based) of extracted URLs in first-seen order, so `found[n]` always corresponds to placeholder index `n`. Callers needing only the list simply write `local found = urls.extract(text)`.
- **Return 2 (`rewritten`):** `string` containing `text` with matched URL spans rewritten according to `opts`.

#### Options Table (`opts`, Optional or `nil`)

All option parsing must match `read_dedup_opts` (`runvil-plugin-urls/crates/plugin-urls/src/lua.rs:316-364`): wrong argument types, non-UTF-8 strings, non-string table keys, or unknown option keys raise a `lua_runtime` error prefixed with `urls.extract:`.

| Option Key | Type | Default | Exact Behavior |
|---|---|---|---|
| `canonicalize` | `boolean` | `true` | Canonicalize each extracted URL via `canonicalize_url` (`true`) or apply lossless `normalize_url` (`false`). Matches `urls.dedup`. |
| `dedup` | `boolean` | `true` | When `true`, identical post-transform URLs appear once in `found` and reuse the same `{n}` index in `rewritten`. When `false`, every occurrence appends to `found` with sequential indices `1..K`. |
| `public_only` | `boolean` | `false` | Require every admitted URL to pass `check_public_web_url` (`is_public_web`). See rejected-URL rewrite rule below. |
| `placeholder` | `string` | `""` | Replacement template written into `rewritten` for each admitted URL span. Supports `{n}` (1-based index in `found`) and `{host}` (lowercased ASCII host from the transformed URL, such as `sec.gov`). Literal `{` or `}` outside `{n}` / `{host}` stay untouched. Default `""` removes matched URL spans. |
| `strip_markdown_links` | `boolean` | `false` | When `true`, collapses each matched inline Markdown link `[anchor](url)` (including `<url>` and optional `"title"`) to `anchor` and removes bare URLs (requires `placeholder == ""`; see rule below). |

**Orthogonal rule for `strip_markdown_links` + `placeholder`:**

- When `strip_markdown_links = false` (default): only the URL span itself is replaced by `placeholder`. Passing `placeholder = "url:{n}"` or `"url:{n}:{host}"` turns `[SEC Order](https://www.sec.gov/...)` cleanly into `[SEC Order](url:1)` or `[SEC Order](url:1:www.sec.gov)` with valid Markdown brackets intact.
- When `strip_markdown_links = true` and `placeholder == ""`: an inline Markdown link `[anchor](url)` (with optional `<...>` angle brackets and `"title"` / `'title'`) collapses to `anchor` (and empty `[](url)` collapses to `""`), while bare URLs outside Markdown links are removed (`""`).
- When `strip_markdown_links = true` and `placeholder ~= ""`: raise `lua_runtime` (`"urls.extract: strip_markdown_links cannot be combined with a non-empty placeholder"`) so callers never get surprising `[anchor]` vs bare-text ambiguity (medium-high confidence - keeps both modes completely predictable and can be relaxed later without breaking callers).

**Error Contract:** Like `urls.parse`, `urls.canonical`, and `urls.dedup`, `urls.extract` never raises on malformed URLs embedded in untrusted input text (it only raises `lua_runtime` on bad Lua argument/option types or unknown option keys). Because prose naturally contains arbitrary text, non-matching tokens are ignored rather than aborting the scan.

### 5.3 Detailed Rust Scanner Rules (`runvil-plugin-urls/crates/plugin-urls/src/ops.rs`)

Add `ExtractOpts`, `ExtractResult { found: Vec<String>, rewritten: String }`, and `extract_urls(input: &str, opts: &ExtractOpts) -> ExtractResult` in `runvil-plugin-urls/crates/plugin-urls/src/ops.rs`:

1. **Scheme detection (ASCII case-insensitive `http://` and `https://`):**
   - Scan bytewise for `http://` or `https://` (matching only web schemes avoids false positives on prose such as `std::vector`, `foo:bar`, `12:30`, or `mailto:`).
   - Require a safe left boundary: start of string, whitespace, or delimiter (`(`, `[`, `<`, `{`, `"`, `'`, `` ` ``, `,`, `;`, `:`, `=`). Reject immediately preceded by an ASCII alphanumeric or `_` so tokens like `foohttps://example.com` do not falsely split mid-identifier.
2. **Angle-bracketed destinations (`<https://...>`):**
   - When the byte immediately preceding the scheme is `<`, scan until the next `>`, whitespace, or ASCII control byte. If closed by `>` with no whitespace inside, treat the inner slice as the candidate URL (handling CommonMark `<https://en.wikipedia.org/wiki/Bloomberg_(disambiguation)>` links cleanly).
3. **Unbracketed candidate span & balanced delimiters:**
   - Advance until ASCII whitespace, control byte (`<= 0x1F` or `0x7F`), or hard delimiter (`<`, `>`, `"`, `` ` ``, `{`, `}`, `|`, `\`, `^`).
   - Track nesting depth for `(` / `)` and `[` / `]`:
     - Increment `paren_depth` on `(`, `bracket_depth` on `[`.
     - On `)`: if `paren_depth > 0`, decrement and consume; if `paren_depth == 0`, stop before `)` (so Markdown `[Mercury](https://en.wikipedia.org/wiki/Mercury_(company))` captures `https://en.wikipedia.org/wiki/Mercury_(company)` and leaves the closing Markdown `)` untouched).
     - On `]`: apply the same balance rule (preserving IPv6 brackets like `http://[2001:db8::1]/` while stopping before an outer `]`).
4. **Trailing prose punctuation trimming:**
   - Iteratively trim trailing characters from the candidate end: `.`, `,`, `;`, `:`, `!`, `?`, `'`, `"` (and any unmatched trailing `)` or `]`).
   - Re-verify parenthesis/bracket balance after each trim, with an explicit preservation rule for delimited URLs ending in a period such as `https://en.wikipedia.org/wiki/Bloomberg_L.P.` from Run 1:
     - Inside a Markdown link `(...Bloomberg_L.P.)` or CommonMark `<...Bloomberg_L.P.>`, the URL is explicitly bounded by `)` or `>`, so a trailing `.` before the closing delimiter stays part of the URL.
     - In bare prose (`See https://example.com/a.`), strip trailing prose punctuation only when not bounded by a Markdown link `)` or autolink `>` and when followed by whitespace or end-of-string. Cover `Bloomberg_L.P.` in both delimited and bare-prose unit tests.
5. **RFC 3986 validation, `public_only`, and canonicalization:**
   - Validate the candidate with `parse_url(candidate)` (verifies RFC 3986 syntax, port in `0..=65535`, and valid UTF-8 percent-decoding). If invalid (for example `http://[::1`), treat as non-URL prose: omit from `found` and copy verbatim into `rewritten`.
   - If `opts.public_only` is `true`, check `check_public_web_url(candidate)`:
     - **Rejected non-public URL during rewrite (security rule):** Omit from `found`, and **strip it (`""`) from `rewritten`** (if inside a Markdown link with `strip_markdown_links = true`, collapse `[anchor](http://169.254.169.254/...)` to `anchor`). Never leave blocked SSRF/internal URLs (`http://169.254.169.254/latest/meta-data/`, `https://intranet.local/`) sitting intact in `rewritten` when a caller explicitly asked for `public_only = true` (high confidence - closes a smuggling gap when sanitizing scraped untrusted pages).
   - Transform admitted URL with `canonicalize_url(candidate)` (`opts.canonicalize == true`) or `normalize_url(candidate)` (`false`).
   - Extract `host` for `{host}` substitution from `parse_url(&transformed).ok().and_then(|p| p.host)` (lowercased ASCII host, or `""` if absent).
6. **Deduplication & placeholder indexing:**
   - Maintain `index_by_url: HashMap<String, usize>` when `opts.dedup == true`:
     - First occurrence pushes `transformed` onto `found`, assigns `idx = found.len()` (`1`-based), and records `index_by_url.insert(transformed, idx)`.
     - Subsequent occurrences reuse `idx`.
   - When `opts.dedup == false`, always push onto `found` and assign `idx = found.len()`.
   - Render `opts.placeholder` by scanning `{n}` -> `idx.to_string()` and `{host}` -> `host` in a single pass (do not run sequential `.replace()` if `{host}` could ever contain `{n}`, though valid DNS hosts cannot contain `{`).
7. **Markdown link wrapper detection when `strip_markdown_links == true`:**
   - Before scanning bare URLs, recognize `[anchor](dest)` spans (skipping image prefix `![` unless `strip_images` is added later, supporting balanced nested `[...]` inside `anchor`, optional `<...>` around `dest`, and optional whitespace + `"title"` / `'title'` before closing `)`).
   - If `dest` is a valid `http://`/`https://` URL: run the same admission/dedup/found steps; replace the entire `[anchor](dest)` span with `anchor` in `rewritten`. If `dest` is not `http(s)` (for example `#section` or `mailto:`), leave untouched or handle consistently (document explicitly: `urls.extract` matches `http://` and `https://` targets only).

### 5.4 How `briefer.md` `record_evidence` Simplifies With `urls.extract`

With `urls.extract`, `runvil-agent/prompts/briefer.md:326-341` replaces its fragile regex while keeping full canonical URLs visible to the model:

```lua
local cleaned = ascii_dashes(a.fact)
local all_urls = urls.extract(cleaned, { canonicalize = true, dedup = false, public_only = false })
if #all_urls == 0 then
  return "fact must include at least one public https:// citation URL"
end
for _, u in ipairs(all_urls) do
  local pub, why = urls.is_public_web(u)
  if not pub then return "rejected non-public URL " .. u .. ": " .. tostring(why) end
  raw_urls[#raw_urls + 1] = u
end
```

This handles Wikipedia parentheses (`Mercury_(company)`), trailing-period titles (`Bloomberg_L.P.`), angle-bracketed links, and bare URLs with zero regex edge cases.

### 5.5 Unit Test Matrix (`runvil-plugin-urls`)

Add tests to `runvil-plugin-urls/crates/plugin-urls/src/ops.rs` and `runvil-plugin-urls/crates/plugin-urls/src/lua-tests.rs`:

1. **Basic extraction & first-seen order:** Mixed prose with multiple `http://` and `https://` URLs; verifies 1-based marked sequence (`found`) and default `placeholder = ""` stripping.
2. **Balanced parentheses & Wikipedia edge cases:** `[Mercury](https://en.wikipedia.org/wiki/Mercury_(company))`, `[Bloomberg](https://en.wikipedia.org/wiki/Bloomberg_L.P.)`, and CommonMark `<https://en.wikipedia.org/wiki/Bloomberg_(disambiguation)> "Title"`.
3. **Trailing punctuation vs. URL content:** `See https://example.com/a, https://example.com/b., and (https://example.com/c)!` strips trailing `,`, `.`, `)`, `!` while preserving balanced parens and path dots inside Markdown delimiters.
4. **Canonicalization & deduplication:** `https://Example.COM:443/a?utm_source=x#top` and `https://example.com/a` collapse to `found = { "https://example.com/a" }` with both occurrences rewritten to `url:1` when `dedup = true`, or `url:1` and `url:2` when `dedup = false`.
5. **Placeholders (`{n}` and `{host}`):** `placeholder = "url:{n}"` and `placeholder = "url:{n}:{host}"` inside Markdown links (`[SEC](https://www.sec.gov/x)` -> `[SEC](url:1:www.sec.gov)`).
6. **`strip_markdown_links = true`:** `[Bloomberg](https://bloomberg.com)` -> `Bloomberg`; `[](https://puck.news/)` -> `""`; nested brackets `[[1]](https://example.com)` -> `[1]`; bare URLs removed; conflicting `strip_markdown_links = true` + `placeholder = "url:{n}"` raises `lua_runtime`.
7. **`public_only = true` SSRF scrubbing:** Input containing `https://www.sec.gov/a` and `http://169.254.169.254/latest/meta-data/` and `https://intranet.local/x` returns only `https://www.sec.gov/a` in `found` AND removes the two non-public URLs from `rewritten`.
8. **False-positive resistance & invalid tokens:** `std::vector`, `12:30`, `mailto:a@b.com`, `ftp://files.example.com/x`, `foohttps://example.com`, and `http://[::1` do not appear in `found` and stay intact in `rewritten`.
9. **Lua contract checks:** Non-string `text`, non-table `opts`, unknown `opts` key, wrong option value type all raise `lua_runtime` starting with `"urls.extract:"`.

### 5.6 Cross-Repo Documentation & Integration Checklist

Every public behavior change across the three workstreams should update its matching docs and integration tests before closing out:

- **`runvil-plugin-urls`:**
  - `runvil-plugin-urls/crates/plugin-urls/src/ops.rs` (implementation + unit tests)
  - `runvil-plugin-urls/crates/plugin-urls/src/lua.rs` + `lua-tests.rs` (register `urls.extract`, option parser, Lua contract tests)
  - `runvil-plugin-urls/README.md` (add `urls.extract(text [, opts])` row to Lua API table)
- **`runvil-plugin-web` & `runvil-core`:**
  - `runvil-core/crates-client/runvil-client/src/search.rs` + `search/brave.rs` + `search-tests.rs`
  - `runvil-plugin-web/crates/plugin-web/src/search.rs` + `search-tests.rs` (`max_snippets` schema & tests)
  - `runvil-plugin-web/crates/plugin-web/src/fetch.rs` + `response.rs` + `fetch/tests.rs` (`strip_links` schema, DOM unwrap & tests)
  - `runvil-plugin-web/crates/plugin-web/src/lib.rs` (crate-level doc comments covering `strip_links` and `max_snippets` + rank-tiered snippet trimming)
- **`runvil-docs`:**
  - `runvil-docs/src/language/12-tools.md` (under `## The \`urls\` Pack prelude`: add `urls.extract` summary row and usage subsection)
  - `runvil-docs/src/language/13-web-fetch-and-search.md` (document `strip_links` on `web/fetch` and `max_snippets` + rank-tiered snippets on `web/search`)
  - `runvil-docs/src/language/17-quick-reference.md` (add `urls.extract` row in Lua globals table; update `web/fetch` and `web/search` rows in Pack tools table)
- **`runvil-agent`:**
  - `runvil-agent/Cargo.toml` (bump `runvil-client`, `web-plugin`, and `urls-plugin` git `rev` pins)
  - `runvil-agent/LANGUAGE.md` (update `web/fetch`, `web/search`, and `runvil/urls` table rows around lines `206-208` and best-practices note around line `505`)
  - `runvil-agent/tests/cli.rs` (extend the offline `urls` integration test around line `1157` to cover `urls.extract`)
  - `runvil-agent/prompts/briefer.md` (adopt `max_snippets = 0` in `Disambiguate`, `strip_links = true` in `Scout`/`Evidence`, `urls.extract` in `record_evidence`, and optional thin `search` wrapper)

---

## 6. Recommended Implementation Order & Risk Matrix

### 6.1 Phased Rollout

1. **Phase 1 - `runvil-core` (`web/search` mechanical trimming + `max_snippets`):** Implement description-vs-snippet dedup, boundary truncation, footnote/`site_name` cleanup, rank-tiered snippet budgeting (`2/1/0` @ `480`), and `max_snippets` (`0..=3`, omitted from Gateway POST body while enforced client-side on both Brave and Gateway replies). *(High confidence - delivers the largest cumulative token reduction, ~48%-58% on `web_search` multiplied by `5.19x` across turns, with zero breaking wire changes.)*
2. **Phase 2 - `runvil-plugin-web` (`web/search` schema + `web/fetch` opt-in `strip_links`):** Bump `runvil-client` pin in `runvil-plugin-web`, expose `max_snippets` on `WebSearch::parameters_schema`, and implement opt-in `strip_links` (default `false`) via DOM-level `<a>` unwrapping in `response.rs`. *(High confidence - completely opt-in on `web/fetch`, reclaims 10%-37% on link-heavy pages and removes Wikipedia's infobox `href` flood before `max_chars` cutoff.)*
3. **Phase 3 - `runvil-plugin-urls` (`urls.extract`):** Implement `extract_urls` in `ops.rs` and bind `urls.extract(text [, opts])` in `lua.rs` with full balanced-delimiter, canonicalization, and `public_only` SSRF scrubbing tests. *(High confidence - self-contained single-crate addition with zero cross-plugin dependencies.)*
4. **Phase 4 - `runvil-agent` + `runvil-docs` integration:** Bump crate `rev` pins in `runvil-agent/Cargo.toml`, update `LANGUAGE.md`, `tests/cli.rs`, and `runvil-docs`, then update `runvil-agent/prompts/briefer.md` (keeping full canonical URLs visible in `web_search` and `raw-research.md`, passing `max_snippets = 0` in `Disambiguate`, `strip_links = true` in `Scout`/`Evidence`, and using `urls.extract` in `record_evidence`). Optionally evaluate the ~25-line `search` Markdown wrapper after measuring narrower-entity eval runs. *(Medium-high confidence - lets eval suites measure fact-recall parity before and after prompt changes.)*
5. **Phase 5 (Optional) - `runvil-gateway-v2` native `max_snippets` parity:** Add `max_snippets` to `FIELDS` in `runvil-gateway-v2/crates/gateway-providers/src/web_search.rs` and align Gateway response caps with `runvil-client` so the Gateway avoids fetching/serializing discarded snippets upstream. *(Medium confidence - nice network/CPU cleanup on the server side, not blocking any client savings.)*

### 6.2 Risk Matrix

| Risk | Affected Workstream | Likelihood | Impact | Mitigation & Verification Gate |
|---|---|---:|---:|---|
| Rank `#7..#10` losing snippets hides a rare primary regulatory PDF ranked low by Brave | Workstream 1 (`brave.rs`) | Medium | Medium | Always keep full `title`, `url`, and `description` on `#7..#10` so scouts can spot `.gov`/`.pdf` URLs and fetch them; allow explicit `max_snippets = 3` override; verify primary filing recall against Run 1 baseline (`sec.gov`, `amf-france.org`, `ag.ny.gov`, `fdic.gov`). |
| Gateway rejects `POST /v1/tools/web_search` with unknown field error on `max_snippets` | Workstream 1 (`search.rs`) | High if unchecked | High | Omit `max_snippets` from Gateway outbound POST body via dedicated wire struct or `skip_serializing`; enforce `max_snippets` client-side on `SearchResults`; add mock-Gateway regression test asserting exactly the 8 allowlisted JSON keys. |
| Model calls `web_fetch` with `strip_links = true` on a directory/index page when it needed links to crawl | Workstream 2 (`fetch.rs`) | Low | Medium | Keep `strip_links` strictly opt-in (`default = false`); document in parameter schema and prompt prose to keep `strip_links = false` on index/navigation pages. |
| DOM `unwrap_anchors` panics or drops text on malformed/deeply nested HTML | Workstream 2 (`response.rs`) | Low | Medium | Use iterative stack traversal (no recursion), update `parent` weak refs cleanly, preserve child order, and test against malformed HTML, nested inline tags, `<pre><code>`, and 1,000-level deep trees. |
| `urls.extract` trims a valid trailing period from Wikipedia URLs like `Bloomberg_L.P.` | Workstream 3 (`ops.rs`) | Medium | Medium | Preserve trailing `.` inside explicit delimiters (`(... )` Markdown links and `<...>` autolinks); only strip trailing sentence punctuation on bare prose URLs; include explicit regression tests for `Bloomberg_L.P.` and `Mercury_(company)`. |
| `public_only = true` leaves an SSRF URL intact inside `rewritten` text | Workstream 3 (`ops.rs`) | Low | High | Explicitly strip (`""`) any valid URL rejected by `check_public_web_url` from `rewritten` as well as omitting it from `found`; add unit test with `http://169.254.169.254/latest/meta-data/`. |
| Masking URLs in `web_search` or `raw-research.md` degrades source authority judgment | Guardrail (All) | High if violated | High | Keep full canonical URLs visible everywhere the model evaluates or writes citations; enforce as an explicit design note in `briefer.md` and code review checklist. |

