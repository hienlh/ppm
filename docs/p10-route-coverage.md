# P10 account route coverage

The terminal detach regression reproduced before the fix with `SHELL=/bin/zsh`. The PTY killer sent only SIGHUP, leaving the interactive child alive past the five-second test timeout. Expiry now gives the shell 500 ms to exit, then sends SIGKILL through its original pidfd. With `SHELL` unset (the server defaults to zsh), all 466 server tests passed in the isolated fixture namespace.

The paired fixture enumerates the pinned TypeScript route declarations at `b22b8718` and sends an authenticated request to each listener. Both listeners returned the status shown for all 40 requests. Requests for account-specific routes use an unknown fixture ID. Enrollment and transfer scenarios in the same suite exercise successful requests separately.

| Method | Route | Paired status | Fixture |
| --- | --- | --- | --- |
| GET | `/api/accounts` | 200 | p5-accounts |
| GET | `/api/accounts/active` | 200 | p5-accounts |
| POST | `/api/accounts/pick` | 200 | p5-accounts |
| GET | `/api/accounts/settings` | 200 | p5-accounts |
| PUT | `/api/accounts/settings` | 200 | p5-accounts |
| POST | `/api/accounts` | 400 | p5-accounts |
| GET | `/api/accounts/oauth/start` | 302 | p5-accounts |
| GET | `/api/accounts/oauth/url` | 200 | p5-accounts |
| POST | `/api/accounts/oauth/exchange` | 400 | p5-accounts |
| GET | `/api/accounts/oauth/callback` | 302 | p5-accounts |
| POST | `/api/accounts/oauth/refresh/:id` | 400 | p5-accounts |
| POST | `/api/accounts/export` | 403 | p5-accounts |
| POST | `/api/accounts/import` | 400 | p5-accounts |
| GET | `/api/accounts/usage` | 200 | p5-accounts |
| GET | `/api/accounts/:id/usage` | 200 | p5-accounts |
| GET | `/api/accounts/:id/usage-history` | 200 | p5-accounts |
| POST | `/api/accounts/:id/limit-reset` | 400 | p5-accounts |
| POST | `/api/accounts/:id/verify` | 404 | p5-accounts |
| POST | `/api/accounts/test-export` | 403 | p5-accounts |
| POST | `/api/accounts/test-raw-token` | 400 | p5-accounts |
| POST | `/api/accounts/:id/test-token` | 404 | p5-accounts |
| DELETE | `/api/accounts/:id` | 200 | p5-accounts |
| PATCH | `/api/accounts/:id` | 400 | p5-accounts |
| GET | `/api/codex-accounts` | 200 | p5-accounts |
| GET | `/api/codex-accounts/usage` | 200 | p5-accounts |
| POST | `/api/codex-accounts/pick` | 200 | p5-accounts |
| PATCH | `/api/codex-accounts/:id` | 400 | p5-accounts |
| POST | `/api/codex-accounts/:id/reset-credit` | 404 | p5-accounts |
| PUT | `/api/codex-accounts/strategy` | 400 | p5-accounts |
| POST | `/api/codex-accounts/api-key` | 400 | p5-accounts |
| POST | `/api/codex-accounts/device-login` | 400 | p5-accounts |
| GET | `/api/codex-accounts/device-login/:id/status` | 200 | p5-accounts |
| DELETE | `/api/codex-accounts/device-login/:id` | 200 | p5-accounts |
| POST | `/api/codex-accounts/browser-login` | 400 | p5-accounts |
| POST | `/api/codex-accounts/browser-login/:id/callback` | 400 | p5-accounts |
| GET | `/api/codex-accounts/browser-login/:id/status` | 200 | p5-accounts |
| DELETE | `/api/codex-accounts/browser-login/:id` | 200 | p5-accounts |
| POST | `/api/codex-accounts/export` | 403 | p5-accounts |
| POST | `/api/codex-accounts/import` | 400 | p5-accounts |
| DELETE | `/api/codex-accounts/:id` | 200 | p5-accounts |
