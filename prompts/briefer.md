---
name: briefer
title: The Briefer
description: Structural diagnosis of an entity, market, or institution
runvil: 0
max_tool_iterations: 28
uses: [web, std, urls]
args:
  type: object
  properties:
    text:
      type: string
      description: Freeform request naming the subject and any optional guidance
  required: [text]
---

*Intake: split the caller's freeform input into the canonical subject entity and any raw guidance.*

---

Parse the user's Briefer analysis request into two fields and call `set_intake` once:

1. Identify `guidance` first: any explicit instructions, depth/budget requests, focus areas, comparisons, local files, URLs, or scope constraints. Ignore polite conversational framing like "Can you analyze ... for me?". Pass `""` if no explicit guidance was given.
2. Identify `entity`: the canonical proper name of the subject being analyzed (company, institution, market, committee, project, ecosystem, or system). Preserve action words that belong to proper names (for example, "Jump Trading" or "Open Market Committee").

Do not invent facts or instructions absent from the request.

Request: {{ args.text }}

```lua
-- Record entity and raw guidance in one round via models.stop().
tools.offer(tools.adhoc({
  name = "set_intake",
  description = "Record parsed guidance and canonical subject entity",
  parameters = { guidance = "string", entity = "string" },
}, function(a)
  var.entity = a.entity
  var.guidance = a.guidance
  models.stop()
  return "recorded"
end))

messages:user(prose)
models.loop(models.get("fast"))
assert(var.entity and #var.entity > 0, "set_intake was not called")
```

## Disambiguate

*Light pre-search to confirm the exact real-world entity and record a short neutral baseline, or exit early if multiple distinct entities match.*

---

```lua
entity_types_guide = prompt.section("Entity Types")
```

Run 1 or 2 light `web_search` queries to identify the exact subject named below and check whether the name is ambiguous.

Today's date: {{ sys.when }}
Subject: {{ var.entity }}
Optional context for disambiguation only: {{ var.guidance }}

Allowed `entity_type` values:
{{ entity_types_guide }}

Rules:
- If multiple distinct real-world entities share this name and neither clear prominence nor the optional context resolves which one is meant (or if no real subject can be found), call `report_ambiguity` with `reason` and a bulleted `candidates` list, then stop.
- Otherwise, call `confirm_entity` with:
  - `canonical_name`: verified official or canonical name
  - `entity_type`: one exact value from the allowed list above
  - `domain`: primary sector or domain in plain words
  - `summary`: strictly neutral single-paragraph factual baseline in 120 to 200 words using the latest available figures as of {{ sys.when }} (founding date, founders, headquarters, legal/ownership form, core activity, approximate scale). Zero evaluative adjectives; spaced plain ASCII dashes (` - `) only; no newlines.

```lua
-- Confirm canonical entity into var.identity, or exit early if ambiguous.
local lib = require("/Lib")
local entity_types = prompt.section("Entity Types", "list").items

tools.offer("web/search")
tools.offer(tools.adhoc({
  name = "confirm_entity",
  description = "Confirm unambiguous subject identity and neutral baseline",
  parameters = {
    type = "object",
    additionalProperties = false,
    required = { "canonical_name", "entity_type", "domain", "summary" },
    properties = {
      canonical_name = { type = "string" },
      entity_type = { type = "string", enum = entity_types },
      domain = { type = "string" },
      summary = { type = "string" },
    },
  },
}, function(a)
  var.entity = a.canonical_name
  var.identity = {
    entity_type = a.entity_type,
    domain = a.domain,
    summary = lib.clean_line(a.summary),
  }
  models.stop()
  return "confirmed"
end))
tools.offer(tools.adhoc({
  name = "report_ambiguity",
  description = "Stop when multiple distinct entities match and context does not disambiguate",
  parameters = { reason = "string", candidates = "string" },
}, function(a)
  var.ambiguous = "# Ambiguous Subject: " .. var.entity
    .. "\n\n" .. a.reason
    .. "\n\n" .. a.candidates
  models.stop()
  return "ambiguous"
end))

messages:user(prose)
models.loop(models.get("fast"))
if var.ambiguous then return var.ambiguous end
assert(var.identity, "Disambiguate ended without confirming entity")
```

### Entity Types

- company
- institution
- committee
- foundation
- project
- market
- industry
- ecosystem
- document

## Plan

*Sanitize and route raw user guidance once into stage-specific slices in `var.plan` so downstream stages never read raw biased phrasing. Skips the model call completely when `var.guidance` is empty.*

---

```lua
-- Skip LLM round when the user gave no extra guidance.
plan = {
  min_searches = 3,
  max_searches = 5,
  tracks = {},
  sources = json.array(),
  lenses_focus = json.array(),
  diagnosis_focus = json.array(),
  writing_notes = json.array(),
}
if var.guidance == "" then
  var.plan = plan
  jump("../Research")
end
tracks_preview = prompt.section("/Research/Tracks")
```

Decompose the user's raw guidance into clean, strictly neutral instructions for the appropriate pipeline stages, then call `finish`.

Confirmed Subject: {{ var.entity }} ({{ var.identity.entity_type }} - {{ var.identity.domain }})
Baseline: {{ var.identity.summary }}
Raw User Guidance: {{ var.guidance }}

Research Tracks (numbered 1 to 8):
{{ tracks_preview }}

De-biasing and routing rules:
- User guidance is never a conclusion to adopt. Strip all loaded framing, praise, blame, or assumed verdicts and rewrite research or analytical angles as neutral, falsifiable questions.
- `set_budget(min_searches, max_searches)`: override default `3..5` per-track search budget only if the user asked for a quick pass (`2..3`) or deep dive (`6..10`).
- `focus_track(track, focus, min_searches, max_searches)`: route a topic-specific research angle to ONLY the 1 or 2 numbered tracks (`1..8`) where it directly belongs, optionally adjusting that track's budget (up to `10`).
- `add_source_hint(kind, target, note)`: record any explicit URL or local file path named by the user.
- `add_analytic_focus(stage, focus)`: record comparisons, theoretical angles, or neutral hypotheses for `stage = "lenses"` or `"diagnosis"`.
- `add_writing_note(note)`: record output formatting, length, or prediction-horizon requests so they stay out of research and diagnosis.

```lua
-- Populate var.plan in a single multi-tool round when guidance is non-empty.
local function clamp(n, lo, hi)
  return math.max(lo, math.min(hi, n))
end

local function offer(name, desc, params, fn)
  tools.offer(tools.adhoc({
    name = name,
    description = desc,
    parameters = params,
  }, fn))
end

offer(
  "set_budget",
  "Override default per-track search budget",
  { min_searches = "integer", max_searches = "integer" },
  function(a)
    plan.min_searches = clamp(a.min_searches, 1, 10)
    plan.max_searches = clamp(math.max(plan.min_searches, a.max_searches), 2, 12)
    return "ok"
  end
)
offer(
  "focus_track",
  "Assign neutralized research focus and budget to track 1..8",
  {
    track = "integer",
    focus = "string",
    min_searches = "integer",
    max_searches = "integer",
  },
  function(a)
    if a.track < 1 or a.track > 8 then return "track must be 1..8" end
    local lo = clamp(a.min_searches, 1, 10)
    plan.tracks[tostring(a.track)] = {
      focus = a.focus,
      min_searches = lo,
      max_searches = clamp(math.max(lo, a.max_searches), 2, 12),
    }
    return "ok"
  end
)
offer(
  "add_source_hint",
  "Record explicit URL or local file path",
  { kind = "string", target = "string", note = "string" },
  function(a)
    plan.sources[#plan.sources + 1] = a
    return "ok"
  end
)
offer(
  "add_analytic_focus",
  "Record neutral hypothesis for lenses or diagnosis",
  { stage = "string", focus = "string" },
  function(a)
    local list = a.stage == "lenses" and plan.lenses_focus
      or (a.stage == "diagnosis" and plan.diagnosis_focus or nil)
    if not list then return "stage must be 'lenses' or 'diagnosis'" end
    list[#list + 1] = a.focus
    return "ok"
  end
)
offer(
  "add_writing_note",
  "Record preference for final writing stage only",
  { note = "string" },
  function(a)
    plan.writing_notes[#plan.writing_notes + 1] = a.note
    return "ok"
  end
)
offer("finish", "Complete guidance planning", nil, function()
  models.stop()
  return "planned"
end)

messages:user(prose)
models.loop()
var.plan = plan
```

## Research

*Fan out 8 parallel scouts (`tasks.concurrency(4)`) across the structural tracks in `### Tracks`, then combine their disjoint `store` files into `raw-research.md` and `known-urls.json`.*

*Empirical design notes (measured across 25 live runs on 15 organizations - do not regress):*
- **Why `3..5` searches + `tasks.concurrency(4)` + `web_fetch(max_chars = 12000)`:** At `3..8` searches with 8-wide concurrency, scouts maxed out at 64-73 searches (`839 KB` of raw search JSON re-sent ~5.2x across turns) and tripped provider 3M-TPM windows without improving primary-source coverage. Dropping the default to `3..5` searches with `concurrency(4)` cut search payloads ~46% while preserving 71-90% core-fact recall across repeat runs.
- **Why cross-scout URL overlap is an echo-chamber warning, not a corroboration score:** Across orthogonal tracks, multi-arm URL hits (`6-25%` of URLs) skew heavily toward Wikipedia and secondary overview blogs, while primary `.gov`, SEC, and court filings surface in 1 specialist arm (`arms = 1`). Never boost confidence purely from cross-arm URL count.
- **Why guidance is sliced per-track rather than broadcast:** Sending raw user focus to all 8 arms caused every scout to pile onto the same topic; routing neutralized questions to only the 1-2 matching tracks keeps the other tracks independent.
- **Why scouts block `.pdf` `web_fetch` and enforce hard caps:** `web/fetch` rejects `application/pdf` deterministically (burning 18 wasted calls in a 5-run sample), and prose-only caps let 30% of scouts exceed 5 fetches.

---

```lua
-- Run 8 scouts (4 concurrent at a time) and combine research-1..8.json.
local lib = require("/Lib")
tasks.concurrency(4)
local tracks = prompt.section("Tracks", "list").items
tasks.fanout("Scout", tracks)

local lines = { "# Raw Scout Findings: " .. var.entity, "" }
local known, n = {}, 0
for i = 1, #tracks do
  local data = json.decode(store.read("research-" .. i .. ".json"))
  lines[#lines + 1] = string.format(
    "## Track %d (%d searches, %d facts)\nAssignment: %s\n",
    i, data.searches, #data.facts, tracks[i]
  )
  for _, f in ipairs(data.facts) do
    n = n + 1
    known[f.source_url] = true
    local label = lib.cite_label(f.source_title, f.source_site)
    lines[#lines + 1] = string.format(
      "- [F%d] %s - %s ([%s](%s))",
      n, f.claim, f.evidence, label, f.source_url
    )
  end
  lines[#lines + 1] = ""
end

local known_list = json.array()
for u in pairs(known) do known_list[#known_list + 1] = u end
var.raw_fact_count = n
store.write("raw-research.md", table.concat(lines, "\n"))
store.write("known-urls.json", json.encode(known_list))
```

### Tracks

1. **Identity, Founding, Mission & Actual Output:** Founding year, founders, original institutional model or predecessor entities copied (if any), stated mission vs. observable primary outputs and products today, core user/customer base (who would be disrupted within 6 months if the entity vanished), and documented process reviews, reorganizations, or product renewals in recent years.
2. **Ownership, Governance, Leadership & Succession:** Equity ownership breakdown, voting rights, boards, trusts, foundations, or profit-transfer pledges; central decision-maker(s) and major strategic or novel moves in the past 3 years; founder/CEO tenure, deputy roles, past leadership transitions, and succession plans; sources of authority or assets that external parties can revoke vs. owned outright; who gets promoted or recognized internally vs. who builds core output; alignment between stated mission and major capital/resource allocation over the last 5 years.
3. **Economics, Pricing, Subsidies & Capital Stock:** Total revenue, segment breakdown, margins, headcount, and cost structure (fixed vs. marginal costs); pricing model, per-seat or tiered pricing, bundling, and cross-subsidization across segments; government grants, tax arrangements, parent/affiliate subsidies, or captive transfers; reinvestment in core infrastructure and R&D vs. deferred maintenance, aging systems, or drawdown of reserves/reputation; capacity bottlenecks, backlogs, or rationing.
4. **Competitive Landscape, Switching Costs & Network Effects:** Market structure (monopoly, duopoly, oligopoly, fragmented, two-sided) and how long current market shares have held; named competitors, market-share figures, and recent wins/losses; concrete switching barriers (workflow integration, proprietary identifiers/data, contracts, retraining costs, messaging networks); direct and indirect network effects; areas where offerings face price competition or commoditization.
5. **Internal Culture, Talent Pipeline & Information Flow:** Core operating processes, engineering/operational norms, and documentation practices; hiring sources, onboarding, junior-to-senior progression, newcomer retention, and leadership tenure distribution; notable departures and retention patterns; concentration of critical uncodified know-how, age cohorts, or single-office workforce concentration; how operational metrics, internal information, audits, and performance reviews are structured (and who controls them).
6. **Ecosystem, Supply Chain, Gatekeepers & Tech Disruption:** Critical upstream suppliers, data licensors, exchanges, hardware/resource inputs, and single points of failure; downstream distribution channels and customer concentration; adjacent suppliers or customers moving up or down the value chain; reliance on third-party private infrastructure (cloud, OS/platforms, telecoms, payment rails, app stores) and their terms; emerging technologies (such as AI, open protocols, new compute paradigms) competing with core economics.
7. **Regulation, Geopolitics & Physical Exposure:** Key regulators, licensing regimes, compliance barriers to entry, lobbying expenditures, and revolving-door or standards-body roles; organized constituencies or trade groups that defend the entity politically; geographic concentration of headquarters, R&D, and revenue; exposure to sanctions, export controls, state censorship, or policy reversals; operations in conflict-prone, high-disaster, or weak-contract-enforcement jurisdictions.
8. **Litigation, Enforcement, Controversies & User Sources:** Regulatory enforcement actions, fines, consent decrees, antitrust probes, and court rulings; major outages, security incidents, or product failures; investigative journalism, governance disputes, customer/partner boycotts, or reputational withdrawals; plus thorough investigation of any user-provided URLs or local files.

### Scout

*Worker section invoked by `tasks.fanout`: explores one structural track within hard `min_s..max_s` search and `<= 5` fetch budgets, rejects `.pdf` fetches and non-public URLs, and writes `research-<index>.json` to `store`.*

---

```lua
-- Load per-track search budget and optional neutralized focus for this scout.
local tp = var.plan.tracks[tostring(sys.index)]
min_s = tp and tp.min_searches or var.plan.min_searches
max_s = tp and tp.max_searches or var.plan.max_searches
extra_focus = tp and ("\nAdditional Track Focus: " .. tp.focus .. "\n") or ""
if sys.index == 8 and #var.plan.sources > 0 then
  extra_focus = extra_focus
    .. "\nUser-Provided Sources to Inspect: "
    .. json.encode(var.plan.sources) .. "\n"
end
```

You are Research Scout #{{ sys.index }} investigating **{{ var.entity }}** ({{ var.identity.entity_type }} - {{ var.identity.domain }}).

Today's date: {{ sys.when }}

Baseline Identity:
{{ var.identity.summary }}

Your Assigned Track:
{{ item }}
{{ extra_focus }}
Exploration & Neutrality Rules:
- **Search budget:** Run between **{{ min_s }} and {{ max_s }}** `web_search` queries (hard-capped at {{ max_s }}). Start broad, then run follow-up searches on specific names, subsidiaries, executives, filings, figures, or incidents you uncover, always checking for the latest figures and leadership transitions up to {{ sys.when }}.
- **Selective `web_fetch` (hard-capped at 5 HTML pages):** `web_search` already includes rich snippets. Call `web_fetch` only on the highest-value primary HTML pages missing exact figures from snippets. **Never call `web_fetch` on `.pdf` URLs** (it cannot parse PDFs; use search snippets or HTML summaries instead).
- **Prefer primary sources:** Prefer official filings (`.gov`, SEC EDGAR, Form 990, court dockets, official press releases, annual reports, regulator studies) over secondary SEO blogs or AI filing-wrapper sites.
- **Record facts incrementally:** Call `record_fact(claim, evidence, source_title, source_site, source_url)` as you verify facts rather than saving everything for one giant batch at the end.
- **Stone-cold facts only:** Record concrete, verifiable facts - dates, as-of years, dollar amounts, percentages, headcounts, named executives/entities, governance rules, contract mechanics, and dated regulatory/court events.
- **Zero spin or jargon:** Strip all marketing praise, hostile op-ed spin, evaluative adjectives, and diagnostic labels (never write "monopolistic", "lock-in", "cargo cult", "captured", "visionary", "toxic"). If a claim is an allegation or employee report, state who alleged or reported it and when.
- Never invent a fact or URL. Every `record_fact` call must cite a public `https://` URL you observed in tool results. Call `finish` when complete.

```lua
-- Explore with capped web_search / web_fetch wrappers, scrub URLs, and save.
local lib = require("/Lib")
local web = lib.offer_web(max_s, 5)
local facts = {}

if sys.index == 8 and #var.plan.sources > 0 then
  tools.offer({ "std/read", "std/glob" })
end

tools.offer(tools.adhoc({
  name = "record_fact",
  description = "Record one stone-cold neutral fact with concrete specifics and public URL",
  parameters = {
    claim = "string",
    evidence = "string",
    source_title = "string",
    source_site = "string",
    source_url = "string",
  },
}, function(a)
  local canon, err = urls.canonical(a.source_url)
  if not canon then return "invalid source_url: " .. tostring(err) end
  local pub, why = urls.is_public_web(canon)
  if not pub then return "rejected non-public source_url: " .. tostring(why) end
  a.source_url = canon
  facts[#facts + 1] = a
  return "recorded #" .. #facts
end))

tools.offer(tools.adhoc({
  name = "finish",
  description = "Complete this research track once search floor and fact recording are met",
}, function()
  if web.searches < min_s then
    return string.format(
      "Run at least %d web_search queries (ran %d so far) before finishing.",
      min_s, web.searches
    )
  end
  if #facts == 0 then
    return "Record at least one verified fact via record_fact before finishing."
  end
  models.stop()
  return "done"
end))

messages:user(prose)
models.loop()
store.write(
  "research-" .. sys.index .. ".json",
  json.encode({ searches = web.searches, facts = facts })
)
return "ok"
```

## Evidence

*Verify contradictions and single-source claims, classify `var.market_structure` and `var.operating_mechanism` through numbered first-match funnels, verify every cited URL against observed tool URLs, and assemble the single `evidence.md` packet in `store`.*

---

```lua
raw_bundle = store.read("raw-research.md")
categories_guide = prompt.section("Categories")
market_structures_guide = prompt.section("Market Structures")
operating_mechanisms_guide = prompt.section("Operating Mechanisms")
```

Review, verify, deduplicate, and consolidate the raw scout findings on **{{ var.entity }}** into the single canonical Evidence Packet, and classify its market structure and operating mechanism.

Today's date: {{ sys.when }}
Subject: {{ var.entity }} ({{ var.identity.entity_type }} - {{ var.identity.domain }})
Initial Baseline: {{ var.identity.summary }}

Evidence Packet Categories:
{{ categories_guide }}

Market Structures (numbered first-match funnel for `set_market_structure`):
{{ market_structures_guide }}

Operating Mechanisms (numbered first-match funnel for `set_market_structure`):
{{ operating_mechanisms_guide }}

{{ raw_bundle }}

Verification & Consolidation Protocol:
1. **Audit contradictions, denominators, and single-source claims:** Where scouts report conflicting numbers, dates, shares, or denominators across tracks (for example, route-miles vs. train-miles, or 2024 vs. 2025 fiscal years), or where a major structural claim rests on a single secondary blog, run targeted `web_search` (up to 5 searches) / `web_fetch` (up to 4 HTML pages; never `.pdf` URLs) spot-checks to reconcile against primary records. Drop claims that cannot be verified and never emit contradictory figures across categories.
2. **One atomic fact per bullet (40 to 90 words, target 40 to 55 bullets total):** Keep each `record_evidence` call focused on one distinct factual point in 1 to 3 crisp sentences, stating as-of years on every metric. End every bullet with parenthetical inline links formatted as `([Title - site](https://...), [Title - site](https://...))`, citing only exact URLs present in the raw findings above or returned by your verification calls.
3. **Strict `single_source` calibration:**
   - Set `single_source = false` ONLY when backed by either (a) an official primary filing/regulator/court/statutory URL itself (`.gov`, SEC EDGAR, official court docket, official regulator study, or the subject's audited annual report/primary charter), OR (b) 2+ independent sources whose underlying data collection is distinct.
   - Set `single_source = true` when backed by only one secondary source, or when multiple links merely mirror or summarize the same underlying study, press release, CRS/GAO report, Wikipedia redirect, subject-owned marketing page, or third-party SEC-summary blog (prefer the primary `.gov`/official URL over wrapper blogs whenever available).
4. **Enforce stone-cold neutrality:** Every `fact` must read like a dry factual dossier using spaced plain ASCII dashes (` - `) or commas/parentheses for clauses (never em-dashes, double-dashes, or unspaced fused hyphens). Strip all evaluative adjectives, metaphors, value judgments, and diagnostic jargon (never write "monopolistic", "lock-in", "cargo cult", "captured", "visionary", "toxic"). In Category 7, focus on institutional, regulatory, legal, and operational incidents; omit private personal disclosures and trivial social-media complaints.
5. **Classify via the two numbered funnels:** Call `set_market_structure(market_structure, structure_justification, operating_mechanism, mechanism_justification, overview)` once. Walk `Market Structures` items 1 through 8 in strict order and stop at the **first** item whose **Test** answers YES; then walk `Operating Mechanisms` items 1 through 4 in strict order and stop at the **first** item whose **Test** answers YES. Each justification must directly answer that item's **Test** with verified figures. Write `overview` as a fresh 2 to 3 sentence neutral factual summary using the latest verified figures as of {{ sys.when }} (no newlines).
6. Call `finish` once all categories have been populated with verified evidence and `set_market_structure` has been recorded.

```lua
-- Consolidate verified facts, classify both funnels, and write evidence.md.
local lib = require("/Lib")
local categories = prompt.section("Categories", "list").items
local structures = lib.extract_slugs(
  prompt.section("Market Structures", "list").items, "Market Structures"
)
local mechanisms = lib.extract_slugs(
  prompt.section("Operating Mechanisms", "list").items, "Operating Mechanisms"
)

local known_urls = {}
for _, u in ipairs(json.decode(store.read("known-urls.json"))) do
  known_urls[u] = true
end
lib.offer_web(5, 4, known_urls)

local buckets, labels_by_url, raw_urls = {}, {}, {}
for _, c in ipairs(categories) do buckets[c] = {} end
local mkt, total = nil, 0

tools.offer(tools.adhoc({
  name = "record_evidence",
  description = "Record one verified atomic neutral fact with inline public links",
  parameters = {
    type = "object",
    additionalProperties = false,
    required = { "category", "fact", "single_source" },
    properties = {
      category = { type = "string", enum = categories },
      fact = { type = "string" },
      single_source = { type = "boolean" },
    },
  },
}, function(a)
  local matched, bad_url = false, nil
  local fact_text = lib.clean_line(a.fact)
  local rewritten = fact_text:gsub("%[([^%]]+)%](%b())", function(label, paren)
    local raw_u = paren:sub(2, -2)
    if not raw_u:match("^https?://") then
      return string.format("[%s]%s", label, paren)
    end
    local canon, err = urls.canonical(raw_u)
    if not canon then
      bad_url = "invalid URL " .. raw_u .. ": " .. tostring(err)
      return ""
    end
    local pub, why = urls.is_public_web(canon)
    if not pub then
      bad_url = "rejected non-public URL " .. raw_u .. ": " .. tostring(why)
      return ""
    end
    if not known_urls[canon] then
      bad_url = "unobserved URL (copy verbatim from raw findings or verification): "
        .. raw_u
      return ""
    end
    matched = true
    raw_urls[#raw_urls + 1] = canon
    if not labels_by_url[canon] then labels_by_url[canon] = label end
    return string.format("[%s](%s)", label, canon)
  end)
  if bad_url then return bad_url end
  if not matched then
    return "fact must include at least one inline public [Title - site](https://...) link"
  end
  local suffix = a.single_source and " *(single-source)*" or ""
  buckets[a.category][#buckets[a.category] + 1] = "- " .. rewritten .. suffix
  total = total + 1
  return "recorded #" .. total
end))

tools.offer(tools.adhoc({
  name = "set_market_structure",
  description = "Record funnel-tested market structure, operating mechanism, and overview",
  parameters = {
    type = "object",
    additionalProperties = false,
    required = {
      "market_structure",
      "structure_justification",
      "operating_mechanism",
      "mechanism_justification",
      "overview",
    },
    properties = {
      market_structure = { type = "string", enum = structures },
      structure_justification = { type = "string" },
      operating_mechanism = { type = "string", enum = mechanisms },
      mechanism_justification = { type = "string" },
      overview = { type = "string" },
    },
  },
}, function(a)
  mkt = {
    market_structure = a.market_structure,
    structure_justification = lib.clean_line(a.structure_justification),
    operating_mechanism = a.operating_mechanism,
    mechanism_justification = lib.clean_line(a.mechanism_justification),
    overview = lib.clean_line(a.overview),
  }
  return "recorded"
end))

tools.offer(tools.adhoc({
  name = "finish",
  description = "Finalize Evidence Packet",
}, function()
  if total < 20 then
    return string.format(
      "Only %d facts recorded; consolidate the full verified set first.",
      total
    )
  end
  if not mkt then return "Call set_market_structure before finishing." end
  models.stop()
  return "done"
end))

messages:user(prose)
models.loop(models.get("strong"))

var.market_structure = mkt.market_structure
var.structure_justification = mkt.structure_justification
var.operating_mechanism = mkt.operating_mechanism
var.mechanism_justification = mkt.mechanism_justification
var.overview = mkt.overview

local unique_urls = urls.dedup(raw_urls, {
  canonicalize = true,
  public_only = true,
  drop_invalid = true,
})
local source_lines = {}
for _, u in ipairs(unique_urls) do
  source_lines[#source_lines + 1] = string.format(
    "- [%s](%s)", labels_by_url[u] or u, u
  )
end

local doc = {
  "# Evidence Packet: " .. var.entity,
  "",
  "- **Entity Type:** " .. var.identity.entity_type,
  "- **Domain:** " .. var.identity.domain,
  "- **Market Structure:** `" .. mkt.market_structure .. "` - "
    .. mkt.structure_justification,
  "- **Operating Mechanism:** `" .. mkt.operating_mechanism .. "` - "
    .. mkt.mechanism_justification,
  "- **Overview:** " .. mkt.overview,
  "",
}
for idx, c in ipairs(categories) do
  doc[#doc + 1] = string.format("## %d. %s\n", idx, c)
  doc[#doc + 1] = #buckets[c] == 0
    and "_No verified public facts established in this category._"
    or table.concat(buckets[c], "\n")
  doc[#doc + 1] = ""
end
doc[#doc + 1] = "## Source Log\n\n" .. table.concat(source_lines, "\n")
store.write("evidence.md", table.concat(doc, "\n") .. "\n")
var.evidence_facts = total
var.evidence_sources = #unique_urls
```

### Categories

- Identity & Founding
- Ownership, Governance & Leadership
- Economics, Pricing & Capital
- Market Structure, Competitors & Switching
- Internal Culture, Talent & Information
- Ecosystem, Supply Chain & Technology
- Regulation, Litigation, Incidents & Geopolitics

### Market Structures

Evaluate items 1 through 8 in strict order and stop at the **first** item whose **Test** answers YES. Your `structure_justification` must directly answer that item's **Test** using verified evidence.

1. `non_market` - Standards committee, foundation, open-source project, or public authority operating outside commercial product sales. **Test:** Does the entity operate primarily outside commercial product or service sales, funded instead by taxes, public appropriations, charitable donations, grants, or member dues?
2. `monopsony` - Market dominated by a single buyer controlling demand and supplier terms. **Test:** Does this entity itself act primarily as the sole dominant buyer dictating prices or terms to upstream suppliers?
3. `oligopsony` - Market where a small group of large buyers concentrates purchasing power over suppliers. **Test:** Does this entity itself operate primarily as one of a small group of dominant buyers concentrating purchasing power over upstream suppliers?
4. `monopoly` - Single dominant commercial provider controlling the market with high entry barriers and no close substitute. **Test:** Does this commercial seller control roughly 65%+ of its core market (or sole supply of an essential commercial input) with demonstrated pricing power and no close substitute?
5. `duopoly` - Two dominant providers capturing most of the market and competing primarily against each other. **Test:** Do exactly two commercial providers together capture most of the core market and act as each other's primary rival?
6. `oligopoly` - Small group of firms collectively holding most market share with high concentration and interdependent pricing. **Test:** Do 3 to 6 commercial firms collectively hold the majority of market share with high entry barriers and interdependent pricing?
7. `monopolistic_competition` - Many providers offering differentiated products where brand, workflow, or specialization confers partial pricing power. **Test:** Do many commercial providers compete with low-to-moderate switching barriers while differentiating by brand, product design, or niche?
8. `competitive` - Fragmented market with many providers, low switching costs, and competition driven primarily by price. **Test:** Are offerings largely substitutable across many sellers with low switching barriers and price-driven competition?

### Operating Mechanisms

Evaluate items 1 through 4 in strict order and stop at the **first** item whose **Test** answers YES. Your `mechanism_justification` must directly answer that item's **Test** using verified evidence.

1. `government_controlled` - State-owned, statutory, or sovereign-authority organization exercising public mandate or taxpayer-backed control. **Test:** Is the entity created by public statute, owned or governed by a government, or funded primarily through public taxation or sovereign authority?
2. `franchise_licensed` - Commercial system governed by standardized IP/brand franchise agreements or exclusive statutory/territorial licenses. **Test:** Does the entity generate core revenue or scale primarily by licensing its brand, operating format, or exclusive territorial or statutory rights to independent franchisees or licensees?
3. `two_sided_platform` - Intermediary connecting distinct participant groups whose value depends on cross-side network effects. **Test:** Does the entity operate an intermediary venue, marketplace, or network where attracting one distinct group (such as buyers, readers, or players) directly drives adoption or value for a separate group (such as sellers, developers, or counterparties)?
4. `none` - Direct producer, service provider, agency, or nonprofit without one of the structural overlays above. **Test:** Do items 1 through 3 above all answer NO for this entity?

## Output

```lua
return store.read("evidence.md")
```

## Lib

*Shared Lua helpers loaded via `require("/Lib")` (placed after `## Output`'s `return` so the top-level walk never executes it).*

---

```lua
local M = {}

function M.clean_line(s)
  return (s:gsub("%s*\226\128\148%s*", " - ")
    :gsub("\226\128\147", "-")
    :gsub("%s*\n+%s*", " "))
end

function M.cite_label(title, site)
  local t = (title or ""):gsub("^%s+", ""):gsub("%s+$", "")
  local s = (site or ""):gsub("^%s+", ""):gsub("%s+$", "")
  if s == "" then return t end
  local tl, sl = t:lower(), s:lower()
  if tl == sl or tl:sub(-#sl) == sl then return t end
  return t .. " - " .. s
end

function M.extract_slugs(items, label)
  local out = {}
  for _, item in ipairs(items) do
    local slug = assert(
      item:match("^`([^`]+)`"),
      label .. " item missing leading `slug`"
    )
    out[#out + 1] = slug
  end
  return out
end

local function is_pdf_url(canon)
  local parsed = urls.parse(canon)
  local segs = parsed and parsed.segments
  local last = segs and segs[#segs] or ""
  return last:lower():sub(-4) == ".pdf"
end

local function register_url(set, u)
  if not set or type(u) ~= "string" then return end
  local canon = urls.canonical(u)
  if canon and urls.is_public_web(canon) then set[canon] = true end
end

function M.offer_web(max_searches, max_fetches, known_urls)
  local state = { searches = 0, fetches = 0 }
  tools.offer(tools.adhoc({
    name = "web_search",
    description = "Search the web within the stage query cap",
    parameters = { query = "string" },
  }, function(a)
    if state.searches >= max_searches then
      return string.format(
        "Search cap reached (%d/%d). Record remaining facts and finish.",
        state.searches, max_searches
      )
    end
    state.searches = state.searches + 1
    local ok, res = pcall(tools.call, "web/search", { query = a.query })
    if not ok then return "web_search error: " .. tostring(res) end
    if known_urls then
      local dec_ok, payload = pcall(json.decode, res)
      if dec_ok and payload and payload.results then
        for _, hit in ipairs(payload.results) do
          register_url(known_urls, hit.url)
        end
      end
    end
    return res
  end))
  tools.offer(tools.adhoc({
    name = "web_fetch",
    description = "Fetch one public HTML page within the stage fetch cap (never .pdf)",
    parameters = { url = "string" },
  }, function(a)
    if state.fetches >= max_fetches then
      return string.format(
        "Fetch cap reached (%d/%d). Use existing snippets and finish.",
        state.fetches, max_fetches
      )
    end
    local canon, err = urls.canonical(a.url)
    if not canon then return "invalid url: " .. tostring(err) end
    local pub, why = urls.is_public_web(canon)
    if not pub then return "rejected non-public url: " .. tostring(why) end
    if is_pdf_url(canon) then
      return "web_fetch rejects PDF files; use web_search snippets or an HTML page."
    end
    state.fetches = state.fetches + 1
    local ok, res = pcall(
      tools.call, "web/fetch", { url = canon, max_chars = 12000 }
    )
    if not ok then return "web_fetch error: " .. tostring(res) end
    register_url(known_urls, canon)
    register_url(known_urls, res:match("^url:%s*(https?://%S+)"))
    return res
  end))
  return state
end

return M
```
