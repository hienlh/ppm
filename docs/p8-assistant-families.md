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

## Schedule family (`assistant/schedule_tools.rs`, `assistant/family.rs`)

`schedules_list`, `schedule_get`, `schedule_save` (create or edit), `schedule_delete`, `schedule_run_now` through a confined caller whose only routes are `/api/schedules…` (`SCHEDULE_ROUTES`). Reads never ask and show every schedule (`project` is null when its folder is no registered project); every write asks, with the reference's card (whole prompt, cron with next three runs and zone, mode, bypass warning, timeout/turn limits, run count on delete), then reads the schedule again and stops with `stale` when anything a person decides moved while the card waited (`unchanged_since`: the scheduler's own `updated_at`/`last_run_at` writes are not an edit). A schedule is changed only when its folder **is** a registered project (equality of real paths, never a folder inside one); chat schedules (`kind: "session"`) are never created, changed or run here (delete is allowed).

- **Unattended turns / hard limits**: every write goes through `Ctx::approve` → the broker (a `watch` turn is refused without a card; Full mode, the cap of 10 per turn and 30 per hour apply). The reference has no extra hard limit for schedule tools.
- **Deliberate differences from the reference** (each stricter, none looser):
  - `schedule_propose_script` is not offered (the script-proposal library is not ported), and a script schedule can only be paused or renamed through `schedule_save`; turning it on, moving it, changing its cron or mode, and `schedule_run_now` on it are refused before anyone is asked. The reference shows the stored script on a card only PPM itself may allow (`reviewInPpm`); this build has no such card flag yet, so it would be allowable from Telegram.
  - A pause always asks. The reference pauses without a card in a turn that has read nothing untrusted (`isCleanTurn`); this build has no untrusted-turn tracking.
  - The wording of a cron parser's complaint is the parser's (croner there, the `cron` crate here); both refuse before any card.

## Git family (`assistant/git_tools.rs`, `git_remote_tools.rs`, `git_history_tools.rs`, `git_cards.rs`, `git_support.rs`)

Twelve tools: reads `git_status`, `git_log`, `git_diff`, `git_branches`; writes `git_stage`, `git_discard`, `git_undo`, `git_commit`, `git_sync` (fetch/pull/push), `git_branch`, `git_stash`, `git_history` (merge, cherry-pick, revert, tag, abort, continue). Each answers from PPM's own git routes through a confined caller (`GIT_ROUTES`: 33 literal rules, `repo` the only query key a write may carry; no rebase, worktree, block-level staging, tag pushing, blame or commit-message routes), so a discard keeps its Undo journal, a commit its message draft, and `git:changed` goes out as for a click.

- **Path confinement**: the repository is resolved only from `GET /git/repos` of the project folder: the folder itself when it is a repository (no `repo` query, same URLs as the UI), the one named by `repo` only if discovery lists it (sent as discovery's absolute path), the only one below the folder, never a guess among several. `../x`, an absolute path, another project's repository and an unregistered repository are refused with the listed ones. `files` must be paths `git_status` lists for that action; a path outside the list never reaches a route.
- **Private data**: answers keep listed fields only (no author e-mail, no remote URL); every route error passes through `hide_remote_urls`, so a token in a remote URL never reaches the provider.
- **Matching approvals**: a card names the exact state (branch, commit, files, staged index signature, push target, hooks that would run, commits a merge/pick/revert brings). After the answer the state is read again; a moved branch/commit/index/operation/push target or merge source → `stale`, nothing runs. Exactly one write route is called.
- **Hard limits**: `git_sync push` asks even in Full mode (`always_ask`: a push sends commits off this machine); everything else follows Full mode and its cap. Unattended (`watch`) turns are refused any card by the broker, so no git write runs unattended.
- **Deliberate differences**: none known; the pinned reference matched step for step on every scripted flow below.

## Verifying

```
CARGO_TARGET_DIR=<own dir> scripts/locked-cargo.sh test
CARGO_TARGET_DIR=<own dir> scripts/locked-cargo.sh build <dir>
PORT_RUST=8343 PORT_REFERENCE=8345 PPM_RS_BINARY=<dir>/ppm-server tests/contracts/run-on-private-ports.sh p8-assistant-tools-projects
```

`p8-assistant-tools-projects` drives the real Claude CLI against the fake Anthropic API only (`ASSISTANT: tool <name> <json>` / `seq [[name,input],…]` in `tests/e2e/fixtures/bash-script-anthropic-api.ts`; shared kit `tests/contracts/p8-assistant-tools-lib.mjs`) and compares 53 steps with the reference: allow, deny, stopped, a project or name that moved while the card waited, 50+ refusals that ask nobody (path confinement, private data, names), Full mode and its per-turn cap. `p8-assistant-tools-schedules` does the same for the schedule tools (53 steps: create with and without options, deny, stopped, a long prompt shown whole, 30+ refusals that ask nobody, schedules in an unregistered folder or a folder inside a project, edits one field at a time, a schedule edited while the card waited, delete, run now, Full mode and its cap). Its mutations (Edit only): removing the delete approval (the contract stops at once), removing the edit's stale re-read (3 steps differ). The kit normalises wall-clock seconds, ISO times and ICU's `Asia/Saigon` for `Asia/Ho_Chi_Minh`. Mutations checked with Edit only for the project suite: removing the ask from `project_remove`, removing the stale re-read of `project_update` (contract: 6 steps differ), blanking the private-root check, letting `..` through the route caller (unit tests fail).

## Open dependencies

- An unattended (`watch`) turn cannot be started end to end until the Assistant wake queue is installed (main's lifecycle wiring); it is covered by the broker's own unit tests and by the fact that every tool asks through the broker.
- The paired contract cannot make a manager chat run a turn, so "the manager chat is running" is covered by reading the code path only.
