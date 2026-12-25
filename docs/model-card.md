# Operating `runvil` (Model Entry Card)

Save as `hello.md`.

````markdown
---
name: hello
description: Greet the caller
runvil: 0
---

## Prepare

```lua
var.name = args.text or "world"
```

## Greet

Hello, {{ var.name }}!

```lua
return prose
```
````

```sh
runvil hello.md --input Ada --check --error-format json
runvil hello.md --input Ada --offline
```

This prints `Hello, Ada!`. `var` survives section changes. Every linked prompt needs `runvil: 0`.

Use `runvil models` for IDs and `--model endpoint/model` for direct calls. Gateway is optional. Check `runvil doc engine/models` or `runvil://docs/engine/models` before requesting Lua `effort` or `thinking_budget`. Support depends on Core and the deployment. `max_tokens` caps generation per call.

Record and inspect with the returned ID:

```sh
runvil hello.md --input Ada --offline --journal runs.db --stop-after Prepare
runvil inspect 1 --journal runs.db --manifest --rounds --json
runvil continue 1 --journal runs.db --offline
```

Use `--at N` with `run.paused_at_seq` to exclude cleanup. `--details --json` shows requested and resolved settings when recorded. Protect journals. Follow child IDs. `--offline` still permits tools and writes. See `runvil doc cli` for replay and `runvil doc engine/language` for syntax.

---

