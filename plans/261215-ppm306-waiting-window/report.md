# ppm/306 — Waiting on you window

Branch: `rust-beta4/waiting-window`; worktree `D:\ppm-wt\ppm306-waiting-window`.
Rebased onto pushed release `d50ac08ef` (ppm/305). Ready for manager review and merge.

Implemented approved compact v2 as a singleton tab and desktop floating window. Open through the palette, Ctrl+Shift+Y, `/waiting?project=...&kind=...&card=...`, Assistant project chips, or the existing Waiting launcher.
Project/kind filters reuse ppm/305's open-card counts. Tasks means task-linked decision cards only, as agreed.
Cards reuse existing answer components/routes: options, draft OK, Write an answer, Dismiss. Answering advances to the next card. Single and scoped bulk report dismissal offer Undo.
Phone uses list → card → Back, with actions at the bottom. Telegram `/reports [project]` provides paged reports, authenticated dismiss buttons and deep links. `ui_open_waiting` is direct navigation.

## Validation

- Mac full cargo: **3471 passed, 0 failed, 4 ignored**; provider_lint **28 passed**. Includes fake Telegram tests.
- Full tsc: **exit 0**; web: **146 passed, 0 failed, 620 assertions across 29 files**. Both repeated after final positioning fix.
- Vite production build: **exit 0**.
- Windows GNU cross-build: **exit 0**, 14m 11s. Binary SHA-256: `5661980785f10cc96f39949ea8a9c827f2ca4068bd4372f7c6c211ac189b406e`.
- Real Windows Chrome + scratch Rust server + fake model API: **passed** at 1440×900 and 390×844. Covers list/counts, project/kind filtering, answer → next, single/bulk dismiss + Undo, empty state, reply toggle, 28/26px controls, phone actions in view, desktop window within viewport. No page errors.
- Count/view invariant unit test covers project and kind combinations.
- Review fixed false Undo on stale dismissal, cleared reply state on card changes, and positioned desktop windows using content-layer bounds. Final layout review found no material issue.
- Instruction golden fixture updated for intentional UI tool documentation: six tool-enabled variants each add 279 bytes; no-tool variants unchanged.

## Evidence

Screenshots and E2E logs: `D:\ppm-wt\ppm306-e2e-final\`:
`desktop-list.png`, `desktop-filtered.png`, `desktop-card.png`, `desktop-empty.png`,
`phone-list.png`, `phone-filtered.png`, `phone-card.png`, `phone-empty.png`.
Validation helpers and native/web logs: `D:\ppm-wt\ppm306-validation\`.
Reproducible test: `tests/e2e/waiting-window-e2e.mjs`.

All data fictional, isolated HOME/PPM_RS_HOME. Minimal scratch install lacks the unrelated extension host; dismissed its startup toast before final screenshots. Browser/server processes closed after tests; both owned Mac targets removed. No live DB, OS input, live-screen capture, push, merge or install.

No open design questions. Manager owns merge/install and user feedback.
