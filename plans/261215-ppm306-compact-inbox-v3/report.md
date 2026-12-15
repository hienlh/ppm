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

## Final checks

- Final full TypeScript noEmit: passed, exit 0.
- Full build:web (main/share Vite builds, Monaco staging and precompression): passed, exit 0.
- Final web unit suite: 150 passed, 0 failed, 640 assertions after phone badge/icon sizing.
- Mac full Rust suite: 3492 passed, 0 failed, 5 ignored. Provider lint: 28 passed.
- Mac plain non-test cargo build -p ppm-server: passed, exit 0 (existing compiler/linker warnings).
- Instruction golden regeneration reviewed: six tool-enabled variants gain 13 bytes for Questions; no-tool variants unchanged. Regenerated contract test passed.
- Windows release cross-build passed. Binary SHA256: 6bbff309eb37df538293b6173f45bafdd1e153e8652320c1fe6f0f7acc1c33f3.
- Final Windows scratch E2E passed on the new binary: desktop 1440x900 and phone 390x844, dark/light. Filtering, shared decision UI, answer/advance, read/undo, verbatim report reply, bulk read/undo, empty and Miu launcher.
- Browser testing caught a container rule overriding phone icon height to 24px. Restricted that rule to desktop; full build:web and full browser suite passed after the fix (phone icons 22px, primary buttons 26px).
- Final screenshots: D:/ppm-wt/ppm306-v3-final-e2e-2. Inspected phone dark inbox/Miu, phone light decision/report composer, and desktop light inbox; desktop dark inbox also reviewed in the first run.
- Validation scripts/logs: D:/ppm-wt/ppm306-v3-validation. Windows jobs use heap <=4096 MB and a 2 GB free-commit stop guard under the user's exception through 15 December UK.

## Handoff

Native and cross gates used checkpoint 7dd794073 plus the reviewed instruction fixture. Subsequent product change is only the two responsive CSS class strings verified by the rebuilt web assets and final browser suite. Own Mac targets were removed after verifying resolved paths and no own running jobs. Final scratch server PID 8208 and its test processes are gone. HIEN-PC heavy slot handed directly to ppm/315.

Ready for manager review and merge. No unresolved questions. Due metadata uses waiting age because cards currently have no due timestamp field.

No push, merge, install, live database access, OS input or live-screen capture.

## Release rebase, 15 December 2026 evening

- Rebased onto af6c75ce6. Resolved the card-shell conflict by retaining both the v3 kind appearance and ppm/324's exhausted-wake notice.
- Claude ppm/334 reviewed the resolution: no blocker. Strengthened the regression assertion to check the header kind chip specifically; four focused tests passed (15 assertions).
- Rebased waiting web suite: 18 passed, 0 failed, 114 assertions. Full tsc and build:web passed.
- Instruction contract passed; regeneration produced no fixture delta.
- Mac targeted Rust: Telegram 287 passed, UI tools 4 passed, wake 71 passed, provider lint 28 passed. Plain non-test build passed.
- Windows release-fast cross-build passed (exit 0, 9m 58s). Executable SHA256: 881e2fba44a800b30547e9d39de5dc3cb60661349c1286967d1116264ddd4b61.
- Stage: D:/ppm-wt/ppm306-stage/ppm.exe and web/. Web archive SHA256: 216bf5b339bb6606e1114a6b9d6efbf29ea28fe0922c8fecc0b2cf1656b2862d.
- This expedited rebase validation used the targeted gates above; the full Rust suite and Windows browser screenshots listed earlier belong to the original implementation. The installer runs its required installation gate separately.
- The installer owns merge and install. The tailnet preview stays running until installation is confirmed.
