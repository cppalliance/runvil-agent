# Operating `runvil` (Model Entry Card)

Core commands:
- Static check (offline, instant): `runvil <PROMPT_FILE> --check --error-format json`
- Manage API keys, endpoints, and roles: `runvil login` (or `runvil models`, `runvil models role`, `runvil auth status`)
- Start MCP daemon / bridge / OS service: `runvil service install` (HTTP at `http://127.0.0.1:8190/mcp`), `runvil serve`, or `runvil mcp` (`stdio` bridge)
- Run with journal + breakpoint: `runvil <PROMPT_FILE> --journal .runvil/journal.db --stop-after <Section> --dump-store ./snap`
- Inspect recorded run: `runvil inspect <RUN_ID> --effects --events --json`
- Replay earlier stages from SQLite: `runvil replay <RUN_ID> --until-before <Section>`
- Read CLI, language, Pack, and tool docs: `runvil doc <scope> [scope ...]` (for example `runvil doc cli`, `runvil doc all`, `runvil doc engine/language engine/models urls`, or `runvil doc std/read`)

---

