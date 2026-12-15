# ppm/306 v3 - Compact inbox A

Approved by the user on card 4958ad04, 15 December 2026 08:44 UK.

## Implementation

- Branch: rust-beta4/waiting-inbox-v3, based on origin/release/0.28.0-beta.2 fe0377392.
- Worktree: D:/ppm-wt/ppm306-v3.
- Reference: designs/waiting-cards-redesign and compact/A3 screenshots in the main checkout.
- Compact two-line inbox rows, urgent first then oldest. Kind labels and icons supplement colour. Existing cards have no due timestamp field, so metadata truthfully shows waiting duration.
- A single horizontally scrolling filter strip. Counts still use ppm/305's shared open-card source. Questions now have a distinct filter, also accepted by ui_open_waiting.
- Existing DecisionSetCard/QuestionOptionTile presentation and decision send pipeline reused. Full body scrolls above pinned options/composer; Back/Dismiss/Send remain outside the action scroller.
- Miu's chat contains historical cards only, with a compact nowrap Waiting launcher; phone shows icon and total badge. Context meter hidden only for the Assistant virtual project.
- Report OK (read) uses the existing dismiss/restore route, with Undo. Reply uses DecisionReplyField and the existing user-word forwarding route, including images, voice receipts and explicit stale-card confirmation.
- Telegram reports get OK (read), using the report route rather than decision approval. Existing message-reply forwarding remains unchanged.

## Tools and protection

- ui_open_waiting: direct UI navigation, existing tool/settings entry; added questions filter.
- card_dismiss_reports/card_restore_reports: existing direct, reversible report-state tools.
- Replies: existing user-word route and its validation; no new tool allowing the Assistant to author a user's reply. No new setting is required for these presentation changes.

## Checks so far

- Full TypeScript noEmit: passed twice before the last small filter/context-panel edits; rerun pending.
- Web build: passed after those edits.
- Web unit suite: latest run pending (earlier 149 passed, one assertion expected explicit false instead of omitted force; corrected to assert not true).
- Interim Windows scratch E2E: passed desktop 1440x900 and phone 390x844, dark/light. Filtering, shared decision UI, answer/advance, read/undo, verbatim report reply, bulk read/undo, empty and Miu launcher.
- Interim E2E used prior ppm306-server.exe because the Mac is offline. It is not the final backend gate.
- Preview artifacts: D:/ppm-wt/ppm306-v3-preview-2. Clean screenshots without unrelated scratch extension notices pending.
- Validation scripts/logs: D:/ppm-wt/ppm306-v3-validation. Windows jobs use heap <=4096 MB and a 2 GB free-commit stop guard under the user's exception through 15 December UK.

## Remaining gates / blockers

Mac 100.84.122.101 offline, confirmed by manager. No Rust job started. Required before merge: exact-tip Mac full cargo test, provider_lint, plain cargo build -p ppm-server, own Windows cross-build, then final scratch Windows E2E/screenshots against that binary. UI instruction golden fixture needs reviewed regeneration for the added questions filter.

No push, merge, install, live database access, OS input or live-screen capture.
