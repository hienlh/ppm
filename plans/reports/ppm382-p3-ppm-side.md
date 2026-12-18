# ppm/382 phase 3: PPM side of "admin screens open over Tailscale with no passkey"

Branch `feat/ppm382-admin-unlock-ppm-side`, on the release tip `21f4baf72`. Code commits: `a0a1156c0` (Rust) and `7960b02cb` (web); the rest is tests and docs. Setting, wire and viewer behaviour: `docs/console-host-admin-unlock.md`.

## Checks

| Check | Result |
|---|---|
| Rust, Mac warm lane, filter `console_host,remote_desktop,settings_,settings_tools,assistant::tool_policy` (on `e485b3679`) | 181 passed, 0 failed |
| Rust, same commit rebased (`7960b02cb`), filter `console_host,remote_desktop,settings_,provider_lint,assistant::` | 1297 passed, 1 failed: `provider_lint::tests::repo_scan`, which names `collab/create_kind.rs` and `collab/schedules.rs`. Neither file is in this branch's diff (`git diff 21f4baf72 HEAD -- ppm-server/src/collab` is empty), so it is already failing on the release tip. |
| Plain `cargo build -p ppm-server` (lane b, `7960b02cb`) | exit 0 |
| `cargo clippy` (`7960b02cb`) | exit 101 with an empty log in 81 s; the release tip `21f4baf72` fails the same way (exit 101, empty log, 60 s). The step does not run on this Mac, so it says nothing about this change. |
| Windows cross build, `PPM_BUILD_SHA` = `7960b02cb1808260551d4e6e541df118e45df8b6` | the full commit occurs 4 times in the exe; no older commit fragment |
| `tsc --noEmit` on the rebased tip | clean |
| `bun test tests/web tests/unit` | 400 pass, 2 fail (`card-reply-result-controls` "Waiting chip…" and `previous-card-section`). Both pass when run alone, and with `remote-desktop-admin-unlock.test.tsx` left out the run still fails 3 tests: cross-file leakage on the release tip, not this change. The new file alone: 28 pass with the phase 1 file. |
| `tests/web/remote-desktop-admin-unlock.test.tsx` | passes (choose path, embed intent, Settings row, card lines and Undo, gate button, Tailscale-only panel) |
| E2E `tests/e2e/admin-unlock-e2e.mjs`: scratch PPM (own HOME, USERPROFILE, PPM_RS_HOME), real Chrome, stand-in Console Host on a real named pipe | 15 checks passed: desktop 1280, phone 390, ceiling below, older service, off the tailnet. Screenshots in `ppm382-p3-shots/`. |
| E2E `tests/e2e/admin-unlock-assistant-e2e.mjs` (Full mode on) | 11 checks passed. The card JSON is `ppm382-p3-shots/admin-unlock-card.json`. |

The tool-card coverage test named in the task (`tests/unit/web/ppm-tool-card-coverage.test.ts`) does not exist on this release tree, and neither does the TS tool list it reads; the Assistant's remote-desktop tools live in `remote-desktop-passkey-tools.json` and were never part of `ASSISTANT_TOOLS`. Both new tools do have a line of their own (`ppm-tool-summaries-remote-desktop.ts`, tested through `ppmToolHasOwnLine` and `ppmToolSummary`).

The e2e used a scratch build of tip `a67cfc21b`: the same code as `7960b02cb` before the rebase onto web-only waiting-window commits, plus `default = ["console-host-test-pipes"]` in `ppm-server/Cargo.toml`. That build is never installed; `7960b02cb` is what the stage carries.

## Not covered

- Undo is covered by a DOM test (press, PUT, "Undone", refusal keeps the button) and the tool answer's `undo.mode`, not by a browser run of a chat card.
- The page signs in on `intent` from any framing parent, like `fit`. A parent that frames the service page can open a no-passkey session inside a frame it cannot read or drive.
- The service's viewer page was built with `vite.console-host.config.ts` taken from branch `feat/ppm382-console-host-two-doors`, left untracked here. Phase 2 owns it, and the same viewer files must reach `main` for the page that `update.ps1 -Ui` installs.
