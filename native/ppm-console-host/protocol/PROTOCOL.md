# PPM Console Host protocol, version 1

The viewer (browser) and the service (`ppm-console-host`, SYSTEM) speak this protocol over two paths:

- **direct:** `wss://<machine>.<tailnet>.ts.net:8444/ws`, over Tailscale, page served by the service;
- **relay:** `wss://<ppm>/ws/console-host-relay` → PPM server → named pipe
  `\\.\pipe\ProtectedPrefix\Administrators\ppm-console-host-relay` → service. PPM copies bytes and reads nothing.

Both pipes live under `ProtectedPrefix\Administrators`: only an administrator or SYSTEM can create a name
there, so a normal user's process cannot claim the name before the service starts and pose as it.

Both paths run the same handshake and the same sealed stream. This file is normative. The Rust crate
(`src/handshake.rs`, `sealed_frame.rs`, `media_header.rs`, `relay_framing.rs`, `viewer_messages.rs`,
`service_messages.rs`, `webauthn_verify.rs`) implements it, and `vectors/*.json` pins every byte. Types for
TypeScript: `console-host-protocol.ts` (types only).

Encodings used everywhere:
- binary fields inside JSON: **base64url without padding**;
- public keys: 65-byte uncompressed P-256 points (`0x04 || x || y`), i.e. WebCrypto `exportKey("raw")`;
- integers in binary headers: **big-endian**;
- JSON tags: `t` for messages, `k` for input events, values in kebab-case; field names in camelCase.

## 1. Frames

Every WebSocket message is **binary**. Its first byte is the kind.

| Kind | Name | Layout | Who |
| `cursor{on}` | Draw the host's mouse pointer into the pictures. On at the start of every session, whatever the previous viewer chose; only `on: false` hides it. Answered `cursor{on}`, or `blocked{unsupported}` when `caps.cursor` is false |
|---|---|---|---|
| `0x01` | plain | `0x01 \|\| UTF-8 JSON`, JSON ≤ 4096 bytes | `hello`, `challenge`, a `bye` before keys exist |
| `0x10` | control | sealed, plaintext = UTF-8 JSON | both |
| `0x11` | video | sealed, plaintext = 24-byte header + picture | service → viewer |
| `0x12` | audio | sealed, plaintext = 16-byte header + Opus packet | service → viewer |

**Sealed frame:** `kind (1) || counter (u64 BE, 8) || AES-256-GCM(plaintext) || tag (16)`.
- One key per direction (section 3). Nonce (12 bytes) = `00 00 00 00 || counter (u64 BE)`. AAD = the kind byte.
- Each direction's counter starts at **0** and goes up by **exactly 1** per frame. A repeated, skipped or
  lower counter, a tag that fails, or an unknown kind: close the connection. No error frame is sent.
- Size limits: anything the service sends ≤ 4 MiB; what it accepts from the viewer ≤ 16 KiB before the
  session, then ≤ 1 MiB + 4 KiB (a `clipboard`); every other viewer message ≤ 64 KiB once decrypted.

**Relay pipe records:** one WebSocket message = one record, `u32 BE length || frame`. Length 0 or over
4 MiB is refused. PPM must not parse, log or alter frames (`vectors/relay.json`).

## 2. Handshake

```
viewer                                                 service
  plain   hello{v:1, path, clientEph}            ──►
          ◄──  plain   challenge{v, serviceEph, serviceStatic, staticSig, nonce, rpId, origin, active, coreVersion}
  [both derive th, keys; everything below is sealed control]
  auth{credId, authenticatorData, clientDataJSON, signature}         ──►   ◄── session{…}
  or enroll-begin{codeProof, rpId?, origin?} ──► ◄── enroll-options{serviceProof, …}
     enroll-finish{credId, authenticatorData, clientDataJSON, alg, publicKey, name?} ──► ◄── enrolled{credId}, session{…}
  or resume{ticketId, proof}                                         ──►   ◄── session{…}
```

1. **`hello`** must be the first frame, within 5 s of connecting. `path` is `"direct"` on `:8444` and
   `"relay"` through PPM; the service refuses a `path` that does not match the door it arrived at.
   `v ≠ 1` → `bye{reason:"version"}`. **A viewer that receives it must not reconnect by itself**: it is out
   of date, and every retry counts toward the path's short lockout.
2. **`challenge`**: `nonce` is 32 random bytes, single use, valid 60 s. `serviceStatic` is the service's
   long-term P-256 key (made at install, admin-only file). Direct: `rpId` = MagicDNS name, `origin` =
   `https://<rpId>:8444`. Relay: both `null`; each relay passkey keeps the origin it was enrolled on.
   `active: true` means a session is open; a successful `auth` replaces it (`bye{reason:"replaced"}` to the old one).
3. **Transcript hash**, fixed-length fields only:
   `th = SHA-256("ppm-console-host/1 transcript" || 0x00 || pathByte || clientEph || serviceEph || serviceStatic || nonce)`,
   `pathByte` = `0x01` direct, `0x02` relay, `0x03` tunnel. `hello.path` names the door the page was served on: `direct`
   for the service's own page over Tailscale, `tunnel` for the service's own page on the owner's Cloudflare hostname,
   `relay` through PPM. A `hello.path` other than the door it arrived on is refused (`bye{protocol}`) before any key is made.
   The tunnel door has its own passkeys (enrolled under its hostname), codes, tickets and limits (section 2.4). By
   default a tunnel session acts with the signed-in user's rights (`session.capped: true`): input on sign-in, lock, UAC, the secure
   desktop and admin windows, Ctrl+Alt+Del and privacy mode get `blocked{needs-direct}`. An administrator can give the door
   full rights (`set-tunnel --full`, admin pipe); then it acts like the direct path.
   The tunnel door is served at `https://<hostname>/` through the owner's Cloudflare tunnel, which reaches the service
   on `127.0.0.1:8445` only from the tunnel service's own `cloudflared.exe`. Its page carries
   `<meta name="ppm-console-door" content="tunnel">`, written by the service: the viewer reads its door there, never
   from the address. The page may be framed only by the PPM origins given to `set-tunnel` (`frame-ancestors`), the
   WebSocket `Origin` must be `https://<hostname>`, and each visitor address holds at most 2 open connections and gets 20 connections a minute and a 15-minute
   hold after 5 failed sign-ins (IPv6 counted per /64). A failure before sign-in on the tunnel door never locks or turns
   off the door itself, since anyone on the Internet can fail there; 20 of them from anywhere withdraw its open
   enrollment codes.
4. **Static signature**: ECDSA P-256/SHA-256 over `"ppm-console-host/1 static-sig" || 0x00 || th`, sent as the
   64-byte `r || s` (WebCrypto `verify({name:"ECDSA", hash:"SHA-256"}, …)`). The viewer **must** compare
   `serviceStatic` with the key it pinned at enrollment for this machine and path, and verify `staticSig`,
   before calling WebAuthn. A mismatch is an attack or a reinstall: stop, ask to enroll again.
5. **Session keys**: `shared = ECDH(clientEph, serviceEph)` (32-byte x coordinate, WebCrypto `deriveBits(…, 256)`),
   then HKDF-SHA-256 with `salt = th`: `info = "ppm-console-host/1 c2s"` → viewer→service key,
   `info = "ppm-console-host/1 s2c"` → service→viewer key, 32 bytes each.
6. **WebAuthn challenges**: `auth = SHA-256("ppm-console-host/1 auth" || 0x00 || th)`,
   `enroll = SHA-256("ppm-console-host/1 enroll" || 0x00 || th)`. The viewer computes them; they are never sent.

All labels are ASCII. `vectors/handshake.json` has both paths with fixed private keys.

### 2.1 `auth`

`navigator.credentials.get({publicKey:{challenge: auth, rpId, userVerification:"required"}})`, then send the
four fields of the assertion. The service checks, in this order (`vectors/passkeys.json`):
- the credential exists and was enrolled for **this path** (a passkey of one door never opens another);
- `clientDataJSON.type == "webauthn.get"`, `challenge` matches, `origin` equals the enrolled origin
  (`crossOrigin: true` is allowed on the direct path, where the viewer runs framed inside PPM; on the tunnel door only
  when `topOrigin` is one of the PPM origins given to `set-tunnel`; on the relay it is refused);
- `authenticatorData`: rpIdHash = SHA-256(enrolled rpId), flags UP **and** UV;
- backup state (BS) requires backup eligibility (BE); BE must match the stored value. Older stores learn
  BE only after a valid assertion. Synced (BE) credentials may return zero or non-monotonic counters;
  device-bound credentials still require the counter to advance when either value is non-zero;
- signature over `authenticatorData || SHA-256(clientDataJSON)`: ES256 (DER, either `s` form) or EdDSA.

Failed passkey checks return a fixed `bye.reason`: `auth-unknown-credential`, `auth-wrong-path`,
`auth-origin`, `auth-rp-id`, `auth-counter`, `auth-signature`, `auth-user-verification`,
`auth-challenge`, `auth-backup-flags`, or `auth-invalid-response`. An unusable enrollment code
returns `auth-invalid-code`. These contain no client-supplied details. Older peers may send `auth-failed`.

### 2.2 Enrollment

A one-time code, 12 characters of Crockford base32 (`0-9 A-Z` without `I L O U`), shown `XXXX-XXXX-XXXX`,
valid 10 minutes. The viewer normalizes what was typed: upper-case, drop `-` and spaces, `O`→`0`,
`I`/`L`→`1`; anything else is invalid (`vectors/codes.json`). Codes come from the installer, the admin
command `enroll-code` (both through the admin pipe, section 5: elevated administrators only), or a session with
full rights: **direct** or **relay**, never the tunnel door (`enroll-code-request{path?}`, at most
three per session, then `blocked{rate-limited}`). PPM never issues one. Codes live only in the service's memory,
and each remembers who asked for it: the enrollment it leads to logs `<Path> passkey enrolled: <id> (<name>) with
a code from <issuer>`, the issuer being `an administrator (admin pipe)` or `<Path> passkey <id> (<name>)`.

The optional requested `path` is `direct` or `relay`; omitted means `relay` for older viewers.
A direct session may request either. A relay session can request only relay (with the fresh scan below).
The viewer requests its current door and labels the returned code's actual path. A direct invitation does
not require administrator access, but the new device still needs the owner's Tailscale identity and code.
Tunnel invitation privileges are unchanged. No device is automatically enrolled.

On the **relay** a code needs a fresh scan, because the viewer there is PPM's page and anything running on it could
ask. `enroll-code-request` is answered `enroll-code-challenge{n, nonce, windowMs}`, never
with a code. The viewer signs `enrollCodeChallenge = SHA-256("ppm-console-host/1 enroll-code-confirm" || 0x00 || th ||
sessionId (16 bytes) || n (u32 BE) || nonce)` with the passkey that opened the session (user verification required)
and sends `enroll-code-confirm{n, credId, authenticatorData, clientDataJSON, signature}`; only then is `enroll-code`
sent (`vectors/confirm.json`, `enrollCodeCases`). The sign-in does not count. A newer request replaces the challenge
before it, a challenge belongs to the connection it was given on (a resume starts without one) and is answered once,
and a cancelled or failed scan sends nothing, so no code comes. A genuine scan that arrives after `windowMs` (60 s)
gives no code and is answered `blocked{unsupported}`, without blame. An `enroll-code-confirm` that does not check out
(no challenge, a stale or replayed one, one from another connection or passkey, a bad or undecodable signature)
closes the connection `auth-failed` and counts as a failed sign-in on the relay. The direct path still answers with
the code at once.

What this does not stop: a script on PPM's page can still call WebAuthn for the relay's name at any moment, and the
browser's prompt cannot say what the scan is for. It guarantees that a code needs the person to scan, not that they
know why they are scanning.

An enrollment link carries the code in its fragment, which no server sees: `https://<PPM>/?consoleHostEnrol=relay#code=<code>`
for the relay (PPM opens Remote Desktop on the relay and fills the code in), `<service page>/#code=<code>` for the
direct path and the tunnel door. `enroll-code` prints it as a QR code under its JSON reply when the page is known:
the relay's needs PPM's address (`enroll-code relay <https://address>`, admin pipe `ppmOrigin`: checked like a relay
viewer's origin, and no IP address, trailing dot or port 0), else a PPM address an administrator gave `set-tunnel`.
Never an address a relay viewer stated at enrollment, which anyone with a relay session chooses. A session's codes
never push out an administrator's when a path is full.

- `codeKey = HKDF-SHA-256(ikm = normalized code (ASCII), salt = th, info = "ppm-console-host/1 enroll-code")`, 32 bytes;
- `codeProof = HMAC-SHA-256(codeKey, "ppm-console-host/1 enroll-client" || 0x00 || th)`;
- `serviceProof = HMAC-SHA-256(codeKey, "ppm-console-host/1 enroll-service" || 0x00 || th)`.

`enroll-begin{codeProof, rpId?, origin?}`: on the relay the viewer states its own `rpId` and `origin` (the
stable HTTPS name PPM is reached at; `trycloudflare.com` and plain HTTP are refused). On direct they are
omitted or must equal the service's. The service tries each live code for this path in constant time.
The viewer pins `serviceStatic` **only after** `serviceProof` checks out.

`enroll-options` carries what `credentials.create` needs: `rpId`, `rpName`, `userId`, `userName`,
`userDisplayName`, `algs` (`[-7, -8]`), `timeoutMs`. `userId` is always
`SHA-256("ppm-console-host/1 user-handle" || 0x00 || serviceStatic)`, so a viewer with no pin yet (a frame
inside PPM, a new browser profile) can compare the `userHandle` an assertion returns with
`SHA-256(label || 0x00 || challenge.serviceStatic)` and pin from that instead of enrolling again
(`vectors/handshake.json`, `userHandle`). Use `challenge = enroll`, `residentKey:"required"`,
`userVerification:"required"`, `attestation:"none"`.

`enroll-finish`: `credId`, `authenticatorData` (`response.getAuthenticatorData()`), `clientDataJSON`, `alg`
(`getPublicKeyAlgorithm()`), `publicKey` (SPKI, `getPublicKey()`), optional `name` (≤ 64 chars). The service
checks type `webauthn.create`, challenge, origin, rpIdHash, UP+UV+AT, and that `credId` is the one inside
`authenticatorData`. It then sends `enrolled` and opens the session: no second fingerprint scan.

### 2.3 Resume

Inside a session the service sends `resume-ticket{ticketId, secret, expiresInMs}`. If the connection drops,
the viewer has 60 s to reconnect: `hello`, `challenge`, then `resume{ticketId, proof}` with
`proof = HMAC-SHA-256(secret, "ppm-console-host/1 resume" || 0x00 || th)`. A ticket works once, on the same
path, and a fresh ticket follows. After 60 s, scan again.

### 2.4 Failures and limits before the session

Any failure → `bye{reason:"auth-failed"}` (sealed if keys exist) and close; the reason is in the service's
log, never on the wire. Failures are counted **per path**: after 5, the path is closed 15 minutes, doubling
each time; 20 in a day turns that path off until an admin turns it back on. The other paths are not affected.
The **tunnel door** is the exception: anyone on the Internet can fail there, so a failure before sign-in counts only
against the sender's address (20 connections a minute, at most 2 open at once, a 15-minute hold after 5 failed sign-ins,
IPv6 counted per /64) and never closes the door; 20 such failures from anywhere withdraw its open enrollment codes.
Whole handshake budget: 120 s. At most 4 handshakes in flight per path; more → plain `bye{reason:"busy"}`.
A wrong `version` counts toward the short block only, never toward turning the path off for the day. Before
sign-in, frames over 16 KiB are refused (on the relay pipe, from the record header, before the body is read).
An administrator clears a lockout with `ppm-console-host.exe reopen <direct|relay|tunnel>` (admin pipe).

## 3. Session

`session` arrives first. **`control` starts `false` (view only)**: the service drops every input and `sas`
and answers `blocked{reason:"view-only"}` until the viewer sends `control{enabled:true}`. Releases
(key-up, button-up, `release-all`) always pass, so nothing stays held down.

**The relay has the direct path's rights** (the owner's decision, security design D18.4): a relay session
acts on every surface, sign-in, lock, UAC, the secure desktop and admin windows included, sends Ctrl+Alt+Del
and may turn privacy mode on; `session.capped` is `false`, as on the direct path. Every path sees every
surface.

**A capped session acts with the signed-in user's rights.** Only the tunnel door is capped, by default
(`session.capped: true`; an administrator can give it full rights, section 2.4). On a capped session, input
and `sas` on a **sensitive** surface (`login`, `lock`, `uac`, `secure`, `elevated`) are dropped with
`blocked{reason:"needs-direct", surface}`; on the normal desktop, a click or key that lands on an admin
window is refused where it is injected and reported as `blocked{reason:"needs-direct", surface:"elevated"}`.
Releases always pass. `confirm-begin` on a capped session is answered `blocked{reason:"needs-direct"}` (on a
session with full rights, `blocked{unsupported}`: there is nothing to confirm) and `caps.confirm` is `false`.
Acting on sensitive surfaces is the job of a session with full rights: the direct path or the relay.

### 3.1 Confirming an action on a capped session (not offered)

Kept in the protocol and in the service, switched off (`caps.confirm: false`): no current service sends
`confirm-challenge`. When a service offers it (`caps.confirm: true`), input and `sas` on a **sensitive** surface (`login`, `lock`, `uac`,
`secure`, `elevated`) are dropped with `blocked{reason:"needs-confirm", surface}` unless a confirmation for
that surface is open. Releases always pass. A session with full rights never asks.

1. Viewer → `confirm-begin` (no fields: the service picks what is confirmed, never the viewer). On a
   sensitive surface it confirms that surface. On the normal desktop it confirms `elevated`: there,
   capped input is checked where it is injected, and a click aimed at an admin window that is not in
   front or under the pointer (or a key while one is in front) is refused and reported as
   `blocked{reason:"needs-confirm", surface:"elevated"}`. A confirmation for `elevated` holds across the
   normal desktop with or without an admin window in front.
2. Service → `confirm-challenge{n, nonce, surface, windowMs, process}`. `n` counts confirmations in this
   session from 1; `nonce` is 32 random bytes, valid 60 s, one use. `process` is, on the normal desktop, the
   admin program the refused click aimed at (`taskmgr.exe`), to be shown before the fingerprint; `null`
   otherwise. Only a refused **click** names a target, only once, and for at most 15 s; a mouse move over
   an admin window is dropped silently and names nothing.
3. Viewer computes `challenge = SHA-256("ppm-console-host/1 confirm" || 0x00 || th || sessionId || surfaceByte || n (u32 BE) || nonce)`,
   where `th` is **this connection's** transcript hash, `sessionId` is `session.sessionId` base64url-decoded
   (16 bytes) and `surfaceByte` is desktop 0, login 1, lock 2, uac 3, cad 4, elevated 5, secure 6, unknown 7
   (`vectors/confirm.json`). It calls `credentials.get` with that challenge (`userVerification:"required"`),
   with the passkey that opened the session.
4. Viewer → `confirm{n, credId, authenticatorData, clientDataJSON, signature}`.
5. Service checks it like `auth` (section 2.1) against that challenge, then answers
   `confirmed{n, surface, untilMs}`: input on `surface` is accepted until `untilMs` (10 s) **or until the
   surface changes**, whichever comes first. It covers **one appearance** of the surface: one UAC prompt, one lock or
   sign-in screen, one admin process. A second prompt or another admin window needs a new confirmation, and a
   resume drops any open one. A wrong confirmation, or one nobody asked for, is `bye{reason:"auth-failed"}`
   and counts as a failed sign-in on that path.

### Viewer → service (sealed control)

| Message | Meaning / limits |
|---|---|
| `input{e}` | `e.k`: `pointer{x,y,button?,down?}` (x, y fractions 0..1 of the shown display; `button` ∈ left/right/middle, with `down`), `wheel{dy,dx?}` (\|v\| ≤ 12000), `key{code,down}` (`KeyboardEvent.code`, ASCII alnum ≤ 32), `text{text}` (1-256 chars, no control chars except `\n` `\t`), `release-all`. ≤ 120 events/s |
| `sas` | Ctrl+Alt+Del, as the real keys: from the sign-in or lock screen, and from the normal desktop (Windows shows its security screen); not on UAC or the secure desktop. Once per 5 s, with full rights only (the direct path, the relay, or the tunnel door when an administrator gave it full rights); a capped session gets `blocked{needs-direct}` |
| `lock` | Lock the console, as Win+L does (Windows ignores a simulated Win+L): the worker calls `LockWorkStation` inside the console session. Offered when `caps.lock` is true. Control on (else `blocked{view-only}`), full rights (a capped session: `blocked{needs-direct}`), from the normal desktop (sign-in, lock, UAC: `blocked{not-desktop}`); once per 5 s with `sas` (`blocked{rate-limited}`). Not answered: the `surface` message shows the lock screen |
| `control{enabled}` | Turn input on or off |
| `quality{tier}` or `quality{percent, fps?}` | `tier` ∈ best/balanced/low; `percent` 10-2000 (RustDesk custom quality), `fps` 5-120. Exactly one of `tier`/`percent` |
| `display{id}` | Choose a display by `displays[].id` |
| `audio{on}` | Speaker loopback on/off: what the machine's speakers play, never a microphone. Off at the start of every session, a resume included; answered `audio{on}`, or `blocked{unsupported}` when `caps.audio` is false. No control needed. Nothing is sent while sign-in, lock, UAC or the secure desktop shows, for any session (Narrator reads a typed PIN aloud): sound stops as soon as the service sees the surface change, at most about a quarter of a second later (the console is observed every 250 ms), and what was captured meanwhile is skipped, never sent late. Audio frames (`0x12`) follow from that moment: Opus, stereo, 48 kHz, 20 ms, about 64 kbit/s, nothing while nothing plays |
| `clipboard{text}` | Paste into the host, ≤ 1 MB. Needs control on (else `blocked{view-only}`), the normal desktop only (sign-in, lock, UAC: `blocked{not-desktop}`; an admin window in front on a capped session, i.e. the tunnel door by default: `blocked{needs-direct}`). One paste or pull per 250 ms (`blocked{rate-limited}`). Not answered |
| `clipboard-pull` | Ask for the host clipboard, same rules as `clipboard`. Answered by `clipboard{text}`, or `blocked{unsupported}` when it holds no text, is over 1 MB, or the clipboard or the console does not answer in time |
| `privacy{on}` | Black screen and blocked mouse and keyboard at the machine; the pictures still show the desktop. Full rights only (the direct path or the relay; a capped session, i.e. the tunnel door by default: `blocked{needs-direct}`), control on, from the normal desktop (`blocked{not-desktop}`); `on: false` always passes. Answered `privacy{on}` with what actually happened (`on: false` if the machine could not do it, e.g. Windows older than 10 2004). Off at the start of every session, a resume included; turned off when the session that turned it on ends, when that session is no longer the open one, and by the machine itself after 10 s with nobody watching. Sign-in, lock and UAC are not covered: they show on their own desktop. Privacy mode ends (answered `privacy{on:false}`) when the console leaves the normal desktop: Ctrl+Alt+Del at the machine, locking, or a UAC prompt; Ctrl+Alt+Del also lifts the input block |
| `ack{seq}` | Last video `seq` drawn; drives congestion control (see How the service sends video). A viewer that never acks is never treated as congested |
| `keyframe` | Ask for a keyframe (decoder reset) |
| `ping{n}` | Answered by `pong{n}` |
| `enroll-code-request{path?}` | Direct: invite to direct or relay; omitted path defaults to relay. Relay: relay only, answered `enroll-code-challenge` (section 2.2). Three codes per session; tunnel cannot issue codes. |
| `enroll-code-confirm{n, credId, authenticatorData, clientDataJSON, signature}` | Relay only: the fresh scan over `enroll-code-challenge`; answered `enroll-code` |
| `confirm-begin` | A capped session: ask for a confirmation of the current sensitive surface (section 3.1, not offered) |
| `confirm{n, credId, authenticatorData, clientDataJSON, signature}` | A capped session: the passkey assertion for confirmation `n` |
| `reclaim` | Relay only, and only as the first message after a sign-in whose `hello` had `reclaim:true` (section 4). Inside a session: `bye{protocol}` |

### Service → viewer (sealed control)

| Message | Meaning |
|---|---|
| `session{sessionId, path, passkeyId, capped, control, displays, display, caps, quality, expiresAt, coreVersion, uiVersion}` | First message of a session. `passkeyId`: the first 8 characters of the id of the passkey that opened it, as the log and `list-passkeys` show it (not a secret). `capped`: `true` when the session acts with the signed-in user's rights only (the tunnel door unless an administrator gave it full rights), `false` on the direct path and the relay (section 3). `expiresAt` = Unix ms of the 8-hour cap |
| `displays{displays, display}` | The display list changed |
| `surface{kind, desktop}` | `kind` ∈ desktop, login, lock, uac, cad, elevated, secure, unknown |
| `blocked{reason, surface}` | `reason` ∈ needs-direct (a capped session, i.e. the tunnel door by default, on a sensitive surface or an admin window), view-only, rate-limited, not-desktop, unsupported; needs-confirm only from a service with `caps.confirm: true` |
| `control{enabled}`, `quality{tier?, percent?, fps}`, `audio{on}`, `privacy{on}`, `cursor{on}` | State actually in force |
| `clipboard{text}` | Answer to `clipboard-pull` |
| `stats{fps, kbps, encoder, width, height, queueMs, dropped}` | About once a second |
| `resume-ticket{ticketId, secret, expiresInMs}` | Section 2.3 |
| `enroll-code{code, path, expiresAt}` | Answer to `enroll-code-request` (direct) or `enroll-code-confirm` (relay) |
| `enroll-code-challenge{n, nonce, windowMs}` | Relay only: scan again to get the code (section 2.2) |
| `pong{n}` | |
| `confirm-challenge{n, nonce, surface, windowMs, process}` | Section 3.1 |
| `confirmed{n, surface, untilMs}` | Section 3.1 |
| `bye{reason}` | Then close. `reason` ∈ closed, replaced, expired, off, service-stopping, protocol, auth-failed, locked-out, busy, version, timeout, relay-disabled, wrong-user, no-console-user, reclaim-failed |

`vectors/messages.json` lists accepted and refused viewer messages and the exact JSON of every service message.

### Video (`0x11`) and audio (`0x12`)

Video header, 24 bytes: `codec u8` (1 = JPEG, 2 = H.264) · `flags u8` (bit 0 key, bit 1 reset: desktop
or display changed, reset the decoder) · `display u16` (index into `displays`) · `seq u32` · `tsUs u64`
(service monotonic µs) · `width u16` · `height u16` · `reserved u32 = 0`. H.264 payload is **one complete
Annex-B access unit** (all slices of the picture); a key frame carries SPS/PPS. Configure WebCodecs with
`optimizeForLatency`.

#### How the service sends video

- `caps.codecs` lists what may arrive (`["h264","jpeg"]` on the service). H.264 is the normal case;
  if the machine's encoder fails the service switches to JPEG for good and the header's `codec` says
  so, picture by picture. `stats.encoder` names what is encoding (the GPU's MFT, Microsoft's software
  MFT, or `jpeg`).
- The stream starts on a key frame, and the picture carrying `reset` is always a key frame. An
  unchanged screen sends nothing; the viewer keeps its last picture. `keyframe` gets one at once.
- A session starts on the `balanced` tier (shown in `session.quality`). `quality` changes the
  bitrate and frame rate while running; the resolution is always the display's own.
- Congestion: once the viewer's oldest undrawn picture has been more than 1 s old for 1 s, the
  service sends nothing until the viewer catches up (oldest undrawn under 300 ms), then restarts on a
  fresh key frame. Shorter delays drop nothing. Skipped pictures are counted in `stats.dropped`.

Audio header, 16 bytes: `codec u8` (1 = Opus, 48 kHz) · `channels u8` · `reserved u16 = 0` · `seq u32` ·
`tsUs u64`, then one Opus packet (20 ms), no container. Decode with WebCodecs `AudioDecoder`.

## 4. Relay path specifics

- The service always keeps one pipe instance waiting, up to 4 in total. A client finding every instance
  busy would otherwise wait 30 s inside `WaitNamedPipe`; PPM sets its own 3 s connect timeout.
- When every handshake slot is taken the service answers a plain `bye{reason:"busy"}` and closes, so the
  client never hangs. A viewer arriving while a session is open is **not** refused: it sees `active: true`
  in `challenge` and replaces the session if it authenticates.
- The service accepts a pipe client only when the user of the process at the other end
  (`GetNamedPipeClientProcessId` → token) is the user signed in at the console. With nobody signed in
  at the console (the sign-in screen, a disconnected console session, Remote Desktop holding the user's
  session) it answers `bye{reason:"no-console-user", reclaim}`; with someone else signed in, `bye{reason:"wrong-user"}`.
  `reclaim` (added 08/12, ignored by older viewers) says what the client's own user could bring back:
  `disconnected` (exactly one session of that user, with no screen: an RDP connection took it and
  closed), `remote` (exactly one, shown over an RDP connection now) or `none` (signed out, or more than
  one session). Only the client's own user is looked at, never anyone else's.
- **Bringing the session back** (security design D8, approved by the owner 09/12). After a
  `disconnected` or `remote` offer, the viewer may connect again with `hello{…, reclaim:true}` (relay
  only; a direct or tunnel hello with it is a protocol error). The service then runs the handshake
  instead of refusing, and the **first sealed message after the sign-in must be `reclaim`** (the
  viewer sends it right behind `auth` or `enroll-finish`): the relay in between sees `hello` only and
  cannot ask for it. A resume never counts. The service then checks at most one attempt a minute and
  five an hour (machine-wide, counted before Windows is asked), logs the passkey, moves the user's
  session to the console (`WTSConnectSessionW` from SYSTEM, no password), waits up to 10 s for it to
  show and starts the session as usual (`session{…}`). Any refusal or failure is a sealed
  `bye{reason:"reclaim-failed"}`; anything but `reclaim` first is `bye{reason:"protocol"}`. When the
  user is already back at the console by then, nothing is moved. Moving a session unlocks the
  machine's real screen: the viewer asks the person to confirm that first, in those words. Once a
  session was moved, the service locks the console again (as `lock` does) as soon as no viewer has
  been connected for 20 s (the tab closed, or the connection dropped and was not resumed): it asks
  again every 3 s until Windows reports the session locked (a lock asked while UAC or the
  Ctrl+Alt+Del screen is up is dropped), for up to 30 minutes. A stopping service locks before it
  ends its worker, and a lock still owed when the service ended (a crash, an update) is kept in
  `state\reclaim-lock-owed` (with the session and when Windows started, so a reboot drops it) and
  paid at the next start, at once. A lock is owed from the moment Windows is asked to move the
  session, even if it shows too late for the viewer's connection, and only for that session.
  Windows can still report the session locked as the RDP disconnect left it, so a "locked" reading
  counts only after an "unlocked" one was seen, or after two lock requests and 10 s of "locked".
  Only after a reclaim (owner's decision, 09/12).
- Relay off in the service's config → `bye{reason:"relay-disabled"}` right after `hello`.

## 5. Control pipe (PPM ↔ service, not the viewer)

`\\.\pipe\ProtectedPrefix\Administrators\ppm-console-host-control`. One JSON object per line each way, one request per connection.
Any signed-in user may connect; only these five commands exist.

| Request | Response |
|---|---|
| `{"cmd":"hello"}` | `{"ok":true,"coreVersion","uiVersion","protocolVersion":1,"minProtocol":1,"relay":bool}` |
| `{"cmd":"status"}` | `{"ok":true,"mode":"test"\|"real","expiresAt","runEndsAt","direct":{"listening","url"},"relay":{"enabled","pipe"},"session":{"path","since"}\|null,"tunnel":{"hostname","rights":"user"\|"full"}\|null,"lockout":{"direct","relay","tunnel"},"passkeys":{"direct","relay","tunnel"}}` (no secrets) |
| `{"cmd":"off"}` | `{"ok":true}`, then the service stops |
| `{"cmd":"stage-ui","dir":"C:\\…"}` / `{"cmd":"stage-core","dir":"C:\\…"}` | `{"ok":true,"kind":"ui","version"}`. `dir` is a local folder (`X:\…`, no `\\` paths) holding `manifest.json` (`name`, `version`, `minProtocol`, `files[]` with `path`, `size`, `sha256`), `manifest.json.minisig` (minisign signature of the manifest by a release key) and the listed files, nothing else. The service reads it as the user who asked, checks the signature first, refuses a version not newer than the installed one, and serves a staged viewer package at once. `stage-core` (package name `ppm-console-host`, must carry `ppm-console-host.exe`) answers `{"ok":true,"kind":"core","version"}`, then the service ends its run and its launcher starts the new core, going back to the previous one by itself after three quick failures; refused when the service does not run under the launcher |

Errors: `{"ok":false,"error":"…"}`. A core built without a release key refuses every package. `uiVersion` is absent
while the service serves no UI package.
A bare `off` line (earlier clients) still turns the service off. `ppm-console-host.exe status` prints both answers.

**Admin pipe** `\\.\pipe\ProtectedPrefix\Administrators\ppm-console-host-admin`: one request line,
`{"cmd":"enroll-code","path":"direct|relay|tunnel"}` (answered `{"ok":true,"path","code","expiresAt"}`) or
`{"cmd":"reopen","path":"direct|relay|tunnel"}` (clears that path's lockout; `{"ok":true,"path","reopened":true}`),
`{"cmd":"list-passkeys"}` (answered `{"ok":true,"passkeys":[{"path","id","name","enrolledAt","lastUsedAt","origin"}]}`,
oldest first: `id` is the first 8 characters of the credential id, as in the log; `name` the device name given at
enrollment or `null`; times in Unix seconds, `lastUsedAt` `null` until the passkey signs in after enrolling; never a key),
`{"cmd":"remove-passkey","id":"<at least those 8 characters>"}` (removes the one passkey whose id starts with that, ends
the session it opened and its resume tickets; answered `{"ok":true,"removed":{…},"endedSession"}`, refused when no passkey
or more than one matches),
`{"cmd":"set-tunnel","hostname","tunnelId","ppmOrigins":["https://…"],"full":false,"credentials":"<cloudflared credentials JSON>"}`
(answered `{"ok":true,"hostname","full","endedSession","removedPasskeys"}`; checks the hostname (not `*.ts.net`, not `*.trycloudflare.com`), the tunnel id,
the origins and that the credentials belong to that tunnel, then writes `ProgramData\PPM Console Host\tunnel\` with its own
DACL and opens the tunnel door at once; `full` defaults to false, the signed-in user's rights) or `{"cmd":"clear-tunnel"}`
(closes the door and removes that folder). Either one ends the open tunnel session and withdraws its resume tickets
and enrollment codes; removing the door or changing its hostname also removes the passkeys enrolled under the old
hostname. The credentials never appear in a reply or the log. All only when the
caller is an elevated administrator (the DACL admits SYSTEM and Administrators; the service also impersonates the
caller and checks). Used by the installer and `ppm-console-host.exe enroll-code <direct|relay>`, `reopen`,
`passkeys` and `remove-passkey <id>`. PPM has no reason to open it.

## 7. Developer mode (for the viewer's and PPM's end-to-end tests)

The same binary runs the whole protocol on a developer PC, **as a normal user**: no service, no SYSTEM,
no Tailscale, nothing installed. Input is **printed, never injected** into the desktop.

```
cargo build --release          (in native/ppm-console-host)
target\release\ppm-console-host.exe dev --state <empty temp folder> [options]
```

| Option | Default | Meaning |
|---|---|---|
| `--state <dir>` | required | Test passkeys, static key, codes, lockouts. Use a fresh temp folder per run |
| `--port <n>` | 9444 | Direct port, on `127.0.0.1` only. Never 8081 |
| `--ui <dir>` | none | Serve the viewer package: `/` = `index.html`, `/embed` = `embed.html` (else `index.html`), other paths as files |
| `--pipe <name>` | `\\.\pipe\ppm-console-host-relay-dev` | Relay pipe. Not ProtectedPrefix (a normal user cannot create those); the client must be the same Windows user |
| `--cert <pem> --key <pem>` | none | TLS instead of plain HTTP |
| `--screen synthetic\|desktop` | synthetic | 640x360 test pattern (a coloured band per surface, a moving block), or your own desktop by GDI |
| `--surface <kind>` | desktop | Starting surface: desktop, login, lock, uac, elevated, secure |
| `--codec h264\|jpeg` | h264 | Pictures as real H.264 from this PC's encoder (JPEG if it fails), or JPEG only for a viewer that does not decode H.264 yet |

- **Origin and passkeys.** Without TLS the page is `http://localhost:<port>`. `localhost` is a secure
  context, so WebAuthn (with Chromium's virtual authenticator) and WebCrypto work, with **rpId
  `localhost`**. Use `localhost`, not `127.0.0.1`: an IP address cannot be an rpId. The WebSocket is
  `ws://localhost:<port>/ws`, and its `Origin` must be exactly the page's origin. With `--cert/--key` it
  is `https://localhost:<port>` and `wss://`.
- **Relay passkeys** may be enrolled on `http://localhost:<port>` (rpId `localhost`) in developer mode
  only; the installed service accepts HTTPS stable names only (section 2.2).
- **stdout**: one JSON object per line.
  - `{"event":"ready","origin","rpId","port","pipe","directCode","relayCode","codeExpiresAt"}` first. Two
    fresh enrollment codes, valid 10 minutes.
  - `{"event":"code","path","code","expiresAt"}`, after a `code` command.
  - `{"event":"input","kind":"button|move|wheel|key|text|release-all","surface":"<protocol name>"}`: what
    would have reached the console.
  - `{"event":"sas"}`, `{"event":"log","line"}`, `{"event":"error","line"}`.
- **stdin**: `surface <kind>` (switch, e.g. to `uac`), `code direct|relay`,
  `quit`. Closing stdin also stops it.
- Proven by `cargo test --test dev_mode_smoke -- --ignored`. That test runs the binary and drives both
  doors from outside:
  - the direct path over a WebSocket (enroll, control, click);
  - the relay over the pipe (enroll on localhost, control, a click on UAC that goes through).
## 6. Changing this protocol

Change `PROTOCOL.md`, the Rust code and `console-host-protocol.ts` together, regenerate the vectors with
`PPM_WRITE_VECTORS=1 cargo test --test protocol_vectors`, review the diff, and bump `v` for anything an
older viewer or service would misread.
