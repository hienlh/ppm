# p8-tab-tools — work in progress (paused 2026-12-02 00:4x +07 to keep quota)

Branch `p8-tab-tools`, worktree `~/Projects/ppm-rs-tab-tools`. Not for review yet: the D fix below is half done and was **not sent to B**.

## Slice D hold (B on a7f303aa): two points still open

B's findings: (1) TS enumerates `chatService.listSessions(undefined, projectPath)` and indexes each provider's `getFullMessages`;
Rust only handled Claude and Codex rows. (2) `INDEXER_VERSION` was still 5, so a saved index with title-only Codex rows and a
matching mtime counted as fresh after the upgrade.

### Done (in the WIP commit, unit tests green)
- `INDEXER_VERSION` 5 → 6 (`basic/chat_search.rs`). Test `an_index_saved_before_content_was_widened_…`: a version-5 title-only row is
  stale although its mtime matches; re-indexing replaces it (one row), adds the content and the turn stamp, and the row is fresh at 6.
- `sessions_of` now lists what the chat list shows: DB rows of every provider (Claude, Codex, Antigravity by its `acp_id`, Cursor by its
  `cli_id`; a row with no provider id never ran and is skipped), plus Antigravity sessions on disk with no row
  (`antigravity::history::list_disk_sessions`, project-scoped) and Cursor sessions on disk (`cursor::list_project_disk_sessions`, new,
  only `~/.cursor/chats/md5(project path)/…`). `SessionInfo` gained `provider: String` and `history_id`.
- `index_session` loads messages with each provider's own history path: Claude `parse_transcript`, Codex `codex_messages`,
  Antigravity `antigravity::history::load_history(main db, home, acp id)`, Cursor `cursor::load_history(cli id, project path)`. The
  DB write is `write_index` (pure, unit-tested). Antigravity/Cursor rows carry no turn id (the reference stamps only Claude and Codex).
- Test `a_cursor_or_antigravity_chat_is_indexed_by_its_content_with_no_turn_to_name` (content-only hit, project scope on the index).

### Not done
1. Paired fixture for Cursor and Antigravity in `tests/contracts/p8-tab-tools.mjs`: a content-only hit for each, one session on disk with
   no chat row, one of another project that must not be found.
   - Antigravity: `$HOME/.gemini/antigravity/brain/<id>/.system_generated/logs/transcript.jsonl`, steps
     `{"step_index":0,"type":"USER_INPUT","created_at":…,"content":"Command Working Directory: <project>\n<USER_REQUEST>\n…\n</USER_REQUEST>"}` and
     `{"step_index":1,"type":"PLANNER_RESPONSE","created_at":…,"content":"…"}`.
   - Cursor: `$HOME/.cursor/chats/md5(<project path>)/<id>/store.db`, tables `blobs(id, data)` (JSON text blobs
     `{"role":"user","content":"…"}`) and `meta` (hex of a JSON with `name`/`createdAt`).
   - Trap: both servers share one HOME. The TS `cursor-provider.listSessions()` has no `listSessionsByDir`, so it lists **every** Cursor
     chat on disk under whichever project searches, which would show as a diff against Rust's project-scoped list. Rust scopes by the
     project folder on purpose (otherwise a chat of project A is found, under A's name, from project B). Document this as a deviation
     in `docs/deviations.md` row 59 and make the fixture use a folder per side (as the `find-<label>` folder does) and remove the other
     side's cursor files, or pin the TS behaviour separately.
2. Rust-only enumeration test (DB with `antigravity_sessions` / `cursor_sessions` rows plus disk files) or the paired steps above.
3. Merge main `de39cdab` before sending (manager's instruction), rebuild, run cargo + the paired suite, then send to B cc manager as
   "thay cho a7f303aa".

## Slice C (grants) — started, not wired
`ppm-server/src/tab_tools/turn_grants.rs` is written (ledger file per chat under `<ppm dir>/session-turn-grants/`, cap 500, atomic
0600 write, alias lookup through `codex_sessions` / `antigravity_sessions` / `cursor_sessions`, `record` / `find` / `grants_for` /
`delete`, five unit tests) but is **not in `tab_tools/mod.rs`, never compiled, not committed as working**. Plan:
- `turn_refs.rs`: a validator that also returns the normalised JSON (`title`, `prompt`, `at` as ISO with milliseconds) and an
  `encode_turn_refs(content, refs, own_project)`; the existing reader already decodes that block.
- Socket: a few lines in `chat/socket.rs` where `_fromUserSocket` is stamped (about line 890): for `"message"` with `turnRefs`, an empty
  list → none; invalid → `message_rejected` with `"Invalid turn reference"`; valid → encode the block into `content` and
  `turn_grants::record` (only for a browser socket, never from `chatControl`). The logic lives in the new module; tell the manager before
  committing `socket.rs` (p8-perm and p8-digest have uncommitted edits there) and merge main right before.
- `session_history.rs::read`: replace the `not_permitted` stub by the reference's `resolveTurnAccess` / `crossProjectAccess`
  (own project first; a session of another project only through grants, exact `turn_ids`, grant pinned to one project and provider,
  transcript looked up in the granted project's configured folder, denied turns reported as `Turn <id>: not_permitted — …`).
- Delete: `turn_grants::delete(home, &deleted_ids)` in the three delete paths (`basic/sessions.rs` twice, `assistant/sessions.rs`).
- Paired fixture: a grant from a browser message with `turnRefs`, a read across projects with and without the grant, a range refused,
  a renamed Codex chat, revocation on delete.

## Held / queued
- `work_stats` (d8e391fa): needs a real-chat fixture with no inserted trace rows (incl. a migrated Codex id once) and a local-midnight day-cut
  fixture (the TS day cut is in local time with the from/to range); waits for the trace writer.
- Next after C: `open_url`, `open_branch_review`, `read_terminal` / `run_in_terminal`, browser tools; strict requester/expiry/revocation/
  read-proof tests; close deviations row 59; stock Antigravity fixture should use the full tool list; update `SERVED` in the Codex steps.
- Assistant MCP moved to coder 016c52b7 (branch `p8-assistant-mcp`): not mine.
