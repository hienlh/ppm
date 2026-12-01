# P10 devices and operations

## Multi-account

| Item | Status | Evidence |
| --- | --- | --- |
| Account routes, enrollment and backup transfer | Verified | [Paired route coverage](p10-route-coverage.md) |
| Explicit switch and disabling an account during a turn | Verified | [Paired chat fixture](../tests/contracts/p5-accounts.mjs) |
| Default-shell terminal expiry | Verified | 466 server tests passed with the default zsh at `10c40230`. |
| Claude authentication | Verified | [Paired provider fixture](../tests/contracts/account-retry.mjs) checks a successful same-account token refresh and a second 401 after refresh, including the sign-in hint and final turn stop. |
| Claude usage limits and overload | Verified | The paired fixture checks the reset timestamp, the account used on the next turn, and the three retry notices with real 15, 30 and 60 second waits. |
| Codex quota and revoked login | Verified | The paired fixture checks the public error, turn stop, done subtype, signed-out flag and next-turn account. With one account, pinned TS reports a quota error followed by a done subtype of `success`. |
| Integrated server unit suite | Verified | 554 tests passed with `SHELL` unset on `51e9b17c`, based on main `4fea310b`. |
| Replay an in-flight request under a different account after a provider rejection | Verified | Owner decision (keep TS): switch at once and resend within the same turn. [Paired fixture](../tests/contracts/p10-account-switch.mjs) (`run-p1.sh p10-account-switch`) checks, on both servers, the browser events in order (`account_retry` reason and label, answer, error, turn stop, done subtype), each account's status and the account the next turn uses: Claude 429, usage limit with a reset time and API-key 401 each move to the second account; a 429 after a top-level assistant message was committed moves too and sends "Continue from where you left off." instead of the prompt, while one after streamed text only sends the original prompt again with its image; a 429 while an approval card is open moves the turn and leaves the card shown until the next message refuses it; a 429 after a follow-up was steered in resends that follow-up; a 429 then a 401 on a lone account give the 10-minute auth cooldown (refusals counted per account, not per turn); with every account limited, one switch then the final error with no backoff wait; Codex usage limit and signed-out login each reopen the thread on the next account and replay the turn, a refusal returned by `turn/start` itself switches the same way, a follow-up steered into the refused turn is steered into the replay, and with every account limited the quota error ends the turn. |
 
## Remaining families

The counts below are unique HTTP registrations in the [pinned inventory](api-inventory.md). For system and settings the counts include routes already implemented in earlier phases. Each owner must identify and pair the remaining valid requests before closing their family.

| HTTP family | Inventory count | Owner | Status |
| --- | ---: | --- | --- |
| remote-desktop | 12 | Devices | Pending family gate |
| android | 19 | Devices | Pending family gate |
| web-browser | 10 | Devices | Pending family gate |
| preview | 3 | Main | Pending family gate |
| tunnel | 11 | Main | Pending family gate |
| tunnels | 5 | Main | Pending family gate |
| share-host | 5 | Main | Pending family gate |
| tailscale | 4 | Main | Pending family gate |
| cloud | 8 | Main | Pending family gate |
| loopback | 1 | Main | Paired `p10-loopback` passed 11 checks, including delivery to the private listener and rejection of credentials and non-loopback addresses. |
| speech | 11 | Settings and integrations | Pending family gate |
| vault | 18 | Settings and integrations | Pending family gate |
| proxy | 10 | Settings and integrations | Pending family gate |
| antigravity-accounts | 10 | B | Pending family gate |
| jira | 32 | Settings and integrations | Pending family gate |
| cli | 1 | Operations | Pending family gate |
| logs | 14 | Operations | Pending family gate |
| trace | 2 | Operations | Pending family gate |
| upgrade | 2 | Operations | Pending family gate |
| debug | 1 | Operations | Pending family gate |
| system | 14 | Operations | Pending family gate |
| settings | 52 | Settings and integrations | Pending family gate |

Main owns preview and network services. Devices is the device-broker helper (9da42f6d) after tab tools. Settings and integrations is the settings helper (3417b3bf) after the settings and SQLite audit. Operations is the basic-routes helper (34979362), starting with logs and trace. B owns Antigravity and Cursor provider integration after the valid-request audit. The providers share chat routes and have no separate HTTP count beyond the account family above.

Pair the three additional WebSockets (`/ws/android`, `/ws/web-browser`, `/ws/remote-desktop`) on disposable peers, including disconnect, stale nonces and revocation. Service and upgrade operations require a VM fixture.
