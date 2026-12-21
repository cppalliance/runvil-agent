# Runvil Prompt Language Reference (Agent Reference)

Load with `CLI.md` when reading, writing, or debugging Runvil `.md` prompts for `runvil-agent`. Engine and built-in Pack code is the source of truth.

## 1. Mental Model & Execution Lifecycle

- A Runvil prompt is one Markdown file: YAML frontmatter (`---` ... `---`) + Markdown body of headings (sections), prose, and `lua` fenced blocks.
- **Terms:** **Engine** (parses/steps runs, emits effects), **Harness** (runs effects, records runs), **Host** (CLI/app such as `runvil-agent`), **Pack** (optional native/Lua prelude + tools), **Plugin** (installs Packs), **Static Set** (model tool list frozen at round 1 of `models.loop`), **Dynamic Set** (tools found via `GetDynamicTools` and invoked via `CallDynamicTool`).
- **Start checks (in order):** (1) `runvil: 0` on root and every linked `prompts:` file (absent -> `structure_invalid`, other major -> `unsupported_version`); (2) caller JSON object checked against root `args:` schema with defaults filled (`args_invalid`); (3) across root then linked prompts in name order, declared `uses:` Packs usable (when roster given) and, when a Host role map is given, `default` present plus `models:` `min_context`/`thinking` satisfied (`requirements_unmet`; empty role map skips model checks and fails on model calls).
- **Section walk:** Top-level sections run sequentially in file order (fall-through). Text before the first section heading (after any ignored leading H1 document title) is the **preamble** (top-level section `""`), included only if it has `>= 1` `lua` block. **Parent walks never descend into child subsections** - enter them with `jump`, `call`, `tasks.spawn`, or `tasks.fanout`; once entered, a child walk still falls through to following sibling subsections unless it `return`s.
- **Fresh VMs & returns:** Each section entry runs in a fresh Lua 5.5 VM; pass state across sections via `var` (JSON) or `store` (in-memory files). Falling off a `lua` block advances to the next block. `return` ends the section and chain immediately using only its first value: `string`/`integer`/`number`/`boolean` coerce to text (`"true"`/`"false"`, Rust float format `3.0` -> `"3"`); `nil`/no value ends with no text; `table`/`function`/`userdata`/`lightuserdata` (`json.null`)/`thread` raises `lua_runtime` (`cannot return a {type} as a result`).
- **Chain outputs:** Root walk -> text or `"done"` when ending with no text; `call`/`execute` -> string or `nil`; task/fanout arm -> string or `""`.

## 2. File Structure, Frontmatter, Headings, and Lua Fences

Strips one leading UTF-8 BOM and normalizes `\r\n` and bare `\r` to `\n`. Frontmatter opens on line 1 (`line.trim() == "---"`) and closes on the first subsequent column-0 `---` (`line.trim_end() == "---"`). Unknown top-level keys fail `frontmatter_invalid`; YAML decode lines are file-absolute.

### Frontmatter Keys (All 10)

| Key | Req | Type / Bounds | Default / Rules |
|---|---|---|---|
| `name` | yes | `^[A-Za-z][A-Za-z0-9_-]{0,63}$` | Enforced at parse time; also prompt tool name. |
| `description` | yes | string | Verbatim (may be empty or multiline). |
| `title` | no | non-empty 1-line string (no control chars, U+2028/U+2029, or outer whitespace) | Unset (`null` = unset). Host display title; Engine ignores. |
| `runvil` | `0` to run | int `0..=4294967295` | Only `0` runs; checked on root and all linked `prompts:`. |
| `max_tool_iterations` | no | int `1..=1000` | `24` (Engine `RunLimits` default; `null` = unset), clamped to `tool_iterations_ceiling` (`1000`). |
| `uses` | no | list of `<id>` or `<vendor>/<id>` (`[a-z0-9._-]+`) | `[]`. Bare `<id>` = `runvil/<id>`. Pack ids unique across vendors; `adhoc`/`dynamic` forbidden. |
| `args` | no | JSON Schema subset (root `type: object`) | Closed object with one optional string field `text`. |
| `models` | no | role -> `{ min_context?: 1..=4294967295, thinking?: bool }` | `{}`. Unique roles in `default`, `strong`, `small`, `fast`, `creative`. `thinking` also toggles thinking on requests for that role (rejects `Never`/`Always`/unknown). |
| `prompts` | no | list of unique non-empty prompt names | `[]`. Direct `execute` whitelist; parsed transitively (cycles/self allowed). Non-transitive. |
| `annotations` | no | `{ readOnlyHint?, destructiveHint?, idempotentHint?, openWorldHint? }` (`bool\|null`) | All unset. MCP hints (all combinations kept); Engine ignores. |

### `args:` Schema Subset & Validation

- **Exact 8 keywords:** `type`, `properties`, `required`, `additionalProperties`, `items`, `enum`, `description`, `default` (duplicates/unknowns fail).
- **Rules:** Every node needs `type` in `string | boolean | integer | number | array | object`. `items` required on `array` only. `properties`, `required` (unique, declared in same `properties`), and `additionalProperties` (bool only, default `false`) on `object` only. `enum` (non-empty distinct list; YAML `i64` ints only on `integer`, no floats) on `string`/`integer` only. `description` on any node. `default` on `properties` field nodes only (never root/`items`, even `null`; on field, `null` = unset; non-null must be finite JSON with string keys, no YAML tags, valid for its node). Property keys at every depth must be unique and match `^[A-Za-z][A-Za-z0-9_-]{0,63}$`.
- **Runtime check (`args_invalid`):** Sorted declared fields then undeclared. Optional `null` drops and uses `default` if any; `required` with `default` uses `default` when omitted, while explicit `null` fails; `null` in `array` fails; undeclared `null` under `additionalProperties: true` stays `json.null`. Whole floats in `(-2^63, 2^63)` coerce to `integer`.

### Headings, Lua Fences, and Thematic Breaks

- **Headings (plain CommonMark):** When the first Markdown element after frontmatter is a non-empty H1 heading (`# Title` or setext `===`), it is ignored as the document title (omitted from the section tree and preamble `prose`), and any later H1 in that body fails `structure_invalid`. Every other H1-H6 outside blockquotes, lists, and fences starts a section. Headings are optional (Lua-only or empty/commentary bodies parse). Shallowest section heading in file is top level; deeper headings must sit directly under `L-1` (no skipped levels; first section heading cannot be deeper than a later heading -> `structure_invalid`). Empty headings fail. Sibling names (decoded visible inline text, trimmed) must be unique (case-sensitive).
- **Exact `lua` fence rules (`opener`, `closer`, `label`, `lookalike` checked across full body before compilation -> `fence_invalid`):**
  - `opener`: exact ```` ```lua ```` at col 0 (no spaces/tabs, no `~~~lua`, no 4+ backticks, not in list/blockquote).
  - `closer`: exact ```` ``` ```` at col 0 (three backticks only, no spaces/tabs).
  - `label`: any fence label starting with `lua` (any case) other than exact `lua` fails.
  - `lookalike`: any line outside fences starting (after spaces/tabs) with 3+ `` ` ``/`~`, optional spaces/tabs, and case-insensitive `lua` fails (wrap example `lua` fences in 4-backtick fences).
  - Unclosed ```` ```lua ```` fails `fence_invalid` during per-section compilation (`prologue` if leading, else `epilog`). Every `lua` block compiles at parse time (`lua_compile`). Non-`lua` fences are prose.
- **Prose & thematic breaks:** Each `lua` block receives the trimmed Markdown immediately above it as `prose` (text after the last `lua` block is commentary). Thematic breaks (`---`, `***`, `___`) clear pending prose above them. **Setext pitfall:** Put a blank line before `---`/`===` or CommonMark parses the line above as an H2/H1 heading.

## 3. Prose, Substitution (`{{ }}`), Section Reads, and `require`

- **`prose`:** Read-only global holding pending prose above the current `lua` block (`""` if none). Lazily substitutes `{{ }}` on first read from live `var`, `sys`, and bare globals, memoizing on success (failed reads caught via `pcall` retry fresh). Unread `prose` is dropped without substituting.
- **`{{ ... }}` substitution:** Outside placeholders, `\\` -> `\`, `\{` -> `{`, `\}` -> `}` (single-pass, never rescanned). Trimmed path; dotted segments must be non-empty without outer spaces and index JSON object keys only (not arrays).
  - **Roots:** `{{ args }}` / `{{ args.k }}`; `{{ item }}` / `{{ item.k }}` (unseeded -> `NilItem`); `{{ var.k }}` (bare `{{ var }}` -> `BadPath`); `{{ sys.k }}` (bare `{{ sys }}` -> `BadPath`); bare global `{{ name }}` / `{{ name.k }}` (reads `_G[name]` via `_G.__index`; dotted paths walk `table.get(k)` hop-by-hop and JSON-convert only the leaf, so `{{ math.pi }}` and tables with sibling functions work; `{{ prose }}` -> `Serialize`).
  - **Rendering:** string verbatim; bool `"true"`/`"false"`; number decimal; array/object compact sorted-key JSON; JSON `null` renders `"null"` only for whole `{{ item }}` (`NullValue` elsewhere, including `{{ item.k }}`).
  - **8 failure reasons (`err.kind = "lua"`, `err.code = "substitution"`):** `Unclosed`, `EmptySegment`, `BadPath`, `UnknownNamespace`, `MissingKey`, `NullValue`, `NilItem`, `Serialize` (in Lua `pcall`, `err` has no `reason` field and `err.message` is located at the placeholder's prompt line without `[Kind at byte N]`; uncaught/Rust diagnostics tag `[Kind at byte N]` + snake_case `Reason` fact).
- **`prompt.section(path [, selector [, n]])` / `prompt.section_or(...)`:** Relative (`Child`, `../Sibling`) or from-top (`/Top/Sub`) path (no path names preamble, though preamble can call them). No `selector` -> section's raw Markdown body (leading blank lines and trailing whitespace trimmed; preserves first-line indent and breaks; excludes children; no substitution/Lua). With `selector` -> parses body without frontmatter (refusing `section`/`frontmatter`), returning a fresh block table with prompt-absolute `line` (`n` = nonzero whole int, negative from end). Bad paths/selectors/`n` (including `n` without `selector`) and **multiple matches with `n == nil` raise from both**; miss/out-of-range raises from `section`, returns `nil` from `section_or`.
- **`markdown` global (`markdown.parse` cap `1_048_576` bytes / 1 MiB):**
  - `markdown.parse(text)` -> marked list of block tables (`[]` for blank-only; strips BOM, normalizes line endings to `\n`). All blocks have `kind`, `line` (1-based), `source` (normalized lines + trailing blank lines; block 1 keeps leading blank lines; `section.source` is heading only). Kind fields: `frontmatter` (`data` if block 1 is valid YAML map within 65,536 nodes / 4 MiB string / depth 127, else regular Markdown), `section` (`level` `1..6`, `title`, `blocks`), `prose` (`text`), `fence` (`lang` = first info token or `""`, `info`, `text`), `list` (`ordered` bool, `items` string[]), `rule` (common only).
  - `markdown.section(blocks, path [, selector [, n]])` / `markdown.section_or(...)`: `path` starts with `/`, forbids `..`, supports `//` (any depth) and `[n]` (nonzero index, negative from end). Returns original table from `blocks`; selector checks direct `section.blocks` (all 6 kinds + `*`). Ambiguous path or selector without `n` raises from both; miss raises/`nil`.
  - `markdown.select(blocks, selector)` -> DFS pre-order marked list of original matching tables at all depths.
  - `markdown.render(blocks)` -> writes each block's UTF-8 `source` (recursing into `section.blocks`, skipping empty `source`, ignoring other fields), inserting `\n` if prior output lacks trailing newline and a blank line between unseparated adjacent `prose` blocks. Walkers accept Engine views (`var`), refuse unreadable views (`sys`) and bare `section` tables (pass `section.blocks`).
  - **Selectors:** `*`, `frontmatter`, `section`, `prose`, `fence`, `list`, `rule`, or `fence <lang>` (exact case-sensitive `block.lang`; `fence ""` matches empty). Walk caps: depth `127`, cycle check, `WalkBudget`.
- **`require(path)`:** From-top path only (`/Lib`). Runs target's Lua blocks in caller's coroutine (suspending calls allowed) under a guarded `_ENV` inheriting `_G` via `__index`/`__newindex`; unqualified `call`, `prompt`, `tasks.spawn`, `tasks.fanout` bind to library's section (`_G.*` stay bound to caller); `jump` raises during load. Cached per section VM by section identity (including `false`). May return any Lua value (first `return` value, or `true` if `nil`/none/ran off). Cycles raise `lua_runtime` (`require cycle: /a -> /b -> /a`); failed loads are not cached (side effects persist). Library `prose` substitutes against caller's `args`/`item`/`var`/`sys`/`_G` and restores caller's `prose`. Top-level `require`d sections still execute on fall-through - place returning libraries after a `return` or as child subsections (`### Lib`).

## 4. Lua 5.5 Sandbox & Core Globals

- **Stdlib loaded:** `string`, `table`, `math`, `utf8` (unloaded: `io`, `os`, `package`, `debug`). **Kept globals (19):** `_G`, `_VERSION`, `assert`, `error`, `getmetatable`, `ipairs`, `math`, `next`, `pairs`, `pcall`, `select`, `setmetatable`, `string`, `table`, `tonumber`, `tostring`, `type`, `utf8`, `xpcall`. **Removed:** `load`, `loadstring`, `dofile`, `loadfile`, `collectgarbage`, `getfenv`, `setfenv`, `rawget`, `rawset`, `rawequal`, `rawlen`, `print`, `warn`, `coroutine` (`require` is Runvil's loader).
- **Engine globals (19):** `args`, `call`, `execute`, `item` (persists across all sections of a fanout arm or `tasks.spawn` chain with `item`; `nil` in `call`/`execute`), `json`, `jump`, `log`, `markdown`, `messages`, `models`, `prompt`, `prose`, `require`, `store`, `sys`, `tasks`, `tools`, `untrusted`, `var`.
- **Metatables & views:** `setmetatable` refuses `__gc` and `__mode` on **every** table. `_G` keeps a guard intercepting `args`, `prose`, `messages` (`setmetatable(_G, mt)` still works for other globals). Engine views (`var`, `args`, fanout results, Pack prelude `var`, sealed prelude tables) unseal by registry identity; `sys`, `tools.packs`, `tools.stats` (and `.packs`/`.tools`) are unreadable by strict `json.encode`/`encode_lines` (`json.encode` `{ debug = true }` emits `"[cannot read: <label>]"`), `var` writes, `args` tables, `models.use` options, and `markdown.*`.
- **Deterministic stdlib:** `pairs`/`next` sort keys (ints `>= 1` -> `false` < `true` -> other numbers exact -> strings bytewise; refuse table/function/userdata/thread keys; `pairs` honors `__pairs`). `math.random` is seeded per section entry from run seed + `sys.id` (`math.randomseed()` with no args reseeds from own draws). `table.sort` is stable atomic merge sort (suspending comparators allowed). `table.concat` allows suspending `__tostring`. `tostring`/`string.format` strip pointer addresses (`%p` raises).
- **`var`:** Guarded JSON state persisted across sections in one chain (fall-through/`jump`). Root keys must be UTF-8 strings; nested tables must be pure JSON objects or contiguous 1-based lists (no mixing; remove non-last list item with `table.remove`, not `nil`). Writes deep-copy via JSON (preserving whole floats), enforcing cycles, depth `<= 127` (`var` = level 1), `100,000` held keys, and `WalkBudget`. Reassigning `_G.var` fails on next read-back (`prose`, `call`, `tasks.spawn`, `tasks.fanout`, or section end). Snapshots: `call`/`tasks.spawn` copy (discarded on exit); `tasks.fanout` shares one initial snapshot across arms (discarded); `execute` starts `{}`; Pack preludes get a live deep read-only view (readable by `pairs`/`json.encode`).
- **`args` & `item`:** Deeply read-only proxies (readable by `#`, `pairs`, `ipairs`, `next`, `json.encode`, `models.use`); `item` is scalar/boolean/`json.null`/`nil` when seeded with a non-table value.
- **`sys` (sealed read-only, string keys only, unknown key raises):** `sys.when` (RFC 3339 UTC `Z`), `sys.id` (entry id `"0.0"`, ...), `sys.taskid` (`"0"` on main walk and its `call`/`execute`), `sys.section_name` (heading without `#`, `""` in preamble), `sys.section_count` (top-level section count including Lua preamble), `sys.index` (persists across all sections of a fanout arm [1-based] or `tasks.spawn` with `index`; absent in `call`/`execute`), `sys.model` (model id name without server prefix; absent when unbound or before first dispatched tool call, then updates live on `models.use`).
- **`json`:** `json.encode(v [, { debug = bool }])` (compact sorted-key JSON; whole floats in `[-2^63, 2^63)` as ints; `{ debug = true }` substitutes placeholders for non-JSON/cycles/depth/NaN while keeping option/`HELD_KEY_LIMIT`/`WalkBudget` checks), `json.encode_lines(list [, opts])` (`\n`-terminated; outer non-list still raises), `json.decode(s)` / `json.decode_lines(s)` (`8_388_608`-byte cap; arrays marked, nulls = `json.null`; `decode_lines` parses any whitespace-separated stream), `json.null` (truthy userdata; compare `v == json.null`), `json.array(t?)` (marks in place for `[]`; refuses tables with another metatable).
- **`log(msg)`:** Records any valid UTF-8 string (1 arg; no length, newline, event, or byte quota).
- **`untrusted(text)`:** Wraps UTF-8 string/number in `<untrusted_input_{32-hex-nonce}>` data-not-instructions envelope, escaping `<` -> `&lt;`, spacing bracket chat delimiters (`[INST]` -> `[ INST]`), and breaking run-nonce occurrences.

## 5. Control Flow (`jump`, `call`, `execute`)

- **Section paths:** Trimmed; escapes `\/`, `\\`, `\[` (Lua string: `'A\\/B'`); prompt paths reject `//` and `[n]`. Relative: `Name` (direct child) or `../Name` (sibling excluding self; from preamble, top-level sections are siblings). From-top: `/Top/Sub` (no `..`). Callers: `jump`/`call`/`tasks.spawn`/`tasks.fanout` -> relative only; `prompt.section*` -> relative or from-top; `require` -> from-top only. In a `require` library, unqualified `call`/`prompt.*`/`tasks.spawn`/`tasks.fanout` resolve from the library section while `jump` resolves from the running section. Missing-section errors append `; available: \`A\`, ...`.
- **`jump(target)`:** Non-suspending transfer (forbidden in adhoc handlers and during `require` load). Checks UTF-8 string `target`, records it, and raises a `lua_runtime` `"jump transfer"` error table; **even if caught with `pcall`, the jump executes at block exit**, discarding returns/errors (later valid `jump` overwrites; bad-type/forbidden calls do not record). Teardown (`var` save + `SECTION_FINISHED`) runs before lookup, so bad jump targets fail after block exit (uncatchable in-block). Sibling jump replaces walk position; child jump pushes jumper and resumes at jumper's next sibling when child slice ends. Does not count toward call depth.
- **`call(target [, args]) -> str | nil`:** Suspending contained chain (`MAX_CALL_DEPTH = 8`). `args`: string (`{ text = s }`) or JSON object table (lists rejected; unchecked against `args:`); `nil`/omitted inherits caller's `args`. Copies `var` (discarded on exit), `current_model()`, and initial `tasks.concurrency` (child changes do not mutate caller, while spawns count against caller's ancestor slots); shares `store`, `sys.taskid`, inbox, cancel flag, and tool VFS.
- **`execute(name [, args]) -> str | nil`:** Suspending child prompt (`MAX_CALL_DEPTH = 8`). `name` must be in caller's `prompts:`. `args` (`nil` -> `{}`, string -> `{ text = s }`, or object) validates against child's `args:` schema with defaults (`args_invalid`). Starts at child's first section with **empty `var`**, **fresh isolated `store`**, and child's `uses:` preludes, `models:` (`default` role), and `max_tool_iterations`. Copies initial `tasks.concurrency`; shares `sys.taskid`, inbox, cancel flag, and tool VFS.

## 6. Models & Conversations (`models.*`, `messages`)

- **Roles & inheritance:** 5 roles (`default`, `strong`, `small`, `fast`, `creative`). Empty Host role map leaves models unbound (`lua_runtime` on `models.use`/`get`/`current`; `model_required` on `infer`/`loop`/`compact` summary; `models:` unchecked). Non-empty map requires `default` and fills missing roles from `default`. Catalog `context`/`thinking` are optional (unmet -> `"none"`/`"Never"`/`"Always"`); `handle.context` is catalog context, `handle.thinking` is frontmatter `models.<role>.thinking`. Current model persists in-chain, copies into `call`/`tasks.spawn`, overrides temporarily in `tasks.fanout(handle, ...)`, and resets to child `default` on `execute`.

### `models.*` API & 10 Handle Fields

| Call / Field | Signature / Type | Behavior |
|---|---|---|
| `models.use` | `(role_or_handle [, opts]) -> handle` | Sets current model; merges `opts` (`temperature`: finite `0.0..=2.0`; `max_tokens`: whole int `1..=4294967295`; unseals views) onto target (role string resets omitted opts to `nil`; handle keeps its own); updates `sys.model` live if populated. |
| `models.get` | `(role) -> handle` | Returns base handle (`temperature = nil`, `max_tokens = nil`) without changing current model. |
| `models.current` | `() -> handle` | Returns current model handle; raises if unbound. |
| `models.infer` | `([handle,] prompt) -> string` | One stateless `user` round, no tools (requires handle, not role string; trailing `nil`s count); skips precheck/compaction, leaves `messages`/tool sets untouched, works in adhoc handlers. Tool calls fail `malformed_response`; provider overflow raises `model_failure` (`context_overflow`), **not** `context_exhausted`. |
| `models.loop` | `([handle]) -> scalar \| nil` | Runs `messages` (handle only; trailing `nil`s count), appending assistant/tool records; freezes Static/Dynamic Sets on round 1; no re-entry in same section. Returns `nil` on final plain-text reply (when no `stop = true` tools are offered) or bare `return` from a `stop = true` tool, or returns the accepted scalar (`string`/`integer`/`number`/`true`) returned by a `stop = true` tool. |
| `models.compact` | `([handle]) -> nil` | Runs built-in compactor once outside loop/compaction (handle only; no-op if unchanged; does not freeze tools or enforce shrink; restores `messages` on error). |
| **Handle fields (10)** | read-only userdata | `name` (role), `label` (`== name`), `model_id` (without server prefix), `description`, `context` (int\|`nil`), `max_output` (int\|`nil`), `provider` (str\|`nil`), `thinking` (bool\|`nil`, frontmatter), `temperature` (num\|`nil`), `max_tokens` (int\|`nil`). |

### `messages` Conversation API

- Empty per section entry; reassigning `messages` or `messages[i] = ...` raises.
- **Builders (return `messages`):** `:system(content [, meta])`, `:user(content [, meta])`, `:assistant(content [, tool_calls [, meta]])`, `:tool(content, tool_call_id [, meta])`, `:append(record)`.
- **Edits (forbidden during `models.loop`/`models.compact`; return `messages`):** `:replace(first, last, ...)` (`1 <= first <= last + 1 <= #messages + 1`, full cross-record validation atomic), `:prune()` (drops `meta.compact = "discard"` units - tool batch drops if assistant or all tool results are `"discard"` unless any member is `"pin"`; also prunes `"discard"` leading `system` records unlike compaction), `:clear()` (empties records, keeps frozen tool sets).
- **Read/iterate:** `#messages`, `messages[i]` (whole index/float -> read-only `RecordView` supporting `pairs(view)` over `role`, `content`, `tool_calls`, `tool_call_id`, `meta`; fresh tables on read; accepted by `:append`/`:replace`, not `var`/`json.encode`), `pairs(messages)` (fixed starting length), `ipairs(messages)`.
- **Record schema:** `role` in `"system"|"user"|"assistant"|"tool"`; `content` = string or non-empty array of `{ type = "text", text = s }` / `{ type = "image_url", image_url = { url = s } }` (extra keys dropped); `tool_calls` (non-empty only on `assistant`) = `{ { id, name, arguments = object? } }`; `tool_call_id` required on `tool`, forbidden elsewhere; `meta` = JSON `<= 8_192` compact bytes (`json.null` -> `nil`; never sent on wire; non-null `meta.compact` must be `"pin"|"discard"`).
- **Validation & projection:** Non-empty; all `system` records must lead (multiple leading `system` records must be plain text, joined `"\n\n"`); `tool_calls[*].id` unique; every assistant tool-call batch immediately followed by matching `tool` records once each. Consecutive `user` records merge `"\n\n"`; consecutive no-tool-call `assistant` records merge `""` (including into a following tool-call assistant record).

### `models.loop` Dispatch, Steering, Empty Replies, and Compaction

- **Round cap, dispatch, `stop = true` tools, & invalid-arg retries:** Effective cap = `prompt.max_tool_iterations or 24`, clamped to `tool_iterations_ceiling` (`1000`); compaction retries and inbox-withdrawn rounds do not count; cap raises `tool_loop_exhausted`. Consecutive catalog calls with `changes_files == false` run in parallel; `changes_files == true`, adhoc, and discovery calls serialize. Catalog tool errors (`err.kind == "tool"`) become nonce-wrapped untrusted tool-result text and keep the loop running; invalid arguments to `tools.adhoc` return a trusted field-level correction message without calling the handler (unlike Lua errors raised *inside* an adhoc handler, which raise directly to Lua). Across both adhoc and catalog tools, `models.loop` tracks consecutive invalid-argument turns per tool (deduplicated to `+1` per round; reset on a valid-only turn for that tool; cap `3` retries); on the 4th consecutive invalid-argument turn for a tool, `models.loop` aborts with `err.kind == "tool"`, `err.code == "tool_invalid_arguments"`, leaving that round uncommitted. **Stop tools (`stop = true` on `tools.adhoc`):** Before running any call in a turn, `models.loop` rejects turns that call `>= 2` stop tools or place a stop tool before any later call in the batch (executing zero calls/handlers and counting `+1` invalid turn on the offending stop tools). If an earlier sibling call in `[..., finish]` fails argument validation, `finish`'s handler is skipped for that turn. When a stop tool handler accepts (`return` -> `nil`, or `return val` where `val` is `string`/`integer`/`number`/`true`), the batch commits and `models.loop()` exits immediately returning `val` (or `nil`); when it rejects via `return nil, "reason"` or `return false, "reason"` (`reason` must be a string), `"reason"` is recorded as the tool output and `models.loop()` continues. Whenever the Static Set contains `>= 1` `stop = true` tool, plain-text replies (and post-tool empty `"stop"` replies) cannot exit `models.loop()` - the Engine appends `"You must call <name> to finish."` (or `"You must call one of: <a, b> to finish."`) and advances to the next round up to `max_tool_iterations`. Results append atomically in call order; colliding tool-call IDs auto-suffix `_2`, `_3`, ....
- **Inbox steering & empty replies:** Queued inbox messages **append** as `user` records (with arrival prefix `"This message arrived while you were working:\n\n"` on main chain or `"The task that started you sent this message while you were working:\n\n"` on a task) before sending without counting a round; mid-chat arrivals withdraw the round uncounted; inbox re-checks once after a final reply if under cap. Empty/whitespace reply with `finish_reason == "stop"` after `>= 1` answered tool call in this loop appends `""` assistant record and runs the post-reply inbox check; all other empty replies raise `empty_model_reply` (`empty_reply`, optional `err.finish_reason`). Truncated text (`"length"`) appends normally.
- **Precheck & compaction:** Output reserve = `min(max_tokens, max_output?)` if `max_tokens` set; else `min(max_output, max(window/4, 8192), 20_000)` if `max_output` set; else `min(window/8, 8192)`; always `<= window/2`. Token count uses chain-persistent `UsageAnchor` exact prefix+reply match (same `ModelId`, subtracting `reasoning_tokens`) + `bytes/4 + 4*msgs` over unanchored text/tool calls (`image_url` = `0` bytes). Compaction preserves leading `system` records and triggers on hard precheck (`count + reserve > context`), proactive soft `near_limit` (`> 85%` usable with rewrite or `>= 512` summarizable tokens), provider `context_overflow`, or `models.compact`. It runs a 3-step deterministic pruning ladder (`meta.compact = "discard"` -> elide older tool-arg strings `>= 1024B` keeping path/id/url/command/name keys and pinned units -> clip older plain-text tool outputs `> 1600B` to 800+400B) stopping without `infer` if sufficiently reduced, else summarizes pre-tail turns (keeping recent batches - `2` on `<= 32,768` windows, `5` on larger/unknown - supporting mid-turn cuts, stripping `<think>`/`<analysis>` blocks; blank raises `empty_model_reply` in `models.compact` and `context_exhausted` in `models.loop`) into `leading_system`, a `user` summary record (`meta = { summary = true }`), pinned records, and kept tail. `models.loop` requires strict token reduction (`< before`) and retries once; persistent overflow restores snapshot (keeping inbox arrivals) and raises `context_exhausted` (`err.reason = "precheck" | "provider"`).

## 7. Tools, Packs, Adhoc Tools, Static & Dynamic Sets (`tools.*`)

- **Packs & `uses:`:** Bare `<id>` = `runvil/<id>`; `<vendor>/<id>` requires exact vendor. Usable installed Packs' tools are always in the catalog, while a Pack's prelude installs only when declared in `uses:`. Built-in empty Packs: `runvil/subagents` (always usable), `runvil/user` (usable only when Host sets `has_user = true`).

### `tools.*` API

| Function / Field | Signature / Shape | Behavior |
|---|---|---|
| `tools.offer` | `([target]) -> nil` | Adds to Static Set. 0 args or `{}` is no-op before freeze; explicit `nil` raises. Accepts `pack/tool`, `pack`, Tool/Pack handle, `tools.packs`, or flat array (max `100,000`; all-or-nothing; unavailable Packs raise). Whole-Pack offers expand lazily at freeze (`"adhoc"` includes later adhoc tools; `.tools` snapshots). Raises once frozen, even with 0 args. |
| `tools.offer_dynamic` | `([target]) -> nil` | Same targets and freeze rule; adds to Dynamic Set. |
| `tools.adhoc` | `(attrs, handler) -> Tool` | Defines section-local adhoc tool without offering (works after freeze; `attrs` rejects unknown keys). `attrs`: `name` (`^[A-Za-z][A-Za-z0-9_-]{0,63}$`, not `GetDynamicTools`/`CallDynamicTool`, unique by exact name and lowercased `adhoc/<name>`), `description` (string), optional `parameters` (default empty object schema; full JSON Schema with `type = "object"`, OR short map `{ k = "string"\|"integer"\|"number"\|"boolean" }` or positional `{ k = { "string"\|..., "desc"? } }` rejecting extra keys, all required in sorted order), optional boolean `stop` (default `false`; marks a loop-ending completion tool). Engine validates incoming arguments against `parameters` JSON Schema (`type`, `nullable`, `properties`, `required`, `additionalProperties`, `items`, `enum`, `const`, numeric/string/array bounds, `anyOf`/`oneOf`, whole-float `integer` coercion) **before** calling `handler`: invalid `tools.call` raises `tool_invalid_arguments`; invalid model calls (static or via `CallDynamicTool`) skip `handler` and return a trusted correction message (up to `3` consecutive invalid turns per tool before aborting `models.loop`). Valid calls pass decoded JSON args to `handler`, which runs inline (`jump` banned). For `stop = false`, `handler` returns a scalar (`nil`/none -> `""`); for `stop = true`, `return` / `return val` (`val` in `string\|integer\|number\|true`) stops `models.loop()` and returns `val` (`nil` on bare `return`), while `return nil, "reason"` or `return false, "reason"` rejects without stopping. **Lua errors / non-scalar returns from `handler` leave round records unappended and raise directly to Lua without rolling back side effects.** |
| `tools.call` | `(id_or_tool [, args]) -> str \| val` | Direct call to section adhoc or any catalog tool (ignores offers; `args` default `{}`). Bare string without `/` -> `lua_runtime`; `model_only_call` -> `model_only_tool`; unknown/`dynamic/*`/render-only -> `unbound_tool`. Decodes JSON if `structured_output = true` (invalid/untrusted non-listing -> `tool_other`). On `stop = true` adhoc rejection (`return nil, reason` / `return false, reason`), returns `(nil, reason)` / `(false, reason)`. Bound tool failures and adhoc schema mismatches -> `err.kind = "tool"` (`tool_invalid_arguments` for invalid adhoc args); Lua errors inside an adhoc handler propagate directly. |
| `tools.get` | `(id) -> Tool \| nil` | Frozen Tool handle (`id`, `description`, `parameters` [fresh table], `pack`, `model_only_call`, `stop`) or `nil`. |
| `tools.packs` | read-only list + helpers | Known Pack handles + `adhoc` in id order (`#`, `[i]`, `pairs`, `ipairs`); `tools.packs.get(name)` -> Pack\|`nil`; `tools.packs.extras()` -> usable non-`uses:` Packs (no `adhoc`). Pack fields: `name`, `required`, `tools` (fresh array in id order). |
| `tools.stats` | `{ packs, tools, total } \| nil` | `nil` until entry's first dispatched tool call; then read-only counts (new offers and adhoc tools under offered `adhoc` seed immediately). `.tools` holds catalog + adhoc IDs only (`dynamic/*` and render-only count only in `.packs`/`.total`). `packs.dynamic` counts `GetDynamicTools`, `CallDynamicTool` refusals, and direct Dynamic Set calls (`CallDynamicTool` reaching target counts under target). Unknown/unseeded reads raise. |

### Freezing, Wire Names, Discovery, Trust, and Preludes

- **Freeze & ordering:** Round 1 of `models.loop` freezes Static/Dynamic Sets for the entry (kept across `:clear()`/compaction; empty `messages`, missing model, or invalid tool sets/schemas leave sets unfrozen; projection/precheck failures leave them frozen). Order follows offer order, grouping each catalog Pack's tools at its first offered position in offer order (whole-Pack offers expand remaining tools in `ToolId` order; `Pack::render` may reorder/rename/drop/add model-only tools; adhoc tools keep their own positions).
- **Wire names & collisions:** Explicit `wire_name` (from Pack or `Pack::render`), else `{pack}_{name}` replacing each `/` and `.` with `_` (adhoc = `attrs.name`). Must match `^[A-Za-z][A-Za-z0-9_-]{0,63}$` with object schema (`tool_schema_invalid`). Within each set, adhoc shadows Pack tools on wire name; across sets, Static drops matching `ToolId`s from Dynamic. Any remaining wire-name clash (including `GetDynamicTools`/`CallDynamicTool` when Dynamic non-empty) fails `tool_sets_invalid` (`err.kind = "internal"`).
- **Dynamic Set discovery:** Non-empty Dynamic Set appends `GetDynamicTools` (lists up to `100` sorted wire names in description; accepts `toolName` [full schema, wins over `pattern`], Rust regex `pattern` on wire names only [case-sensitive unless `(?i)`, `<= 256` chars, `256 KiB` cap], or `{}` [lists all in Dynamic Set order; descriptions truncated at `200` chars]; returns untrusted JSON) and `CallDynamicTool` (`toolName` + optional `arguments` object, `null`/non-object refused). Discovery refusals (including direct model calls to Dynamic Set tools) return trusted Engine text without aborting; calls outside both sets raise `out_of_scope_tool`.
- **Trust & preludes:** Untrusted tool output is nonce-wrapped; `tools.call` on an untrusted `describes_tools` listing returns raw text and marks the innermost enclosing adhoc call's output untrusted (when fetched inside that call). Pack preludes install before `require` in `uses:` order (native opener first, then Lua source with `... = pack_id`) in a restricted `_ENV` (21 stdlib/Engine names + read-only `var`); no suspending calls during load; top-level table globals sealed shallowly read-only; collisions with `_G`/reserved/earlier preludes raise `lua_runtime`.

## 8. Prompt Store & VFS Claims (`store.*`)

- **Isolation:** Empty in-memory `store` per prompt, shared across fall-through/`jump`/`call`/`tasks.spawn`/`tasks.fanout`; **`execute` allocates a fresh empty `store`**. Completely separate from tool VFS (`--workdir`, `std/*`, `bash/shell`).

### `store.*` API (Exact 8 Suspending Functions)

| Function | Signature | Behavior |
|---|---|---|
| `store.write` | `(path, contents) -> nil` | Creates/overwrites UTF-8 file and missing parent dirs. |
| `store.append` | `(path, contents) -> nil` | Appends UTF-8 text, creating file/parents if absent. |
| `store.read` | `(path [, start [, end]]) -> str` | Whole file verbatim if bounds omitted. 1-based inclusive bounds (int/whole float in `[-2^63, 2^63)`; bad type raises `lua`): `end` without `start` fails `invalid_range` before path check; after read, `start < 1` -> `invalid_range`, `start > lines` -> `""` regardless of `end`, else `end < start` -> `invalid_range`. Strips only final `\r\n`/`\n`; **preserves internal `\r\n` verbatim**. |
| `store.read_numbered` | `(path [, start [, end]]) -> str` | Same range rules; strips `\r\n`/`\n` per line, formats `"{N}\| {text}"` right-aligned to `effective_end` width, `\n`-joined (`""` if empty). |
| `store.str_replace` | `(path, old, new) -> nil` | Non-empty `old` must match **exactly once** (non-overlapping); else `anchor` (`err.anchor`, `err.count`). |
| `store.delete` | `(path) -> nil` | Deletes file or empty dir; silent no-op if absent; non-empty dir -> `directory_not_empty`. |
| `store.exists` | `(path) -> bool` | `true` for existing file or dir. |
| `store.glob` | `(pattern) -> string[]` | Sorted marked array of relative paths. Only `*` (segment) and whole-segment `**` are special (`?`, `[...]`, `{...}` are literal; `\`, `***`, partial `**` fail `invalid_path`). Trailing `/` (1+, stripped before path checks) matches dirs only (returned without `/`); else files only. Root `/` fails `absolute`. |

- **Path rules (`invalid_path`, `err.rule`):** Relative UTF-8 `/` paths `<= 1,024` bytes. Path ops check whole-path `empty` -> `too_long` -> `absolute` -> `control` (`< 0x20`/`0x7f`) -> `backslash` -> `reserved_name` (`:`), then per-segment `empty_segment` (`//`/trailing `/`) -> `traversal` (`.`/`..`) -> `unsafe_suffix` (trailing `.`/space) -> `reserved_name` (Windows device names `CON`/`PRN`/`AUX`/`NUL`/`COM0-9`/`LPT0-9` + `¹²³` before first `.`). `store.glob` checks `empty` -> `too_long` -> `control` -> `backslash` -> `wildcard` first, then strips trailing `/` and runs path checks from `absolute` onward.
- **Errors (`err.kind = "store"`, `err.code == err.reason`, all include `err.path`):** `not_found`, `not_a_directory` (`err.path` = blocking file ancestor), `is_a_directory`, `directory_not_empty`, `invalid_path`, `invalid_range`, `anchor` (bad arg types/UTF-8 raise `err.kind = "lua"`).
- **Concurrency claims (`determinism`):** Every `tasks.spawn`/`tasks.fanout` arm forks a vector clock. Unordered ops conflict if `>= 1` writes (`write`/`append`/`str_replace`/`delete`, even absent target) and paths, created ancestor dirs, or globs overlap (`store.glob("*")` conflicts with `store.write("out/1.md", ...)` via ancestor `out`, while `store.glob("out/*.md")` does not conflict with `store.write("out/log.txt", ...)`). Joining merges clocks (`tasks.cancel` alone does not merge until joined; `tasks.reply` merges only reply-time snapshot). Conflicts emit `store determinism violation: ... identity #N ...` and **abort the run immediately (uncatchable by `pcall`)**. Write per-arm disjoint paths (`out/{{ sys.index }}.md`) and aggregate after join.

## 9. Tasks, Fanout, Inbox, and Scheduler (`tasks.*`)

- **`tasks.fanout(worker, col)` / `tasks.fanout(handle, worker, col) -> results[]`:** Exact 2 or 3 args (3-arg requires model handle, not role string; restores caller's model after spawning). `worker`: relative section path. `col`: non-empty table/Engine view; contiguous list `1..N` (up to first `nil`) emits bare values, remaining entries emit `{ key = k, value = v }` sorted deterministically (UTF-8 string/finite num/bool keys; JSON data members including `json.null`). All arms spawn up front (unordered in `store`), each getting `item` + 1-based `sys.index` across all sections of that arm's task chain (`nil`/absent in `call`/`execute`), one shared `var` snapshot (discarded), caller's `args`, shared `store`, copied model (`MAX_CALL_DEPTH = 8`). Returns mutable array of read-only Engine-view proxies (`tostring(r) == r.text`): `{ ok, text, item, exhausted }`. On `tool_loop_exhausted`: `ok = false, exhausted = true, text = "## <item>\n\nUNKNOWN\n\n(section incomplete: tool loop exhausted)"` while siblings continue. Any other arm error cancels remaining live arms and re-raises. Arms calling `tasks.reply` are canceled once delivered.

### All Other `tasks.*` Functions (12; Task Args Accept `{ task = id }` or Bare `id`)

| Function | Signature | Behavior |
|---|---|---|
| `tasks.spawn` | `(target [, opts]) -> { task = id }` | Async relative `target`. `opts` allows **only** `args` (str -> `{ text = s }` or object; omitted inherits caller's `args`), `item` (JSON, persists across task chain), `index` (int `>= 0` only, no floats; `sys.index` across task chain). Copies model & `var` (discarded), shares `store`, increments depth (`MAX_CALL_DEPTH = 8`). |
| `tasks.join_any` | `(set [, { timeout? }]) -> h, ok, res` | Non-empty 1-based sequence; `opts` allows only `timeout` (non-neg finite Duration seconds; never cancels; ready beats timer). Validates ownership/unconsumed on all members; delivers first ready in `set` order. Returns `handle, ok, result (str\|err)` or `nil` on timeout. Never raises for member error/cancel. |
| `tasks.join` | `(set [, { timeout? }]) -> results, timed_out` | Waits for all distinct tasks (shared timer). Returns marked array of `{ task, ok, result }` (each non-nil entry is a Task handle; unfinished `nil` on timeout) + `timed_out` bool. |
| `tasks.cancel` | `(task) -> nil` | Owner-only, idempotent; cancels running/queued/idle task, withdraws effects, abandons nested tasks. |
| `tasks.status` | `(task) -> table` | Owner or self (`'0'` -> `task_not_owned`). Fields: `target`, `state` (`"running"\|"done"\|"canceled"\|"abandoned"`; queued/idle = `"running"`), `section` (live admitted only; `nil` while queued/ended), `blocked` (`"chat"\|"tool_call"\|"store"\|"tasks"\|"call"\|"queued"\|"inbox"`, live parked only), `ok` (`bool` once ended - `false` on `canceled`/`abandoned` - `nil` while running), `turns`, `tasks` (marked array of live direct child ids, `{}` when ended), `depth` (`1` from main), `note` (`nil` until set). |
| `tasks.ready` | `(task) -> bool` | Owner-only; `true` if ended/canceled (stays `true` after delivery) or holding undelivered `tasks.reply` (`false` once idle reply delivered). |
| `tasks.note` | `(text) -> nil` | Sets enclosing task's `status.note` (no-op on main `'0'`). |
| `tasks.pending` | `() -> { { task = id }, ... }` | Marked array of live owned tasks (running/queued/idle) in spawn order; refuses non-nil args. |
| `tasks.send` | `(task, text) -> bool` | Owner-only; queues in task inbox (wakes `receive`/`reply` or withdraws in-flight `models.loop` chat). `true` if live/queued, `false` once ended/canceled/closed. |
| `tasks.receive` | `() -> string` | Rejects any arg (even `nil`). Pops oldest inbox FIFO or parks (frees slot). Main chain + its `call`/`execute` read operator messages; tasks read owner's `tasks.send`. |
| `tasks.reply` | `([value]) -> string` | Task-only (works in task's `call`/`execute`; raises on main + its children). Publishes scalar (`nil`/none -> `""`, overwrites undelivered reply; snapshots `store` clock), then returns next inbox message or idles (frees slot). |
| `tasks.concurrency` | `([limit]) -> int` | Reads (no arg/`nil`) or sets positive whole-number cap (`< 2^64`; whole floats ok, `>= 2^64` raises), clamped to enclosing chain's live limit (root = `RunLimits.max_concurrency`, `8`); can raise back up; gates future admissions only. |

- **Scheduler, ownership, idle cap, `stalled`:** Deterministic dot-separated IDs (`0`, `0.0`, `0.1`; `call`, `execute`, and timeout timers share parent's child counter). Admitted tasks hold 1 slot at owner + every enclosing ancestor; parking on task waits/inbox frees the slot across ancestors; timer expiry reclaims unconditionally. Resuming chains admit first (FIFO), then queued fresh spawns admit **deepest-first** (FIFO tie-break). `task_not_owned` (`err.task`) distinguishes unowned vs unknown; `task_consumed` (`err.task`) fires on re-waiting delivered ended/idle tasks (canceled tasks always deliver `err.kind = "canceled"`, `err.code = "task_canceled"`, `err.task = id`); `tasks_live` (`err.tasks` comma-space-joined) fires when a chain ends normally with running/queued non-idle tasks (idle tasks are not leaks). Exceeding `max_idle_tasks` (`8` across run) closes the longest-idle other task owning no live task (else longest-idle other, abandoning its live children without `tasks_live`), keeping its reply and setting `done`/`ok = true`. `stalled` is run-fatal when nothing is ready/in-flight, main is not waiting on its inbox, and `>= 1` task waits on its inbox.

## 10. Built-In Packs & Host Defaults in `runvil-agent`

- **Host defaults:** `--model` (or Gateway's first model) binds **one model to all 5 roles**. Direct cloud mode (`--model <provider>/<model>` or `RUNVIL_MODEL` with no `--gateway-url`/`RUNVIL_GATEWAY_URL`, even if a local Gateway runs) synthesizes `context = 1_048_576`, `max_output = 65_536`, `thinking = Switchable` for `gemini/<model>` (and `google/<model>`), and `context = 200_000`, `thinking = Never` (`thinking: true` fails `requirements_unmet`) for all other direct providers. Uses default `RunLimits`, `max_tool_calls_in_flight = 10`, `has_user = false` (`runvil/user` unavailable). `--workdir <DIR>` mounts `DIR` at `/` for tool VFS (`std/*`, `bash/shell`); omitted uses empty in-memory tool VFS (separate from `store`).
- **All 4 built-in Packs (`std`, `web`, `urls`, `bash`):** Every tool sets `model_only_call = false` and returns **`ToolOutput::trusted(...)`** (no nonce envelope). Inside `models.loop`, `std`/`web`/`bash` convert errors into trusted text; in `tools.call`, hard errors raise `err.kind = "tool"`.

### `runvil/std` (`uses: [std]`) - 7 Tool-VFS Tools (`16 MiB` File/Write Cap; Unknown Keys Rejected Except `std/grep` `"-n": true|null`)

| Tool ID (Wire) | `changes_files` | Parameters (`*` required) & Behavior |
|---|---|---|
| `std/read` (`Read`) | `false` | `path*`, `offset?` (`1`; `0` = `1`; neg from end; pos past EOF errors), `limit?` (`>= 1`). `> 100,000` raw chars returns soft `ok = true` refusal notice with byte size (no content, even to `tools.call`); empty -> `"File is empty."`; extracts `.pdf` to Markdown; numbers multiples of 10; refuses dirs/special/binary. |
| `std/write` (`Write`) | `true` | `path*`, `contents*` (`<= 16 MiB`). Overwrites/creates file + parents; `"Wrote N byte(s)."`. |
| `std/replace` (`StrReplace`) | `true` | `path*`, `old_string*` (non-empty), `new_string*` (`!= old_string`), `replace_all?` (`false`). Strict UTF-8; `replace_all = false` needs 1 occurrence (overlapping matches like `"ana"` in `"banana"` refused); `replace_all = true` replaces `>= 1` non-overlapping left-to-right; result `<= 16 MiB`; `"Made N replacement(s)."`. |
| `std/rm` (`Delete`) | `true` | `path*`. Deletes file/symlink (target stays); fails if absent or directory. |
| `std/glob` (`Glob`) | `false` | `glob_pattern*` (`*` and whole-segment `**` only, `<= 1024B`), `target_directory?` (`"/"`). DFS sorted; skips `.git`; truncates at `15,000B`. |
| `std/grep` (`Grep`) | `false` | `pattern*` (Rust regex), `path?` (`"/"`), `glob?`, `output_mode?` (`"content"\|"files_with_matches"\|"count"`, def `"content"`), `-B?`, `-A?`, `-C?`, `-i?`, `type?` (`js,ts,py,rust,go,java,c,cpp,cs,rb,php,md,json,yaml,toml,html`), `head_limit?` (`>= 0`, `0` = all), `offset?` (`>= 0`, def `0`), `multiline?`, `literal?`. Caps `15,000B` output, `100,000` files, `1 GiB` read; ignores no `.gitignore` (skips `.git`, binary, symlinks below root, `> 16 MiB`, unreadable/control-char entries). |
| `std/dir` (`ListDir`) | `false` | `target_directory*`, `ignore_globs?` (`string[]`). BFS indented bullet tree; skips `.git`; caps `15,000B`. |

### `runvil/web` (`uses: [web]`, Pinned `b6ee439`), `runvil/urls` (`uses: [urls]`), and `runvil/bash` (`uses: [bash]`)

| Pack / Tool (Wire) | `changes_files` | Parameters (`*` required) & Behavior |
|---|---|---|
| `web/fetch` (`web_fetch`) | `false` | `url*`, `max_chars?` (`1..=40000`, def `40000`, clamped), `raw?` (`false`, skip readability); ignores unknown keys. Returns trusted `url:`/`truncated:`/`extraction: readability\|raw-html\|plain` + blank line + content; outbound `GET` sends caller query string verbatim while cleaning the post-redirect final URL (`clean_web_url`: strips `#fragment`, default `http:80`/`https:443` ports, empty root path -> `/`, and `utm_*`/tracking params while keeping other query params) for both the `url:` provenance header and relative-link resolution. Policy: `https`, ports `80`/`443`, `<= 2000` chars, no userinfo/IP literals, `5` redirects (no `https->http`), 31 blocked CIDRs + IPv6 `2000::/3`, `8 MiB` decompressed (flat `text/*` truncated; HTML/JSON/XML refused), `5s`/`20s` timeouts, links absolutized, whole-page `raw-html` fallback (stripping `<script>`/`<style>`) when readability is empty, `< 250` chars, or `< 3,000` chars and `< 20%` of the whole page (unless non-empty and whole page `> max_chars`). **Soft `ok = true` errors (even to `tools.call`):** blocked scheme (`http://`), DNS lookup, network/body-read, timeout, non-2xx HTTP, refused redirect, missing/bad content-type, unknown charset, oversized HTML/JSON/XML. **Hard `err.kind = "tool"`:** bad args, other URL/SSRF rejections (unparseable, `> 2000` chars, userinfo, port, IP literal, blocked/no-allowed resolved IP), panicked task. |
| `web/search` (`web_search`) | `false` | `query*` (`1..=400`, non-blank), `count?` (`1..=20`), `freshness?` (`pd\|pw\|pm\|py`), `country?` (`1..=128`, non-blank; 2 ASCII letters on direct Brave), `search_lang?` (`1..=128`, non-blank; `2..=3` ASCII letters on direct Brave), `safesearch?` (`off\|moderate\|strict`), `include_domains?`/`exclude_domains?` (`<= 20` bare hostnames `1..=128`, no `/`/ws/ctrl; valid multi-label ASCII domains on direct Brave); unknown keys rejected. Trusted JSON `{"query","results":[{"title","url","description","age"?,"site_name"?,"extra_snippets"?}]}` (`30s` timeout; `256 KiB` Gateway cap / `8 MiB` raw Brave cap with HTML/entity cleaning, `2,048`-char `description` cap, `3 x 600`-char `extra_snippets` cap, canonical URL deduplication before host caps, and `<= 2` results per `www.`-normalized host). Retries pre-stream transient `429`/`502`/`503`/`504` up to `2` times (`<= 10s` jittered sleep honoring `Retry-After`/`retry-after-ms`/`retryDelay`, advancing shared rate-limit cooldown on `429`/`503`, and failing fast when Brave `X-RateLimit-Remaining` monthly quota is `0` or body marks hard quota). Works via a Runvil Gateway (keyed or keyless loopback; unpaced unless `--search-rps` / `RUNVIL_SEARCH_RPS` is set) or directly via Brave Search in direct provider mode when `BRAVE_API_KEY` / `--brave-key` is set (default `1.0` req/s shared rate limit, overridable via `--search-rps` / `RUNVIL_SEARCH_RPS`); `--offline` and direct provider mode without a Brave key fail `web_search: the host offers no web search right now`. |
| `runvil/urls` prelude | *(0 tools)* | `uses: [urls]` installs read-only **`urls`** (RFC 3986; bad argument/option types, sequence holes, or unknown table keys raise `lua_runtime`): `urls.parse(s) -> { scheme?, username?, password?, host?, port? (0..=65535), path_absolute, segments, params? ({key,value?}[]), fragment? } \| (nil, err)`; `urls.serialize(tbl) -> str`; `urls.validate(s) -> true \| (false, err)`; `urls.is_public_web(s) -> true \| (false, reason)` (pure-syntax SSRF/internal-link guard: requires `<= 2048` chars, `http`/`https`, no userinfo, port omitted/`80`/`443`, multi-label public domain after unreserved percent-decoding, and rejects IPv4/IPv6/IPvFuture literals, WHATWG octal/hex/decimal/shorthand IPv4 forms, and reserved/internal TLDs `.localhost`, `.local`, `.internal`, `.arpa`, `.onion`, `.corp`, `.lan`, etc.); `urls.normalize(s) -> str \| (nil, err)` (keeps explicit ports); `urls.canonical(s) -> str \| (nil, err)` (lowercases scheme/host, resolves dot segments, strips `#fragment`, default `http:80`/`https:443` ports, and case-insensitive `utm_*` + 17 tracking params [`fbclid`, `gclid`, `srsltid`, `msclkid`, `yclid`, `igshid`, `igsh`, `gbraid`, `wbraid`, `twclid`, `ttclid`, `li_fat_id`, `_hsenc`, `_hsmi`, `mkt_tok`, `mc_cid`, `mc_eid`] + empty `&` segments, and normalizes empty `http`/`https` root path to `/`); `urls.dedup(list [, opts]) -> string[] \| (nil, err)` (fast single-pass Rust deduplication over a contiguous `string[]` sequence preserving first-seen order; `opts` bool `canonicalize` or `{ canonicalize = true, drop_invalid = false, public_only = false }`, where `false` deduplicates via lossless `urls.normalize` and `public_only = true` enforces `urls.is_public_web`); `urls.resolve(base, ref) -> str \| (nil, err)` (relative/absolute `ref` against hierarchical `base`, fragment stripped). |
| `bash/shell` (`Shell`) | `true` | `command*`, `working_directory?` (`"/"`; failed `cd` returns non-zero without running `command`), `block_until_ms?` (`>= 1`, def/max `30000` ms, clamped), `description?` (ignored); unknown keys rejected. Fresh in-process `bashkit` at `/` per call (built-ins only, no external bins/network; `cd`/vars reset; tool-VFS writes persist; modes `0o644`/`0o755`, run scripts via `bash script.sh`; no symlink create/readlink; VFS `/dev/` writes refused, `> /dev/null` works; `16 MiB` cap). Returns trusted ````"Exit code: <N>\n\nCommand output:\n\n```\n<stdout+stderr>\n```"```` (middle-cut `20,000` chars). **Non-zero exits return `ok = true` text**; timeouts/faults raise `err.kind = "tool"` to `tools.call`. |

## 11. Errors, Catchability, and Limits Reference

Caught Engine errors are Lua tables: `{ kind, code, message, ... }` (`message` = `"{file}:{line}: {prose}"` when located except `code == "internal"`; `tostring(err)` returns `message`, `..` coerces via `tostring`). Plain Lua errors (`error("msg")`, `error(tbl)`, OOM/stack overflow) pass through `pcall`/`xpcall` unchanged.

| `err.kind` | Extra Fields | Actionable `err.code` Tags |
|---|---|---|
| `lua` | *(none)* | `lua_runtime`, `lua_compile`, `lua_quota`, `call_depth_exceeded`, `substitution`, `args_invalid` (`execute`) |
| `store` | `reason` (`== code`), `path?`, `rule?`, `anchor?`/`count?` (int), `valid_up_to?` (int, `not_utf8`) | `not_found`, `not_a_directory`, `is_a_directory`, `directory_not_empty`, `invalid_path`, `invalid_range`, `anchor` |
| `tool` | *(none)* | `tool_invalid_arguments`, `tool_backend`, `tool_transport`, `tool_other` |
| `out_of_scope_tool` / `unbound_tool` / `model_only_tool` | `name` | same as `kind` |
| `tool_loop_exhausted` / `model_required` | *(none)* | same as `kind` |
| `model_failure` | *(none)* | Retryable: `rate_limited`, `overloaded`, `timeout`, `transport`, `server_error`, `malformed_response`. Other: `context_overflow` (`models.infer`/compaction), `quota_exhausted`, `refused`, `rejected`, `unavailable`, `invalid_parts` |
| `empty_model_reply` | `finish_reason?` | `empty_reply` |
| `context_exhausted` | `reason` (`"precheck"\|"provider"`) | `context_exhausted` |
| `tasks_live` | `tasks` (comma-space ids) | `tasks_live` |
| `task_not_owned` / `task_consumed` | `task` | same as `kind` |
| `canceled` | `task?` (`task_canceled`) | `task_canceled`, `canceled` |
| `internal` | *(none)* | `tool_schema_invalid`, `tool_sets_invalid`, `invalid_value`, `internal` (outside Lua: `frontmatter_invalid`, `structure_invalid`, `fence_invalid`, `unsupported_version`, `requirements_unmet`, `stalled`, `determinism`) |

- **3-tier HTTP `429` classification & pre-stream retries:** HTTP `429` classifies in 3 tiers: (1) hard/long-horizon quota markers (`insufficient_quota`, daily/monthly quota phrases, credit/billing hard limits, `limit: 0`, zero `quotaValue`) -> `quota_exhausted`; (2) short-horizon rate-limit signals (`Retry-After`/`retry-after-ms` `<= 300s` or `retryDelay` / per-second / per-minute / `rate_limit_*` phrases with body delay `<= 300s`) -> `rate_limited` (even when provider prose calls the bucket `"quota"`); (3) fallback `quota`/`billing`/`credit` words -> `quota_exhausted`, else `rate_limited`. Model/catalog clients (`DirectClient`, `GatewayClient`) automatically retry pre-stream `429` (`rate_limited`), `503`/`529`/overloaded `5xx` (`overloaded`), and `502`/`504` (`server_error`) up to `3` times (honoring `Retry-After`/`retry-after-ms`/`retryDelay` up to `65s`, failing fast above `65s`, else `1s, 2s, 4s` + jitter; retries apply only before streaming starts).
- **Catchability:** `pcall`/`xpcall` catch plain Lua errors, synchronous Engine callbacks (`prose` `substitution`, etc.), and suspending Engine errors. **Run-fatal (uncatchable everywhere):** run `canceled` (skips `xpcall` handler), `determinism`, `stalled`. **Uncatchable in-block (catchable by enclosing `call`/`execute`):** raw yields, post-block `jump` target errors, section-end `var` reassignment, non-scalar `return`, own-chain `tasks_live`. Re-raising a retained Engine error table preserves its `ErrorCode` across subsequent yields.

### Limits & Defaults

| Limit | Value | Scope |
|---|---|---|
| `max_tool_iterations` / ceiling | `24` (frontmatter `1..=1000`) / `1000` | Per `models.loop` (`RunLimits`) |
| `max_concurrency` / `max_idle_tasks` | `8` / `8` | Run-wide (`tasks.concurrency` adjusts per chain) |
| `lua_memory_bytes` / instruction limit | `64 MiB` / none (cancel poll every `10,000` instr) | Per section VM; `WalkBudget` = `mem/8` vals, `mem` bytes |
| `MAX_CALL_DEPTH` / `DEPTH_LIMIT` / `HELD_KEY_LIMIT` | `8` / `127` / `100,000` (fixed) | Call/task depth / JSON+`var`+AST+args+meta nesting / walk keys & `tools.offer` array |
| `json.decode*` / `markdown.parse` / `record.meta` / `store` path | `8 MiB` / `1 MiB` / `8 KiB` / `1,024B` (fixed) | Input / metadata / path caps |
| `GetDynamicTools` / `table.sort` / native prelude | `100` names, `256`-char / `256 KiB` regex, `200`-char desc / `< 2^31 - 1` / `255` args & returns | Discovery, sorting, native prelude caps |
| `max_tool_calls_in_flight` / HTTP client | `10` (Harness) / `120s` receive, `16 MiB` body, `3` model retries (`<= 65s`), `2` search retries (`<= 10s`) | Tool concurrency, HTTP limits & pre-stream backoff |

## 12. Canonical Prompt Templates & Common Pitfalls

### Template 1: `args:` Schema + `var` + `store.*` + `tasks.fanout` (Model-Free)

````markdown
---
name: batch_notes
description: Fan out items into isolated store files and combine them
runvil: 0
args:
  type: object
  properties:
    items:
      type: array
      items: { type: string }
      default: [alpha, beta]
---

## Prepare

```lua
var.prefix = "NOTE"
local results = tasks.fanout("Worker", args.items)
local out = {}
for i, r in ipairs(results) do
  out[#out + 1] = store.read("out/" .. i .. ".txt")
end
return table.concat(out, "\n")
```

### Worker

{{ var.prefix }}: {{ item }}

```lua
store.write("out/" .. sys.index .. ".txt", prose)
return prose
```
````

### Template 2: `models.infer` + `models.loop` + Static/Dynamic/Adhoc Tools + `urls` Prelude

````markdown
---
name: web_brief
title: Web Brief
description: Plan a query with a fast role and gather sources with tools
runvil: 0
max_tool_iterations: 12
uses: [web, urls]
models:
  default: { min_context: 32000 }
  fast: { min_context: 16000 }
args:
  type: object
  properties:
    topic: { type: string, description: Topic to brief }
  required: [topic]
annotations:
  readOnlyHint: true
  openWorldHint: true
---

## Plan

Write one concise search query for: {{ args.topic }}

```lua
var.query = models.infer(models.get("fast"), prose)
```

## Research

```lua
tools.offer("web/fetch")
tools.offer_dynamic("web/search")
local norm = tools.adhoc({
  name = "normalize_url",
  description = "Normalize a URL string",
  parameters = { url = { "string", "URL to normalize" } },
}, function(a)
  local clean, err = urls.normalize(a.url)
  return clean or ("invalid: " .. err)
end)
tools.offer(norm)
```

Investigate "{{ args.topic }}" starting from query "{{ var.query }}". Return a concise summary with sources.

```lua
messages:system("Be factual and concise.")
messages:user(prose)
models.loop()
return messages[#messages].content
```
````

### Template 3: `require` + `call` + `execute` + `jump` (Model-Free, Paired with `helper.md`)

````markdown
---
name: pipeline
description: Demonstrate require, call, execute, and jump
runvil: 0
prompts: [helper.md]
---

## Main

```lua
local lib = require("/Lib")
var.step = call("Step", { label = "ok" })
var.child = execute("helper.md", "world")
var.tagged = lib.tag(var.step .. ":" .. var.child)
jump("../Done")
```

### Step

```lua
return "step-" .. args.label
```

## Skipped

```lua
return "unreachable"
```

## Done

```lua
return var.tagged
```

## Lib

```lua
return {
  tag = function(s) return "[" .. s .. "]" end,
}
```
````

Companion `helper.md`:

````markdown
---
name: helper
description: Child prompt invoked via execute
runvil: 0
---

## Main

```lua
return "hello " .. (args.text or "")
```
````

### Template 4: `tasks.spawn` + `tasks.reply` + `tasks.send` + `tasks.join_any` + Adhoc Tool (Model-Free)

````markdown
---
name: worker_loop
description: Spawn a stateful worker task and call an adhoc tool
runvil: 0
---

## Coordinator

```lua
tools.adhoc({
  name = "double",
  description = "Double an integer",
  parameters = { n = "integer" },
}, function(a) return a.n * 2 end)

local h = tasks.spawn("Worker", { index = 1 })
local _, ok1, first = tasks.join_any({ h })
assert(ok1, tostring(first))
tasks.send(h, "stop")
local _, ok2, second = tasks.join_any({ h })
assert(ok2, tostring(second))
local val = tools.call("adhoc/double", { n = 21 })
return first .. "|" .. second .. "|" .. val
```

### Worker

```lua
tasks.note("ready")
local msg = tasks.reply("ping-" .. sys.index)
return "got:" .. msg
```
````

- **Structured output via `tools.adhoc` (`stop = true`) + `models.loop()` (idiomatic Runvil pattern):** Do **not** ask a model to emit a big JSON blob in its text reply and parse it with `json.decode`. Instead, define typed `tools.adhoc` tools with `stop = true` on exit tools and run `models.loop()`:
  - **Single-shot structured submission / mutually exclusive decisions:** Set `stop = true` on the submission or decision tools (`pass_test` vs `flag_finding`). `models.loop()` finishes in **1 model round**, returns the accepted scalar directly (`local out = models.loop()`), rejects conflicting multi-stop turns before any handler runs, and refuses plain-text replies automatically (zero post-loop `assert`s needed).
  - **Multi-item extraction:** Emit **one small tool call per item or record** (`record_finding`, `record_source`, `record_claim` with default `stop = false`) paired with a `finish` tool (`stop = true`). Sibling recording calls in `[record_claim, ..., finish]` execute before `finish` commits and stops; if an earlier sibling failed schema validation, `finish` is skipped so the model fixes it, and if `finish` checks domain floors (such as `searches < min_s`), returning `nil, "reason"` rejects without stopping so the model keeps working.
  - Reserve plain text replies (`models.infer` or `models.loop()` without `stop = true` tools) for freeform prose.

### Template 5: Structured Extraction via `tools.adhoc` (`stop = true`) + `models.loop()`

````markdown
---
name: extract_claims
description: Extract structured items incrementally via typed adhoc tools and stop cleanly
runvil: 0
---

## Extract

Read the input text, call `record_claim` once for each factual financial statement, and then call `finish`.

Input: {{ args.text }}

```lua
local claims = {}
tools.offer(tools.adhoc({
  name = "record_claim",
  description = "Record one financial statement extracted from the text",
  parameters = {
    quote = { "string", "Exact sentence from the input" },
    metric = { "string", "Financial metric referenced (e.g. revenue, debt)" },
  },
}, function(a)
  claims[#claims + 1] = { quote = a.quote, metric = a.metric }
  return "recorded #" .. #claims
end))
tools.offer(tools.adhoc({
  name = "finish",
  description = "End extraction once all claims are recorded",
  stop = true,
}, function()
  if #claims == 0 then
    return nil, "Record at least one claim via record_claim before finishing."
  end
  return "done"
end))

messages:user(prose)
models.loop()
var.claims = claims
return "extracted " .. #claims .. " claims"
```
````

### Common LLM Authoring Pitfalls

- **Fences & setext:** Exact col-0 ```` ```lua ```` / ```` ``` ```` (no spaces, no `Lua`); put a blank line before `---`/`===` or CommonMark creates a setext H2/H1 heading.
- **`prose` & fresh VMs:** `prose` holds only pending text immediately above that block (dropped if unread); Lua locals/globals reset each section entry (use `var` or `store`).
- **Walks & `require` libraries:** Parent walks skip `###` children, but an entered `###` child falls through to sibling `###` sections unless it `return`s; place top-level `require` libraries that return tables after a `return` or under `###`.
- **Store vs tool VFS & parallel writes:** `store.*` is isolated in memory (new empty `store` per `execute`), separate from `--workdir`/`std/*`/`bash/shell`; parallel arms writing overlapping `store` paths (or a sibling `store.glob` matching a written path or ancestor) trigger uncatchable `determinism` errors - write `out/{{ sys.index }}.txt` and read after join.
- **Always capture `tasks.fanout` results and check `r.exhausted`:** `local results = tasks.fanout(...)` returns an array of `{ ok, text, item, exhausted }` records (`tostring(r) == r.text`). When an arm exhausts `max_tool_iterations`, `tasks.fanout` does NOT raise - it returns `{ ok = false, exhausted = true, text = "## <item>\n\nUNKNOWN\n\n(section incomplete: tool loop exhausted)", item = ... }` so siblings keep running. Never discard `tasks.fanout`'s return value and blindly call `store.read` on per-arm files that an exhausted arm never wrote; return scalar/JSON payloads via `return` and branch on `if r.exhausted then ... else ... end`.
- **Structured data vs prose & tools:** Prefer typed `tools.adhoc` tools inside `models.loop()` (setting `stop = true` on single-shot decision or `finish` tools and returning `nil, "reason"` to reject premature completion) over asking the model for raw JSON + `json.decode`; Engine validates `parameters` JSON Schema automatically, rejects conflicting/misordered `stop = true` batches before handlers run, and blocks plain-text exits whenever a `stop = true` tool is offered. Call `tools.offer*` before round 1 of `models.loop()`; `models.infer`/`loop`/`compact` and 3-arg `tasks.fanout` take a model handle (not a role string); `models.infer` raises `model_failure` (`context_overflow`), not `context_exhausted`.
- **`runvil-agent` quirks & `replay`-only testing:** Always test mid-pipeline section edits via `runvil-agent replay <RUN_ID> <PROMPT_FILE> --until-before <Section>` (copying the SQLite journal if needed) - never build standalone harness `.md` prompts that slice or mock `var`/`store`. `--model` binds one model to all 5 roles; direct cloud mode exposes `thinking = Switchable` (`context = 1_048_576`, `max_output = 65_536`) on `gemini/<model>` and `thinking = Never` (`context = 200_000`) on other direct providers; `web/search` works via a Runvil Gateway (keyed or loopback) or directly via Brave Search when `BRAVE_API_KEY` / `--brave-key` is set (`--offline` disables it); `urls` global needs `uses: [urls]`; `web/fetch` blocked-scheme/network/HTTP failures, `std/read` >100k-char refusals, and `bash/shell` non-zero exits return `ok = true` text.

## 13. Prompt Style Guide

- **Styled comments via `---`, never `<!-- -->`:** Write section commentary as ordinary formatted Markdown (italics, bold, bullets, blockquotes; avoid code fences inside comments) above a blank-line-separated `---` thematic break. The thematic break clears pending `prose` so comments render cleanly for readers and cost zero model tokens.
- **Write comments for rationale, never code narration:** Do not narrate what the Lua or prompt is obviously doing. Open with one broad-strokes sentence on the stage's purpose, followed by one or two sentences explaining *why* it is built that way - a novel design choice, an empirical tradeoff, or a failure mode it prevents. Never name files, Lua symbols, variables, or section names in comments unless doing so carries non-obvious signal a reader could not get from reading the prompt itself.
- **Omit step, phase, and list-count numbers:** Never write ordinal labels like "Step 1", "Step 2", "Phase 1", "Phase 2", or hardcoded list bounds like "items 1 through 8" in headings, prose, section comments, or Lua comments. Refer to sections and passes by their semantic names (such as **Discovery** or **Gate**) and say "in order from top to bottom" so inserting, splitting, or reordering stages or list items never leaves stale numbers behind.
- **Keep domain text in Markdown, not Lua:** Place category lists, taxonomies, rubrics, and track descriptions in child Markdown subsections (`### Categories`, `### Options`) and read them in Lua via `prompt.section("Categories", "list").items` or `prompt.section("Categories")` rather than hardcoding domain strings in Lua tables.
- **Light on Lua, heavy on prose:** Target <= 15-20% Lua lines as the ideal to strive for (even when multi-stage pipelines with typed schemas, declarative parsers, and provenance guards realistically run higher). Explain tool parameters and behavioral rules in prose and use compact short-form `tools.adhoc` parameter maps unless `enum` or nested JSON Schema validation is needed.
- **Wrap Lua lines at <= 100 columns at semantic stops:** Never force a horizontal scrollbar in rendered code panes (keep a ~10% right-hand buffer inside ~115-column boxes by keeping Lua lines at or below 96-100 characters). Break lines at natural semantic boundaries in weighted order: (1) function arguments and table fields onto indented lines, (2) logical operators (`and`/`or`) and concatenation (`..`), (3) long strings split with `..` or moved into Markdown prose.
- **Keep shared static prefixes up front for KV prefix caching (especially in `tasks.fanout`):** Place all invariant instructions, rubrics, reference indexes, and shared documents (`evidence.md`, baseline summaries) at the very top of the prompt (or in a leading `messages:system(...)`), and place per-arm variables (`{{ sys.index }}`, `{{ item }}`, per-arm budgets, extra focus) at the end of `messages:user(...)`. Never lead a fanout worker prompt with `Worker #{{ sys.index }}` - a single differing token on line 1 invalidates the entire prefix cache across every parallel arm (`runvil-providers` automatically handles Gemini turn-boundary checkpoints and Anthropic `cache_control` breakpoints once prefixes reach 4,096 bytes).
- **Separate `messages:system(...)` from `messages:user(...)` without putting prose in Lua:** Put standing stage rules, persona, and anti-injection guardrails into `messages:system(...)` (pinned across compaction and higher-privilege than user/tool data) and put variable subject data into `messages:user(...)`. Never hardcode multi-line prompt prose inside Lua strings: normally place the system rules in a Markdown prose block above the section's setup `lua` fence (`messages:system(prose)`), followed by the variable payload prose block above the loop fence (`messages:user(prose)`); when two or more sections share one system prompt, place it in a child Markdown subsection and load it via `messages:system(prompt.section("System"))`.
- **Structured output & URL hygiene:** Record structured items via typed `tools.adhoc` calls inside `models.loop()` and mark single-shot or `finish` tools with `stop = true`. Canonicalize and scrub external citations with `urls.canonical`, `urls.is_public_web`, and `urls.dedup(..., { canonicalize = true, public_only = true })`.
- **Downward fork-join-jump flow:** When a section forks parallel work via `tasks.spawn`, place every spawned branch section (and any shared helper section they call) strictly below the forking section in the file; after `tasks.join(...)` converges all branches, `jump` directly to the first section below the end of those branch subtrees so control flow reads monotonically top-to-bottom.
- **Branch in Lua, never in prose:** Never ask a model "When `flag` is true do X, when false do Y" or "Reply OMIT if condition holds" when Lua already knows the flag or count. Let Lua select the relevant Markdown child section, build only the active tool parameters, and filter out skipped fanout items before calling the model.



