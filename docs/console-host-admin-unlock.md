# Console Host: how admin screens open (ppm/382, PPM side)

Remote Desktop has two doors. The ordinary one is PPM's own viewer: it opens at once with the signed-in Windows user's
rights, and PPM's sign-in is its only gate. **Admin screens** (sign-in and lock screens, UAC and other administrator
prompts, Ctrl+Alt+Del) go through the Console Host service, and only over Tailscale: the relay is capped to the user's
rights on every install. The wire side is `native/ppm-console-host/protocol/PROTOCOL.md` (sections 2.5, 3 and 5).

## The setting

Three values, all kept by the service. PPM reads them from the control pipe and keeps no copy in its database.

| Value | Who sets it | Meaning |
|---|---|---|
| `ceiling` | An administrator, once, in the elevated installer (`update.ps1 -AdminUnlock passkey\|tailscale-device`) | The most the machine allows. `passkey` is the default on every install. |
| `preference` | The signed-in user, through PPM | `passkey`, or `tailscale-device`: the owner's own devices need no passkey. |
| `effective` | The service | `tailscale-device` only when the ceiling and the preference both say so. |

A service older than the setting sends no `adminUnlock`: PPM treats it as passkey only, hides the row, and the tools say
the service needs an update.

## What PPM adds (`ppm-server/src/ops/console_host_admin_unlock.rs` and friends)

- `GET /api/console-host/status` carries `adminUnlock` and, from a service that caps its relay, `relayRights: "user"`.
- `PUT /api/console-host/admin-unlock {mode, expect?}`: the owner's token and a same-host `Origin` are required, so the
  `ppm` CLI, a bare `curl`, a foreign page and a request that says it comes from an AI chat get 401 or 403. That is a
  guardrail, not a boundary: a program running as the signed-in user can forge those headers or write the service's
  control pipe itself. **The boundary is the ceiling** an administrator set with `update.ps1 -AdminUnlock`. Above the
  ceiling the route answers 409 with the command to run on the machine and sends nothing to the service; with `expect`
  (an Undo) it answers 409 when the setting is no longer that. It answers `{adminUnlock, previous, endedSession}`.
- Settings → Remote Desktop → **Admin screens**: Passkey / This Tailscale account's devices. The second is off, with the
  command, while the ceiling is `passkey`; choosing it asks first (it lowers protection).
- Assistant tools: `remote_desktop_admin_unlock_get` (direct) and `remote_desktop_admin_unlock_set` (always a card, Full
  mode included, both directions; the owner token is re-checked after the approval). The card holds for an AI that
  goes through this tool; it does not stop a program that writes the control pipe. On a service older than the setting
  a change is an error. The change answers with `undo: {mode, expect}`; the chat card, in the Assistant's own chat
  only, shows an **Undo** button (the person's own press). It asks what Settings asks before letting the Tailscale
  devices in, and it is refused (409) once the setting is no longer what the card left. `ppm_status` →
  `remoteDesktop` reports `adminUnlock` and a plain `adminScreens` line. The settings key `remote_desktop.admin_unlock`
  is described as `always-card` and cannot be written through `settings_set`.

## The viewer

- The admin door offers the service's page over Tailscale only (`console-host-path-choice.ts`). Off Tailscale on a
  capped relay the box says so (`tailscale-only`) and keeps one way through PPM: bringing the user's own session back to
  the machine's screen (no admin rights needed).
- Once the framed page says `ready`, the admin door posts `{type:"ppm-console-host", event:"intent", admin:true}` to it.
  The page honours it only from an `https:` page that really is its parent (`ev.origin` equals the ancestor origin the
  browser reports), once per page load. It then signs in with `auth-tailscale{}` when the challenge carries
  `tailscaleDevice: true`, with no WebAuthn call and no scan, at most once, and turns Control on after the session
  opens. Nothing else is accepted from the page around it but `fit`.
- **Who may frame the page is the service's decision, not the viewer's.** The installed service sends `frame-ancestors`
  with only the PPM origins an administrator set (`update.ps1 -PpmOrigins`; `https://pc.hienle.tech` on HIEN-PC) and
  `'none'` when none are set, so the browser refuses every other frame. A PPM page that cannot frame it (a tailnet
  address over plain http, an origin not on the list) finds no `ready` within 3 seconds: the box then says admin screens
  open from a device on your Tailscale and offers the page's own address with **Open**. Opened on its own the page has
  no parent, so no intent: the gate shows an **Open admin screens** button, one tap.
- The strip names the device: "Signed in as this Tailscale device (<name>)".

## Tests

Rust: `ops::console_host_admin_unlock`, `ops::console_host` (the route), `ops::console_host_status`,
`assistant::remote_desktop_admin_unlock`, `assistant::remote_desktop_links`. Web: `tests/web/remote-desktop-admin-unlock.test.tsx`.
End to end (Windows, a build with the `console-host-test-pipes` feature, a stand-in service in
`tests/e2e/fixtures/fake-console-host.mjs`): `tests/e2e/admin-unlock-e2e.mjs` (Settings row and Unlock, desktop 1280 and
phone 390) and `tests/e2e/admin-unlock-assistant-e2e.mjs` (the Assistant tools and their card).
