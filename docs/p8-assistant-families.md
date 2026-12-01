# P8 Assistant tool families: project, schedule, git

The Assistant's `project_*`, `schedule*` and `git_*` tools on `/api/assistant-mcp`, with every write behind the approval broker (`assistant/approval_broker.rs`). Reference: TypeScript pin `b22b8718` (`assistant-mcp/assistant-tool-family.ts`, `assistant-route-call.ts`, `assistant-project-*.ts`, `assistant-schedule-*.ts`, `assistant-git-*.ts`, `project-folder-refusal.ts`, `assistant/assistant-private-paths.ts`).

Batches (each verified before the next): **1 shared infrastructure + project family**, 2 schedule family, 3 git family.

## Shared infrastructure

- **`assistant/route_call.rs`** — the confined in-process route caller every family reaches PPM's routes through. A family declares `Rule { method, path template, query keys }` (`:name` = exactly one segment, never a pattern). A call is refused with `route_not_allowed` (403) before any router sees it for: a method or template not listed, a path a router could read differently (dot segments, `%2e`, an encoded `/` or `\`, double encoding `%252F`, an empty segment, a trailing `/`, raw `"<>` `` ` `` `{}`, a second `?`, a path over 4096 characters), a query key the rule does not name or one given twice, a control character in a value, a body on a GET/DELETE, a body that is not a JSON object, a body over 1 MiB. A project route names its project with `:project`, which must be a registered project's exact name (404 `project_not_found`). A rule that cannot be enforced as written is dropped when the caller is built: a project rule may reach only `git/…`, one chat session's marks and change review, and the tag list; a project-list rule only the list, one project and its colour. **Stricter than the reference:** a family may name only `/api/projects`, `/api/project` and `/api/schedules` (the reference fences only the routers it mounts; this build's router also holds the file routes).
- **`assistant/private_paths.rs`** — `folder_refusal(abs)` (a whole drive, a folder holding home, PPM's own folder / `~/.cloudflared` / snapshot folders, the home's application-state area `.*`/`Library`, then the private roots: credential stores, relocated stores via `CLAUDE_CONFIG_DIR`/`CODEX_HOME`/`XDG_CONFIG_HOME`/`GNUPGHOME`, `/proc`, `/sys`, `/dev`, each in its configured and its real spelling). **Stricter than the reference:** a link is also judged by where it points (`…/link is a link, and …`), since the project would then hold that store.
- **`assistant/card_summary.rs`** — `fact` (cut at 200 UTF-16 units) and `exact_fact` (whole): a card shows a path, a name or an address whole.
- **`assistant/project_scope.rs`** — a registered project by its exact name; the Assistant's own project and a path used as a name are refused with the reference's wording.
- Tool definitions are the reference's, generated from the pin (`project-tools.json`, `project-add-tool.json`); `tools/list` keeps the reference's order.

## Project family (`assistant/project_tools.rs`)

`project_add`, `project_update`, `project_remove`: read the list through the route → check → (manager busy?) → **ask** → read the list again (the answer can come much later: renamed, moved, removed, a name or folder taken → nothing is changed) → call the route. `project_add` registers through the same handler as `POST /api/projects` (the reference calls the service directly and announces `projects:changed`). Folder rules apply to an add and to a move: refused before anyone is asked. Cards show the folder whole.

- **Unattended turns**: every write asks through the broker, which refuses a PPM-started (`watch`) turn without a card; no write path skips `ctx.ask`.
- **Full mode**: a user-started turn runs them with no card, the eleventh action of a turn asks. The project tools have no extra hard limit (the reference's table has none for them either: a private folder never reaches a card because the folder rules refuse it first).
- `POST /api/projects` now answers the reference's reserved-name messages (`"__assistant__" is reserved for the PPM Assistant`, `"reorder" is reserved by PPM's project routes; choose another name`), as `PATCH` already did; the paired contract found the difference.

## Verifying

```
CARGO_TARGET_DIR=<own dir> scripts/locked-cargo.sh test
CARGO_TARGET_DIR=<own dir> scripts/locked-cargo.sh build <dir>
PORT_RUST=8343 PORT_REFERENCE=8345 PPM_RS_BINARY=<dir>/ppm-server tests/contracts/run-on-private-ports.sh p8-assistant-tools-projects
```

`p8-assistant-tools-projects` drives the real Claude CLI against the fake Anthropic API only (`ASSISTANT: tool <name> <json>` / `seq [[name,input],…]` in `tests/e2e/fixtures/bash-script-anthropic-api.ts`; shared kit `tests/contracts/p8-assistant-tools-lib.mjs`) and compares 53 steps with the reference: allow, deny, stopped, a project or name that moved while the card waited, 50+ refusals that ask nobody (path confinement, private data, names), Full mode and its per-turn cap. Mutations checked with Edit only: removing the ask from `project_remove`, removing the stale re-read of `project_update` (contract: 6 steps differ), blanking the private-root check, letting `..` through the route caller (unit tests fail).

## Open dependencies

- An unattended (`watch`) turn cannot be started end to end until the Assistant wake queue is installed (main's lifecycle wiring); it is covered by the broker's own unit tests and by the fact that every tool asks through the broker.
- The paired contract cannot make a manager chat run a turn, so "the manager chat is running" is covered by reading the code path only.
