# ppm/324 validation

Implementation branch: `rust-beta4/assistant-answered-cards`, base `fe0377392`, source commit `8ab7585a17755040e0118a176e86f798e71f8cb9`. Implementation complete. Full matrix: **403 PASS, 1 FAIL, 58 N/A**; the sole failure is the known ppm/325 Telegram cell listed below. All other required checks passed. No rebase, merge, push or install.

## Implemented

- User answers on rules, direct questions and all tool/script approval channels join existing decision/draft notes. Synthetic turns leave notes queued; snapshot acknowledgement preserves arrivals during rendering.
- `chats_attention.recentlyAnswered`: metadata only, `answeredHours` 1–168 (default 24). Existing bounded group size applies.
- Held proposal receipts include `cardId`, boolean `applied`, `appliedCounts`, and `pending` added/removed/nonblank-line counts. The held text and card are saved together.
- Failed report wakes persist attempt count; the third failure exposes `wakeStatus=exhausted`, keeps the card open and prevents expiry. Ordinary manager prose is still not a substitute for `report_to_assistant`.
- Direct, explicit standing instructions suggest a self-layer draft without model calls. Existing held drafts win. Assistant can read self/reports with `agent_rules_get`, or create approval-only proposals with `agent_rules_propose`. Base hash and source reference required; Full mode cannot apply these drafts automatically.
- Source-card link retains the client message ID and enriches it with the durable turn ID. Enrichment is best effort; shutdown can interrupt it, so client-ID fallback remains.

## Known bounds

Existing queue cap is 30 notes, and rendered context is capped at 12,000 characters with a lookup notice. Acknowledgement follows rendering, not provider acceptance: subsequent provider failure can consume notes. Stored recent-answer metadata remains queryable. No new wake is generated for every card answer.

## ppm/321 debug investigation (separate, unresolved)

Windows dev-profile builds, default runtime stack:

- Ordinary entry chat overflowed before provider handshake (`ppm324-entry-01`, `ppm324-entry-02`).
- Exact original cell `manager-plain / claude / before-original / assistant-tool / approve` still overflowed after boxing proposal entry points and the shared-context caller (`ppm324-smoke321-debug-02`, SHA256 `8BC1744852CA1BF157D3B25CB90D8AD8FC94BF6EFEC89E7920649340C8A65203`).
- Same diagnostic cell passed with a temporary scratch-only 8 MB runtime stack: 1 PASS / 0 FAIL, filtered, `complete=false`. This is diagnostic evidence, not a full matrix gate.
- Final measured round (`ppm324-smoke321-measured`): `run` future 157,256 bytes; provider match 75,280; Claude execute 31,904; `prepare_for_turn` 16,952. This supports bounded frame size as a cause but does not identify the exact overflowing stack frame. No baseline `320b72106` size comparison or stack trace.
- Temporary size logging and runtime stack override removed. No increased runtime stack ships. Keep ppm/321 open. Optimized validation uses repository profile `release-fast` (inherits release, no LTO, 16 codegen units), explicitly distinct from the published release profile.

## Gates

- Final full native Rust run: **3,500 passed, 0 failed, 5 ignored**, 82.57 seconds of tests. Earlier run before final shared-context caller boxing had 3,499 passed, 1 failed, 5 ignored: untouched `chat::claude_spare::tests::spares_expire_and_a_dead_one_is_dropped` fixture-start timing failure. Final full rerun is green without exemptions.
- `provider_lint`: **28 passed, 0 failed**.
- Full tsc and build:web passed on final UI source.
- Windows dev and `release-fast` cross-builds passed. Optimized binary SHA256: `635806CFB5BEDD32147CA3A6F1D008D13C1E871D0A0E697EE24DE1A0D501E80F`. Plain non-test `cargo build --locked -p ppm-server -j 4` passed.
- Final optimized entry run `D:/ppm-wt/ppm324-entry-release-03`: **10 passed, 0 failed**, including all six pre-existing cases and four new manager/agent approve/revert cases. [Entry evidence](ppm324-entry-paths.json), [suggestion screenshot](ppm324-standing-instruction-card.png).
- Fixture protocol regression: **1 passed, 0 failed** (`node --test tests/e2e/rules-session-cli-protocol.test.mjs`).
- Full optimized matrix attempt `D:/ppm-wt/ppm324-matrix-release-01`: **incomplete**, stopped by the 10 GB memory floor at 9.9 GB free commit. Before shutdown: 159 PASS, 28 N/A; browser shutdown caused one interrupted `agent-starting/claude/phone-390/revert` failure. This is **not** a green gate. Owned cleanup PID set and scratch-process scan verified empty. Called PPM memory wait before the correction below.
- Correction from QL PPM at 12:25Z: user card `0587ec1b` temporarily removes the pre-job memory floor through 15 December UK time, with one Windows heavy job and a 2 GB running-job stop floor. The memory-wait call returned `free_now` (13.1 GB), so no wait was registered. Fresh full run `ppm324-matrix-release-02` uses the same binary and a run-only 2 GB stop override. The normal 10 GB rule resumes on 16 December.
- Final full optimized matrix `D:/ppm-wt/ppm324-matrix-release-02`: **403 PASS, 1 FAIL, 58 N/A**, `complete=true`, no phone approval gaps. Sole failure: **assistant-project / claude / before-original / telegram / revert — Timed out: Telegram decision result**. No other failures. This matches the known ppm/325 cell family accepted for this task by QL PPM's 12:25Z instruction; the process correctly returned exit 1, not a green install-gate result. The ppm/325 owner confirmed the row and added its artifact paths to diagnostics. [Full matrix evidence](ppm324-rules-matrix.json).
- Excerpt/design review found pending-draft replacement race; fixed with pending-hash compare and refusal to overwrite a held sourced proposal. Review is not represented as full-file review.

No live DB, backups or transcripts read. All runtime tests use isolated scratch state. No merge, push or install.

## Install-gate fixture fidelity

`rules-gate.ps1` is the mandatory install gate. The initial optimized entry run had six passes and four failures because the fake CLI never called the prompt hook: source cards existed, but had no durable turn ID. The fixture now calls the installed `UserPromptSubmit` hook only when an idle CLI opens a new turn, waits for its reply, and ignores active-turn pushes for hook purposes. It reads control replies and pushes while awaiting a tool/hook, rather than processing buffered pushes later as new turns. The protocol regression explicitly proves that an active-turn push creates no second hook, while the next idle-turn prompt does.

Production-contract evidence: `ppm-server/src/chat/prompt_turn_binder.rs:4–9` documents one hook for each prompt that opens a turn, distinct from pushes into a running turn; `claude_host.rs:230–237` installs that hook. Final entry rerun preserves all six existing cases. The completed full matrix uses its existing Assistant CLI fixture and the shared production binary; only the named ppm/325 Telegram case failed. No Telegram fixture changes were made here.

## Handoff and outstanding work

Exact owned cleanup PID set and a scratch-process scan were empty after the final matrix. Demo processes were untouched. Sent **HIEN-PC heavy slot free** directly to merge chat `e50bd7be-a834-466e-b585-016310c8965e`, following QL PPM's revised order: ppm/324 → merge ppm/322 → ppm/325.

ppm/321 remains open for the debug-stack crash. ppm/325 owns the one Telegram matrix failure. No other implementation blocker or unresolved decision. Source was not rebased: ppm/322 merges first, and rebase is deferred until user approval of the merge.
