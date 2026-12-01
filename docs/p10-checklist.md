# P10 multi-account

| Item | Status | Evidence |
| --- | --- | --- |
| Account routes, enrollment and backup transfer | Verified | [Paired route coverage](p10-route-coverage.md) |
| Explicit switch and disabling an account during a turn | Verified | [Paired chat fixture](../tests/contracts/p5-accounts.mjs) |
| Default-shell terminal expiry | Verified | 466 server tests passed with the default zsh at `10c40230`. |
| Claude authentication | Verified | [Paired provider fixture](../tests/contracts/account-retry.mjs) checks a successful same-account token refresh and a second 401 after refresh, including the sign-in hint and final turn stop. |
| Claude usage limits and overload | Verified | The paired fixture checks the reset timestamp, the account used on the next turn, and the three retry notices with real 15, 30 and 60 second waits. |
| Codex quota and revoked login | Verified | The paired fixture checks the public error, turn stop, done subtype, signed-out flag and next-turn account. With one account, pinned TS reports a quota error followed by a done subtype of `success`. |
| Integrated server unit suite | Verified | 554 tests passed with `SHELL` unset on `51e9b17c`, based on main `4fea310b`. |
| Replay an in-flight request under a different account after a provider rejection | Pending owner decision | The owner is deciding whether to support automatic switching within a turn. |
