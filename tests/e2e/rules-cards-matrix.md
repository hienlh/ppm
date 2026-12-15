# Rules cards installer gate (Windows)

Run once against the **exact staged executable and web bundle** before installing either.
Requires Node with `node:sqlite`, Bun, Chrome, and Playwright Core. Run only one heavy job
on HIEN-PC. The runner creates a new scratch folder, copies the package, and isolates
`HOME`, `USERPROFILE`, `PPM_HOME` and `PPM_RS_HOME`. It never uses live PPM state.

```powershell
$env:PPM_RS_BINARY = 'D:/ppm-rs-8eb-stage/packages/ppm-win32-x64/ppm.exe'
$env:PPM_RS_WEB = 'D:/ppm-rs-8eb-stage/packages/ppm-win32-x64/web'
$env:PPM_PLAYWRIGHT_MODULE = 'C:/Users/PC/AppData/Local/npm-cache/_npx/9833c18b2d85bc59/node_modules/playwright-core/index.mjs'
$env:PPM_MATRIX_REVISION = '8eb504d3c'
$env:PORT = '39439'
# User-authorized override through 2026-12-15 only; afterwards remove this override (10 GB default).
$env:RULES_MATRIX_MIN_FREE_GB = '2'
Remove-Item Env:RULES_MATRIX_FILTER -ErrorAction SilentlyContinue
node --max-old-space-size=4096 tests/e2e/rules-cards-matrix.mjs "D:/ppm-wt/rules-gate-$([guid]::NewGuid())"
if ($LASTEXITCODE -ne 0) { throw 'Rules cards matrix failed: do not install' }
```

Replace the package paths and revision with the candidate. Revision is a supplied label;
the manifest independently measures executable SHA256 and a sorted web-file SHA256 manifest.
The sibling `app` and `node_modules` directories must belong to the staged package.
No build runs here. A fresh output directory is required and existing paths are refused.

The runner prints each cell and a final table, writes `matrix.json` after every cell,
and exits nonzero on any failure, interruption, or diagnostic filter. A passing installer
gate has `complete: true`, zero FAIL rows, and exit code zero. N/A rows carry a reason;
they neither pass nor block. Phone approval gaps are reported separately.

Coverage: plain and bound manager hashes, glossary and child held files, agent own and
starting rules, Reports, department, project and global layers; Claude and Codex owners;
desktop 1440, phone 390, Manager chats Settings dialog, Rules screen, actual Telegram
callback buttons through a local fake Bot API, and the real Assistant `rules_change_decide`
MCP path with its user approval. A deterministic Claude CLI replaces only the model
boundary for the Assistant caller; card owners still vary by provider.

Telegram cases stop the bridge before creating their proposal. Restart invalidates button
codes, and an old in-flight send may arrive after stop returns, so matching a title or
moving a request timestamp alone is insufficient. The runner selects the exact card ID,
correlates the callback reply by query ID, and requires the expected decision result.
Each Telegram case writes `telegram-<card-id>.json` with lifecycle boundaries and fake API
calls even on failure. Run the focused Windows regression with
`node --test tests/e2e/rules-matrix-telegram.test.mjs`.

Additional layer API cells exercise original and thread request IDs. For Codex own,
starting and Reports rules, proposals precede/follow migration. Only `codex_sessions.thread_id`
changes during migration; card, membership and storage IDs retain original PPM IDs.
The main matrix seeds held states directly and does not claim to exercise `create_session`.

Settings exposes manager rules only. The Rules screen has no glossary/child held-file
layer. These combinations are explicitly N/A. Every supported decision checks the closed
card and accepted text (and held/manager file where applicable), cleared proposal/hash,
and UI error alerts for browser cells. Telegram additionally checks removed buttons.

Debug a subset with `RULES_MATRIX_FILTER`, a regex over space-separated kind/provider/
migration/surface/action. Such a run deliberately returns nonzero and cannot approve an install.
Screenshots show scratch browser pages only. The five-second memory watchdog stops the
scratch server tree at the configured floor (never below 2 GB). Cleanup records exact owned
PIDs in `cleanup-pids.json`; `pids.json` supports recovery after interruption.

The separate entry-path supplement uses the same package/environment and another fresh
output directory:

```powershell
node --max-old-space-size=4096 tests/e2e/rules-cards-entry-paths.mjs "D:/ppm-wt/rules-entry-$([guid]::NewGuid())"
if ($LASTEXITCODE -ne 0) { throw 'Rules entry paths failed: do not install' }
```

It calls the real session-scoped MCP `org_rules_propose` and `create_session` tools.
The first-project case restores both raw manager baselines to NULL after provider startup,
immediately before the proposal. Starting rules come from actual `role.rules`, and the
Codex provider fixture lets the server perform its real first-turn ID migration. Each
case creates its proposal on the tested build; malformed older cards are not reused.
Results and package hashes are written to `entry-paths.json`. Both decisions are checked.
