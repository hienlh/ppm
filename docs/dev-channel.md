# Dev channel: run a build of a local checkout

On a machine where PPM was installed globally with npm or bun (`npm install -g @hienlh/ppm`, `bun install -g
@hienlh/ppm`), a fix committed in a local ppm-rs checkout can run without waiting for a release:

```bash
ppm upgrade --from-local <checkout>     # build that checkout, install it, restart PPM into it
ppm upgrade --rollback                  # back to the release it replaced
ppm upgrade --rollback 0.28.0-beta.2    # or to a version you name
```

Code: `ppm-server/src/ops/dev_build.rs` (TS 9bf9e26b5…43ee09b2b; the differences are in `docs/ts-sync.md`, row K).

## What `--from-local` does

1. Refuses anything but an npm or bun global install, found from where the running `ppm` binary really is (every
   symlink followed). A binary under `~/.local/share/ppm-rs-release/` (or `$XDG_DATA_HOME/ppm-rs-release/`) is always
   refused: release folders belong to their own deploy (`switch-release.sh`, rs-launch). So is a standalone binary.
2. Refuses a checkout that is not ppm-rs (a TS checkout has no `ppm-server/Cargo.toml`) or has uncommitted changes to
   tracked files: the build is exactly one commit, which the version chip names.
3. Builds in the checkout: `bun install --frozen-lockfile` (only when `node_modules` is missing), `cargo build
   --release -p ppm-server -p ppm-walk` (`CARGO_TARGET_DIR` is honoured), `bun run build:web`, then `bun
   scripts/npm-packages.ts` lays the platform package out in `<PPM dir>/dev-builds/ppm-dev-<commit>-<ms>/`. The two
   newest builds are kept.
4. Records the release to return to in `<PPM dir>/dev-channel.json`, written and synced to disk before anything is
   replaced, and kept across later dev builds.
5. Replaces `app/`, then `ppm`, `ppm-walk` and `web/` in the installed platform package (the release updater's own
   swap, which keeps `.old` copies until every file is in), and last writes `dev-build.json` beside the binary.
   A failed swap puts every `.old` back first, then the record as it was.
6. Asks the supervisor to restart, as `ppm upgrade` does. With no supervisor it says to run `ppm restart`.

The main package (and the Agent SDK it carries) stays the release's; a checkout that pins another SDK version says so.
The database is never touched: the restarted server migrates it itself, after its usual pre-migration snapshot.

The version chip then reads `v<version> · dev <commit>`, and its popover names the branch, build time and the
rollback command. `GET /api/upgrade` carries the same as `devBuild` (null on a release).

### Memory

`cargo build --release` builds with fat LTO (`[profile.release]`, `docs/release-ci.md`), which needs well over 8 GB
of RAM for `ppm-server`. Run `--from-local` from a terminal outside PPM: a command run from a PPM chat lives in that
chat's slice, whose memory cap (`ai.chat_memory_max_gb`) can stop the build halfway. A build that fails installs
nothing.

## What `--rollback` does

It reinstalls `@hienlh/ppm@<version>` with the install's own npm or bun, with `--force` (a dev build keeps its
release's version, so to the package manager the release is already there), then checks that the platform package is
that version and carries no `dev-build.json`. Only then does it remove the record and the laid-out builds. If the
check fails the record stays, and the error gives the command to run by hand.

The database never goes back down. The highest schema any dev build reached is recorded; when it is past what the
release knows, `--rollback` says so: the release still starts, but a later release skips any migration under those
numbers. Unless those migrations are on main and will ship unchanged, `ppm restore` the snapshot taken before them
(`ppm restore --list`). With `--rollback <version>` other than the recorded one, PPM cannot tell which schema that
version knows, and says that instead.

An ordinary `ppm upgrade` (or the Upgrade button) over a dev build installs a *newer* release when there is one, and
drops the dev channel's record and builds as well. It offers nothing while the dev build's version is already the
newest (a dev build keeps its release's version), so going back to that same release is `--rollback`'s job. It does
not take the dev-channel lock.

## When a command is cut off

- One dev-channel command runs at a time per PPM folder: an OS lock on `<PPM dir>/dev-builds/.lock`, released when the
  command ends however it ends.
- A command killed (not failing) after `app/` was replaced but before `dev-build.json` was written leaves the new
  files without a marker. The PPM then reads as a release, so `ppm upgrade --rollback` alone refuses ("is not a dev
  build") and names the recorded version; run `ppm upgrade --rollback <that version>`.
- A swap whose `app/` could not be put back says so and keeps the record, so `--rollback <version>` can reinstall.
