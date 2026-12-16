# ppm/327: queued Claude startup and account holds

Branch: `fix/ppm327-cap-switch`, base `af6c75ce6`, validated build tip `9299a11ce63f75892a61b92e20e73b6a5c9b9571`. Separate follow-up to the installed usage hotfix.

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

## Validation

Clean rebase onto `af6c75ce6` (installed usage hotfix + ppm/331): no conflicts, all five patches unchanged in `git range-diff`. Shared accounts and Assistant files remain in scope. Claude Opus approved the source at `93b061027`; the following code commit adds only three provider-lint explanations.

On the rebased tip, the Mac gate passed with `CARGO_BUILD_JOBS=4` and `RUST_MIN_STACK=16777216`:

- 28 targeted Rust tests: capped (19), account_retry (2), account_switch (2), account_hold_report (3), startup_timeout (1), chat_routes_all_pass_rule_problem (1).
- All 28 provider_lint tests, including repository scan.
- Clippy with existing baseline allowances only: `-A clippy::invisible_characters -A clippy::never_loop`.
- Plain non-test `cargo build -p ppm-server` (4m 13s).
- Windows `release-fast` cross-build on Rust 1.100.1, target `x86_64-pc-windows-gnu`, packages ppm-server and ppm-walk (13m 21s, exit 0).
- SDK process-start regression previously passed on both Windows and Mac; its patch is unchanged by the rebase.

Windows executable SHA256: `9e80c0fb73121118b4de7479dcdcfc7d1955f488af111c43eb28488ff7d815c9`.
Mac artifact: `/Users/hienlh/ppm-target-327-win/x86_64-pc-windows-gnu/release-fast/ppm-server.exe`.
Windows staging: `D:/ppm-wt/ppm327-cap-artifact/ppm-server.exe` (copied; local SHA256 matches the Mac artifact).
Logs: `/tmp/ppm327-test.log`, `/tmp/ppm327-clippy.log`, `/tmp/ppm327-build.log`, `/tmp/ppm327-cap-winbuild.log`; both rebased gate exit files contain 0. Local test evidence: `D:/ppm-wt/ppm327-cap-artifact/native-tests.log`.

Assistant protection: `chat_account_status` is read-only; `chat_switch_account` always requires an approval card, including Full mode. No merge, push or install performed by this chat. The usage hotfix was installed separately with ppm/331 in `af6c75ce6`.
## Known limits

Claude has no project account allowlist; Nxsys business-only is manager policy. This patch does not invent one. The usage hotfix report proposes a separate scoped setting and Assistant control.
