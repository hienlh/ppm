# Basic routes: P1-P7 gaps closed with paired fixtures

Branch `p1-p7-basic-routes`, started from `7a4f695`. Owner list: PLAN.md "P1-P7 gaps" (98 pairs) plus the 14 "Mounted methods returning 405" rows assigned to Basic routes (cb30959). Six Clawbot pairs and `PUT /api/settings/clawbot` belong to P8 Telegram; account credential pairs belong to P10.

Every row names the suite that exercises the route against the pinned TypeScript server (`b22b8718`) and ppm-rs in one private namespace (ports 8383 Rust / 8385 TS, scratch `PPM_HOME` and `PPM_RS_HOME`), through `tests/contracts/run-on-private-ports.sh <suite>`. Suites compare status, content type and body after normalising generated values, and the files each server leaves behind.

## Run record

| Item | Value |
|---|---|
| Web build (copied, read-only, git-excluded `dist/web`) | tree sha256 `23b6fdbe513b01961a934836005bec6bd835ee8e8e8eae6c8560df8de92a34cf`, from the main checkout's build |
| Runner | `tests/contracts/run-on-private-ports.sh`, `PORT_RUST=8383 PORT_REFERENCE=8385`, `CARGO_TARGET_DIR=~/.cache/ppm-rs-basic-routes-target`, binary copied by `scripts/locked-cargo.sh build ~/.cache/ppm-rs-basic-routes-fixture` |
| Isolation | `bwrap --unshare-all --clearenv --die-with-parent` inside `systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0`; only the scratch directory is writable |
| Before each build | `/home` unallocated >= 10 GiB, `/tmp` free >= 4 GiB, netconsole loaded, `freeze-watch` active (all checked by `locked-cargo.sh`) |

## Batches

| Batch | Suite (sha256) | Binary (sha256) | Result |
|---|---|---|---|
| 1. Projects | `basic-projects.mjs` `01ef2e74ba78` | `8fddb786f983` | 95 pass, 0 fail |
| 2. Tags and chat metadata | `basic-sessions.mjs` `dff8c874f02c` | `8fddb786f983` | 142 pass, 0 fail |
| 3. Chat models, prewarm, debug, account, cancel, side question, images, uploads | `basic-chat.mjs` `b07b25d7abeb` | `8fddb786f983` | 224 pass, 0 fail |
| 3. Tasks, pre-compact messages, context usage | `basic-chat-reads.mjs` `6186f3e62c78` | `8fddb786f983` | 45 pass, 0 fail |
| 3. Turns, turn, export.md, turn-window | `basic-turns.mjs` `6f971f825c3e` | `8fddb786f983` | 89 pass, 0 fail |
| 3. Chat status, global running | `basic-chat-status.mjs` `be925c7072aa` | `8fddb786f983` | 42 pass, 0 fail |
| 3. Chat search | `basic-chat-search.mjs` `1f7f49b724fd` | `8fddb786f983` | 45 pass, 0 fail |
| 3. Chat fork | `basic-chat-fork.mjs` `0f04f967b6fe` | `8fddb786f983` | 26 pass, 0 fail |
| 3. Headless send (POST messages) | `basic-chat-send.mjs` `204499151f89` | `8fddb786f983` | 44 pass, 0 fail |
| 3. File changes (7 routes) | `basic-file-changes.mjs` `f6ab5e1543e1` | `8fddb786f983` | 90 pass, 0 fail |
| 4. Approval rules | `basic-approvals.mjs` `2745d1285e0d` | `8fddb786f983` | 57 pass, 0 fail |
| 4. Device name, theme, themes, keybindings | `basic-settings-appearance.mjs` `bfee1b9d0da8` | `8fddb786f983` | 239 pass, 0 fail |
| 4. Proxy, auth password, design, AI providers | `basic-settings-access.mjs` `a0b0bd437d7a` | `8fddb786f983` | 200 pass, 0 fail |
| 4. Session trace, config key | `basic-settings-config.mjs` `0bae055c06ed` | `8fddb786f983` | 192 pass, 0 fail |
| 4. MCP server settings | `basic-settings-mcp.mjs` `3ad851f52f65` | `8fddb786f983` | 149 pass, 0 fail |
| 5. Tab-tools MCP, CORS preflight | `basic-tab-tools.mjs` `00bc25c2eaa4` | `8fddb786f983` | 41 pass, 0 fail |
| 5. MCP sign-in flows | `basic-mcp-auth.mjs` `d3bad8f7d22f` | `8fddb786f983` | 57 pass, 0 fail |
| 6. Process details, kill, signal | `basic-system-procs.mjs` `c282792fa9e8` | `8fddb786f983` | 82 pass, 0 fail |
| 6. Event loop, resources, hardware, host, app icon, services | `basic-system-info.mjs` `e76edab54a4f` | `8fddb786f983` | 92 pass, 0 fail |
| Sweep: every listed 501/405 pair is mounted | `basic-coverage-sweep.mjs` `bf79ec87ef3a` | `8fddb786f983` | 110 pairs, none 501/405 |

All 20 suites above (the sweep is one of them; the batch rows are grouped by route family) were re-run in one sequence on the final binary of the standalone branch (`8fddb786f983...`, source head `9d6a855`, tree `be27ad24ea51...`) with `basic-lib.mjs` `3c4f5dc5f7de` and `run-p1.sh` `bf87ee0ae1ff`, after the global CORS layer landed, because that layer touches every response. 0 failures.

### Integrated on main `e4aed596`

Branch `p1-p7-basic-integrated`, head `9c15a83b`: the six commits `ad24d247`..`8c3bac53` that main did not have, picked on top of main. Conflicts were in `run-p1.sh` (main's `$PPM_TS_PORT` and suite list kept, `basic-system-info`'s fake host tools and `basic-mcp-auth` added), `ppm-server/src/main.rs` (design-mcp, db-tools-mcp and `design_share::protect_shell` kept, tab-tools-mcp, the mcp-auth callback and the CORS wrap added) and `docs/deviations.md` (both sides' rows kept). One change beyond the merge: the CORS layer leaves `/s` and `/s/*` alone, because the reference mounts the design share pages ahead of its CORS layer (they set their own headers and answer OPTIONS themselves).

Binary `8111e518cb1e...` (sha256 `8111e518cb1eb8c991235c68eaf36096c9a9e947f152420dd774319a872c1a97`), tree `d3985b346a91...`, built with `CARGO_TARGET_DIR=~/.cache/ppm-rs-basic-integrate-target`. All 20 suites: 0 failures, counts as in the table (approvals 57, chat-fork 26, chat 224, chat-reads 45, chat-search 45, chat-send 44, chat-status 42, sweep 1 check over 110 pairs, file-changes 90, mcp-auth 57, projects 95, sessions 142, settings-access 200, settings-appearance 239, settings-config 192, settings-mcp 149, system-info 92, system-procs 82, tab-tools 41, turns 89). `basic-chat.mjs` is main's copy (`c5048a1d8e38`), the rest are unchanged. Main's design-share suites on the same binary: p9-guest 6, p9-preview 20, p9-comments 168, p9-comments-notify 14 paired checks (own runner), all green; p9-route-coverage prints the same ts/rs statuses.

Still open and explicit: a valid file-changes request that needs the reference's line diff (a kept "before" copy, a path inside a git repository, an Undo journal, a turn list or revert for a session with a transcript) answers 501 on ppm-rs.

## What is not paired

- 31 account credential pairs (P10), 6 Clawbot pairs and `PUT /api/settings/clawbot` (P8), `PUT /api/settings/query-audit` and `DELETE /api/settings/query-audit/logs` (P9): still 501, by assignment.
- The file-changes routes are paired only where the reference answers "no change" (no "before" copy kept, no git repository above the file). A compared file, a kept "before" copy, an Undo journal, or a session with a transcript answers 501 here, never a guess. See the file-changes row in `deviations.md`.
- `tab-tools-mcp` is paired as seen without a chat's capability token; the token path is not implemented.
- Services are paired through fake `systemctl` and `journalctl` only; real systemd, launchd and Windows are untested.

Every other deviation found is in `docs/deviations.md`.

### Batch 1 pairs

| Method | Route | Fixture cases |
|---|---|---|
| PATCH | `/api/projects/:name` | rename, trim, blank name, reserved names, duplicate name/path, missing folder, move with dotted path, move+rename, refused rename leaves path, unknown project, invalid JSON, workspace after rename |
| DELETE | `/api/projects/:name` | by name, by absolute path, unknown, twice, login required, avatar file removed when unreferenced |
| PATCH | `/api/projects/:name/color` | set, clear with null and empty string, unknown project, invalid JSON, no content type, list shows colour |
| GET, POST, DELETE | `/api/projects/:name/image` | before upload, upload, bytes + cache headers, shared file between projects, replace, delete, not multipart, missing file, text part, 2,000,001 bytes, 2,000,000 bytes, unknown project |
| GET | `/api/projects/last-clone-dir` | empty, raw target after clone, `~` kept |
| PATCH | `/api/projects/reorder` | order, unknown and duplicate names, empty, not an array, missing field, invalid JSON, login |
| GET | `/api/projects/suggest-dirs` | nested repos, skip list, hidden, symlink, depth limit, `q` by name and path, repo root, missing folder, file, five-minute cache, default home |

Also covered: the `projects:changed` push on `/ws/global` after a write; project list now carries `color`.

### Batch 2 pairs

| Method | Route | Fixture cases |
|---|---|---|
| POST | `/api/project/:name/tags` | trim, duplicate, missing/blank/non-string name and colour, invalid JSON, unknown project, login |
| PATCH | `/api/project/:name/tags/default-tag` | set, clear with null, other project's tag, unknown, invalid JSON (500, as the reference) |
| POST | `/api/project/:name/tags/reset` | restores the four defaults, keeps others |
| PATCH, DELETE | `/api/project/:name/tags/:id` | edit each field, duplicate name, foreign project (403), unknown (404), delete untags chats and clears the default |
| PATCH, DELETE, PUT, POST | `/chat/sessions/:id`, `/pin`, `/archive`, `/read`, `/unread`, `/tag`, `/bulk-tag` | accepted bodies, wrong types, invalid JSON, unknown ids and projects |
| GET | `/chat/sessions/unread`, `/chat/sessions/running` | empty, after marks, a turn in flight on both servers |
| POST | `/api/chat/sessions/read` | many ids, non-strings, not a list, login |
| DELETE | `/chat/sessions/:id` | side tables and conversation file removed, `stopRunning=1` on a live turn (409 without it) |
| DELETE | `/chat/sessions?olderThanDays=N` | bad days, too young, pinned kept, old chat swept (aged by its conversation file) |

Fixture notes: the reference lists chats its first page missed out of a scan cached for 60 s, so the fixture waits a minute before list-after-delete and the sweep; the CLI writes a last line to its file as a turn winds down, so the fixture ages the file three seconds after the turn. Both servers share one Claude config folder, so each gets its own project folder.
