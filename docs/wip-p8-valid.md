# WIP: P8 Valid-Request Audit (`p8-valid-requests`)

- **Branch / worktree**: `p8-valid-requests` at `/home/thawngho/Projects/ppm-rs-p8-valid` (branched from `main@de39cdab`)
- **Dedicated cache / ports**: `CARGO_TARGET_DIR=/home/thawngho/.cache/ppm-rs-p8-valid-target`, binary dir `/home/thawngho/.cache/ppm-rs-p8-valid-bin`, ports **8433 (TS)** / **8435 (Rust)** (`PORT_REFERENCE=8433 PORT_RUST=8435`)
- **Reviewer / CC**: Reviewer A (`01a22a8d-87ed-7511-90cf-baa65ca697e6`), CC Manager (`14fd2d2e-ef48-4049-9aed-20b6a4c49caf`)
- **Paused**: 2026-12-02 00:36 +07 per Manager quota-save stop. **Not yet compiled or tested** (no Cargo / paired suites started after pause).

---

## Completed Audit (All 193 HTTP Pairs + Group WS + Media 501 + `NOT_IMPLEMENTED`)

### 1. Full 193 HTTP + 1 Group WS Audit against Existing Paired Fixtures (`main@de39cdab`)

Already covered by real valid-request paired fixtures (200/201/206/101 on both TS & Rust):
- `/api/ai-resources` (6/6): `p8-resources`
- `/api/card-files` (2/2): `p8-card-files`
- `/api/group-chat` (13/13) + `/ws/project/:projectName/group/:groupId` (1/1): `p8-group`
- `/api/journal` (9/9): `p8-journal`
- `/api/notifications` (21/21): `p8-notifications`
- `/api/org` (16/16): `p8-org`
- `/api/project/:projectName/specs*` (14/14): `p8-specs`
- `/api/schedules*` (16/16): `p8-schedules`
- `/api/sessions-collab/approvals/:requestId` (1/1): `p6-controls`
- `/api/settings/clawbot*` + `/api/settings/telegram*` (11/11): `p8-telegram-settings`, `p8-notifications`
- `/api/tasks*` (19/19): `p8-tasks`, `p8-notify-manager`, `p8-schedules`
- `/api/teams*` (5/5): `p8-teams`
- `/api/assistant/*` (30/33): `p8-assistant`, `p8-assistant-settings`, `p8-telegram`, `p8-specs` (`spec-actions/:id/undo` is paired at `p8-specs.mjs:237-241`)
- `/api/memory/*` (5/6): `p8-memory` (`DELETE /embedding/install`, `POST /embedding/test`, `PUT /settings`, `GET /status`, `POST /sync`)
- MCP `POST` (valid token) + `/api/assistant-mcp OPTIONS`: `p8-spec-mcp`, `p8-settings-mcp`, `p6-controls`

### 2. Real Gaps & Uncovered Valid Requests Found

1. **CRITICAL BUG — `POST /api/assistant/cards/:id/answer` returned 503 on every valid request on `main@de39cdab`**:
   - `Control` in `ppm-server/src/assistant/chat_control.rs` did not implement `ChatControl::answer_approval` (fell through to default `None`), so `card_actions::answer_card` always answered `503 "Chats are not available in this PPM process"`.
   - `p8-assistant.mjs` previously only tested refusals on `/answer`, `/ok`, and `/choose` (no valid 200 requests).
   - **WIP fix committed in this worktree** (not yet compiled/tested):
     - `ppm-server/src/chat/approval_queue.rs`: track `claimed: HashSet<String>` and add `find`, `claim_provider`, `unclaim`; include `"ppm:vault"` in `is_ppm`.
     - `ppm-server/src/collab/approvals.rs`: add `has` and `settle_for_session`.
     - `ppm-server/src/assistant/approval_broker.rs`: add `owns`.
     - `ppm-server/src/chat/socket.rs`: add `Chats::find_pending_card` and `Chats::answer_provider_approval`; strip `_emitResolved` on untrusted WS frames; honor `_emitResolved` in Claude/Codex/Antigravity `approval_response` handlers.
     - `ppm-server/src/assistant/chat_control.rs`: implement `Control::answer_approval` matching TS `chat.ts:answerApproval` + `answerApprovalCore` (refuse `ppm_ui`, vault, `ppm:db_execute`, incomplete `deciding_input` on allow; settle collab/assistant/provider approvals; return `Some("stale")` otherwise).
2. **`Authorization: Bearer` parsing mismatch in `ppm-server/src/mcp_http.rs`**:
   - Used `split_once(' ')` instead of TS `/^Bearer\s+(\S+)$/i` (`src/services/mcp-http-endpoint.ts:95`).
   - **WIP fix committed in `ppm-server/src/mcp_http.rs`** (not yet compiled/tested).
3. **Uncovered valid-request routes still needing paired tests**:
   - `POST /api/assistant/cards/:id/{answer,ok,choose}`: valid 200 paired tests (live allow/deny + stale `/answer`; plain + draft `/ok`; `/choose` option) + unit tests for `Control::answer_approval` and `mcp_http::bearer`.
   - All 7 verbs (`GET`, `POST`, `DELETE`, `PUT`, `PATCH`, `OPTIONS`, `HEAD`) on `/api/assistant-mcp`, `/api/sessions-mcp`, `/api/specs-mcp`: pair BOTH unauthenticated/login/bad-Bearer/Origin refusals AND live capability-token calls (`OPTIONS` 204 CORS, `POST` 200/202, `DELETE` 204, `GET`/`HEAD`/`PUT`/`PATCH` 405 + `Allow: POST, DELETE`, `Origin` 403) using a live Codex fixture turn (`PPM_SPECS_MCP_TOKEN`, `PPM_SESSIONS_MCP_TOKEN`, `PPM_ASSISTANT_MCP_TOKEN`).
   - `POST /api/memory/embedding/install`: currently guarded by `if (port === RS_PORT)` in `tests/contracts/p8-memory.mjs:106` because `memory-fixture-bun.sh` only intercepts `/scratch/rust/memory-embed` and TS `resolveBunPath()` short-circuits on `process.execPath.includes("bun")`. Fix in `run-p1.sh` (bind real bun at `/tools/real-runner` for `p8-memory` so TS falls through to `which bun` -> `/scratch/bin/bun`), `memory-fixture-bun.sh` (handle both `rust` and `reference` dirs), and `p8-memory.mjs` (also fix `PPM_TS_PORT || PPM_REF_PORT` instead of `RS_PORT + 2`).
   - Media 501 (`ppm-server/src/files/media.rs:191`): extend `tests/contracts/basic-media-unavailable.mjs` to pair `/api/fs/transcode` + `/probe` alongside `/api/project/media-test/files/transcode`.
   - `tests/contracts/p8-route-coverage.mjs`: upgrade to pair both Rust (`PPM_RS_PORT`) and TS (`PPM_TS_PORT || PPM_REF_PORT`) across all 193 HTTP pairs + group WS.

### 3. `rg NOT_IMPLEMENTED ppm-server/src` Snapshot (`main@de39cdab`)

Only **2 production sites** remain in `ppm-server/src`:
1. `ppm-server/src/files/media.rs:191` — intentional TS parity (`transcode` without working H.264 encoder).
2. `ppm-server/src/main.rs:352` — temporary `/api/{*path}` catch-all (explicitly out of scope until whole-server sweep).

`ppm-server/src/bootstrap/routes.json` has all 6 entries `deferred: true` and `bootstrap/mod.rs:44` already uses `404` (not `501`). `docs/not-implemented.md` is stale from `66502256` (including the resolved `/api/tab-tools-mcp` note, now covered by `p8-tab-tools.mjs`).

---

## Next Steps (Resume Tomorrow When Instructed)

1. Check if `main` has advanced (especially once Reviewer A integrates `p8-cards@9767017f`) and merge `main` into `p8-valid-requests` if needed.
2. Add Rust unit tests for `Control::answer_approval` (`chat_control.rs`) and `mcp_http::bearer` (`mcp_http.rs`).
3. Add paired valid-request fixtures:
   - New `tests/contracts/p8-valid-requests.mjs` (wired into `run-p1.sh`): valid `/api/assistant/cards/:id/{answer,ok,choose}` + all 7 verbs on `/api/{assistant,sessions,specs}-mcp` with & without live capability tokens.
   - Pair `POST /api/memory/embedding/install` in `p8-memory.mjs` + `memory-fixture-bun.sh` + `run-p1.sh`.
   - Extend `basic-media-unavailable.mjs` to cover `/api/fs/transcode` + `/probe`.
   - Upgrade `p8-route-coverage.mjs` to paired Rust+TS using `PPM_RS_PORT` / `PPM_TS_PORT`.
4. Update `docs/p8-route-coverage.md` (named valid-request fixture on every one of the 193 HTTP rows + group WS) and `docs/not-implemented.md`.
5. Run verification via `/home/thawngho/.local/bin/ppm-rs-heavy` (remember `CARGO_PROFILE_DEV_CODEGEN_UNITS=32` under `MemoryMax=8G`, separate scopes for `cargo test` vs `cargo build`, `PORT_REFERENCE=8433 PORT_RUST=8435`, `PPM_WEB_DIST=/home/thawngho/Projects/ppm-rs/dist/web`, `PATH="$HOME/.local/bin:$PATH"`):
   - `cargo test --offline --locked -j 6 -p ppm-server`
   - `cargo build --offline --locked -j 6 -p ppm-server` -> copy to `/home/thawngho/.cache/ppm-rs-p8-valid-bin/ppm-server` + `.build`
   - Paired suites: `basic-media-unavailable`, `p8-route-coverage`, `p8-valid-requests`, `p8-memory`, `p8-assistant`, `p8-spec-mcp`, `p6-controls`, and inspect `p1-p7-route-coverage`.
6. Commit cleanly on `p8-valid-requests` and submit to Reviewer A (`01a22a8d-87ed-7511-90cf-baa65ca697e6`), CC Manager.
