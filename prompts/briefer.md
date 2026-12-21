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
-- Load Great Founder Theory battery, then record entity and raw guidance.
local gft = require("/Great Founder Theory")
var.clusters = gft.clusters
var.diagnostics = gft.diagnostics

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
  - `summary`: strictly neutral single-paragraph factual baseline in 120 to 200 words using the latest available figures as of {{ sys.when }} (founding date, founders, headquarters, legal/ownership form, core activity, approximate scale). Zero evaluative adjectives; spaced plain ASCII dashes ( - ) only; no newlines.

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
- `set_budget(min_searches, max_searches)`: override default **3 to 5** per-track search budget only if the user asked for a quick pass (**2 to 3**) or deep dive (**6 to 10**).
- `focus_track(track, focus, min_searches, max_searches)`: route a topic-specific research angle to ONLY the 1 or 2 numbered tracks (**1 to 8**) where it directly belongs, optionally adjusting that track's budget (up to **10**).
- `add_source_hint(kind, target, note)`: record any explicit URL or local file path named by the user.
- `add_analytic_focus(stage, focus)`: record comparisons, theoretical angles, or neutral hypotheses for `stage` set to `"lenses"` or `"diagnosis"`.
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

*Fan out 8 parallel scouts (`tasks.concurrency(4)`) across the structural tracks in **Tracks**, then combine their disjoint `store` files into `raw-research.md` and `known-urls.json`.*

*Empirical design notes (measured across 25 live runs on 15 organizations - do not regress):*
- **Why 3 to 5 searches + `tasks.concurrency(4)` + `web_fetch` (`max_chars` = 12000):** At **3 to 8** searches with 8-wide concurrency, scouts maxed out at 64-73 searches (839 KB of raw search JSON re-sent ~5.2x across turns) and tripped provider 3M-TPM windows without improving primary-source coverage. Dropping the default to **3 to 5** searches with `tasks.concurrency(4)` cut search payloads ~46% while preserving 71-90% core-fact recall across repeat runs.
- **Why cross-scout URL overlap is an echo-chamber warning, not a corroboration score:** Across orthogonal tracks, multi-arm URL hits (6-25% of URLs) skew heavily toward Wikipedia and secondary overview blogs, while primary government, SEC, and court filings surface in 1 specialist arm (single-arm hits). Never boost confidence purely from cross-arm URL count.
- **Why guidance is sliced per-track rather than broadcast:** Sending raw user focus to all 8 arms caused every scout to pile onto the same topic; routing neutralized questions to only the 1-2 matching tracks keeps the other tracks independent.
- **Why scouts block PDF `web_fetch` calls and enforce hard caps:** `web/fetch` rejects PDF responses deterministically (burning 18 wasted calls in a 5-run sample), and prose-only caps let 30% of scouts exceed 5 fetches.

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

*Worker section invoked by `tasks.fanout`: explores one structural track within hard `min_s` to `max_s` search and 5-page fetch budgets, rejects PDF fetches and non-public URLs, and writes `research-<index>.json` to `store`.*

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

You are a Research Scout investigating **{{ var.entity }}** ({{ var.identity.entity_type }} - {{ var.identity.domain }}).

Today's date: {{ sys.when }}

Baseline Identity:
{{ var.identity.summary }}

Exploration & Neutrality Rules:
- **Search strategy:** Start broad, then run follow-up searches on specific names, subsidiaries, executives, filings, figures, or incidents you uncover, always checking for the latest figures and leadership transitions up to {{ sys.when }}.
- **Selective `web_fetch` (hard-capped at 5 HTML pages):** `web_search` already includes rich snippets. Call `web_fetch` only on the highest-value primary HTML pages missing exact figures from snippets. **Never call `web_fetch` on PDF URLs** (it cannot parse PDFs; use search snippets or HTML summaries instead).
- **Prefer primary sources:** Prefer official filings (government domains, SEC EDGAR, Form 990, court dockets, official press releases, annual reports, regulator studies) over secondary SEO blogs or AI filing-wrapper sites.
- **Record facts incrementally:** Call `record_fact(claim, evidence, source_title, source_site, source_url)` as you verify facts rather than saving everything for one giant batch at the end.
- **Stone-cold facts only:** Record concrete, verifiable facts - dates, as-of years, dollar amounts, percentages, headcounts, named executives/entities, governance rules, contract mechanics, and dated regulatory/court events.
- **Zero spin or jargon:** Strip all marketing praise, hostile op-ed spin, evaluative adjectives, and diagnostic labels (never write "monopolistic", "lock-in", "cargo cult", "captured", "visionary", "toxic"). If a claim is an allegation or employee report, state who alleged or reported it and when.
- Never invent a fact or URL. Every `record_fact` call must cite a public HTTPS URL you observed in tool results. Call `finish` when complete.

**Assignment for Scout #{{ sys.index }}:**
- **Search budget:** Run between **{{ min_s }} and {{ max_s }}** `web_search` queries (hard-capped at {{ max_s }}).
- **Assigned Track:** {{ item }}
{{ extra_focus }}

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
1. **Audit contradictions, denominators, and single-source claims:** Where scouts report conflicting numbers, dates, shares, or denominators across tracks (for example, route-miles vs. train-miles, or 2024 vs. 2025 fiscal years), or where a major structural claim rests on a single secondary blog, run targeted `web_search` (up to **5** searches) / `web_fetch` (up to **4** HTML pages; never PDF URLs) spot-checks to reconcile against primary records. Drop claims that cannot be verified and never emit contradictory figures across categories.
2. **One atomic fact per bullet (40 to 90 words, target 40 to 55 bullets total):** Keep each `record_evidence` call focused on one distinct factual point in 1 to 3 crisp sentences, stating as-of years on every metric. End every bullet with parenthetical inline Markdown links formatted as ([Title - site](https://...), [Title - site](https://...)), citing only exact URLs present in the raw findings above or returned by your verification calls.
3. **Strict `single_source` calibration:**
   - Set `single_source` to `false` ONLY when backed by either (a) an official primary filing/regulator/court/statutory URL itself (government domains, SEC EDGAR, official court docket, official regulator study, or the subject's audited annual report/primary charter), OR (b) 2+ independent sources whose underlying data collection is distinct.
   - Set `single_source` to `true` when backed by only one secondary source, or when multiple links merely mirror or summarize the same underlying study, press release, CRS/GAO report, Wikipedia redirect, subject-owned marketing page, or third-party SEC-summary blog (prefer the primary government or official URL over wrapper blogs whenever available).
4. **Enforce stone-cold neutrality:** Every `fact` must read like a dry factual dossier using spaced plain ASCII dashes ( - ) or commas/parentheses for clauses (never em-dashes, double-dashes, or unspaced fused hyphens). Strip all evaluative adjectives, metaphors, value judgments, and diagnostic jargon (never write "monopolistic", "lock-in", "cargo cult", "captured", "visionary", "toxic"). In Category 7, focus on institutional, regulatory, legal, and operational incidents; omit private personal disclosures and trivial social-media complaints.
5. **Classify via the two numbered funnels:** Call `set_market_structure(market_structure, structure_justification, operating_mechanism, mechanism_justification, overview)` once. Walk **Market Structures** items 1 through 8 in strict order and stop at the **first** item whose **Test** answers YES; then walk **Operating Mechanisms** items 1 through 4 in strict order and stop at the **first** item whose **Test** answers YES. Each justification must directly answer that item's **Test** with verified figures. Write `overview` as a fresh 2 to 3 sentence neutral factual summary using the latest verified figures as of {{ sys.when }} (no newlines).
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
  "- **Market Structure:** **" .. mkt.market_structure .. "** - "
    .. mkt.structure_justification,
  "- **Operating Mechanism:** **" .. mkt.operating_mechanism .. "** - "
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

## Theoretical Foundation

*Lightly season the 45-test Great Founder Theory battery with up to **5** verified, net-new dynamic diagnostics (capping total diagnostics at **50**) using a strict header-only Evidence Firewall so every added test remains a genuine a priori hypothesis.*

*Empirical design basis (109 citation-verified candidates tested across 15 diverse organizations - do not regress):*
- **Hard cap of 5 (at most 50 total):** Clean public-evidence hit rate averaged 71% (77/109) and peaked at 4-6 tests per org; slots past 5 reliably degraded into GFT overlap, KPI splitting, compound "A + B" padding, or ivory-tower abstractions.
- **Guide away + over-generate (8-10) -> Gate to at most 5:** Roughly 40-50% of first-hit literature duplicates baked-in GFT tests (**#4, #6, #8, #15, #18, #19, #21, #22, #23, #26, #28, #30, #33, #37, #43**). Leading with the static 45-test index, requiring an explicit `nearest_gft_id` + `delta`, and over-generating before gating guarantees up to **5** sharp survivors instead of starving to 2-3.
- **Header-only firewall + Organizational Observability Gate:** Running after **Evidence** supplies verified `market_structure` and `operating_mechanism` without exposing `evidence.md` facts. Requiring concrete single-entity public artifacts (`confirm_if` + `falsify_if`) eliminates the 27% level-of-analysis failure mode seen on public authorities (macro time series, redacted tax schedules, microdata, or internal psychology).
- **Decoupled quality tournament + 9-step two-tier relaxation funnel:** Phase 1 discovers search-grounded candidates without prematurely forcing buckets; Phase 2 (**Gate**, fresh context) first runs a bucket-blind quality tournament across all candidates (scoring binary `confirm_if`/`falsify_if` unambiguity, public observability, GFT delta, and structural stakes) to pick the top **5** winners, and only then assigns every winner a home via the 9-step funnel (Steps 1-6 primary tests cover ~97% of winners; Steps 7-9 widened relaxation tests deterministically route technical-artifact constraints like codebase monoculture or ABI overhang without ever dropping a strong diagnostic).

---

```lua
-- Build static KV-cache prefix (45-test index) and header slice.
local lib = require("/Lib")
gft_index = lib.gft_index(var.diagnostics)
lenses_focus = #var.plan.lenses_focus > 0
  and ("\nNeutral Analytical Focus Hints:\n- "
    .. table.concat(var.plan.lenses_focus, "\n- ") .. "\n")
  or ""
```

Existing Baked-In Great Founder Theory Battery (do NOT duplicate these mechanisms):
{{ gft_index }}

Discovery Protocol (Phase 1 - Over-Generate 8 to 10 Verified Net-New Candidates, Bucket-Blind):
- **Dual search angles:** Run targeted `web_search` queries (up to **8** searches; up to **3** HTML `web_fetch` calls; never PDF URLs) across BOTH:
  1. **Sector, legal, accounting, or statutory mechanics (`domain_rule`):** Binding structural rules specific to this domain (such as tax-exemption/payout rules, licensing/copyleft ceilings, shared-infrastructure dispatch rights, franchise/real-estate contract terms, protocol/codebase architecture constraints, or exchange/benchmark fee regimes) framed at the structural-regime level rather than obscure procedural sub-clauses.
  2. **Institutional and market-structure academic theory (`theory_prediction`):** Peer-reviewed or canonical papers matched to this entity's `entity_type`, `market_structure`, and `operating_mechanism` (never broad survey chapters or duplicates of the 45 tests above).
- **Live citation verification only:** Every `cite` (formatted as Author, "Title," Journal/Publisher or Statute/RFC, Year) MUST come directly from a `web_search` or `web_fetch` result returned in this section (never cite from memory; skip `web_fetch` on Electronic Code of Federal Regulations and Federal Register pages, which serve bot CAPTCHAs, and rely on search snippets or regulator/law-firm HTML summaries).
- **Unambiguous two-sided testability (no pre-fitting):** Every candidate must test THIS confirmed entity and its direct interfaces using publicly observable single-entity records (filings, Form 990/10-K, OIG/GAO audits, bylaws/charters, pricing/fee schedules, court dockets, repository/node/conformance metrics). Write `confirm_if` and `falsify_if` as objective general thresholds/conditions - never copy specific facts or numbers from the baseline above into `confirm_if` or `falsify_if`. Reject macro-economy time series, redacted tax schedules, internal factory microdata, and unobservable psychological attitudes.
- **One causal engine per candidate:** No compound "A and B" tests and no splitting a theory's KPI into a second candidate. Do not worry about cluster bucketing yet (**Gate** assigns clusters after ranking quality).
- Call `propose_candidate` for **8 to 10** genuinely net-new verified candidates (each explicitly naming `nearest_gft_id` and its 1-sentence `delta` beyond that GFT test), then call `finish_discovery`.

Subject Profile (Strict Pre-Evidence Firewall - Zero Post-Research Leakage):
- **Today's date:** {{ sys.when }}
- **Subject:** {{ var.entity }} ({{ var.identity.entity_type }} - {{ var.identity.domain }})
- **Market Structure:** {{ var.market_structure }}
- **Operating Mechanism:** {{ var.operating_mechanism }}
- **Pre-Research Baseline:** {{ var.identity.summary }}
{{ lenses_focus }}

```lua
-- Phase 1: discover 8-10 citation-verified candidates, then invoke ### Gate.
local lib = require("/Lib")
lib.offer_web(8, 3)
local candidates = {}

tools.offer(tools.adhoc({
  name = "propose_candidate",
  description = "Propose one citation-verified, net-new dynamic diagnostic candidate",
  parameters = lib.diagnostic_schema(nil, #var.diagnostics),
}, function(a)
  if #candidates >= 12 then
    return "Candidate pool cap reached (12). Call finish_discovery now."
  end
  candidates[#candidates + 1] = lib.clean_diagnostic(a)
  return "proposed #" .. #candidates
end))

tools.offer(tools.adhoc({
  name = "finish_discovery",
  description = "Complete candidate discovery and pass pool to Gate",
}, function()
  if #candidates < 6 then
    return string.format(
      "Only %d candidates proposed; discover 8 to 10 verified candidates first.",
      #candidates
    )
  end
  models.stop()
  return "done"
end))

messages:user(prose)
models.loop(models.get("strong"))
store.write("tf-candidates.json", json.encode(candidates))
call("Gate")

local admitted = json.decode(store.read("tf-admitted.json"))
local diags = json.decode(json.encode(var.diagnostics))
local clusters = json.decode(json.encode(var.clusters))
local by_name = {}
for _, c in ipairs(clusters) do by_name[c.name] = c end

local md = {
  "# Theoretical Foundation: " .. var.entity,
  "",
  string.format(
    "- **Candidates Proposed:** %d | **Admitted:** %d | **Total Battery:** %d",
    #candidates, #admitted, #diags + #admitted
  ),
  "",
}
for _, item in ipairs(admitted) do
  local id = #diags + 1
  local entry = {
    id = id,
    name = item.name,
    kind = item.kind,
    cluster = item.cluster,
    cite = item.cite,
    nearest_gft_id = item.nearest_gft_id,
    delta = item.delta,
    when = item.when,
    how = item.how,
    confirm_if = item.confirm_if,
    falsify_if = item.falsify_if,
  }
  if item.gap and #item.gap > 0 then entry.gap = item.gap end
  diags[id] = entry
  local target_c = by_name[entry.cluster]
  target_c.tests[#target_c.tests + 1] = id

  md[#md + 1] = string.format("## %d. %s (%s)", id, entry.name, entry.kind)
  md[#md + 1] = "- **Cluster:** " .. entry.cluster
  md[#md + 1] = "- **Cite:** " .. entry.cite
  md[#md + 1] = string.format(
    "- **GFT Delta (vs. #%d):** %s", entry.nearest_gft_id, entry.delta
  )
  md[#md + 1] = "- **When:** " .. entry.when
  md[#md + 1] = "- **How:** " .. entry.how
  md[#md + 1] = "- **Confirm If:** " .. entry.confirm_if
  md[#md + 1] = "- **Falsify If:** " .. entry.falsify_if
  if entry.gap then md[#md + 1] = "- **Gap:** " .. entry.gap end
  md[#md + 1] = ""
end

var.diagnostics = diags
var.clusters = clusters
var.dynamic_diagnostic_count = #admitted
store.write("theoretical-foundation.md", table.concat(md, "\n") .. "\n")
```

### Gate

*Phase 2 child section invoked by `call("Gate")`: evaluates the raw candidate pool in a fresh VM by running a bucket-blind quality tournament first (selecting the top **5** diagnostics purely on test sharpness, observability, GFT delta, and stakes) and then placing every winner deterministically via the 9-step two-tier cluster relaxation funnel.*

---

```lua
-- Build static KV-cache prefix and render Phase 1 candidate pool.
local lib = require("/Lib")
gft_index = lib.gft_index(var.diagnostics)
clusters_guide = prompt.section("/Great Founder Theory/The Six Clusters")
candidates_json = store.read("tf-candidates.json")
```

Existing Baked-In Great Founder Theory Battery:
{{ gft_index }}

Diagnostic Clusters (9-step two-tier relaxation funnel):
{{ clusters_guide }}

Two-Step Gate Protocol (Separate Quality Ranking from Bucket Placement):

**Step A - Bucket-Blind Quality Tournament (Select ONLY the Top 1 to 5 Winners):**
First ignore cluster buckets completely and evaluate all candidates head-to-head on diagnostic quality:
1. **Unambiguous Binary Testability:** Both `confirm_if` and `falsify_if` must name concrete, publicly observable single-entity evidence (filings, Form 990/10-K, OIG/GAO audits, bylaws/charters, pricing/fee schedules, court dockets, repository/node/conformance counts) sharp enough that two analysts reach the same answer. Drop macro-economy time series, redacted tax schedules, internal factory microdata, unobservable psychology, or vague design philosophies.
2. **True GFT Delta:** Drop any candidate whose mechanism merely renames an existing GFT test (**#1 to #45**, especially **#4, #6, #8, #15, #18, #19, #21, #22, #23, #26, #28, #30, #33, #37, #43**).
3. **Intra-Pool Non-Overlap & Atomic Engine:** Compare overlapping candidates head-to-head and keep only the single sharpest formulation per causal engine (folding any useful secondary KPI into the winner's `how` field, and splitting or sharpening any accidental "A and B" compound).
4. **Materiality & Pairwise Strength Ranking:** Rank surviving candidates by **core-activity materiality** (prioritizing mechanisms governing the entity's primary revenue, authority, or output engine over minor <5% ancillary subsidiaries) + sharpness of their binary test (preferring a blend of sector mechanics and academic theory when tied), and keep **at most 5 winners**. **Never drop a strong, unambiguous test just because it does not sit neatly in primary clusters 1-6.**

**Step B - Deterministic 9-Step Funnel Placement (Assign Every Winner a Bucket):**
For each of your **5** (or fewer) winning diagnostics, walk items 1 through 9 of **Diagnostic Clusters** in strict order and stop at the **first** item whose **Test** answers YES (items 1-6 test primary cluster boundaries; items 7-9 widen **External Exposure**, **Market Structure**, and **Institutional Form** so strong technical-artifact, compatibility, or charter diagnostics always land deterministically in the right home).

Subject: {{ var.entity }} ({{ var.identity.entity_type }} - {{ var.identity.domain }})
Market Structure: {{ var.market_structure }} | Operating Mechanism: {{ var.operating_mechanism }}

Candidate Pool:
{{ candidates_json }}

Call `admit_diagnostic` once for each winning diagnostic (up to **5** total, ranked strongest first), then call `finish`. Pass `""` for `gap` if a test has no distinct blind spot.

```lua
-- Admit up to 5 gated winners placed into the 6 canonical clusters.
local lib = require("/Lib")
local admitted = {}

tools.offer(tools.adhoc({
  name = "admit_diagnostic",
  description = "Admit one top-ranked diagnostic (hard cap 5) with its 9-step funnel cluster",
  parameters = lib.diagnostic_schema(var.clusters, #var.diagnostics),
}, function(a)
  if #admitted >= 5 then
    return "Cap of 5 dynamic diagnostics reached. Call finish now."
  end
  admitted[#admitted + 1] = lib.clean_diagnostic(a)
  return "admitted #" .. #admitted
end))

tools.offer(tools.adhoc({
  name = "finish",
  description = "Finalize the admitted dynamic diagnostics (1 to 5 winners)",
}, function()
  if #admitted == 0 then
    return "Admit at least 1 strong diagnostic before finishing."
  end
  models.stop()
  return "done"
end))

messages:user(prose)
models.loop(models.get("strong"))
store.write("tf-admitted.json", json.encode(admitted))
return "ok"
```

## Output

```lua
return store.read("evidence.md")
  .. "\n---\n\n"
  .. store.read("theoretical-foundation.md")
```

## Lib

*Shared Lua helpers loaded via `require("/Lib")` (placed after **Output** returns so the top-level walk never executes it).*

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

function M.gft_index(diags)
  local lines = {}
  for _, d in ipairs(diags) do
    lines[#lines + 1] = string.format(
      "%d. %s [%s] - %s", d.id, d.name, d.cluster, d.cite
    )
  end
  return table.concat(lines, "\n")
end

function M.diagnostic_schema(clusters, base_count)
  local req = {
    "name", "kind", "cite", "nearest_gft_id", "delta",
    "when", "how", "confirm_if", "falsify_if", "gap",
  }
  local props = {
    name = { type = "string" },
    kind = { type = "string", enum = { "domain_rule", "theory_prediction" } },
    cite = { type = "string" },
    nearest_gft_id = { type = "integer", minimum = 1, maximum = base_count },
    delta = { type = "string" },
    when = { type = "string" },
    how = { type = "string" },
    confirm_if = { type = "string" },
    falsify_if = { type = "string" },
    gap = { type = "string" },
  }
  if clusters then
    local names = {}
    for i, c in ipairs(clusters) do names[i] = c.name end
    req[#req + 1] = "cluster"
    props.cluster = { type = "string", enum = names }
  end
  return {
    type = "object",
    additionalProperties = false,
    required = req,
    properties = props,
  }
end

function M.clean_diagnostic(a)
  local out = {
    name = M.clean_line(a.name),
    kind = a.kind,
    cite = M.clean_line(a.cite),
    nearest_gft_id = a.nearest_gft_id,
    delta = M.clean_line(a.delta),
    when = M.clean_line(a.when),
    how = M.clean_line(a.how),
    confirm_if = M.clean_line(a.confirm_if),
    falsify_if = M.clean_line(a.falsify_if),
    gap = M.clean_line(a.gap),
  }
  if a.cluster then out.cluster = a.cluster end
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

## Great Founder Theory

This diagnostic battery stands on the shoulders of Samo Burja's [Great Founder Theory](https://samoburja.com/gft/) ([2020 Manuscript, PDF](https://samoburja.com/wp-content/uploads/2020/11/Great_Founder_Theory_by_Samo_Burja_2020_Manuscript.pdf)). Institutions do not run on autopilot, and prestige outlives competence by decades: what separates a living institution from a hollowed-out monument is whether a live player still holds owned power, renews its social technologies, and transfers tacit knowledge before succession fails. Built around Burja's core concepts and fortified with industrial organization economics and political risk analysis, the forty-five tests below dissect any organization that claims to last.

---

```lua
-- Parse ### The Six Clusters and ### Tests into validated tables.
local function trim(s) return (s:match("^%s*(.-)%s*$")) end

local clusters, by_name = {}, {}
for _, item in ipairs(prompt.section("The Six Clusters", "list").items) do
  local name, rest = item:match("^%*%*([^%*]+)%*%*%s*%-%s*(.+)$")
  assert(name and rest, "malformed cluster item: " .. item)
  local question, test_q = rest:match("^(.-)%s*%*%*Test:%*%*%s*(.+)$")
  assert(question and test_q, "cluster missing **Test:** " .. item)
  name, question, test_q = trim(name), trim(question), trim(test_q)
  assert(
    #name > 0 and #question > 0 and #test_q > 0,
    "empty cluster field: " .. item
  )
  local existing = by_name[name]
  if not existing then
    local c = {
      name = name,
      question = question,
      test = test_q,
      wide_tests = json.array(),
      tests = json.array(),
    }
    clusters[#clusters + 1] = c
    by_name[name] = c
  else
    existing.wide_tests[#existing.wide_tests + 1] = test_q
  end
end
assert(#clusters == 6, "expected 6 unique clusters, got " .. #clusters)

local allowed = {
  cluster = true, cite = true, when = true, how = true, gap = true,
}
local required = { "cluster", "cite", "when", "how" }
local blocks = markdown.parse(prompt.section("Tests"))
assert(
  #blocks > 0 and #blocks % 2 == 0,
  "Tests must be prose/list pairs, got " .. #blocks .. " blocks"
)

local diagnostics, diag_count = {}, 0
for i = 1, #blocks, 2 do
  local head, list = blocks[i], blocks[i + 1]
  assert(
    head.kind == "prose" and list.kind == "list" and not list.ordered,
    "Tests pair #" .. ((i + 1) // 2) .. " must be prose + bullet list"
  )
  local num_s, name = trim(head.text):match("^%*%*(%d+)%.%s+(.-)%*%*$")
  local id = tonumber(num_s)
  name = name and trim(name) or ""
  assert(
    id and math.type(id) == "integer" and id >= 1 and #name > 0,
    "malformed test header: " .. head.text
  )
  assert(diagnostics[id] == nil, "duplicate test id: " .. id)
  local entry = { id = id, name = name, kind = "gft" }
  for _, item in ipairs(list.items) do
    local k, v = item:match("^%*%*([A-Za-z]+):%*%*%s+(.-)%s*$")
    assert(k and #v > 0, "malformed field in test #" .. id .. ": " .. item)
    local key = k:lower()
    assert(allowed[key], "unexpected field '" .. key .. "' in test #" .. id)
    assert(entry[key] == nil, "duplicate field '" .. key .. "' in test #" .. id)
    entry[key] = v
  end
  for _, req in ipairs(required) do
    assert(entry[req] and #entry[req] > 0, "missing '" .. req .. "' in #" .. id)
  end
  local c = assert(
    by_name[entry.cluster],
    "unknown cluster '" .. entry.cluster .. "' in test #" .. id
  )
  diagnostics[id] = entry
  diag_count = diag_count + 1
  c.tests[#c.tests + 1] = id
end
assert(diag_count > 0, "expected at least one diagnostic test")
for i = 1, diag_count do
  assert(diagnostics[i] ~= nil, "missing diagnostic #" .. i)
end

return { clusters = clusters, diagnostics = diagnostics }
```

### The Six Clusters

When assigning a winning dynamic diagnostic to a cluster, evaluate items 1 through 9 in strict order and stop at the **first** item whose **Test** answers YES (items 1-6 test primary cluster boundaries; items 7-9 widen three clusters so strong technical-artifact, compatibility, or charter diagnostics always receive a deterministic home).

1. **External Exposure** - What could disrupt the subject from outside? **Test:** Does this test primarily examine forces outside the subject's direct control (states, sanctions, export controls, armed conflict, political constituency, upstream supply nodes, discretionary third-party gatekeepers/platforms, or external reputational contagion)?
2. **Market Structure** - What does the competitive structure produce? **Test:** Does this test primarily examine competition, pricing, bundling, switching costs, network effects, two-sided markets, scale economics, vertical integration, auctions/bidding, capacity rationing, or technology disruption?
3. **Sustainability** - Is the subject consuming more than it replaces? **Test:** Does this test primarily examine long-run stock-and-flow replacement (subsidies, capital or reserve depletion, physical resource scarcity, talent inflow, demographic cliffs, or non-transferable tacit knowledge)?
4. **Power and Governance** - Who steers, and is that power legitimate? **Test:** Does this test primarily examine central steering authority, adaptive leadership, succession, revocable vs. owned power, legitimacy, prestige allocation, mission alignment, or regulatory capture?
5. **Information and Detection** - Can participants see what is happening? **Test:** Does this test primarily examine information flow, observability, adverse selection, principal-agent monitoring, metric distortion, or independent self-correction feedback loops?
6. **Institutional Form** - Is the institutional form functional or ceremonial? **Test:** Does this test primarily examine whether the subject's core niche, social technologies, ecosystem role, imitation of a predecessor, or active maintenance is genuinely functional versus ceremonial?
7. **External Exposure** - Widened systemic-fragility match. **Test:** Does this test examine systemic single-artifact, single-codebase, or shared-infrastructure monoculture where a single technical defect or shock cascades across the ecosystem?
8. **Market Structure** - Widened technical-lock-in match. **Test:** Does this test examine technical path dependence, backward-compatibility/ABI freezes, or deployed protocol/installed-base ossification that constrains evolution or adoption?
9. **Institutional Form** - Widest structural fallback. **Test:** Does this test examine any remaining structural constraint of the entity's legal charter, statutory mandate, or technical architecture?

### Tests

**1. Live Player**

- **Cluster:** Power and Governance
- **Cite:** Burja, S. "Great Founder Theory." Manuscript, 2020.
- **When:** the subject has or could have a central decision-maker, steering body, or coordinating actor
- **How:** identify the central power; determine whether the subject has done something outside its expected domain or adapted to a novel situation in a novel way in the last three years; bureaucratized repetition does not count
- **Gap:** does not evaluate whether participants outside the central power develop learned helplessness - deferring judgment and initiative because the live player monopolizes adaptive capacity

**2. Niche**

- **Cluster:** Institutional Form
- **Cite:** Hannan, M.T. and Freeman, J. "The Population Ecology of Organizations." *American Journal of Sociology* 82(5):929-964, 1977.
- **When:** always
- **How:** identify stated function; ask if this subject vanished, who would notice within six months; if only its members, the niche is not real

**3. Social Technology**

- **Cluster:** Institutional Form
- **Cite:** Burja, S. "Great Founder Theory." Manuscript, 2020.
- **When:** the subject has coordination mechanisms, decision-making processes, or norms governing participant behavior
- **How:** identify key social technologies; for each, determine if documented, current, and understood by practitioners; look for ceremonies performed without understanding
- **Gap:** does not evaluate whether practitioners who perform ceremonies without understanding believe the ceremonies are functional - whether the gap between form and understanding is visible to participants

**4. Succession**

- **Cluster:** Power and Governance
- **Cite:** Weber, M. *Economy and Society.* University of California Press, 1978.
- **When:** the subject depends on specific irreplaceable people, knowledge holders, or nodes whose departure would degrade function
- **How:** identify founder or central power; determine if skill has transferred and if power is structured so a successor can pilot; if the founder holds all key relationships personally, skill succession has not occurred
- **Gap:** does not evaluate whether the knowledge required for succession is actually transmissible or whether it exists only as embodied judgment that resists formalization

**5. Power Source**

- **Cluster:** Power and Governance
- **Cite:** Grossman, S.J. and Hart, O.D. "The Costs and Benefits of Ownership." *Journal of Political Economy* 94(4):691-719, 1986.
- **When:** the subject exercises power or depends on power from external parties
- **How:** list sources of power; for each, determine if revocable by an external party; assess the owned-to-borrowed ratio
- **Gap:** does not evaluate the speed and severity of capability loss when borrowed power is revoked - whether the subject can maintain function during the transition or collapses immediately (medium)

**6. Intellectual Dark Matter**

- **Cluster:** Sustainability
- **Cite:** Polanyi, M. *The Tacit Dimension.* University of Chicago Press, 1966.
- **When:** the subject's function depends on knowledge that is not fully documented or transferable
- **How:** identify three most critical processes; for each, ask if the designer left tomorrow, could someone maintain it from documentation alone
- **Gap:** does not evaluate whether practitioners who carry tacit knowledge recognize its non-transferability or assume documentation is adequate - whether the organization discovers the knowledge gap only after departure

**7. Functionality**

- **Cluster:** Institutional Form
- **Cite:** North, D.C. *Institutions, Institutional Change and Economic Performance.* Cambridge University Press, 1990.
- **When:** the subject claims to produce something that can be compared against what it actually produces
- **How:** identify stated output; identify actual output; compare; if primary activity is maintaining its own existence, it is non-functional
- **Gap:** does not evaluate whether participants within a non-functional institution recognize the gap between stated and actual output or have rationalized the gap as the institution's real purpose

**8. Ecosystem Position**

- **Cluster:** Institutional Form
- **Cite:** Pfeffer, J. and Salancik, G.R. *The External Control of Organizations.* Harper & Row, 1978.
- **When:** the subject exists within an ecosystem of interdependent entities
- **How:** map dependencies; determine if net provider or net consumer; assess what would cascade if the subject disappeared

**9. Imitation Distance**

- **Cluster:** Institutional Form
- **Cite:** Burja, S. "Great Founder Theory." Manuscript, 2020.
- **When:** the subject is modeled on or descends from another entity or design
- **How:** identify the original model; determine if the subject copied generating principles or only external forms; each generation removed from the original loses understanding
- **Gap:** does not evaluate whether the subject recognizes its own imitation distance or believes it has captured the original's generating principles

**10. Entropy Resistance**

- **Cluster:** Institutional Form
- **Cite:** Katz, D. and Kahn, R.L. *The Social Psychology of Organizations.* John Wiley & Sons, 1966.
- **When:** always
- **How:** identify active maintenance on social technology; look for process reviews, knowledge transfer programs, adaptation to changed circumstances; stasis in a changing environment is decay
- **Gap:** does not evaluate whether stasis is perceived as stability by participants - whether the absence of visible decay masks the accumulation of entropy in a changing environment

**11. Legitimacy**

- **Cluster:** Power and Governance
- **Cite:** Suchman, M.C. "Managing Legitimacy." *Academy of Management Review* 20(3):571-610, 1995.
- **When:** the subject claims authority, credibility, or deference that others accept
- **How:** identify basis of legitimacy; determine if self-renewing through ongoing function or depreciating from past function
- **Gap:** does not evaluate what compliance mechanisms substitute when legitimacy depreciates - whether participants stay from inertia, dependency, or coercion rather than from genuine deference

**12. Prestige Allocation**

- **Cluster:** Power and Governance
- **Cite:** Bourdieu, P. *Distinction.* Harvard University Press, 1984.
- **When:** the subject has internal status hierarchies that direct resource allocation, attention, or behavior
- **How:** identify who is promoted, celebrated, deferred to; compare to who produces the stated output; if the lists diverge, prestige is misallocated
- **Gap:** does not evaluate whether prestige misallocation drives productive participants to exit or disengage - whether the people who produce the stated output withdraw effort when recognition flows elsewhere (medium)

**13. Alignment**

- **Cluster:** Power and Governance
- **Cite:** Jensen, M.C. and Meckling, W.H. "Theory of the Firm." *Journal of Financial Economics* 3(4):305-360, 1976.
- **When:** the subject has both a stated mission and observable behavior that can be compared
- **How:** compare stated mission with actual resource allocation; an alignment gap that has widened over five years is a finding
- **Gap:** does not evaluate whether participants rationalize the alignment gap as necessary adaptation rather than drift - whether the stated mission becomes a rhetorical artifact while actual goals evolve undiscussed (medium)

**14. Information Architecture**

- **Cluster:** Information and Detection
- **Cite:** Akerlof, G.A. "The Market for 'Lemons'." *Quarterly Journal of Economics* 84(3):488-500, 1970.
- **When:** information asymmetry could affect the subject's function or governance
- **How:** identify how information flows; determine if decision-relevant information is concentrated among a few; if a small group consistently has more and that translates to power, the subject is captured
- **Gap:** does not evaluate detection lag - how long participants take to identify external structural causes when the asymmetry makes only internal explanations visible

**15. Talent Pipeline**

- **Cluster:** Sustainability
- **Cite:** Lave, J. and Wenger, E. *Situated Learning.* Cambridge University Press, 1991.
- **When:** the subject depends on a continuing flow of new practitioners to maintain function
- **How:** determine newcomer retention over three years; look for early departure patterns, hostile onboarding, impenetrable inner circles; if leadership is entirely long-tenured with no newcomer rising, the pipeline is broken
- **Gap:** does not evaluate whether pipeline failures alter the institutional culture of remaining participants - whether the absence of newcomers produces insularity, orthodoxy enforcement, or closing of ranks (medium)

**16. Competitive Landscape**

- **Cluster:** Market Structure
- **Cite:** Schumpeter, J.A. *Capitalism, Socialism and Democracy.* Harper & Brothers, 1942.
- **When:** the subject could face competition, alternatives, or substitutes; monopoly is a finding, not a skip
- **How:** identify competitive environment; if monopoly, how long and what maintains it; monopoly for more than a decade without external pressure is high risk

**17. Self-Correction**

- **Cluster:** Information and Detection
- **Cite:** Ashby, W.R. *An Introduction to Cybernetics.* Chapman & Hall, 1956.
- **When:** the subject could benefit from detecting its own dysfunction
- **How:** identify feedback mechanisms; determine if they are independent of the dynamics they detect; a self-correction mechanism run by the people whose work it evaluates is a ceremony
- **Gap:** does not evaluate whether the absence of independent feedback causes participants to treat the current baseline as normal regardless of how far it has drifted from the original

**18. Regulatory Capture**

- **Cluster:** Power and Governance
- **Cite:** Stigler, G.J. "The Theory of Economic Regulation." *Bell Journal of Economics* 2(1):3-21, 1971.
- **When:** the subject operates in a regulated environment where rules could favor incumbents
- **How:** identify regulations affecting the subject; determine if they raise barriers to entry or protect existing players; assess whether the regulated have influenced the regulators
- **Gap:** does not evaluate whether captured regulation creates a false sense of oversight among participants - whether the existence of regulatory structure substitutes for actual quality discipline (medium)

**19. Network Effects**

- **Cluster:** Market Structure
- **Cite:** Katz, M.L. and Shapiro, C. "Network Externalities, Competition, and Compatibility." *American Economic Review* 75(3):424-440, 1985.
- **When:** the subject's value could increase with the number of participants or users
- **How:** identify whether more participants make the subject more valuable to each participant; determine strength (direct vs indirect) and defensibility of the effect

**20. Economies of Scale**

- **Cluster:** Market Structure
- **Cite:** Baumol, W.J. "On the Proper Cost Tests for Natural Monopoly in a Multiproduct Industry." *American Economic Review* 67(5):809-822, 1977.
- **When:** size could confer cost advantages that smaller entrants cannot match
- **How:** identify fixed vs marginal cost structure; determine if the cost curve produces natural monopoly at the extreme; assess whether scale advantages are growing or eroding

**21. Lock-in / Switching Costs**

- **Cluster:** Market Structure
- **Cite:** Klemperer, P. "Markets with Consumer Switching Costs." *Quarterly Journal of Economics* 102(2):375-394, 1987.
- **When:** participants could face costs to switch that exceed the cost of staying
- **How:** identify sources of lock-in (technical integration, data, workflow, contracts, learning curves); estimate switching cost relative to dissatisfaction threshold
- **Gap:** does not evaluate whether participants deepen their lock-in through compensating investments made while misattributing the problem - workarounds that increase switching costs while the participant believes they are solving the issue (medium)

**22. Adverse Selection**

- **Cluster:** Information and Detection
- **Cite:** Akerlof, G.A. "The Market for 'Lemons'." *Quarterly Journal of Economics* 84(3):488-500, 1970.
- **When:** the subject's mechanisms could attract the wrong participants or repel the right ones
- **How:** identify selection dynamics; determine if highest-value participants exit first (evaporative cooling); assess whether the remaining pool degrades the subject's function
- **Gap:** does not evaluate how remaining participants psychologically adapt to the degraded environment - whether they recalibrate expectations downward, mistake structural degradation for personal inadequacy, or develop compensating behaviors that mask the degradation from themselves

**23. Principal-Agent Misalignment**

- **Cluster:** Information and Detection
- **Cite:** Jensen, M.C. and Meckling, W.H. "Theory of the Firm." *Journal of Financial Economics* 3(4):305-360, 1976.
- **When:** those who act could have different incentives than those who bear consequences
- **How:** identify the principal and the agent; determine where incentives diverge; assess whether the agent can take risks the principal bears (moral hazard) or reduce quality the principal cannot observe
- **Gap:** does not evaluate whether the agent actively removes the principal's monitoring capability when reducing unobservable effort - whether observation mechanisms are dismantled in sequence with quality reduction

**24. Commodity Trap**

- **Cluster:** Market Structure
- **Cite:** Porter, M.E. *Competitive Strategy.* Free Press, 1980.
- **When:** the subject's core product or service could become undifferentiated
- **How:** assess whether competition is collapsing to price; identify remaining differentiation and whether it is durable or eroding

**25. Supply Chain Concentration**

- **Cluster:** External Exposure
- **Cite:** Chopra, S. and Sodhi, M.S. "Managing Risk to Avoid Supply-Chain Breakdown." *MIT Sloan Management Review* 46(1):53-61, 2004.
- **When:** the subject depends on supply nodes whose failure would cascade
- **How:** map critical dependencies; identify single points of failure; assess whether alternatives exist or could be built

**26. Subsidy Dependency**

- **Cluster:** Sustainability
- **Cite:** Faulhaber, G.R. "Cross-Subsidization: Pricing in Public Enterprises." *American Economic Review* 65(5):966-977, 1975.
- **When:** the subject's economics depends on cross-subsidization, government support, or hidden transfers
- **How:** identify subsidy sources; assess what happens if withdrawn; determine whether the subject is viable at unsubsidized economics
- **Gap:** does not evaluate whether participants have calibrated their expectations and operations to subsidized economics - whether withdrawal produces shock disproportionate to the subsidy's size because practices assumed permanence

**27. Goodhart's Law**

- **Cluster:** Information and Detection
- **Cite:** Goodhart, C.A.E. *Monetary Theory and Practice.* Macmillan, 1984.
- **When:** the subject uses measurements as targets for optimization
- **How:** identify key metrics; determine if they have diverged from the outcomes they were meant to track; assess whether optimization against the metric has displaced the underlying goal
- **Gap:** does not evaluate whether participants continue to rely on decoupled metrics as quality signals, making decisions calibrated to a measurement that no longer tracks the underlying reality

**28. Two-Sided Market**

- **Cluster:** Market Structure
- **Cite:** Rochet, J.-C. and Tirole, J. "Platform Competition in Two-Sided Markets." *Journal of the European Economic Association* 1(4):990-1029, 2003.
- **When:** the subject needs two or more distinct participant groups who depend on each other's presence
- **How:** identify the sides; determine which side is harder to attract; assess chicken-and-egg vulnerability and whether the platform has solved it

**29. Price Discrimination**

- **Cluster:** Market Structure
- **Cite:** Pigou, A.C. *The Economics of Welfare.* Macmillan, 1920.
- **When:** the subject sells the same product at different prices to different segments
- **How:** identify tiers and segments; determine which segments subsidize which; assess whether the cross-subsidization is stable or vulnerable to cream-skimming

**30. Vertical Integration Risk**

- **Cluster:** Market Structure
- **Cite:** Klein, B., Crawford, R.G. and Alchian, A.A. "Vertical Integration, Appropriable Rents, and the Competitive Contracting Process." *Journal of Law and Economics* 21(2):297-326, 1978.
- **When:** the subject's suppliers or customers could become competitors by moving up or down the stack
- **How:** identify which adjacent players have the capability and incentive to integrate; assess hold-up risk and appropriable quasi-rents

**31. Winner's Curse**

- **Cluster:** Market Structure
- **Cite:** Capen, E.C., Clapp, R.V. and Campbell, W.M. "Competitive Bidding in High-Risk Situations." *Journal of Petroleum Technology* 23(6):641-653, 1971.
- **When:** the subject involves competitive bidding, auctions, or acquisition competition
- **How:** determine if bidding pressure drives prices above intrinsic value; assess whether winners systematically overpay

**32. Capacity Constraints**

- **Cluster:** Market Structure
- **Cite:** Laffont, J.-J. and Tirole, J. *A Theory of Incentives in Procurement and Regulation.* MIT Press, 1993.
- **When:** demand could grow faster than supply can expand
- **How:** assess demand trajectory vs supply expansion timeline; determine if quality shading, allocation pressure, or rationing results from the gap
- **Gap:** does not evaluate whether participants attribute capacity-driven quality shading to the provider or to their own behavior - whether the rationing is visible or absorbed as normal variation (medium)

**33. Capital Consumption**

- **Cluster:** Sustainability
- **Cite:** Mises, L. *Human Action.* Yale University Press, 1949.
- **When:** the subject has accumulated capital - physical, intellectual, reputational, or institutional - that could be drawn down while the surface appears stable
- **How:** assess whether gross investment in maintaining capital stock is sufficient to replace what is being consumed; look for deferred maintenance, aging infrastructure, endowments spent on operations, reputational capital spent on short-term gains, failure to invest in next-generation productive capacity; capital consumption can be masked for extended periods because the capital goods remain present while their economic value erodes
- **Gap:** does not evaluate whether participants recognize the consumption for what it is or mistake the persistence of surface metrics for genuine health

**34. Talent Supply**

- **Cluster:** Sustainability
- **Cite:** Becker, G.S. *Human Capital.* Columbia University Press, 1964.
- **When:** the subject depends on specialized practitioners whose supply is not guaranteed
- **How:** assess whether universities, training programs, and adjacent fields produce enough practitioners; determine if the field is contracting against competing opportunities (wage competition, prestige, working conditions)
- **Gap:** does not evaluate whether talent scarcity creates quality dilution among remaining practitioners - whether the subject fills positions with less qualified replacements rather than leaving them empty (medium)

**35. Demographic Concentration**

- **Cluster:** Sustainability
- **Cite:** Rao, H. and Argote, L. "Organizational Learning and Forgetting." *European Management Review* 3(2):77-85, 2006.
- **When:** the workforce or knowledge base is concentrated in an age cohort, geography, or generation
- **How:** assess age distribution of key practitioners; determine if departure creates a cliff (sudden) or a slope (gradual); estimate knowledge loss rate
- **Gap:** does not evaluate whether the subject recognizes its demographic concentration as a risk or treats the current cohort as permanent (medium)

**36. Jurisdictional Concentration**

- **Cluster:** External Exposure
- **Cite:** Tiebout, C.M. "Exports and Regional Economic Growth." *Journal of Political Economy* 64(2):160-164, 1956.
- **When:** critical functions are concentrated in a single country or political jurisdiction whose stability is not guaranteed
- **How:** identify geographic concentration of key capabilities; assess political stability of the jurisdiction; determine if alternatives exist or could be built under pressure

**37. Sanctions / Export Control Exposure**

- **Cluster:** External Exposure
- **Cite:** Hufbauer, G.C. and Schott, J.J. *Economic Sanctions Reconsidered.* Institute for International Economics, 1985.
- **When:** the subject could be disrupted by trade restrictions between states
- **How:** identify cross-border dependencies; assess which restrictions are plausible; determine impact on function if imposed

**38. Regime Dependency**

- **Cluster:** External Exposure
- **Cite:** North, D.C. *Institutions, Institutional Change and Economic Performance.* Cambridge University Press, 1990.
- **When:** the subject's function depends on a specific government's policy, goodwill, or stability
- **How:** identify which government policies the subject depends on; assess probability and impact of policy reversal or regime change

**39. Political Orphan**

- **Cluster:** External Exposure
- **Cite:** Mayhew, D.R. *Congress: The Electoral Connection.* Yale University Press, 1974.
- **When:** the subject could lack a political constituency that would fight for its survival under pressure
- **How:** identify who benefits from the subject's existence; determine if beneficiaries have political voice and organization; assess whether anyone would lobby for the subject if threatened

**40. Conflict Exposure**

- **Cluster:** External Exposure
- **Cite:** Collier, P. and Hoeffler, A. "On Economic Causes of Civil War." *Oxford Economic Papers* 50(4):563-573, 1998.
- **When:** the subject sits in or depends on geography where armed conflict is plausible
- **How:** identify geographic exposure; assess conflict probability on relevant timescales; determine impact on function

**41. Resource Scarcity**

- **Cluster:** Sustainability
- **Cite:** Hotelling, H. "The Economics of Exhaustible Resources." *Journal of Political Economy* 39(2):137-175, 1931.
- **When:** the subject depends on a finite, depleting, or physically constrained resource
- **How:** identify critical resource dependencies; assess depletion trajectory and substitutability; determine price sensitivity to scarcity

**42. Technology Disruption**

- **Cluster:** Market Structure
- **Cite:** Schumpeter, J.A. *Capitalism, Socialism and Democracy.* Harper & Brothers, 1942.
- **When:** a fundamentally different technology could change the subject's economics or make it obsolete
- **How:** identify where the subject sits on the technology S-curve; assess what emerging technologies threaten the current paradigm; determine timeline and probability of disruption

**43. Gatekeeper Dependency**

- **Cluster:** External Exposure
- **Cite:** Areeda, P. "Essential Facilities: An Epithet in Need of Limiting Principles." *Antitrust Law Journal* 58(3):841-878, 1990.
- **When:** the subject depends on private infrastructure (payment processors, cloud providers, DNS registrars, app stores, certificate authorities) that can unilaterally deny access based on discretionary policy
- **How:** identify which infrastructure the subject cannot operate without; determine if the gatekeeper's decision to serve is discretionary or contractually guaranteed; assess whether alternatives exist or if the gatekeeper is a monopoly tollbooth; determine what would trigger refusal of service

**44. Platform Risk**

- **Cluster:** External Exposure
- **Cite:** Rochet, J.-C. and Tirole, J. "Platform Competition in Two-Sided Markets." *Journal of the European Economic Association* 1(4):990-1029, 2003.
- **When:** the subject is built on or inside another entity's platform that controls the rules of engagement
- **How:** identify which platforms the subject depends on; determine what the platform controls (terms, pricing, feature access, visibility, removal); assess whether the platform has incentive to compete with, tax, or remove the subject; determine if the subject could survive de-platforming

**45. Reputational Contagion**

- **Cluster:** External Exposure
- **Cite:** Jonsson, S., Greve, H.R. and Fujiwara-Greve, T. "Undeserved Loss: The Spread of Legitimacy Loss to Innocent Organizations in Response to Reported Corporate Deviance." *Administrative Science Quarterly* 54(2):195-228, 2009.
- **When:** third parties (banks, advertisers, investors, partners) could refuse association because the reputational cost of being linked to the subject exceeds the economic benefit
- **How:** identify which ecosystem participants are sensitive to reputational contagion; assess whether the subject's activities, sector, or associations carry stigma that could trigger withdrawal; determine if withdrawal by key partners would be survivable or fatal
