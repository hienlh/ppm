# ppm/327: queued Claude startup and account holds

Branch: `fix/ppm327-cap-switch`, base `0d0c6eda2`. Separate follow-up to the urgent usage hotfix; validation/review still in progress.

## Diagnosis

The release already releases a Claude pin at its PPM cap before choosing an account; this is independent of max_retry. A baseline actor test with a warm Jim process, cap95%, Alden95% used/cap100%, options_changed close and two queued deliveries passed on the release for retry0 and3. Those conditions alone did not reproduce the live incident.

The SDK host query.open waits for the SDK's process-spawn callback or query exit, before Rust reaches its timed initialization handshake. If neither arrives, the actor remains Initializing and cannot consume the queued messages. A fake SDK test without the callback failed with the old code and passes with a bounded startup deadline and cleanup. This proves the mechanism, not that it caused the live incident: persisted old turn-start logs omitted session/delivery ids, so starts after14:25 cannot be attributed conclusively.

No Nxsys message content was read and no action was taken on its chat. Recovery instructions were sent to the manager: user Stop, Switch account to an eligible account, then Send now/resend. Changing retry/cooldown settings does not restart an already blocked actor.

## Changes

- Bound SDK process-start waiting to60seconds, close on timeout, classify the error structurally in Rust. Preserve queued messages in a paused state and record a clear startup failure.
- Always show cap/startup holds in chat. Create one Waiting on you report only without a browser viewer: immediately for schedule/session/Assistant-created chats, otherwise after five minutes held. Resolve old reports inline on resume, using an immediate transaction to cancel the incident and resolve its cards. Report failure never replaces the cap stop. Pending notification timers are cancelled on resume.
- Log explicit session and delivery ids in persisted turn-start lines.
- Read accounts.max_retry for real provider-failure account switches. Preserve Settings semantics:0 means all eligible accounts; a positive number limits switches per turn. Pre-request cap selection does not spend this budget. TS getMaxRetry also had no chat consumer; the old Assistant label incorrectly said0 disabled retries.
- Add read-only `chat_account_status` with sanitized account/cap/hold/queue state, and `chat_switch_account` with an always-required approval card (Full mode included), scoped lookup, atomic expected-binding comparison and existing provider/cap eligibility checks. It changes the next message's binding, not the current turn.

## Validation pending

Claude Opus source review approved `93b061027`; `3d4de1bd4` adds only three explicit provider-lint explanations. Earlier `8aa6eed9f` passed 27 targeted Rust tests (cap selection, retry budgets, account switching, held-card policy, startup timeout and route policy). Its provider-lint run found those three missing explanations, now corrected. SDK regression passed on both Mac and Windows.

Final native gate on `3d4de1bd4` started at 16:58 UTC on 15 December. Its disk watchdog stopped Cargo during test compilation when free disk fell below 5 GB. Final tests, lint and plain non-test build did not complete: this branch is NOT ready to merge. At 17:16 UTC, the owned runner/Cargo/rustc PIDs were gone and the reserved slot was returned to ppm/334. Log: `/tmp/ppm327-test.log`. The old `/tmp/ppm327-clippy.log` contains baseline errors from an earlier run, not a result of this final attempt. No cap-switch Windows executable has been produced.

The separate usage hotfix `fix/ppm327-usage-hotfix` at `86c1aa12c` is fully green and has its verified Windows artifact. Its completed Mac cross-build cache was removed to free disk; the staged executable on D: remains intact. Final cap validation needs disk headroom and another reserved slot. No merge, push or install performed.

## Known limits

Claude has no project account allowlist; Nxsys business-only is manager policy. This patch does not invent one. The usage hotfix report proposes a separate scoped setting and Assistant control.
