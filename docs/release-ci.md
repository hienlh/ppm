# Release CI: build and publish on npm (ppm/95 T6, T9)

The Rust build replaces `main` of hienlh/ppm, so its workflows live in this repository's `.github/workflows` and run
there. The macOS binaries are not built on GitHub: anh builds them on his Mac (fat LTO) with
`scripts/release-darwin.sh`, which puts them on the tag's draft GitHub release, and the workflow takes them from there.

- **`build.yml`**: builds the Linux binaries, takes the darwin ones from a draft release when told which, and packs the
  npm packages as artifacts. Called by `publish.yml`; can also be run by hand (Actions → Build → Run workflow), with no
  `darwin_release`, to check a commit builds and packs for Linux without publishing anything.
- **`publish.yml`**: runs for a pushed `v*` tag, or by hand for an existing tag (a dry run unless told otherwise).
  It checks the tag names the version in `ppm-server/Cargo.toml` (and `package.json`), calls `build.yml` with
  `darwin_release` set to the tag, refuses to go on unless all four platform packages were packed, publishes the npm
  packages, then publishes the draft release with the npm tarballs added.

Nothing else publishes. `scripts/npm-packages.ts` lays packages out and packs them; `scripts/npm-publish.sh` publishes
them; neither logs in.

## Making a release

1. Bump the version (`ppm-server/Cargo.toml`, `package.json`), commit, tag `v<version>`, push the tag. The tag push
   starts `publish.yml`; its Linux builds take a while, then its `package` job waits (up to 3 hours) for the darwin
   archives.
2. On the Mac, in a clone of the repository: `git fetch --tags && scripts/release-darwin.sh v<version> --upload`.
   It builds both darwin targets from a worktree of the tag, checks them, and uploads
   `ppm-rs-darwin-{arm64,x64}.tar.gz` with a `.sha256` each to the tag's release, creating it as a draft if needed
   (`gh` logged in as an account that can push to hienlh/ppm). Without `--upload` it only builds and checks, leaving
   the archives in `dist/release-darwin/<tag>/`.
3. The workflow picks them up, checks each against its `.sha256`, its Mach-O architecture and the contract-test mark,
   packs, and waits at the `npm` environment for a reviewer if one is set.

If the wait runs out, upload from the Mac and re-run the failed jobs. The archive names keep clear of
`ppm-<os>-<arch>.tar.gz`, the names TS 0.27's binary installs download from a release.

## What `build.yml` builds

| Platform | Built on | Target | Notes |
|---|---|---|---|
| `linux-x64` | `ubuntu-22.04` | `x86_64-unknown-linux-gnu` | cargo-zigbuild, linked against glibc 2.17 |
| `linux-arm64` | `ubuntu-22.04-arm` | `aarch64-unknown-linux-gnu` | same |
| `darwin-arm64` | anh's Mac (M1 Max, 32 GB) | `aarch64-apple-darwin` | `scripts/release-darwin.sh`, macOS 11+ |
| `darwin-x64` | anh's Mac, cross-compiled | `x86_64-apple-darwin` | same; run under Rosetta when it is installed |

Every platform: `[profile.release]` (fat LTO, one codegen unit), `-p ppm-server -p ppm-walk`, the ordinary features.
A `--features contract-tests` binary is refused (it carries `PPM_RS_TEST_NPM_PACKAGE`). The Linux job runs
`ppm --version`, which must equal the Cargo version, and checks that no symbol needs a glibc newer than the floor;
the Mac script checks the version, the architecture and `minos 11.0`. `ppm-server` ships as `ppm`.

Once: `bun install --frozen-lockfile`, `bun run build:web` (vite, Monaco staged, `.br`/`.gz` siblings), then
`scripts/npm-packages.ts --bin … --walk … --web dist/web --out npm --pack`, which also bundles `app/`. The result
is the `npm-tarballs` artifact: `@hienlh/ppm` and the four `@hienlh/ppm-<platform>` packages. Windows (`win32-x64`)
waits for 0.28.x; the main package's `os` leaves it out.

Toolchain pins: rustc 1.100.1 (the workflow and `release-darwin.sh`, which installs it with both darwin targets),
bun 1.3.11 (what the shared PC builds and gates with), zig 0.17.1, cargo-zigbuild 0.24.1,
`MACOSX_DEPLOYMENT_TARGET=11.0`.

### Why the Linux binaries are linked against an old glibc

A binary linked on `ubuntu-22.04` needs glibc 2.35 (one built on the shared PC needs 2.39). TS 0.27's binary needs
2.25, and its npm install whatever Bun runs on, so a TS machine on Ubuntu 20.04, Debian 11 or RHEL 8 would upgrade to
a `ppm` that does not start, with no way back from the UI. cargo-zigbuild links against the glibc 2.17 symbol versions
instead. Tried on 2026-12-09 with zig 0.17.1 and cargo-zigbuild 0.24.1: both binaries need at most `GLIBC_2.17`,
`ppm --version` runs, and the server started and answered `/api/health` in a CentOS 7 container (glibc 2.17) and in
Ubuntu 20.04.

## What `publish.yml` publishes

`scripts/npm-publish.sh` takes the tarballs and:

- publishes every platform package, then the main package, so the registry never has a main package naming a
  platform package it lacks; it refuses a folder where the main package names a platform package that is not there;
- uses one dist-tag for all of them: `next` for a prerelease (`0.28.0-beta.N`, the beta channel), `latest` for a
  release (the stable channel). The repository variable `NPM_PRERELEASE_DIST_TAG` (Settings → Secrets and variables →
  Actions → Variables) puts prereleases on another dist-tag, e.g. `rust-beta`, that no update channel follows: the
  build is then installed only by name (`npm install -g @hienlh/ppm@<version>`) and no 0.27 machine on the beta channel
  is offered it. The run's summary names the dist-tag before the `npm` environment asks for approval; a prerelease is
  never put on `latest`;
- skips a version the registry already has, so re-running the job after a partial publish finishes it; a package
  already published from *another* build (different integrity) stops the run before anything more goes up, so one
  version never mixes two builds;
- adds `--provenance` (the job has `id-token: write`) and `--access public` (a scoped package is private on its first
  publish otherwise). npm checks provenance against `repository.url`, which `npm-packages.ts` sets to
  `git+https://github.com/hienlh/ppm.git` in every package.

The publish job runs in the GitHub environment `npm`. A manual run defaults to `dry_run: true` (`npm publish
--dry-run`, the release stays a draft). It still needs the darwin archives on the draft.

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

No other secret is needed: the workflow reads the draft and publishes the release with its own `GITHUB_TOKEN`
(`contents: write`), and the Mac uploads with anh's `gh` login, which has push access.

### Not covered

- TS installs made from a GitHub release binary (`binary-upgrade-apply.ts`) look for
  `v<version>/ppm-<os>-<arch>.tar.gz` and `SHA256SUMS`. The Rust release attaches other names, so such a machine
  answers "Release asset not yet available on GitHub" and keeps TS. Giving those machines a path is open.
- Once `0.28.0` is `latest`, a TS 0.27.x fix published with `--tag latest` (TS `release.sh`) would move `latest` back
  to TS for new installs. Such fixes need another dist-tag.

## Fat LTO (anh, 2026-12-09)

Every release is built with `[profile.release]`, fat LTO. Measured before the choice, both profiles built cold from
the same commit on the shared PC (Ryzen, `-j 3`, `CARGO_INCREMENTAL=0`, in its own target directory):

| | fat (`lto = "fat"`, 1 unit) | thin (`lto = "thin"`, 16 units) |
|---|---|---|
| Build time | 736 s | 391 s |
| Peak anonymous memory of the build | 10,872 MiB | 10,289 MiB |
| `ppm-server` | 111.4 MB | 161.6 MB |
| `ppm-walk` | 2.47 MB | 3.49 MB |
| Server start to first `/api/health` (median of 7) | 40 ms | 40 ms |
| 3000 sequential `/api/health` (median of 7) | 105 ms | 102 ms |
| `ppm-walk` of a 72,609-entry tree (median of 8) | 73 ms | 72 ms |

Thin saves almost no memory and gives a binary 45% larger; neither is faster at run time. A standard Linux runner has
16 GB, so the fat link fits; the cgroup peak of 12 GB on the PC includes page cache.

On anh's Mac (M1 Max, 32 GB, macOS 15.8, `-j 6` at `nice 10` with the browsers in use), 2026-12-09, cold:
`darwin-arm64` built in 1,707 s and `darwin-x64` in 3,757 s (the second link ran while the Mac was swapping about
9 GB); the largest process (the fat-LTO `rustc`) peaked at 9.6 GiB resident, 10.3 GB by `time -l`. `ppm` is 96.3 MB
(arm64) and 102.2 MB (x64), `ppm-walk` 2.0 and 2.2 MB; both `--version` checks passed, x64 under Rosetta. 32 GB is
enough; closing the browsers is what would make it faster.

## Testing the pipeline without GitHub

- `actionlint .github/workflows/*.yml` (1.7.12; shellcheck is run on the `run:` blocks), and `shellcheck` on
  `scripts/release-darwin.sh`, `scripts/fetch-darwin-release.sh` and `scripts/npm-publish.sh`.
- `tests/packaging/fetch-darwin-release.sh`: the fetch against a fake `gh` whose draft fills in while it waits; it
  refuses a wrong checksum, a binary of the other architecture and a release the Mac never filled.
- `tests/packaging/npm-publish-order.sh`: lays out and packs stand-in packages for two platforms, then runs
  `scripts/npm-publish.sh` against a writable fake registry on loopback in a network namespace: dry run uploads
  nothing; a folder missing a platform package is refused; a beta goes to `next` with the platform packages first,
  finishing a partial publish; a re-run skips everything; `npm install -g` of the result installs this machine's
  platform package; a stable goes to `latest`.
- `scripts/release-darwin.sh <tag>` without `--upload` on the Mac, from a clone holding the tag.
- The `build:web` and `--frozen-lockfile` steps were run in a clean `git archive` of the branch.
