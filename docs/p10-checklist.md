# P10 multi-account

| Item | Status | Evidence |
| --- | --- | --- |
| Account routes, enrollment and backup transfer | Verified | [Paired route coverage](p10-route-coverage.md) |
| Explicit switch and disabling an account during a turn | Verified | [Paired chat fixture](../tests/contracts/p5-accounts.mjs) |
| Default-shell terminal expiry | Verified | 466 server tests passed with the default zsh at `10c40230`. |
| Replay an in-flight request under a different account after a provider rejection | Pending owner decision | The owner is deciding whether to support automatic switching within a turn. |
