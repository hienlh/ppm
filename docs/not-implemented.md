# Valid-request coverage for HTTP 501

This inventory was taken at `66502256`. Reference paths and line numbers refer to the pinned TypeScript commit `b22b8718`. A sweep that supplies an unknown ID does not establish the outcome for an existing object.

| Rust location in ppm-server/src | Condition | Evidence or work remaining |
| --- | --- | --- |
| bootstrap/mod.rs:46 | Method other than GET on a bootstrap route | Open. Compare every active route's methods with the reference router. |
| files/media.rs:191 | Transcode requested with no working H.264 encoder | TS parity, not a gap. `basic-media-unavailable` opens a fixture WAV and checks the 501 status and error body on both servers. Missing ffmpeg or encoder throws at `src/services/media-transcode/transcode-stream.ts:99`. The HTTP handler returns 501 at `src/server/helpers/media-route-handlers.ts:73`. |
| accounts.rs:20 | Account route served by the placeholder | Removed by the P10 accounts merge. The paired `p5-accounts` fixture passed on main at `74e8a8ee`, including enrollment and retry cases. |
| chat/sessions.rs:52 | Session create with a provider other than Claude or Codex | `basic-provider-create` pairs mock creation, unavailable Cursor and Antigravity, an unknown provider, and design and Assistant capability errors. See `src/providers/registry.ts`, `src/server/routes/chat.ts:347` and `src/services/chat.service.ts:230`. |
| chat/sessions.rs:68 | Session create with a non-null spec | Implemented through the spec store. Paired `p8-specs` verifies the returned slug, session binding, kind and checks for a new bugfix spec. An unknown kind creates an ordinary chat on both servers. |
| assistant/settings_route.rs:85 | In-process settings call reaches its fallback | The settings router mounts the pane handlers for every write in `SETTINGS_ROUTES`. The paired `p8-settings-mcp` fixture exercises writes through the approval flow, including account strategy and query-audit settings. |
| basic/file_changes.rs | File review and turn revert | `basic-file-changes` compares captured text and Git HEAD, checks review versions, keeps a text change, reverts a file and undoes both operations. With stored write history it pairs preview, stale apply and attribution of later overlapping edits. It verifies apply preserves unrelated lines and undo restores the pre-revert bytes. `basic-turns` covers transcript turns and empty history. These fixtures seed the history files directly. |
| database/server_routes.rs:27 | Saved SQLite connection reaches the server-connection helper | The callers resolve saved SQLite connections before dispatching to the server driver. `run-p9-db-driver.sh sqlite all paired` exercises saved connections, queries, schema operations and file access. |
| main.rs:275 | Unknown API path or an unmounted feature | Open. Distinguish a genuinely unknown path from an unmounted TypeScript route before changing the fallback. |
| metrics.rs:125 | Full process metrics requested | `basic-system-processes` pairs the full stream on disposable processes, including grouping, command redaction and subscription lifetime. Metrics implementation and fixture from `0af0ee1e`. The fixture does not compare GPU or per-device measurements. |

The tab tools endpoint needs a valid chat capability fixture as well. Its guard-only checks cannot verify opening files and previews or calling memory, journal and session-turn tools.

`basic-provider-file-capture` starts a chat on each server with a fixture CLI. Its Edit tool sends the registered pre-write callback, edits the scratch file, then sends the post-write callback. The fixture compares the captured snapshot, tool ID, phases, hashes and text, then applies turn revert and undo and checks the bytes on disk.
