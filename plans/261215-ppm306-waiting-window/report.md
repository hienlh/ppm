# ppm/306 — Waiting window build checkpoint

Branch: `rust-beta4/waiting-window`, worktree `D:\ppm-wt\ppm306-waiting-window`.
Base: ppm/305 `c85a7769c`. Rebase on the release tip after 305 lands, before final gates.

Implemented the approved compact v2 layout as a singleton tab with desktop floating-window support.
Palette command, Ctrl+Shift+Y, `/waiting?project=...&kind=...&card=...`, Assistant project chips and the existing Waiting launcher open it.
The window reuses the existing cards and answer routes. Options, drafts, custom replies and their confirmation rules remain in those components.
Report dismissal supports per-card Undo and scoped bulk dismissal/Undo through the existing report-cleanup routes.
Telegram `/reports [project]` lists paged reports with authenticated, chat-bound dismiss buttons and deep links. `ui_open_waiting` is direct UI navigation.

Counts use ppm/305 helpers. Tasks means task-linked decision cards; uncovered `waiting_on=user` tasks are excluded, confirmed by QL PPM.

## Checks so far

- Full TypeScript check: clean (before final release rebase).
- Web tests: 146 passed, 0 failed, 620 assertions across 29 files.
- Vite production build: successful; final UI changes still need rebuilding for screenshots.
- Mac full Rust suite: 3469 passed, 0 failed, 4 ignored. This first run used the initial source snapshot; final rebase requires rerunning.
- Review: fixed false Undo on stale dismissal; clear inline reply on card changes. Telegram access/pagination/link risks reviewed.
- Whitespace/syntax check: clean with the repository's existing CRLF files accounted for.

## Remaining gates

1. Rebase after ppm/305 merges onto release.
2. Final full tsc/web tests/build, Mac cargo suite and provider_lint.
3. Windows cross-build in `~/ppm306-wincross-own`, target `~/ppm306-cross-target` (clone prepared; build NOT started).
4. Windows scratch browser E2E `tests/e2e/waiting-window-e2e.mjs`, desktop 1440×900 and phone 390×844; capture scratch-page screenshots.
5. Remove own Mac target dirs, record task result, send final branch/tip/checks/screenshots to QL PPM.

Mac native tree: `~/ppm306-waiting-window`; guarded run logs `cargo.log`, `provider-lint.log`, exits in matching `.exit` files.
Do not start cross-build while 2 cargo processes are running or free Mac disk is below 8 GB. Build guard stops below 5 GB.
No live database, OS input or live-screen capture; no push or merge.
