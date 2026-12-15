# 0.28 release: what the automated upgrade test does not cover (for Hiển)

`tests/packaging/ts-upgrade-container.sh` (ppm/95 T11) runs the upgrade from TS to this build end to end. It uses a Linux
container with a real systemd user manager, a fake npm registry and no network. Scenarios A–G pass on linux-x64 (see the
script's header). This list holds what that test cannot check. Each item is something to look at when building and
publishing 0.28.

## Release notes: upgrade in two steps (anh, 2026-12-11)

- [ ] Publish 0.28 under `next` first, not `latest`. Only machines that chose the beta channel are offered it, and 0.26
      machines are not offered it at all, since they only ever ask for `latest`.
- [ ] Add one line to the release notes (ppm/157): **the queue for heavy commands (tests, type checks, builds, e2e) is
      now off by default.** A heavy command no longer waits for another one, only the low-memory hold applies; turn the
      queue on in Settings → AI Provider ("Queue heavy jobs"), where "Heavy jobs at once" (default 3, 0 = no limit)
      sets how many may run side by side. (ppm-rs has no `CHANGELOG.md` of its own: the app reads the TS repo's.)
- [ ] Release notes text, in substance:
      1. **Move to the latest PPM 0.27 first.**
         - Installed with bun: `ppm upgrade`, or `bun i -g @hienlh/ppm@0.27`.
         - Installed with npm: run `npm i -g @hienlh/ppm@0.27` by hand. 0.27's own updater installs with bun, so for an
           npm install it does nothing useful (item 1 below).
         - Start it once.
      2. **Then move to 0.28.**
         - Installed with bun: `ppm upgrade` with the beta channel on, or `bun i -g @hienlh/ppm@<0.28 version>`.
         - Installed with npm: `npm i -g @hienlh/ppm@<0.28 version>`, then `ppm restart`.
- What a machine that skips step 1 sees: 0.28 refuses data older than 0.26.52 (schema v88) and does not import it.
  - It does not exit into a restart loop. The supervisor waits, holding PPM's port.
  - `/api/health` answers 503, the browser shows a page with both steps, and `ppm status` / `ppm start` /
    `ppm restart` print the same steps. Nothing is changed, and no tunnel runs.
  - Once `@hienlh/ppm@0.27` is installed over it (with bun or npm), it exits by itself and the service manager starts
    0.27; with no service manager, the user runs `ppm start`, as the page says.
  - The next start of 0.28 hands over from that 0.27 and stops its edge and tunnel, as a direct upgrade from 0.27 does.
  - The container test covers this from 0.26.30: scenario F (bun, systemd), F-npm (npm, systemd) and G (bun,
    `ppm start`).

## Release notes: lines to include

- [ ] Voice (ppm/156): "The web mic now uses the browser's speech recognition by default (audio goes to the browser
      vendor); switch back in Settings → Speech to text." It applies to every browser with no saved choice, existing
      ones included (anh, card d5d6c1f8). The PPM Android app and Telegram voice messages still use Whisper on the host.

## Decisions still open (anh)

1. **An npm-installed 0.27 cannot upgrade itself.**
   - Why: 0.27's `ppm upgrade` and its in-app update run under bun (`#!/usr/bin/env bun`). `getInstallMethod()` then
     reports "bun", so 0.28 is installed with `bun install -g` beside the npm package the unit runs. PPM comes back as
     0.27, with no error.
   - Scenario B asserts this defect. A 0.27.x that fixes it turns B red.
   - Until anh decides: the release notes tell npm users to run `npm i -g @hienlh/ppm@next` (or `@latest` for the stable
     release), then `ppm restart`. Scenario C runs exactly this and passes.
   - Since 0.17.23, so npm machines may sit on any release from August on. Those older than 0.26.52 get the waiting
     page above, which tells them to install 0.27 first; the floor stays at v88 (anh: upgrade in two steps).

## To check on the real release

- [ ] **The published `@hienlh/ppm` tarball contains both stubs**: `src/services/cloud-ws.service.ts` and
      `src/services/ppm-instance-locks.ts` (`TS_EXIT_STUBS` in `scripts/npm-packages.ts`).
      - Without them, a TS supervisor (every tag from 0.25.0 to 0.27.0) hangs on its way out of the upgrade, and
        nothing answers on the port.
      - Check with `npm pack --dry-run` or `tar tzf` on the tarball. `npm-packages-dry-run.sh` checks the layout, but
        not what CI actually published.
- [ ] **`npm i -g @hienlh/ppm@0.27.0` against the real registry, with no flag.**
      - Against the fake registry, which holds one version per package, npm 11 looped on 0.27's peer dependencies
        (glide-data-grid ↔ react 19). The test therefore installs 0.27 with `--legacy-peer-deps`.
      - The step up to 0.28 runs with no flag and passes in 5–6 s.
      - The real registry has every version. Confirm once that a plain install of 0.27.0 works there, so an npm user can
        go back (`docs/upgrade-from-0.27.md`).
- [ ] **macOS (launchd) is not tested.**
      - The container covers systemd and `ppm start` with no service manager.
      - On a Mac, repeat scenario A by hand from an installed 0.27.0:
        1. `ppm autostart enable`.
        2. `ppm upgrade` once 0.28 is published under `next`, with `update_channel` set to `beta`.
        3. Check that `ppm status` shows health ok and the tunnel.
        4. Check that `~/Library/LaunchAgents/…plist` runs the platform binary.
        5. Run `launchctl kickstart -k` and check that the binary starts again with no bun process.
      - The waiting page (data older than 0.26.52) is also untested under launchd. Check that its exit, once 0.27 is
        installed over it, makes launchd start 0.27.
- [ ] **`ppm-walk` is not in the test packages.** The binary under test was an ordinary `ppm-server` build. The release
      packages must carry `ppm-walk` beside `ppm`. Check that `ppm-walk --version` answers from the installed platform
      package.
- [ ] **Windows and linux-arm64 are not tested.** The container scenario runs on linux-x64 only.

## Known differences in the test environment (no action)

- `loginctl enable-linger` fails in the rootless container. The image creates the linger file at build time instead.
- 0.27's update check goes to a stand-in HTTPS peer that `NODE_EXTRA_CA_CERTS` trusts. The real check goes to
  registry.npmjs.org.
- The cloudflared in the test is a stand-in that prints a fixed trycloudflare URL. A real tunnel is not opened.
