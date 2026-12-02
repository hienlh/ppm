# p8-tab-tools — work in progress

Branch `p8-tab-tools`, worktree `~/Projects/ppm-rs-tab-tools`. 
## Slice D
Done (Antigravity/Cursor indexing, INDEXER_VERSION 6, paired fixture); sent to B.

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
