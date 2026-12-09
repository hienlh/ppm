# Release CI: build and publish on npm (ppm/95 T6, T9)

The Rust build replaces `main` of hienlh/ppm, so its workflows live in this repository's `.github/workflows` and run
there. Two workflows:

- **`build.yml`**: builds a release and uploads it as artifacts. Called by `publish.yml`; can also be run by hand
  (Actions → Build → Run workflow) to check a commit builds on every platform without publishing anything.
- **`publish.yml`**: runs for a pushed `v*` tag, or by hand for an existing tag (a dry run unless told otherwise).
  It checks the tag names the version in `ppm-server/Cargo.toml` (and `package.json`), calls `build.yml`, publishes
  the npm packages, then creates the GitHub release with the tarballs attached.

Nothing else publishes. `scripts/npm-packages.ts` lays packages out and packs them; `scripts/npm-publish.sh` publishes
them; neither logs in.

## What `build.yml` builds

| Platform | Runner | Target | Notes |
|---|---|---|---|
| `linux-x64` | `ubuntu-22.04` | `x86_64-unknown-linux-gnu` | linked by cargo-zigbuild against glibc 2.17 |
| `linux-arm64` | `ubuntu-22.04-arm` | `aarch64-unknown-linux-gnu` | same |
| `darwin-arm64` | `macos-14` | `aarch64-apple-darwin` | 7 GB RAM, 3 cores (free runner) — see LTO below |
| `darwin-x64` | `macos-15-intel` | `x86_64-apple-darwin` | the last Intel image GitHub offers |

Per platform: `cargo build --locked --profile <release|release-thin> -p ppm-server -p ppm-walk` with the ordinary
features. A `--features contract-tests` binary is refused (it carries `PPM_RS_TEST_NPM_PACKAGE`). The job runs
`ppm --version`, which must equal the Cargo version, and on Linux checks that no symbol needs a glibc newer than the
floor. `ppm-server` ships as `ppm`.

Once: `bun install --frozen-lockfile`, `bun run build:web` (vite, Monaco staged, `.br`/`.gz` siblings), then
`scripts/npm-packages.ts --bin … --walk … --web dist/web --out npm --pack`, which also bundles `app/`. The result
is the `npm-tarballs` artifact: `@hienlh/ppm` and the four `@hienlh/ppm-<platform>` packages. Windows (`win32-x64`)
waits for 0.28.x; the main package's `os` leaves it out.

Toolchain pins in the workflow: rustc 1.100.1, bun 1.3.11 (what the shared PC builds and gates with), zig 0.17.1,
cargo-zigbuild 0.24.1, `MACOSX_DEPLOYMENT_TARGET=11.0`.

### Why the Linux binaries are linked against an old glibc

A binary linked on `ubuntu-22.04` needs glibc 2.35 (one built on the shared PC needs 2.39). TS 0.27's binary needs
2.25, and its npm install whatever Bun runs on, so a TS machine on Ubuntu 20.04, Debian 11 or RHEL 8 would upgrade to
a `ppm` that does not start, with no way back from the UI. cargo-zigbuild links against the glibc 2.17 symbol versions
instead. GLIBC_RESULT_PLACEHOLDER

## What `publish.yml` publishes

`scripts/npm-publish.sh` takes the tarballs and:

- publishes every platform package, then the main package, so the registry never has a main package naming a
  platform package it lacks; it refuses a folder where the main package names a platform package that is not there;
- uses one dist-tag for all of them: `next` for a prerelease (`0.28.0-beta.N`, the beta channel), `latest` for a
  release (the stable channel);
- skips a version the registry already has, so re-running the job after a partial publish finishes it;
- adds `--provenance` (the job has `id-token: write`) and `--access public` (a scoped package is private on its first
  publish otherwise). npm checks provenance against `repository.url`, which `npm-packages.ts` sets to
  `git+https://github.com/hienlh/ppm.git` in every package.

The publish job runs in the GitHub environment `npm`. A manual run defaults to `dry_run: true` (`npm publish
--dry-run`, no GitHub release).

### What Hiển has to set up on hienlh/ppm

1. **Secret `NPM_TOKEN`** (Settings → Secrets and variables → Actions): an npm *granular access token* of an owner of
   the `@hienlh` scope, with *Read and write* on packages and scopes `@hienlh` (it must be allowed to create the four
   new `@hienlh/ppm-<platform>` packages) and *Bypass two-factor authentication* ticked, or the publish stops at an OTP
   prompt. npm limits write tokens to 90 days.
2. **Environment `npm`** (Settings → Environments): created by the first run if missing; add *Required reviewers* to
   hold every publish until someone approves it.
3. **Later, instead of the token: trusted publishing.** Once the five packages exist, set each one's *Trusted
   publisher* on npmjs.com to GitHub Actions, repository `hienlh/ppm`, workflow `publish.yml`, environment `npm`, then
   delete `NPM_TOKEN`: the job installs npm 11, which publishes through the workflow's OIDC identity when no token is
   set.

No other secret is needed: the GitHub release uses the job's own `GITHUB_TOKEN`.

### Not covered

- TS installs made from a GitHub release binary (`binary-upgrade-apply.ts`) look for
  `v<version>/ppm-<os>-<arch>.tar.gz` and `SHA256SUMS`. The Rust release attaches only the npm tarballs, so such a
  machine answers "Release asset not yet available on GitHub" and keeps TS. Giving those machines a path is open.
- Once `0.28.0` is `latest`, a TS 0.27.x fix published with `--tag latest` (TS `release.sh`) would move `latest` back
  to TS for new installs. Such fixes need another dist-tag.

## Fat or thin LTO (open: anh and Hiển choose)

`[profile.release]` is fat LTO with one codegen unit; `[profile.release-thin]` (`lto = "thin"`, 16 codegen units) is
the fallback for runners too small for it. `build.yml` takes the profile as an input (`release` by default).

LTO_TABLE_PLACEHOLDER

## Testing the pipeline without GitHub

- `actionlint .github/workflows/*.yml` (1.7.12 knows `macos-15-intel`; shellcheck is run on the `run:` blocks).
- `tests/packaging/npm-publish-order.sh`: lays out and packs stand-in packages for two platforms, then runs
  `scripts/npm-publish.sh` against a writable fake registry on loopback in a network namespace: dry run uploads
  nothing; a folder missing a platform package is refused; a beta goes to `next` with the platform packages first,
  finishing a partial publish; a re-run skips everything; `npm install -g` of the result installs this machine's
  platform package; a stable goes to `latest`.
- The `build:web` and `--frozen-lockfile` steps were run in a clean `git archive` of the branch.
