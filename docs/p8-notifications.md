# P8 notifications (branch h2)

Reference: TypeScript at `b22b8718a85105537545ea20077409a2586a75a9`. Code: `ppm-server/src/notifications/`.

## Producer interface

`notifications::broadcast(&Server, kind, Payload, Options) -> Outcome` is the one door. `kind` is one of the eleven events in
`notifications/settings.rs`. It applies the event switch, the delay (one waiting notification per session, `own_key` or
`coalesce_key`, a newer one replaces the older), asks `still_unseen`, records the feed row and fans out to the enabled channels.
It resolves to `Sent`, `Off`, `Replaced` or `Seen`; a fire-and-forget producer spawns it. Producers pass the project NAME in
`Payload.project`, never a path. `ppm.notify` calls it as `extension` with a fresh coalesce key (`extensions/notify.rs`).

## Done and compared with the reference (`tests/contracts/p8-notifications.mjs`, 147 steps)

- Settings GET/PUT, strict patches. Feed list/paging/read/unread/read-all and `notifications:feed_changed` on `/ws/global`.
- ntfy: status, validation, health and token probe, token kept or dropped on a server change, publish, test, delete.
- Telegram: bot token (`/api/settings/telegram` GET/PUT/test), connect link, reading the bot's messages while a link is open,
  expired-link reply, chats list/remove, delivery to every chat, a failing chat not stopping the others.
- `ppm.notify`: validation, budget, deep links, session provider, "off" / "sent" / "queued", per-channel switches.

## Not done

- Web Push and FCM. Their routes (`/api/notifications/push*`, `/api/notifications/fcm`) still fall to the catch-all 501.
- Vault scrubbing of values in a payload (needs the P10 vault). Producers in other phases (chat, schedules, specs, memory).
- The tunnel / Tailscale link base: links are `http://localhost:<port>` until P10 supplies a public base.

## Differences from the reference

| Case | TypeScript | Rust |
|---|---|---|
| ntfy server with a non-ASCII host | punycodes it | refused (`Enter the server's address…`) |
| ntfy refusal with no JSON `error` | HTTP status text from the response | canonical reason phrase for 400/401/403/404/429/500/502/503, else `error` |
| ntfy / Telegram network failure wording | the JavaScript fetch message | curl's message (token redacted) |
| Provider of a session named by `ppm.notify` | recorded provider, default provider | `codex` when a Codex row exists, else `claude` |
| `sharedWithPPMBot` | compares with the Assistant's bot | always `false` (no Assistant Telegram bot yet) |
| Delivery answer to `ppm.notify` | `queued` whenever delivery outlasts 2 s (TS probes Tailscale first) | same 2 s window; delivery is faster, so usually `sent` |

## Running

    scripts/locked-cargo.sh test                      # unit tests
    scripts/locked-cargo.sh build <private-dir>       # builds this checkout, proves origin, copies the binary
    PPM_RS_BINARY=<private-dir>/ppm-server tests/contracts/run-h2-notifications.sh

`locked-cargo.sh` holds `$HOME/.cache/ppm-rs-target/.ppm-build-copy.lock` from before the capacity checks to the end of the
copy. Cargo hashes a workspace member without its checkout path, so checkouts sharing a target directory share one unit and a
build by one makes the others "fresh": h2 once copied an h1 binary that lacked h2's code. The script adds a per-checkout
`-C metadata` and refuses a binary whose recorded build directory is not this checkout's (or is a sibling's).
The runner refuses a binary whose sha256 differs from the record written beside it.
