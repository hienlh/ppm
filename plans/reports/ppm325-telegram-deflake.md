# ppm/325: deterministic Telegram rules matrix

Branch: `rust-beta4/rules-matrix-telegram-deflake`, based on release `0d0c6eda2`.

## Cause and evidence

The matrix created real Assistant proposals while Telegram was running, then restarted the bridge to restore its cards. The selector could pick a delivery carrying old button codes. Restart intentionally invalidates those codes. The server correctly replied `This button is no longer valid.`, but the harness checked only `show_alert` (absent on this callback response), then timed out waiting for a card transition.

Stopping does not drain already-running outbound HTTP requests. Moving the request snapshot after stop was insufficient: an old delivery could arrive after that snapshot too.

- Original failed runs: `D:/ppm-wt/rules-gate-6841c2d3-8d2c-4803-ac03-911a0656177b` (fe0377392 control) and `D:/ppm-wt/ppm324-matrix-release-02` (403 PASS / 1 FAIL / 58 N/A). Logs show restart and `/cards`, but do not record callback replies.
- Fresh original-behavior diagnostic on `0d0c6eda2`: 8 PASS / 0 FAIL. A passing run alone did not disprove the race.
- A condition barrier forced old delivery before restart. The unchanged selector chose message 504 and reproduced the exact timeout. [Before-stop trace](ppm325-stale-callback-before-stop.json): selected delivery precedes stop; callback rejects it; card remains open. Run: `D:/ppm-wt/ppm325-forced-old01`.
- Snapshot-only repair passed that forced case, but its first natural 8-cell run failed one cell. [After-stop trace](ppm325-stale-callback-after-stop.json): old message 508 and new message 510 carry different codes for the same card; selector chose 508 and callback rejected it. Run: `D:/ppm-wt/ppm325-verify-telegram-1`.

## Repair

- Disable and await the stopped bridge **before seeding/proposing each Telegram case**. The current card cannot acquire old-generation codes.
- Reset held state while stopped, then restart and request `/cards`.
- Match exact card ID as well as title, excluding late sends from earlier cases.
- Assign a unique callback query ID and require that exact reply with the expected decision result. Rejections fail immediately.
- Save selected messages, lifecycle boundaries, callback replies and final status, including on failure.

No timeout increase, arbitrary sleeps, product changes or fake Telegram polling changes. Existing card-state and button-removal assertions remain.

## Verification

- Four focused Node regression tests pass: approve/revert, delivery during stop, late old delivery, same-title different card, unrelated callback errors, rejection without `show_alert`.
- Node syntax checks and `git diff --check` pass.
- Fresh post-install verification: ten consecutive Telegram runs, **80 PASS / 0 FAIL**; three other-Assistant runs, **144 PASS / 0 FAIL**.
- Full matrix: **404 PASS / 0 FAIL / 58 N/A**, 462 rows, `complete=true`, exit 0, no phone approval gaps.
- [All 14 run summaries and package hashes](ppm325-verification.json), [full matrix](ppm325-rules-matrix.json). Diagnostic filtered runs intentionally exit 1 with `complete=false`; their exact cell counts and zero failures are asserted separately.
- All 14 runs verified zero remaining owned scratch PIDs; final port39525 listener absent. Heavy slot handed to ppm/327.

Final runs use unchanged release executable SHA256 `8488de54710b4cde9df5e0adfc04404d027d49a64a4aaa5a810591b72c39091f` from `D:/ppm-wt/ppm322-324-326-merged-stage`, copied into fresh scratch packages. Port 39525, isolated HOME/PPM_RS_HOME; one heavy job, 2 GB floor under the approved 15 December exception. Installer candidate and demo untouched.

Review: root-session review using ak-code-review; no subagents per task constraint. Harness-only scope requires no Rust build or TypeScript compilation. No merge, push or install.

An earlier verification sequence paused for the approved install after five passing runs; the interrupted sixth run is excluded. The final evidence above is a fresh, uninterrupted sequence under `D:/ppm-wt/ppm325-verify3-*`, with runner `D:/ppm-wt/ppm325-verify.ps1` and aggregate `D:/ppm-wt/ppm325-verification3.json`.

Unresolved questions: none.
