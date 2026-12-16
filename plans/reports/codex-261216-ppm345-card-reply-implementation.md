# ppm345: same-card reply results

Branch: `feat/ppm345-card-reply-result`, based on `64d304936`.
Worktree: `D:/ppm-wt/ppm345`. No socket.rs changes, merge, push, installation or Windows executable.

## Delivered behavior

- A free-form reply creates a durable request before delivery to the manager. Reply/result state is independent of the card's original approval. Pending requests survive restart and remain in Waiting on you.
- Clear automatically correlated output becomes the same card's result. Acknowledgements, ambiguous multi-request turns and unrelated new cards remain pending. An explicit `report_reply` result is not overwritten by the final chat line.
- `report_reply` requires the original card and reply ID, accepts progress/result/blocked plus an optional linked card, and checks current manager/project ownership. Short card IDs work for answered cards too. The tool has readable running/done/failed summaries.
- Waiting displays request, result, unread marker and bounded Ask again / Mark read / Close request controls. It preserves earlier follow-up and approval history. Answered decisions cannot display the old OK button.
- One manager reminder after ten minutes, one user escalation after thirty minutes, then no automatic wakes. Busy managers are not interrupted. Explicit blockers end the reminder budget. Retry asks for status without replaying the user's original instruction.
- Telegram has a durable outbox, per-event/destination claims, quiet-hours behavior, privacy/access checks and same-card links. Before sending, the queue rechecks closure and superseded result revisions.
- Assistant tools can list requests/results and mark read directly; close/retry require a user approval card, including Full mode. Changing old approvals is never supported. Phone-visible reads respect title-only projects; manager text marks Assistant context as untrusted data.

## Validation

Final validation completed successfully. Mac-only Rust checks use an isolated worktree, target and test HOME/PPM directories, `CARGO_BUILD_JOBS=4`, `RUST_MIN_STACK=16777216`; one cargo job at a time. No production data was opened.

Web: 18 tests passed, 0 failed, 132 assertions across five files, including rendered same-card controls and absence of the old approval button. TypeScript `tsc --noEmit` passed. The three DOM/event tests run in their own Bun process, because existing test files replace the global window while module-level store listeners are cached.
Rust: 184 passed, 0 failed: card suites 117; report suites 41; Telegram card follow-ups 12; waiting/count suites 8; tool policy 6. Plain non-test `cargo build -p ppm-server` passed (2m 54s; existing compiler warnings).
All 44 modified/new source and test files match the Mac verification snapshot by SHA-256. New Rust modules pass scoped rustfmt checks. Git whitespace check uses `cr-at-eol` for the existing CRLF Waiting component.

Rust commands: `cargo test -p ppm-server <filter> -- --test-threads=2`, with filters `assistant::card_`, `assistant::report_`, `assistant::telegram::card_followups`, `assistant::waiting_`, `assistant::tool_policy`; then `cargo build -p ppm-server`.
Web commands: `bun test tests/web/card-reply-requests.test.ts tests/web/waiting-window-model.test.ts tests/web/assistant-waiting-reports-split.test.tsx tests/web/waiting-report-undo.test.tsx`; separately `bun test tests/web/card-reply-result-controls.test.tsx`; then `bun node_modules/typescript/bin/tsc --noEmit`.

Earlier validation caught and fixed missing fixture parents, optional empty-field snapshot compatibility, a DB-error type conversion, and short-ID lookup limited to open cards, and a test expecting a Telegram button for a local HTTP link (which is correctly rendered inline). Those failed attempts are not counted as passing checks.

## Review notes and limits

- Telegram's Bot API cannot guarantee transactional exactly-once delivery. A durable claim avoids duplicate uncertain sends; a crash between claim and acknowledgement can lose that phone notification. The result is retained on the card. Known transient failures use the existing bounded queue.
- Automatic text capture is deliberately conservative. Lost in-memory turn correlation after restart requires `report_reply`; the durable request and bounded escalation keep the obligation visible.
- Legacy unanswered rounds migrate to blocked with reminders already exhausted, avoiding historical wake storms. Open request cards are excluded from retention pruning.
- DOM/unit checks ran on Mac; no real-browser test or live Telegram send was performed. Claude cross-review remains required before merge/install, as requested by the manager.

Functional documentation: `docs/card-reply-results.md`. Validation logs: `D:/ppm-wt/ppm345-build/validation/`.

## Changed files

- `docs/card-reply-results.md`
- `plans/reports/codex-261216-ppm345-card-reply-implementation.md`
- `ppm-server/src/assistant/card_followup.rs`
- `ppm-server/src/assistant/card_forward.rs`
- `ppm-server/src/assistant/card_live.rs`
- `ppm-server/src/assistant/card_reply_capture_tests.rs`
- `ppm-server/src/assistant/card_reply_outbox.rs`
- `ppm-server/src/assistant/card_reply_reminders.rs`
- `ppm-server/src/assistant/card_reply_requests.rs`
- `ppm-server/src/assistant/card_reply_requests_tests.rs`
- `ppm-server/src/assistant/card_reply_service.rs`
- `ppm-server/src/assistant/card_reply_tools.rs`
- `ppm-server/src/assistant/card_store.rs`
- `ppm-server/src/assistant/cards.rs`
- `ppm-server/src/assistant/mcp.rs`
- `ppm-server/src/assistant/mod.rs`
- `ppm-server/src/assistant/report_cleanup.rs`
- `ppm-server/src/assistant/report_reply.rs`
- `ppm-server/src/assistant/schema.sql`
- `ppm-server/src/assistant/telegram/bridge.rs`
- `ppm-server/src/assistant/telegram/card_followups.rs`
- `ppm-server/src/assistant/tool_policy.rs`
- `ppm-server/src/assistant/waiting_summary.rs`
- `ppm-server/src/chat/shared_context/mod.rs`
- `ppm-server/src/chat/tool-names.json`
- `ppm-server/src/collab/feature-hints.json`
- `ppm-server/src/collab/tools.json`
- `ppm-server/src/specs/mcp.rs`
- `ppm-server/src/storage.rs`
- `src/shared/assistant-cards.ts`
- `src/web/components/assistant/assistant-waiting-cards.tsx`
- `src/web/components/assistant/cards/card-followup-thread.tsx`
- `src/web/components/assistant/cards/card-reply-requests.tsx`
- `src/web/components/assistant/cards/decision-card.tsx`
- `src/web/components/assistant/cards/decision-set/decision-set-card.tsx`
- `src/web/components/assistant/waiting-counts.tsx`
- `src/web/components/assistant/waiting/waiting-item-meta.tsx`
- `src/web/components/assistant/waiting/waiting-window.tsx`
- `src/web/components/assistant/waiting/window-model.ts`
- `src/web/lib/ppm-tool-call.ts`
- `src/web/lib/ppm-tool-summaries-assistant-cards.ts`
- `src/web/lib/ppm-tool-summaries-sessions.ts`
- `src/web/stores/assistant-open-cards-store.ts`
- `src/web/stores/assistant-waiting-store.ts`
- `tests/web/card-reply-requests.test.ts`
- `tests/web/card-reply-result-controls.test.tsx`

## Unresolved questions

None for implementation. Review and installation remain with the manager.
