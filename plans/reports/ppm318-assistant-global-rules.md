# ppm/318: Assistant global and project manager rules

Branch: `rust-beta4/assistant-global-rules` (rebased onto release `320b72106`).

## Behavior

- Authenticated Assistant MCP `manager_rules_propose`: append/replace `global/*` or a registered project's manager layer.
- Entire change waits on the existing Rules change card, even in Full mode with automatic rule changes enabled.
- Existing baseline-bound hash, diff, Approve/Revert, stale-card and Telegram flows.
- `settings_get` exposes `manager_rules.global` read-only. `settings_set` refuses it.
- Approval records prior/next text in settings history (`setting`, reserved `manager_rules.*` keys). Undo always asks, refuses moved/pending rules, and records a linked undo. No migration.
- User direct edits retain existing behavior.

Protection levels: [p8-assistant-settings.md](../../docs/p8-assistant-settings.md).

## Verification

- Full TypeScript check: exit 0.
- Windows web build: exit 0.
- Final targeted Rust gate: 169 passed, 0 failed, including provider_lint, org::rules, settings, MCP, rules_change and tool_policy.
- Final plain non-test `cargo build -p ppm-server`: passed.
- Final Windows cross-build (`+1.100.1`, `x86_64-pc-windows-gnu`, no test features): passed.
- Diagnostic new-case matrix: 56 PASS, 0 FAIL (filtered, not the complete gate).
- Complete Windows matrix: **404 PASS, 0 FAIL, 58 N/A**, 462 rows, `complete=true`, exit 0; no phone approval gaps. The 58 N/A entries are existing unavailable surface/layer combinations.

## Evidence

- [Desktop card](ppm318-global-rules-desktop.png)
- [Phone card](ppm318-global-rules-phone.png)
- [Full matrix](ppm318-rules-matrix.json)
- Windows artifact: `D:/ppm-wt/ppm318-stage/ppm.exe`
- Logs: `D:/ppm-wt/ppm318-rust-tests.log`, `ppm318-rust-build.log`, `ppm318-windows-build.log`, `ppm318-tsc.log`, `ppm318-vite.log`, `ppm318-matrix-full01.log`.
- Rust binary: `3e4d6eb0c`; harness: `6f4953360` (adds only the undo-history assertion).

## Review

Root-session review per task restriction on Codex subagents. Tests cover pre-approval immutability, duplicate proposals, append/replace, Approve/Revert, stale hashes, read-only global access, pending-change undo refusal, and naming the target layer on the undo approval card.

No live database/rules, merge, push or install touched. Scratch HOME and PPM_RS_HOME only. Mac Rust builds; Windows browser tests; exact owned process cleanup.

Unresolved questions: none.
