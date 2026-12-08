# PPM Console Host on Windows: install, update, remove

Run each script from an **elevated 64-bit PowerShell**:
`powershell -ExecutionPolicy Bypass -File .\<script>.ps1 ...`. Each takes `-CheckOnly`, which
needs no administrator and changes nothing.

| Where | What |
|---|---|
| `C:\Program Files\PPM Console Host\ppm-console-host.exe` | The program. Users may run it (`status`, `off`); only administrators may change it. `.prev` = the build before the last update |
| `C:\Program Files\PPM Console Host\ui\` | The viewer page served on port 8444, checked against its `manifest.json` by the installer and again by the service at every start |
| `C:\ProgramData\PPM Console Host\` | `config.json`, `state\` (passkeys, lockouts), `logs\service.log`, `install-record.json`. SYSTEM and Administrators only |
| Service `PPMConsoleHost` | LocalSystem. Test install: Manual. `-Real`: Automatic + restart after a failure |
| Firewall rule `PPM-ConsoleHost-8444` | Inbound TCP 8444 on the Tailscale interface, for this exe only |

## Install

```powershell
.\install.ps1 -Source <folder with ppm-console-host.exe and ui\> -CheckOnly   # read-only rehearsal
.\install.ps1 -Source <folder>                                        # test install: expires in 2 h, each run stops after 15 min
.\install.ps1 -Source <folder> -Real                                  # permanent: no expiry, starts with Windows
```

Options: `-ExpiryHours 0.1..4` (test only), `-Relay on|off` (the path through PPM, on by default;
it sees every screen but acts only on the normal desktop), `-Codec h264|jpeg` (`jpeg` never opens an
H.264 encoder), `-Ui <folder>` (the viewer package, default `<Source>\ui`; `-NoUi` installs without a
page), `-NoStart`.

A released viewer package carries its signature, `manifest.json.minisig`, beside the manifest. The
installer accepts that one file under that exact name (anything else the manifest does not list is
refused, as before) and does not copy it: the installed `ui\` holds the manifest and its files only.
`native\ppm-console-host\tests\packaging\test-ui-package.ps1` (kept outside `packaging\`, which ships;
read-only, temp folders) checks this.

## Ctrl+Alt+Del (a separate step)

```powershell
.\set-sas-policy.ps1            # SoftwareSASGeneration = 1, the old value recorded
.\set-sas-policy.ps1 -Restore   # put the old value back (uninstall.ps1 does too)
```

After starting, the installer shows one enrollment code per path, each on a cleared screen. Codes
are valid 10 minutes, work once, are never stored and never appear in the summary. **No
screenshot while a code is shown.** Under each code is a QR code a phone can scan instead of typing
it: the direct one opens the service's own page, the relay one opens PPM ready to enrol, so it
needs PPM's address: `.\install.ps1 ... -PpmUrl https://pc.example.com` (HTTPS on a name that does
not change, as the relay itself requires). The code rides in the link's `#` part, which no server
sees.

A device already enrolled can also let another one in: **Add a device** above the picture (and in
Remote Desktop's menu), over Tailscale or through PPM (three codes a session; through PPM each one
needs a fresh fingerprint scan). It shows the code and, when it knows PPM's address, a QR code of
the enrolment link for the new device's camera. The log says which passkey let which passkey in.
The relay's enrol and error screens show this machine's Tailscale address with a QR code, so
nobody has to remember it; the PPM Assistant's `ppm_status` reports both addresses.

## Every day

```powershell
& "C:\Program Files\PPM Console Host\ppm-console-host.exe" status        # any shell: what PPM sees
& "C:\Program Files\PPM Console Host\ppm-console-host.exe" off           # any shell: stop now
Start-Service PPMConsoleHost                                              # elevated: start again
& "C:\Program Files\PPM Console Host\ppm-console-host.exe" enroll-code direct   # elevated: a new code
& "C:\Program Files\PPM Console Host\ppm-console-host.exe" enroll-code relay https://pc.example.com   # with a QR code
& "C:\Program Files\PPM Console Host\ppm-console-host.exe" reopen direct        # elevated: unlock a path
& "C:\Program Files\PPM Console Host\ppm-console-host.exe" reopen relay
& "C:\Program Files\PPM Console Host\ppm-console-host.exe" passkeys              # elevated: every passkey, no keys
& "C:\Program Files\PPM Console Host\ppm-console-host.exe" remove-passkey <id>   # elevated: remove one by its short id
```

`reopen` clears a path's lockout, including a path turned off for the day after 20 failed sign-ins.
`passkeys` lists each passkey's door, short id (as in the log), device name, enrolled and last used
dates and the page it was enrolled on; look at it now and then and remove any you do not recognise.
`remove-passkey` also ends the session that passkey opened. `status` counts the passkeys per door.

## Update

```powershell
.\update.ps1 -Source <folder with the new exe> -Sha256 <hash from the card>
.\update.ps1 -Source <folder> -Sha256 <hash> -Ui <folder>\ui   # new build and new viewer page together
.\update.ps1 -Ui <folder>\ui  # new viewer page only, on the installed build
.\update.ps1 -Codec jpeg      # no new build: switch the installed one to JPEG and restart it
.\update.ps1 -Relay off       # no new build: turn the path through PPM off (on again: -Relay on)
```

`-Relay off` keeps the passkeys; the relay then refuses every viewer until `-Relay on`. Not combined
with `-Sha256` or `-Ui`: run it on its own, before or after an update.

Refuses if the hash differs, the viewer package does not match its own manifest, or a test install has
expired. Holds off restart-after-failure during the swap, keeps the running build as `.prev` (and with
`-Ui` the installed page as `ui.prev`), starts the new one, and waits up to 120 s for it to run,
answer on its control pipe and (if it answered before the update) on port 8444, and stay that way for
10 s; with `-Ui` it must also report the new page's version, because the service checks `ui\` only
when it starts and serves no page if it fails. If anything after the swap fails, it puts back both
`.prev` and `ui.prev`, starts it, keeps the failed ones as `.failed` and `ui.failed`, and exits 1. A
service that was stopped before the update is stopped again after it.

The service keeps no hash of the page in `config.json`; `install-record.json` records the installed
page's version and manifest hash. A signed page staged through the control pipe (`ui-staged\current`)
is served instead of `ui\`, so `-Ui` refuses while one is there.

## Remove

```powershell
.\uninstall.ps1
```

Stops and deletes the service, the firewall rule and both folders (passkeys with them), restores
`SoftwareSASGeneration` if `-Sas` changed it, copies the log and the record to `%TEMP%`, then prints
PASS or FAIL per item. Exit code 0 only when every item passed.

The earlier test build (`PPMConsoleHostSpike`) has its own scripts in `spike\`; `install.ps1`
refuses to run while it is still installed.

## Tunnel door (optional, security design D19)

Not part of a plain install. After `install.ps1`:

1. `tunnel-install.ps1 -Source <folder with cloudflared.exe>`: checks cloudflared 2026.3.0 against its
   pinned SHA-256, copies it under the program folder, creates the `PPMConsoleHostTunnel` service
   (LocalService, its own SID in its token, Manual) and four outbound block rules for that SID that
   leave it only Cloudflare's edge and the core's door on `127.0.0.1:8445`.
2. `set-tunnel.ps1 -Hostname <name> -TunnelId <uuid> -Credentials <file> -PpmOrigin <https://...>`:
   hands the settings to the core through the admin pipe, removes the credentials file from where it
   was, and starts the tunnel service with Windows. The door acts with the signed-in user's rights;
   `-Full` gives it full rights and is refused while this machine holds `cert.pem`,
   `cert.pem.bak-*` or `TUNNEL_ORIGIN_CERT`. `-Clear` closes the door.
3. `tunnel-uninstall.ps1` removes all of it and checks each piece.

Every script has `-CheckOnly`, which changes nothing.