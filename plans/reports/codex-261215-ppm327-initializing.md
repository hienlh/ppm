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

Initial targeted Rust tests passed on the Mac; SDK regression passed on both Mac and Windows. Plain clippy encounters baseline invisible_characters/never_loop errors, which the usage hotfix documents. Final review, plain build, final tests and Windows artifact remain to do.

## Known limits

Claude has no project account allowlist; Nxsys business-only is manager policy. This patch does not invent one. The usage hotfix report proposes a separate scoped setting and Assistant control.
