## [0.28.0] - unreleased

PPM is now written in Rust. It is the same app: the same `ppm` command, the same npm package (`@hienlh/ppm`) and the same data folder, and your 0.27 data moves over by itself.

### Changed
- The server, the command line and the supervisor are one Rust binary, installed by npm or Bun as before.
- Bun 1.3.11 or newer (1.4.4 on Windows) must be on your `PATH`; the install scripts check it.
- The first `ppm start` after the upgrade builds a new database (`ppm-rs.db`) from a copy of your 0.27 data and renames the old files to `ppm.db.bak-v<schema>-<date>`; no other command does this.
- A 0.27 autostart entry is rewritten to start the new build.
- The install scripts for macOS, Linux and Windows install with Bun or npm and pick the newest version that has a build for your machine.
- Stable machines follow the npm tag `latest`, beta machines the tag `next`; a stable machine is never offered a prerelease.

### Added
- Voice replies read aloud on the host (Listen, auto-listen, Telegram voice notes), and voice input follows the language set in Settings → Voice.
- Waiting on you is its own window: a grouped inbox with a key for every action, replies in a pinned area, and cards that say what each button does.
- The PPM Assistant can read and change most of Settings, and can run the Settings window's one-off actions.
- Tasks can have a due time and milestones, and PPM wakes the task's chat at each one.
- Usage caps per account (5-hour, weekly, Claude Fable weekly); an account at its cap is skipped.
- Codex accounts can keep a share of each week for work only Codex does, and Codex chats take audio and video attachments.
- PPM wakes a chat that stopped while still on duty, or that was left waiting on another chat's answer.
- Remote Desktop on Windows opens on PPM's own viewer at once; the lock screen and UAC prompts sit behind an Unlock button.

### Platforms
- macOS (Apple silicon and Intel, macOS 11 or newer), Linux x64 (glibc 2.17 or newer) and Windows x64.
- Linux arm64 has no 0.28 build yet: those machines stay on 0.27.4, and the install scripts install it.

### Upgrading from 0.27
- On 0.27.2 or older, go to 0.27.4 first (press Upgrade, or `bun add -g @hienlh/ppm@0.27.4`), then upgrade to 0.28.
- From 0.26, go to 0.26.52 first; older data stops the first start and changes nothing.
- Stop PPM (`ppm down`), install 0.28, then run `ppm start`.
- A 0.27 install from the binary script (`~/.ppm/bin`) must leave your `PATH`, or the old `ppm` keeps winning.

### Going back to 0.27.4
- Stop PPM, move `ppm-rs.db` and `vault-files` aside, rename the `ppm.db.bak-…` and `vault-files.bak-…` files back, and install `@hienlh/ppm@0.27.4`; the steps are in the README.
- You get 0.27's data as it was at the upgrade, and Claude sign-ins that 0.28 refreshed need signing in again.
- After going back, do not press Upgrade: 0.27.4 offers 0.28 again while it is the newest stable version.

Everything else that changed during the betas is listed under 0.28.0-beta.3 and 0.28.0-beta.2 below.
