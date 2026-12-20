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
2. Identify `entity`: the canonical proper name of the subject being analyzed (company, institution, market, committee, ecosystem, or system). Preserve action words that belong to proper names (for example, "Jump Trading" or "Open Market Committee").

Do not invent facts or instructions absent from the request.

Request: {{ args.text }}

```lua
-- Record entity and raw guidance in one round via models.stop().
tools.offer(tools.adhoc({
  name = "set_intake",
  description = "Record parsed guidance and canonical subject entity",
  parameters = { guidance = "string", entity = "string" },
}, function(a)
  var.entity, var.guidance = a.entity, a.guidance
  models.stop()
  return "recorded"
end))
messages:user(prose)
models.loop()
assert(var.entity and #var.entity > 0, "set_intake was not called")
```

## Disambiguate

*Light pre-search to confirm the exact real-world entity and record a short neutral baseline, or exit early if multiple distinct entities match.*

---

Run 1 or 2 light `web_search` queries to identify the exact subject named below and check whether the name is ambiguous.

Subject: {{ var.entity }}
Optional context for disambiguation only: {{ var.guidance }}

Rules:
- If multiple distinct real-world entities share this name and neither clear prominence nor the optional context resolves which one is meant (or if no real subject can be found), call `report_ambiguity` with `reason` and a bulleted `candidates` list, then stop.
- Otherwise, call `confirm_entity` with:
  - `canonical_name`: verified official or canonical name
  - `entity_type`: `company`, `institution`, `committee`, `foundation`, `market`, `industry`, `ecosystem`, or `document`
  - `domain`: primary sector or domain in plain words
  - `summary`: strictly neutral factual baseline in 120 to 200 words (founding date, founders, headquarters, legal/ownership form, core activity, approximate scale). Zero evaluative adjectives; plain ASCII dashes only.

```lua
-- Confirm canonical entity into var.identity, or exit early if ambiguous.
tools.offer("web/search")
tools.offer(tools.adhoc({
  name = "confirm_entity",
  description = "Confirm unambiguous subject identity and neutral baseline",
  parameters = { canonical_name = "string", entity_type = "string", domain = "string", summary = "string" },
}, function(a)
  var.entity = a.canonical_name
  var.identity = { entity_type = a.entity_type, domain = a.domain, summary = a.summary }
  models.stop()
  return "confirmed"
end))
tools.offer(tools.adhoc({
  name = "report_ambiguity",
  description = "Stop when multiple distinct entities match and context does not disambiguate",
  parameters = { reason = "string", candidates = "string" },
}, function(a)
  var.ambiguous = "# Ambiguous Subject: " .. var.entity .. "\n\n" .. a.reason .. "\n\n" .. a.candidates
  models.stop()
  return "ambiguous"
end))
messages:user(prose)
models.loop()
if var.ambiguous then return var.ambiguous end
assert(var.identity, "Disambiguate ended without confirming entity")
```

## Plan

*Sanitize and route raw user guidance once into stage-specific slices in `var.plan` so downstream stages never read raw biased phrasing. Skips the model call completely when `var.guidance` is empty.*

---

```lua
-- Skip LLM round when the user gave no extra guidance.
plan = {
  min_searches = 3, max_searches = 5, tracks = {},
  sources = json.array(), lenses_focus = json.array(),
  diagnosis_focus = json.array(), writing_notes = json.array(),
}
if var.guidance == "" then var.plan = plan; jump("../Research") end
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
local function clamp(n, lo, hi) return math.max(lo, math.min(hi, n)) end
local function offer(name, desc, params, fn)
  tools.offer(tools.adhoc({ name = name, description = desc, parameters = params }, fn))
end
offer("set_budget", "Override default per-track search budget", { min_searches = "integer", max_searches = "integer" }, function(a)
  plan.min_searches = clamp(a.min_searches, 1, 10)
  plan.max_searches = clamp(math.max(plan.min_searches, a.max_searches), 2, 12)
  return "ok"
end)
offer("focus_track", "Assign neutralized research focus and budget to track 1..8", { track = "integer", focus = "string", min_searches = "integer", max_searches = "integer" }, function(a)
  if a.track < 1 or a.track > 8 then return "track must be 1..8" end
  local lo = clamp(a.min_searches, 1, 10)
  plan.tracks[tostring(a.track)] = { focus = a.focus, min_searches = lo, max_searches = clamp(math.max(lo, a.max_searches), 2, 12) }
  return "ok"
end)
offer("add_source_hint", "Record explicit URL or local file path", { kind = "string", target = "string", note = "string" }, function(a)
  plan.sources[#plan.sources + 1] = a; return "ok"
end)
offer("add_analytic_focus", "Record neutral hypothesis for lenses or diagnosis", { stage = "string", focus = "string" }, function(a)
  local list = a.stage == "lenses" and plan.lenses_focus or (a.stage == "diagnosis" and plan.diagnosis_focus or nil)
  if not list then return "stage must be 'lenses' or 'diagnosis'" end
  list[#list + 1] = a.focus; return "ok"
end)
offer("add_writing_note", "Record preference for final writing stage only", { note = "string" }, function(a)
  plan.writing_notes[#plan.writing_notes + 1] = a.note; return "ok"
end)
offer("finish", "Complete guidance planning", nil, function() models.stop(); return "planned" end)

messages:user(prose)
models.loop()
var.plan = plan
```

## Research

*Fan out 8 parallel scouts (4 concurrent at a time) across the structural tracks in `### Tracks`, then combine their disjoint `store` files into `raw-research.md`.*

---

```lua
-- Run 8 scouts (4 concurrent at a time) and combine research-1.json .. research-8.json.
tasks.concurrency(4)
local tracks = prompt.section("Tracks", "list").items
tasks.fanout("Scout", tracks)

local lines, n = { "# Raw Scout Findings: " .. var.entity, "" }, 0
for i = 1, #tracks do
  local data = json.decode(store.read("research-" .. i .. ".json"))
  lines[#lines + 1] = string.format("## Track %d (%d searches, %d facts)\nAssignment: %s\n", i, data.searches, #data.facts, tracks[i])
  for _, f in ipairs(data.facts) do
    n = n + 1
    lines[#lines + 1] = string.format("- [F%d] %s - %s ([%s - %s](%s))", n, f.claim, f.evidence, f.source_title, f.source_site, f.source_url)
  end
  lines[#lines + 1] = ""
end
var.raw_fact_count = n
store.write("raw-research.md", table.concat(lines, "\n"))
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

*Worker section invoked by `tasks.fanout`: explores one structural track within its `min_s..max_s` search budget, scrubs non-public URLs, and writes `research-<index>.json` to `store`.*

---

```lua
-- Load per-track search budget and optional neutralized focus for this scout.
local tp = var.plan.tracks[tostring(sys.index)]
min_s = tp and tp.min_searches or var.plan.min_searches
max_s = tp and tp.max_searches or var.plan.max_searches
extra_focus = tp and ("\nAdditional Track Focus: " .. tp.focus .. "\n") or ""
if sys.index == 8 and #var.plan.sources > 0 then
  extra_focus = extra_focus .. "\nUser-Provided Sources to Inspect: " .. json.encode(var.plan.sources) .. "\n"
end
```

You are Research Scout #{{ sys.index }} investigating **{{ var.entity }}** ({{ var.identity.entity_type }} - {{ var.identity.domain }}).

Baseline Identity:
{{ var.identity.summary }}

Your Assigned Track:
{{ item }}
{{ extra_focus }}
Exploration & Neutrality Rules:
- **Search budget:** Run between **{{ min_s }} and {{ max_s }}** `web_search` queries. Start broad, then run follow-up searches on specific names, subsidiaries, executives, filings, figures, or incidents you uncover. Stop searching once you reach {{ max_s }} queries.
- **Selective `web_fetch`:** `web_search` already includes rich snippets. Call `web_fetch` only on the 2 to 5 highest-value primary pages or articles that hold exact figures or details missing from snippets, and always pass `max_chars = 12000`.
- **Record facts incrementally:** Call `record_fact(claim, evidence, source_title, source_site, source_url)` as you verify facts rather than saving everything for one giant batch at the end.
- **Stone-cold facts only:** Record concrete, verifiable facts - dates, dollar amounts, percentages, headcounts, named executives/entities, governance rules, contract mechanics, and dated regulatory/court events.
- **Zero spin or jargon:** Strip all marketing praise, hostile op-ed spin, evaluative adjectives, and diagnostic labels (never write "monopolistic", "lock-in", "cargo cult", "captured", "visionary", "toxic"). If a claim is an allegation or employee report, state who alleged or reported it and when.
- Never invent a fact or URL. Every `record_fact` call must cite a public `https://` URL. Call `finish` when complete.

```lua
-- Explore with web/search + web/fetch, scrub URLs via urls.is_public_web, and save to store.
local facts = {}
tools.offer({ "web/search", "web/fetch" })
if sys.index == 8 and #var.plan.sources > 0 then tools.offer({ "std/read", "std/glob" }) end
tools.offer(tools.adhoc({
  name = "record_fact",
  description = "Record one stone-cold neutral fact with concrete specifics and its public source URL",
  parameters = { claim = "string", evidence = "string", source_title = "string", source_site = "string", source_url = "string" },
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
  description = "Complete this research track once search budget floor and fact recording are met",
}, function()
  local s = (tools.stats and tools.stats.tools["web/search"]) or 0
  if s < min_s then return string.format("Run at least %d web_search queries (ran %d so far) before finishing.", min_s, s) end
  if #facts == 0 then return "Record at least one verified fact via record_fact before finishing." end
  models.stop()
  return "done"
end))
messages:user(prose)
models.loop()
local searches = (tools.stats and tools.stats.tools["web/search"]) or 0
store.write("research-" .. sys.index .. ".json", json.encode({ searches = searches, facts = facts }))
return "ok"
```

## Evidence

*Verify contradictions and single-source claims, classify market structure into `var.market_structure`, scrub and deduplicate public URLs, and assemble the single `evidence.md` packet in `store`.*

---

```lua
raw_bundle = store.read("raw-research.md")
categories_guide = prompt.section("Categories")
market_structures_guide = prompt.section("Market Structures")
```

Review, verify, deduplicate, and consolidate the raw scout findings on **{{ var.entity }}** into the single canonical Evidence Packet, and classify its market structure.

Subject: {{ var.entity }} ({{ var.identity.entity_type }} - {{ var.identity.domain }})
Baseline: {{ var.identity.summary }}

Evidence Packet Categories:
{{ categories_guide }}

Market Structure Classifications (for `set_market_structure`):
{{ market_structures_guide }}

{{ raw_bundle }}

Verification & Consolidation Protocol:
1. **Audit contradictions & single-source claims:** Where scouts report conflicting numbers/dates, or where an important structural claim (revenue, ownership stake, pricing, major fine, leadership structure, dependency) rests on a single secondary blog, run targeted `web_search` / `web_fetch` (`max_chars = 12000`) spot-checks (up to 5 verification searches) to confirm against a second independent or primary source. Drop any claim that cannot be verified.
2. **One atomic fact per bullet (1 to 3 crisp sentences):** Keep each `record_evidence` call focused on one distinct factual point (40 to 90 words), rather than packing five unrelated sub-topics into one giant paragraph. Cite all corroborating links inline as `[Title - site](URL)`. Set `single_source = false` when corroborated by 2+ independent sources or an official primary filing/regulator record; set `single_source = true` when backed by only one source.
3. **Enforce stone-cold neutrality:** Every `fact` must read like a dry factual dossier - exact figures, ranges, dates, named actors, formal structures, and attributed events, using plain ASCII dashes (`-`) only and inline public markdown links formatted as `[Title - site](https://...)`. Strip all loaded adjectives, metaphors, value judgments, and diagnostic framework terms.
4. **Classify market structure:** Call `set_market_structure(primary, secondary, summary)` once based on verified market-share, competitor, and buyer/seller evidence (`secondary = ""` unless the entity is a genuine hybrid such as an oligopoly that also operates a two-sided network).
5. Call `finish` once all categories have been populated with verified evidence and `set_market_structure` has been recorded.

```lua
-- Extract domain lists directly from child Markdown subsections (no hardcoded domain text in Lua).
local categories = prompt.section("Categories", "list").items
local structures, structures_opt = {}, { "" }
for _, item in ipairs(prompt.section("Market Structures", "list").items) do
  local slug = assert(item:match("^`([^`]+)`"), "Market Structures item missing leading `slug`")
  structures[#structures + 1] = slug
  structures_opt[#structures_opt + 1] = slug
end

local buckets, labels_by_url, raw_urls, mkt, total = {}, {}, {}, nil, 0
for _, c in ipairs(categories) do buckets[c] = {} end
local function ascii_dashes(s) return (s:gsub("\226\128\148", " - "):gsub("\226\128\147", "-")) end

tools.offer({ "web/search", "web/fetch" })
tools.offer(tools.adhoc({
  name = "record_evidence",
  description = "Record one verified, atomic neutral fact (1-3 sentences) with inline public [Title - site](URL) links",
  parameters = {
    type = "object", additionalProperties = false, required = { "category", "fact", "single_source" },
    properties = {
      category = { type = "string", enum = categories },
      fact = { type = "string" },
      single_source = { type = "boolean" },
    },
  },
}, function(a)
  local matched, bad_url = false, nil
  local rewritten = ascii_dashes(a.fact):gsub("%[([^%]]+)%]%((https?://[^%s%)]+)%)", function(label, raw_u)
    local canon, err = urls.canonical(raw_u)
    if not canon then bad_url = "invalid URL " .. raw_u .. ": " .. tostring(err); return "" end
    local pub, why = urls.is_public_web(canon)
    if not pub then bad_url = "rejected non-public URL " .. raw_u .. ": " .. tostring(why); return "" end
    matched = true
    raw_urls[#raw_urls + 1] = canon
    if not labels_by_url[canon] then labels_by_url[canon] = label end
    return string.format("[%s](%s)", label, canon)
  end)
  if bad_url then return bad_url end
  if not matched then return "fact must include at least one inline public [Title - site](https://...) markdown link" end
  buckets[a.category][#buckets[a.category] + 1] = "- " .. rewritten .. (a.single_source and " *(single-source)*" or "")
  total = total + 1
  return "recorded #" .. total
end))
tools.offer(tools.adhoc({
  name = "set_market_structure",
  description = "Record verified primary (and optional hybrid secondary) market structure classification",
  parameters = {
    type = "object", additionalProperties = false, required = { "primary", "secondary", "summary" },
    properties = {
      primary = { type = "string", enum = structures },
      secondary = { type = "string", enum = structures_opt },
      summary = { type = "string" },
    },
  },
}, function(a)
  mkt = { primary = a.primary, secondary = a.secondary, summary = ascii_dashes(a.summary) }
  return "recorded"
end))
tools.offer(tools.adhoc({ name = "finish", description = "Finalize Evidence Packet" }, function()
  if total < 20 then return string.format("Only %d facts recorded; consolidate the full verified set first.", total) end
  if not mkt then return "Call set_market_structure before finishing." end
  models.stop(); return "done"
end))
messages:user(prose)
models.loop()

var.market_structure = mkt
local mkt_label = mkt.secondary ~= "" and (mkt.primary .. " + " .. mkt.secondary) or mkt.primary
local unique_urls = urls.dedup(raw_urls, { canonicalize = true, public_only = true, drop_invalid = true })
local source_lines = {}
for _, u in ipairs(unique_urls) do
  source_lines[#source_lines + 1] = string.format("- [%s](%s)", labels_by_url[u] or u, u)
end
local doc = {
  "# Evidence Packet: " .. var.entity, "",
  "- **Entity Type:** " .. var.identity.entity_type,
  "- **Domain:** " .. var.identity.domain,
  "- **Market Structure:** `" .. mkt_label .. "` - " .. mkt.summary,
  "- **Baseline:** " .. ascii_dashes(var.identity.summary), "",
}
for idx, c in ipairs(categories) do
  doc[#doc + 1] = string.format("## %d. %s\n", idx, c)
  doc[#doc + 1] = #buckets[c] == 0 and "_No verified public facts established in this category._" or table.concat(buckets[c], "\n")
  doc[#doc + 1] = ""
end
doc[#doc + 1] = "## Source Log\n\n" .. table.concat(source_lines, "\n")
store.write("evidence.md", table.concat(doc, "\n") .. "\n")
var.evidence_facts, var.evidence_sources = total, #unique_urls
```

### Categories

- Identity & Founding
- Ownership, Governance & Leadership
- Economics, Pricing & Capital
- Market Structure, Competitors & Switching
- Internal Culture, Talent & Information
- Ecosystem, Supply Chain & Technology
- Regulation, Litigation & Geopolitics

### Market Structures

- `monopoly` - Single dominant provider controlling the market with high entry barriers and no close substitute.
- `duopoly` - Two dominant providers capturing most of the market and competing primarily against each other.
- `oligopoly` - Small group of firms collectively holding most market share with high concentration and interdependent pricing.
- `monopolistic_competition` - Many providers offering differentiated products where workflow, brand, or specialization confers partial pricing power.
- `competitive` - Fragmented market with many providers, low switching costs, and competition driven primarily by price.
- `monopsony` - Market dominated by a single buyer controlling demand and supplier terms.
- `oligopsony` - Market where a small group of large buyers concentrates purchasing power over suppliers.
- `two_sided_platform` - Intermediary connecting distinct participant groups whose value depends on cross-side or network effects.
- `government_controlled` - State-owned, statutory, or regulator-mandated enterprise or public authority.
- `franchise_licensed` - Activity governed by exclusive territorial, statutory, or intellectual-property licensing grants.
- `non_market` - Standards committee, foundation, open-source project, or institution operating on governance and legitimacy rather than commercial sales.

## Output

```lua
return store.read("evidence.md")
```
