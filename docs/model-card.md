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

Check and run offline. `--check` requires `runvil: 0` in the entry prompt and every prompt linked through `prompts:`.

```sh
runvil hello.md --input Ada --check --error-format json
runvil hello.md --input Ada --offline
```

This prints `Hello, Ada!`. Lua locals reset each section. `var` carries the name into `Greet`, where `prose` reads the preceding Markdown.

For JSON objects, use `--input` or `--input-file data.json`.

## Find the right reference

- Start with `runvil doc engine/language`. Combine topics with `runvil doc engine/models engine/messages`.
- Use `engine/tasks` for `tasks.fanout`, `urls` for `urls.parse`, and `std/read` for a single tool.
- `runvil doc cli` covers setup and debugging. Use `runvil <command> --help` for flags.
- `runvil auth set <PROVIDER> --verify` checks the key before saving. Supply `--url <URL>` to test a specific endpoint. Canceling an OpenRouter login with Ctrl+C exits with code `4`.

## Debug a recorded run

If `run.paused_at_seq` is 7 in the inspection JSON, use `--at 7` to see records 0 through 6.

```sh
runvil hello.md --input Ada --offline --journal runs.db --stop-after Prepare
runvil inspect 1 --journal runs.db --at 7 --store --events --effects --json
# Edit Greet. Replay reuses Prepare and its input.
runvil replay 1 --journal runs.db --offline --until-before Greet
```

---

