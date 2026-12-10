# P8 notifications (branch h2)

Reference: TypeScript at `b22b8718a85105537545ea20077409a2586a75a9`. Code: `ppm-server/src/notifications/`.

## Producer interface

`notifications::broadcast(&Server, kind, Payload, Options) -> Outcome` is the one door. `kind` is one of the eleven events in
`notifications/settings.rs`. It applies the event switch, the delay (one waiting notification per session, `own_key` or
`coalesce_key`, a newer one replaces the older), asks `still_unseen`, records the feed row and fans out to the enabled channels.
It resolves to `Sent`, `Off`, `Replaced` or `Seen`; a fire-and-forget producer spawns it. Producers pass the project NAME in
`Payload.project`, never a path. `ppm.notify` calls it as `extension` with a fresh coalesce key (`extensions/notify.rs`).

## Done and compared with the reference (`tests/contracts/p8-notifications.mjs`, 263 steps)

- Settings GET/PUT, strict patches. Feed list/paging/read/unread/read-all and `notifications:feed_changed` on `/ws/global`.
- ntfy: status, validation, health and token probe, token kept or dropped on a server change, publish, test, delete.
- Telegram: bot token (`/api/settings/telegram` GET/PUT/test), connect link, reading the bot's messages while a link is open,
  expired-link reply, chats list/remove, delivery to every chat, a failing chat not stopping the others.
- `ppm.notify`: validation, budget, deep links, session provider, "off" / "sent" / "queued", per-channel switches.
- Web Push (`GET /push`, `/push/subscribe`, `/push/unsubscribe`, `/push/test`): VAPID key row `web_push_vapid`, subscription row
  `web_push_subscriptions` (max 50, newest first, upsert by endpoint), RFC 8291 `aes128gcm` encryption (unit-tested byte for byte
  against RFC 8291 Appendix A; the contract's HTTPS push peer decrypts what each server sends), VAPID ES256 verified by the peer,
  TTL 12 h, `Urgency`, 404/410 forget the device, other failures land in `lastError`, a device with an old VAPID key is skipped,
  redirects are not followed.
- Firebase for the Android app (`GET/PUT/DELETE /fcm`, `kind: "fcm"` subscriptions): service-account RS256 assertion verified by
  the fake Google peer, access token cached (renewed 5 min early, shared by concurrent sends, dropped on a 401), data-only FCM
  HTTP v1 message with `data.ppm` cut to 3500 bytes, UNREGISTERED / token-INVALID_ARGUMENT forget the device. Google's endpoints
  can be moved only to loopback (`PPM_FCM_OAUTH_BASE`, `PPM_FCM_API_BASE`).
- Android push is end to end encrypted (ppm/94): the app sends `keys.p256dh`/`keys.auth` with its token (`upsert_fcm` replaces them with
  every subscribe), and `data.ppm` is the payload cut to `MAX_ENCRYPTED_PLAINTEXT_BYTES` (2522), encrypted like Web Push and written
  in base64url. No keys, or keys that cannot encrypt: `data: {"generic":"1"}`, no content. Bodies are checked by `fcm.rs` unit tests
  (round trip with the receiver's key, the worst case, the app's own TS fixtures) and `scripts/check-web-push-fixture.mjs`.
- The dispatcher sends push alongside Telegram and ntfy with the reference's tag rules (`ppm-<key>` for an own key, else the
  session, else the coalesce key, else random) and `Urgency: high` for approval/question/collab/spec events.
- Vault value scrubbing (`s.vault.scrubber`), public link resolution (active tunnel -> active Tailscale Service -> localhost),
  quick-tunnel `*.trycloudflare.com` click-URL rewriting in `push::service::target_url`, and real `sharedWithPPMBot` detection
  against the Assistant's Telegram bot.
- Producers wired and paired (`tests/contracts/p8-notification-producers.mjs`, `tests/contracts/p10-jira.mjs`,
  `tests/contracts/basic-chat-status.mjs`): chat `done` (incl. `turnStop`, `chat_spawns`, headless `notifyOnDone`, `stillUnseen`,
  `session_unread`, `POST .../read` clearing `notification_feed`), chat `approval_request` (`Bash`, `ppm:db_execute` with password
  redaction, `ppm:vault` lock-screen redaction), `question` (`AskUserQuestion`), `collab_approval`, `spec_review`, `jira`
  (notify watcher + debug completion), `schedule`, `design_review`, `extension`, and watch `done`.

## Remaining notes

- `memory` (host memory watchdog) and `schedule_created` (AI-created session schedule MCP notice) remain unwired until their
  backing features land.

## Differences from the reference

| Case | TypeScript | Rust |
|---|---|---|
| ntfy server with a non-ASCII host | punycodes it | refused (`Enter the server's address…`) |
| ntfy refusal with no JSON `error` | HTTP status text from the response | canonical reason phrase for 400/401/403/404/429/500/502/503, else `error` |
| ntfy / Telegram network failure wording | the JavaScript fetch message | curl's message (token redacted) |
| Provider of a session named by `ppm.notify` | recorded provider, default provider | checks `codex_sessions`, `other_chat_providers`, `chat_sessions` |
| Delivery answer to `ppm.notify` | the outcome when known inside 2 s, else `queued` (TS's first delivery probes Tailscale and can pass 2 s) | same rule; the contract requires Rust to say `sent` for undelayed events and judges the reference by the clock |
| Push endpoint host with non-ASCII characters | WHATWG URL (punycode) | the `url` crate's WHATWG parser, same |
| FCM service-account key under 2048 bits | WebCrypto imports it | refused as unreadable (`ring` needs 2048+; Google issues 2048) |
| Push network-failure wording in `lastError` | the JavaScript fetch message | curl's message; the contract masks it |

## Running

    scripts/locked-cargo.sh fetch                     # only after a Cargo.toml edit; every other mode is --locked
    scripts/locked-cargo.sh test                      # unit tests
    scripts/locked-cargo.sh build <private-dir>       # builds this checkout, proves origin, copies the binary
    PPM_RS_BINARY=<private-dir>/ppm-server tests/contracts/run-h2-notifications.sh

The target directory is h2's own, `$HOME/.cache/ppm-rs-h2-target`; btrfs "Device unallocated" is read in exact bytes (`-b`,
at least 10737418240). `locked-cargo.sh` holds `$HOME/.cache/ppm-rs-target/.ppm-build-copy.lock` from before the capacity checks to the end of the
copy. Cargo hashes a workspace member without its checkout path, so checkouts sharing a target directory share one unit and a
build by one makes the others "fresh": h2 once copied an h1 binary that lacked h2's code. The script adds a per-checkout
`-C metadata` and refuses a binary whose recorded build directory is not this checkout's (or is a sibling's).
The Web Push peer uses HTTPS with a certificate the runner generates and both servers are told to trust (`NODE_EXTRA_CA_CERTS`,
`CURL_CA_BUNDLE`); no verification is switched off. The runner refuses a binary whose sha256 differs from the record written beside it.
