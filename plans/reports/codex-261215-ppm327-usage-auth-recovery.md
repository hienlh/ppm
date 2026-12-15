# ppm/327: usage authentication recovery and visible skip reasons

Branch: `fix/ppm327-usage-auth-recovery`, based on installed `af6c75ce6`. Hold for the next install round with cap-switch and ppm/334.

## Findings

Live-log inspection emitted only account IDs, timestamps and classified states. No database or credential file was opened.

- Account `4908e472` read usage successfully every sweep from 18:35 through 19:06 on the installed hotfix, then received HTTP 401 at 19:11:59. Token retrieval, usage headers and missing-scope fallback were unchanged by that hotfix. The log proves provider rejection, but cannot distinguish expiry from revocation. A refresh may recover it; re-login is needed if refresh fails.
- No account `21b84357`/Bruno usage or cooldown entry appeared in the last 40,000 log lines. Its exact state remains unverified. The periodic sweep silently skipped reauth accounts and failed expired-token refreshes; non-OAuth access silently returned empty usage. Disabled accounts were skipped during import but lacked a periodic-sweep guard. Cooldown skips already used account IDs and logged their remaining delay.

## Change

Persist a sanitized in-memory usage error for each skipped account with fixed reason codes: disabled, reauth, refresh_failed, no_oauth_access. Log only account ID and reason. Existing account cards display this error alongside previous readings. Disabled accounts do not reach the provider in periodic sweeps.

On usage HTTP 401, refresh once under the existing OAuth operation lock, reload the saved access token, and retry usage once. No recursion through the usage mutex and no credential comparison. Only failed refresh asks the user to sign in again; another 401 after successful refresh remains a usage failure without looping. Successful reading clears the prior error.

## Validation

Mac: 5 new recovery tests, 17 Claude usage tests, 1 refresh-gap test and all 28 provider_lint tests passed. Clippy passed with existing baseline allowances (`invisible_characters`, `never_loop`). Plain non-test `cargo build -p ppm-server` passed (3m 01s); the complete native gate exited 0. Claude Opus review remains pending and is paused by the manager until after 14:00 UK on 16 December 2026. No Windows build is planned while held. Tests cover four skip cases, successful refresh/retry, refresh rejection, a missing refresh token, and a second 401 without another refresh. No build or install on HIEN-PC.