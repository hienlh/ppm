#!/bin/bash
set -uo pipefail

# release.sh — full PPM release from a local machine.
#
# GitHub Actions release is disabled (billing), so binaries are built and
# uploaded here instead. Run this AFTER you have committed & pushed your source
# changes + the version bump in package.json. This script itself does NOT commit
# source; it performs the release steps:
#   1. regenerate skill assets + build frontend
#   2. publish the npm package (skipped if the version is already on npm)
#   3. compile binaries for every platform
#   4. package each binary with web assets + the matching Claude CLI + SHA256SUMS
#      then wait (bounded) until npm shows the version — see "npm review" below
#   5. create + push the git tag
#   6. create/update the GitHub release and upload the archives + SHA256SUMS
#
# The npm version and the GitHub binary release always share the same version,
# so `curl … | sh` installs stay in sync with `bunx @hienlh/ppm`.
#
# npm review ("Validating"): npm reviews a version after accepting it, and until the review ends
# (~17 min for 0.27.0) `npm view` answers E404 and a second publish gets 409 "Cannot publish over
# previously staged version". Neither is a failure. The tag and the GitHub release are made only
# once npm shows the version: they are what binary installs and `ppm upgrade` read, so making them
# first would hand binary users a version npm users may never get (a held or rejected review), and
# the tag could not be taken back. Binaries compile while npm reviews, so the wait costs little.
# If npm still has not shown it after PPM_RELEASE_NPM_WAIT_MIN minutes (default 30), the script
# says so, keeps the archives in dist/, and exits 75 before tagging; re-run with --resume-from=npm.
#
# Channels (plans/261201-0757-release-channels/policy.md):
#   X.Y.Z          stable — npm dist-tag `latest`, a normal GitHub release (marked Latest).
#                  From `main`, or from a `release/*` branch for a hotfix on stable.
#   X.Y.Z-beta.N   beta   — npm dist-tag `next` (never `latest`), a GitHub pre-release. From `main`.
# Any other version is refused. Publishing a version older than what its dist-tag names now
# is refused too: it would hand every machine on that channel a downgrade.
#
# Usage:
#   bash scripts/release.sh                      # version from package.json
#   bash scripts/release.sh 0.27.0-beta.1        # explicit version (must match package.json)
#   bash scripts/release.sh --dry-run [version]  # print what would happen; changes nothing
#   bash scripts/release.sh --resume-from=npm [version]
#                                                # finish a release from the npm step: publish if
#                                                # npm has nothing yet, wait for it, then tag and
#                                                # make the GitHub release. Compiles nothing.
#
# --dry-run builds nothing, publishes nothing, tags nothing and pushes nothing. It still reads
# (git fetch, npm view), and it reports every preflight problem instead of stopping at the
# first, so it also runs on a feature branch or against a version package.json does not hold yet.
#
# --resume-from=npm never compiles or re-uploads binaries. A GitHub release that already exists
# keeps its binaries; otherwise it uploads the archives an earlier run left in dist/, which must be
# for this version and this commit. When the tag exists, check it out first (git checkout vX.Y.Z):
# the npm package is built from what the tag names. It never commits: if rebuilding the assets
# changes a tracked file, it stops instead of publishing something the tag does not hold.
#
# The npm log of the publish step is kept in $PPM_RELEASE_LOG_DIR (default ~/.ppm-release-logs),
# one folder per attempt, and its path is printed.

REPO_DEFAULT="hienlh/ppm"

DRY_RUN=0
RESUME_FROM=""
VERSION=""
for arg in "$@"; do
  case "$arg" in
    --dry-run|-n) DRY_RUN=1 ;;
    --resume-from=npm) RESUME_FROM="npm" ;;
    --resume-from=*) echo "✗ --resume-from only knows 'npm' (got '${arg#--resume-from=}')" >&2; exit 64 ;;
    -h|--help) sed -n '2,/^REPO_DEFAULT/p' "$0" | sed '$d'; exit 0 ;;
    -*) echo "✗ unknown option $arg" >&2; exit 64 ;;
    *) VERSION="$arg" ;;
  esac
done

# How long to wait for npm to show a submitted version, and how often to ask.
NPM_WAIT_MIN="${PPM_RELEASE_NPM_WAIT_MIN:-30}"
NPM_WAIT_INTERVAL_S="${PPM_RELEASE_NPM_WAIT_INTERVAL_S:-30}"
case "$NPM_WAIT_MIN$NPM_WAIT_INTERVAL_S" in *[!0-9]*|"") echo "✗ PPM_RELEASE_NPM_WAIT_MIN / _INTERVAL_S must be whole numbers" >&2; exit 64 ;; esac
# Base 10 explicitly: bash reads "08" as a bad octal number and would stop the run after compiling.
NPM_WAIT_MIN=$((10#$NPM_WAIT_MIN)); NPM_WAIT_INTERVAL_S=$((10#$NPM_WAIT_INTERVAL_S))
[ "$NPM_WAIT_INTERVAL_S" -ge 1 ] || { echo "✗ PPM_RELEASE_NPM_WAIT_INTERVAL_S must be at least 1" >&2; exit 64; }
RELEASE_LOG_ROOT="${PPM_RELEASE_LOG_DIR:-$HOME/.ppm-release-logs}"
# Which commit this machine uploaded to npm for a version. npm keeps no commit (gitHead is empty), so
# when npm later answers 409 "previously staged", this record is the only way to know the staged
# upload is the commit about to be tagged. PPM_RELEASE_NPM_COMMIT=<full sha> confirms it by hand
# when the upload came from another machine or an older script.
npm_record_file() { echo "$RELEASE_LOG_ROOT/$VERSION/npm-submitted.env"; }
# Written beside the archives so a resumed run can tell they are this release's. Its name matches
# `dist/ppm-*` in .npmignore, so a resumed publish never ships it.
ARCHIVES_MARKER="dist/ppm-release-archives.env"
EXIT_NPM_STILL_VALIDATING=75   # npm does not show the version yet (EX_TEMPFAIL)
EXIT_NPM_UNREACHABLE=69        # the last registry check failed outright (EX_UNAVAILABLE)

if [ -z "$VERSION" ]; then
  VERSION=$(node -p "require('./package.json').version")
fi
VERSION="${VERSION#v}"          # strip leading 'v' if provided
TAG="v$VERSION"
PKG_VERSION=$(node -p "require('./package.json').version")
PKG_NAME=$(node -p "require('./package.json').name")

fail() { echo "✗ $1" >&2; exit 1; }

# A preflight problem stops a real run; a dry run lists it and carries on.
PREFLIGHT_PROBLEMS=0
refuse() {
  if [ "$DRY_RUN" = "1" ]; then
    echo "  ✗ a real run would stop here: $1"
    PREFLIGHT_PROBLEMS=$((PREFLIGHT_PROBLEMS + 1))
  else
    fail "$1"
  fi
}

# Runs a command that changes something, or only prints it in a dry run.
run() {
  if [ "$DRY_RUN" = "1" ]; then
    echo "  [dry-run] would run: $*"
  else
    "$@"
  fi
}

if [ "$DRY_RUN" = "1" ]; then
  echo "=== PPM release $TAG ($PKG_NAME) — DRY RUN: nothing will be built, published, tagged or pushed ==="
else
  echo "=== PPM release $TAG ($PKG_NAME) ==="
fi
[ -z "$RESUME_FROM" ] || echo "=== resuming from the npm step: nothing is compiled, no binary is re-uploaded ==="

# ---------------------------------------------------------------------------
# Channel — which dist-tag and GitHub release kind this version gets
# ---------------------------------------------------------------------------
TAGS_JSON=$(npm view "$PKG_NAME" dist-tags --json 2>/dev/null || echo '{}')
NPM_LATEST=$(node -e "try { process.stdout.write(JSON.parse(process.argv[1]).latest || '') } catch {}" "$TAGS_JSON")
NPM_NEXT=$(node -e "try { process.stdout.write(JSON.parse(process.argv[1]).next || '') } catch {}" "$TAGS_JSON")
PLAN=$(bun scripts/release-channel.ts plan "$VERSION" "$NPM_LATEST" "$NPM_NEXT") || exit 2
eval "$PLAN"   # CHANNEL, DIST_TAG, PRERELEASE, TAG_GUARD

echo "[channel] $CHANNEL — npm dist-tag '$DIST_TAG', GitHub $([ "$PRERELEASE" = "1" ] && echo "pre-release" || echo "release (Latest)")"
echo "  npm now: latest=${NPM_LATEST:-none} next=${NPM_NEXT:-none}"

# ---------------------------------------------------------------------------
# Preflight — refuse to release from an inconsistent state
# ---------------------------------------------------------------------------
echo "[preflight] validating repository state..."

[ "$VERSION" = "$PKG_VERSION" ] || \
  refuse "requested $VERSION but package.json is $PKG_VERSION — bump + commit first."

[ -z "$TAG_GUARD" ] || refuse "$TAG_GUARD"

BRANCH=$(git rev-parse --abbrev-ref HEAD)

# No uncommitted TRACKED changes (untracked files are fine — dist/, etc.)
if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
  git status --short >&2
  refuse "working tree has uncommitted tracked changes — commit or stash first."
fi
# A dev build's marker left by an interrupted `ppm upgrade --from-local` is untracked, so the check
# above misses it, and npm would ship it: every install would then call itself a dev build.
[ ! -e dev-build.json ] || refuse "dev-build.json is in this checkout (left by ppm upgrade --from-local) — delete it first."

# Guard the concurrent multi-device release race: never release while behind,
# never tag commits the remote has not seen.
git fetch origin --tags --quiet || refuse "git fetch failed."
TAG_COMMIT=$(git rev-parse --verify --quiet "refs/tags/$TAG^{commit}" 2>/dev/null || true)
HEAD_COMMIT=$(git rev-parse HEAD)
if [ -n "$RESUME_FROM" ] && [ -n "$TAG_COMMIT" ]; then
  # The tag already says which commit this release is; npm must ship that one.
  [ "$HEAD_COMMIT" = "$TAG_COMMIT" ] || \
    refuse "$TAG exists at ${TAG_COMMIT:0:9} but HEAD is ${HEAD_COMMIT:0:9} — run \`git checkout $TAG\` first so npm ships what the tag names."
elif [ -n "$RESUME_FROM" ]; then
  # No tag yet: the commit an earlier run built from. It must be on origin (the tag will point at
  # it), but origin may have moved on since — other machines push while npm reviews.
  # HEAD may be detached here (a checkout of the commit npm holds), so any origin branch counts.
  [ -n "$(git branch -r --contains HEAD 2>/dev/null)" ] || \
    refuse "HEAD ${HEAD_COMMIT:0:9} is on no origin branch — a resumed release tags the commit an earlier run built and pushed."
else
  case "$CHANNEL:$BRANCH" in
    *:main) ;;
    stable:release/*) ;;   # a hotfix on stable, cut from the stable line
    beta:*) refuse "on branch '$BRANCH', but a beta is released from 'main'." ;;
    *) refuse "on branch '$BRANCH', expected 'main' (or a 'release/*' branch for a stable hotfix)." ;;
  esac
  if git rev-parse --verify --quiet "origin/$BRANCH" >/dev/null; then
    BEHIND=$(git rev-list --count "HEAD..origin/$BRANCH")
    AHEAD=$(git rev-list --count "origin/$BRANCH..HEAD")
    [ "$BEHIND" = "0" ] || refuse "local is $BEHIND commit(s) behind origin/$BRANCH — pull/rebase first."
    [ "$AHEAD" = "0" ] || refuse "local is $AHEAD commit(s) ahead of origin/$BRANCH — push your source first."
  else
    refuse "origin has no branch '$BRANCH' — push it first."
  fi
fi

if command -v shasum >/dev/null 2>&1; then
  HASH_CMD="shasum -a 256"
elif command -v sha256sum >/dev/null 2>&1; then
  HASH_CMD="sha256sum"
else
  HASH_CMD=""
fi

# A resumed run uploads no binary it did not find: either the GitHub release already has them, or
# dist/ holds this release's archives. Checked now, before anything is built or published.
GH_RELEASE_EXISTS=0
if [ -n "$RESUME_FROM" ]; then
  if gh release view "$TAG" >/dev/null 2>&1; then
    GH_RELEASE_EXISTS=1
    # A resumed run leaves an existing release's binaries alone, so it must already be whole: a
    # missing archive or SHA256SUMS breaks `ppm upgrade` on that platform, and a draft is invisible.
    GH_ASSETS=$(gh release view "$TAG" --json assets -q '.assets[].name' 2>/dev/null || true)
    GH_DRAFT=$(gh release view "$TAG" --json isDraft -q .isDraft 2>/dev/null || true)
    MISSING=""
    for name in ppm-darwin-arm64.tar.gz ppm-darwin-x64.tar.gz ppm-linux-x64.tar.gz ppm-linux-arm64.tar.gz ppm-windows-x64.zip SHA256SUMS; do
      printf '%s\n' "$GH_ASSETS" | grep -qxF "$name" || MISSING="$MISSING $name"
    done
    if [ -n "$MISSING" ] || [ "$GH_DRAFT" != "false" ]; then
      refuse "GitHub release $TAG is $([ "$GH_DRAFT" != "false" ] && echo "a draft or unreadable" || echo "missing:$MISSING") — a resumed run never uploads binaries; finish that release by hand (or delete it and run a full release)."
    else
      echo "  -> GitHub release $TAG exists with every archive: its binaries stay as they are"
    fi
  elif [ ! -f "$ARCHIVES_MARKER" ] || [ ! -s dist/SHA256SUMS ]; then
    refuse "no GitHub release $TAG and no packaged archives in dist/ — a resumed run never compiles; run a full release instead."
  else
    ARCHIVES_VERSION=$(sed -n 's/^ARCHIVES_VERSION=//p' "$ARCHIVES_MARKER")
    ARCHIVES_COMMIT=$(sed -n 's/^ARCHIVES_COMMIT=//p' "$ARCHIVES_MARKER")
    [ "$ARCHIVES_VERSION" = "$VERSION" ] || refuse "the archives in dist/ are for ${ARCHIVES_VERSION:-an unknown version}, not $VERSION."
    [ "$ARCHIVES_COMMIT" = "$HEAD_COMMIT" ] || refuse "the archives in dist/ were built from ${ARCHIVES_COMMIT:0:9}, not HEAD ${HEAD_COMMIT:0:9}."
    [ -n "$HASH_CMD" ] || refuse "neither shasum nor sha256sum found — cannot check dist/SHA256SUMS."
    [ -z "$HASH_CMD" ] || ( cd dist && $HASH_CMD -c --status SHA256SUMS ) || refuse "dist/SHA256SUMS does not match the archives in dist/."
    echo "  -> archives in dist/ are $VERSION from ${HEAD_COMMIT:0:9}, checksums match"
  fi
fi

# `bun build --compile` embeds the builder's own runtime in every binary, so a
# Bun known to leak on Windows would ship that leak to every binary install.
# That is anything before 1.4.4 (see bun-runtime-advisory.ts for the measurements).
bun -e "const { bunRuntimeAdvisory } = await import('./src/services/bun-runtime-advisory.ts'); process.exit(bunRuntimeAdvisory(Bun.version, 'win32') ? 1 : 0)" || \
  refuse "Bun $(bun --version) leaks memory on Windows and would be embedded in the binaries — run \`bun upgrade\` (1.4.4 or later) first."

if [ "$PREFLIGHT_PROBLEMS" = "0" ]; then
  if [ -n "$RESUME_FROM" ]; then
    echo "  ✓ at ${HEAD_COMMIT:0:9} · clean · version $VERSION ($CHANNEL) · resuming from npm"
  else
    echo "  ✓ on $BRANCH · clean · in sync with origin · version $VERSION ($CHANNEL)"
  fi
fi

# Is this version already visible on npm? One look, asked online: npm's cache would answer an old 404.
# A version still under review answers 404 too; the publish below then gets a 409 and says so.
NPM_VISIBLE=0
bun scripts/release-npm-publish.ts wait "$PKG_NAME" "$VERSION" 0 >/dev/null && NPM_VISIBLE=1

# ---------------------------------------------------------------------------
# 1. Skill assets + frontend
# ---------------------------------------------------------------------------
if [ -n "$RESUME_FROM" ] && [ "$NPM_VISIBLE" = "1" ]; then
  # Only the npm package needs these, and npm already has it.
  echo "[1/6] ${PKG_NAME}@${VERSION} is already on npm — nothing to build"
else
  echo "[1/6] Regenerating skill assets + building frontend..."
  run bun run generate:skill || fail "generate:skill failed."
  run bun run build:web      || fail "build:web failed."
  # `npm publish --ignore-scripts` below deliberately skips `prepublishOnly`, so
  # the release path must run the two post-build steps itself. Monaco is loaded
  # dynamically from `dist/web/assets/monaco/vs`; without this copy an editor
  # receives its file contents but spins forever waiting for the AMD loader.
  run bun scripts/copy-monaco.ts || fail "copy-monaco failed."
  run bun scripts/precompress-web.ts || fail "precompress-web failed."
  # The Console Host's viewer package (`native/ppm-console-host/ui/`): it ships in the npm package and
  # beside the binary, and PPM hands it to the service with `stage-ui`, which accepts it only with the
  # owner's minisign signature (security design D15, D17). The package has its own version, which moves
  # only when its content does (`scripts/console-host-ui-release.ts`): unchanged, the last signature is
  # reused; changed, the owner signs it here. minisign asks for the key's password on this terminal;
  # this script never reads, passes or stores it, and stops if no person is at the terminal.
  run bun run build:console-host-ui || fail "build:console-host-ui failed."
  if [ "$DRY_RUN" = "1" ]; then
    echo "  [dry-run] would compare the viewer package with the last signed one and ask you to sign it only if it changed"
  else
    UI_OUT=$(bun scripts/console-host-ui-release.ts prepare) || fail "preparing the viewer package failed."
    UI_STATE=$(printf '%s\n' "$UI_OUT" | grep -E '^UI_STATE=(unchanged|changed)$' | cut -d= -f2)
    UI_VERSION=$(printf '%s\n' "$UI_OUT" | grep -E '^UI_VERSION=[0-9]+\.[0-9]+\.[0-9]+$' | cut -d= -f2)
    { [ -n "$UI_STATE" ] && [ -n "$UI_VERSION" ]; } || fail "could not read the viewer package's state."
    # The release public key as a minisign .pub file: signing checks against it, and so does reuse.
    UI_PUB=$(mktemp)
    { echo "untrusted comment: PPM release key"; grep -vE '^\s*(#|$)' native/ppm-console-host/protocol/release-keys.txt | head -1; } > "$UI_PUB"
    if [ "$UI_STATE" = "changed" ]; then
      [ -z "$RESUME_FROM" ] || { rm -f "$UI_PUB"; fail "the viewer package differs from the one this release recorded — a resumed release never signs or commits; investigate before publishing."; }
      echo "  -> the viewer package changed: version $UI_VERSION needs your signature"
      { [ -t 0 ] && [ -t 1 ]; } \
        || fail "the viewer package changed and needs your signature: run this release yourself in a terminal (minisign asks for the key's password there)."
      { [ -n "${PPM_CONSOLE_UI_SIGNING_KEY:-}" ] && [ -f "$PPM_CONSOLE_UI_SIGNING_KEY" ]; } \
        || fail "set PPM_CONSOLE_UI_SIGNING_KEY to the path of your minisign secret key file (the file's path, never its password)."
      bun scripts/sign-console-host-package.ts native/ppm-console-host/ui --name ppm-console-ui --version "$UI_VERSION" \
        --key "$PPM_CONSOLE_UI_SIGNING_KEY" --pub "$UI_PUB" || { rm -f "$UI_PUB"; fail "signing the viewer package failed."; }
      bun scripts/console-host-ui-release.ts record || { rm -f "$UI_PUB"; fail "recording the signed viewer package failed."; }
    else
      # A reused signature is checked like a fresh one: against the release key, with no password involved.
      command -v minisign >/dev/null 2>&1 || { rm -f "$UI_PUB"; fail "minisign is not installed: it checks the reused viewer package signature."; }
      minisign -V -q -p "$UI_PUB" -m native/ppm-console-host/ui/manifest.json -x native/ppm-console-host/ui/manifest.json.minisig \
        || { rm -f "$UI_PUB"; fail "the reused viewer package signature does not verify with the release key."; }
      echo "  -> the viewer package is unchanged: version $UI_VERSION, its signature reused and verified"
    fi
    rm -f "$UI_PUB"
    bun -e 'import { checkBundledUi } from "./src/services/console-host/console-host-bundle.ts";
  import { existsSync } from "node:fs";
  const r = checkBundledUi("native/ppm-console-host/ui");
  if (!r.ok) { console.error(r.error); process.exit(1); }
  if (!existsSync("native/ppm-console-host/ui/manifest.json.minisig")) { console.error("no signature beside the manifest"); process.exit(1); }
  console.log(`  -> viewer package ${r.ui.version}, ${r.ui.files.length} files, signed`);' || fail "the viewer package does not match its manifest or is not signed."
  fi

  # Skill assets are generated artifacts kept in git (mirrors the published pkg).
  # Commit + push them if regeneration changed anything, so the tag we cut below
  # matches exactly what npm ships.
  if [ "$DRY_RUN" = "1" ]; then
    if [ -n "$RESUME_FROM" ]; then
      echo "  [dry-run] would stop if regenerating changed any tracked file (a resumed release never commits)"
    else
      echo "  [dry-run] would commit + push regenerated assets/skills and the viewer package to origin/$BRANCH if they changed"
    fi
  elif [ -n "$RESUME_FROM" ] && [ -n "$(git status --porcelain --untracked-files=no; git status --porcelain assets/skills native/ppm-console-host/ui)" ]; then
    # Tracked changes anywhere, and new files too in the generated folders: npm would ship them.
    { git status --short --untracked-files=no; git status --short assets/skills native/ppm-console-host/ui; } >&2
    fail "rebuilding changed files (above): npm would ship something $([ -n "$TAG_COMMIT" ] && echo "$TAG" || echo "${HEAD_COMMIT:0:9}") does not hold. A resumed release never commits — investigate first."
  elif [ -n "$(git status --porcelain assets/skills native/ppm-console-host/ui native/ppm-console-host/ui-release.json native/ppm-console-host/ui-release.minisig)" ]; then
    echo "  -> skill assets changed — committing"
    # `-A` on the viewer package: a rebuild removes the old hashed files as well as adding new ones.
    git add assets/skills
    git add -A native/ppm-console-host/ui
    [ -f native/ppm-console-host/ui-release.json ] && git add native/ppm-console-host/ui-release.json native/ppm-console-host/ui-release.minisig
    git commit -q -m "chore: regenerate skill assets and the viewer package for $TAG"
    git push origin "$BRANCH" || fail "pushing skill-asset commit failed (remote moved?)."
    HEAD_COMMIT=$(git rev-parse HEAD)
  fi
fi   # step 1 skipped when resuming a version npm already shows

# ---------------------------------------------------------------------------
# 2. npm publish (idempotent) — betas to `next`, stables to `latest`
# ---------------------------------------------------------------------------
echo "[2/6] Publishing to npm (dist-tag '$DIST_TAG')..."
if [ "$NPM_VISIBLE" = "1" ]; then
  echo "  -> ${PKG_NAME}@${VERSION} already published — skipping"
elif [ "$DRY_RUN" = "1" ]; then
  echo "  [dry-run] would run: npm publish --access public --ignore-scripts --tag $DIST_TAG --logs-dir $RELEASE_LOG_ROOT/$VERSION/<time> --logs-max=1000"
  echo "            (a 409 \"previously staged\" would mean npm already holds $VERSION under review: not retried, not an error)"
else
  # generate:skill + build:web already ran above; --ignore-scripts avoids a
  # redundant second frontend build via prepublishOnly. The tag is always named:
  # without it npm moves `latest`, which must never point at a beta.
  # npm keeps its own debug log of the command in a folder of this attempt's own, where later npm
  # commands cannot rotate it away; the console is left alone so a web-login prompt still reaches
  # the terminal (piping it through tee would take the TTY away from npm).
  PUBLISH_LOG_DIR="$RELEASE_LOG_ROOT/$VERSION/$(date -u +%Y%m%dT%H%M%SZ)-$$"
  mkdir -p "$PUBLISH_LOG_DIR" || fail "could not create $PUBLISH_LOG_DIR for the npm log."
  npm publish --access public --ignore-scripts --tag "$DIST_TAG" --logs-dir "$PUBLISH_LOG_DIR" --logs-max=1000
  NPM_CODE=$?
  PUBLISH_STATE=""; PUBLISH_LOG=""; PUBLISH_ERROR=""
  # Captured before eval: `eval "$(cmd)"` succeeds even when cmd fails, so a crash here would
  # otherwise read as "npm publish failed" about an upload npm may well have accepted.
  PS_OUT=$(bun scripts/release-npm-publish.ts publish-state "$NPM_CODE" "$PUBLISH_LOG_DIR") \
    || fail "npm publish exited $NPM_CODE, and reading its log failed — do NOT publish again before checking $PUBLISH_LOG_DIR and npmjs.com's Version History."
  eval "$PS_OUT"
  echo "  npm log: ${PUBLISH_LOG:-none written in $PUBLISH_LOG_DIR}"
  NPM_RECORD=$(npm_record_file)
  case "$PUBLISH_STATE" in
    submitted)
      printf 'NPM_SUBMITTED_COMMIT=%s\n' "$HEAD_COMMIT" > "$NPM_RECORD" \
        || echo "  ! could not write $NPM_RECORD (a re-run will then ask you to confirm the commit)"
      echo "  -> npm accepted ${PKG_NAME}@${VERSION} as '$DIST_TAG' from ${HEAD_COMMIT:0:9}; it may review it for a while before showing it" ;;
    staged|already-published)
      # npm holds this version but does not show it yet. It holds whatever was uploaded then, which
      # is only safe to tag if that upload was this commit (npm records no commit of its own).
      if [ "$PUBLISH_STATE" = "staged" ]; then
        echo "  -> npm already holds ${PKG_NAME}@${VERSION} under review (409 \"previously staged version\"):"
        echo "     an earlier attempt was submitted (đã nộp, đang duyệt). Not publishing again, no retry."
      else
        echo "  -> npm refused to publish over ${PKG_NAME}@${VERSION} (\"previously published\") though it does not show it yet."
      fi
      STAGED_COMMIT=$(sed -n 's/^NPM_SUBMITTED_COMMIT=//p' "$NPM_RECORD" 2>/dev/null)
      if [ -n "${PPM_RELEASE_NPM_COMMIT:-}" ]; then
        [ "$PPM_RELEASE_NPM_COMMIT" = "$HEAD_COMMIT" ] \
          || fail "PPM_RELEASE_NPM_COMMIT is $PPM_RELEASE_NPM_COMMIT but HEAD is $HEAD_COMMIT — check out the commit npm holds and re-run."
        echo "     You confirmed npm holds $HEAD_COMMIT (PPM_RELEASE_NPM_COMMIT)."
      elif [ -z "$STAGED_COMMIT" ]; then
        fail "npm holds $VERSION, but this machine has no record ($NPM_RECORD) of which commit was uploaded, so tagging HEAD ${HEAD_COMMIT:0:9} could ship binaries npm does not match. Check out the commit that was published, then re-run with PPM_RELEASE_NPM_COMMIT=<its full sha> (--resume-from=npm skips compiling)."
      elif [ "$STAGED_COMMIT" != "$HEAD_COMMIT" ]; then
        fail "npm holds $VERSION as uploaded from ${STAGED_COMMIT:0:9}, but HEAD is ${HEAD_COMMIT:0:9}. Run \`git checkout $STAGED_COMMIT\` and then: bash scripts/release.sh --resume-from=npm $VERSION"
      else
        echo "     It was uploaded from this commit (${HEAD_COMMIT:0:9}): going on."
      fi ;;
    unconfirmed)
      # If anything was uploaded, it was this commit.
      printf 'NPM_SUBMITTED_COMMIT=%s\n' "$HEAD_COMMIT" > "$NPM_RECORD" 2>/dev/null || true
      echo "  ! npm exited 0 but its log shows no accepted upload. Going on: the registry check before"
      echo "    tagging decides. If $VERSION never appears, read the log above and npmjs.com's Version History." ;;
    *)
      fail "npm publish failed (exit $NPM_CODE): ${PUBLISH_ERROR:-see the log} — log: ${PUBLISH_LOG:-$PUBLISH_LOG_DIR}" ;;
  esac
fi

# ---------------------------------------------------------------------------
# 3. Compile binaries (reuse dist/web from step 1)
# ---------------------------------------------------------------------------
echo "[3/6] Compiling binaries..."
if [ -n "$RESUME_FROM" ]; then
  echo "  -> resuming: no binary is compiled or packaged again"
  echo "[4/6] Packaging... skipped ($([ "$GH_RELEASE_EXISTS" = "1" ] && echo "the GitHub release has them" || echo "the archives in dist/ are uploaded as they are"))"
elif [ "$DRY_RUN" = "1" ]; then
  echo "  [dry-run] would compile ppm-darwin-arm64, ppm-darwin-x64, ppm-linux-x64, ppm-linux-arm64, ppm-windows-x64.exe"
  echo "[3b] Fetching per-platform Claude CLI..."
  echo "  [dry-run] would npm pack @anthropic-ai/claude-agent-sdk-<platform>@$(node -p "require('./package.json').dependencies['@anthropic-ai/claude-agent-sdk']" | tr -d '^~') for 5 platforms"
  echo "[4/6] Packaging..."
  echo "  [dry-run] would write dist/ppm-*.tar.gz, dist/ppm-windows-x64.zip and dist/SHA256SUMS"
else
  mkdir -p dist
  # Until the new archives are hashed, dist/ holds no archives a resumed run may trust.
  rm -f "$ARCHIVES_MARKER"
  TARGETS=(
    "bun-darwin-arm64:ppm-darwin-arm64"
    "bun-darwin-x64-baseline:ppm-darwin-x64"
    "bun-linux-x64-baseline:ppm-linux-x64"
    "bun-linux-arm64:ppm-linux-arm64"
    "bun-windows-x64-baseline:ppm-windows-x64.exe"
  )
  for entry in "${TARGETS[@]}"; do
    target="${entry%%:*}"; artifact="${entry##*:}"
    echo "  -> $artifact ($target)"
    # The same entry points as the `build` script: a Worker is in the binary only if it is one.
    bun build src/index.ts src/services/extension-host-worker.ts src/services/file-index/file-index-worker.ts \
      --compile --target="$target" --outfile="dist/$artifact" \
      || fail "compile failed for $target."
  done

  # ---------------------------------------------------------------------------
  # 3b. Fetch each platform's Claude CLI (version-matched to the SDK dep).
  # The SDK spawns a native `claude`; a compiled binary has no node_modules, so we
  # ship the matching CLI in each archive as a fallback (runtime prefers a system
  # claude). `npm pack` downloads a platform package regardless of the host's
  # os/cpu, so all 5 can be fetched on one machine.
  # ---------------------------------------------------------------------------
  echo "[3b] Fetching per-platform Claude CLI..."
  SDK_VER=$(node -p "require('./package.json').dependencies['@anthropic-ai/claude-agent-sdk']" | tr -d '^~')
  [ -n "$SDK_VER" ] || fail "could not read claude-agent-sdk version from package.json."
  CLI_CACHE="dist/.cli-cache"
  rm -rf "$CLI_CACHE"; mkdir -p "$CLI_CACHE"
  for plat in darwin-arm64 darwin-x64 linux-x64 linux-arm64 win32-x64; do
    pkg="@anthropic-ai/claude-agent-sdk-$plat"
    tgz=$( cd "$CLI_CACHE" && npm pack "$pkg@$SDK_VER" 2>/dev/null | tail -1 )
    [ -n "$tgz" ] || fail "npm pack $pkg@$SDK_VER produced no tarball."
    mkdir -p "$CLI_CACHE/$plat"
    tar xzf "$CLI_CACHE/$tgz" -C "$CLI_CACHE/$plat" || fail "extract $pkg failed."
    if [ "$plat" = "win32-x64" ]; then
      [ -f "$CLI_CACHE/$plat/package/claude.exe" ] || fail "$pkg missing package/claude.exe."
    else
      [ -f "$CLI_CACHE/$plat/package/claude" ] || fail "$pkg missing package/claude."
    fi
    echo "  -> $pkg@$SDK_VER"
  done

  # Map a packaged artifact name (ppm-<os>-<arch>[.exe]) → SDK platform pkg dir.
  cli_plat_for() {
    local p="${1#ppm-}"; p="${p%.exe}"
    case "$p" in windows-x64) echo "win32-x64";; *) echo "$p";; esac
  }

  # ---------------------------------------------------------------------------
  # 4. Package binaries with web assets + Claude CLI
  # ---------------------------------------------------------------------------
  echo "[4/6] Packaging..."
  rm -f dist/ppm-*.tar.gz dist/ppm-*.zip
  for entry in "${TARGETS[@]}"; do
    artifact="${entry##*:}"
    plat=$(cli_plat_for "$artifact")
    if [[ "$artifact" == *.exe ]]; then
      name="${artifact%.exe}"
      mkdir -p "dist/$name/cli"
      cp "dist/$artifact" "dist/$name/ppm.exe"
      cp -r dist/web "dist/$name/web"
      mkdir -p "dist/$name/console-host"
      cp -r native/ppm-console-host/ui "dist/$name/console-host/ui"
      cp "$CLI_CACHE/$plat/package/claude.exe" "dist/$name/cli/claude.exe" || fail "cli copy failed for $name."
      (cd dist && zip -qr "${name}.zip" "$name") || fail "zip failed for $name."
      rm -rf "dist/$name"
      echo "  -> ${name}.zip"
    else
      mkdir -p "dist/$artifact-pkg/cli"
      cp "dist/$artifact" "dist/$artifact-pkg/ppm"
      cp -r dist/web "dist/$artifact-pkg/web"
      mkdir -p "dist/$artifact-pkg/console-host"
      cp -r native/ppm-console-host/ui "dist/$artifact-pkg/console-host/ui"
      cp "$CLI_CACHE/$plat/package/claude" "dist/$artifact-pkg/cli/claude" || fail "cli copy failed for $artifact."
      chmod +x "dist/$artifact-pkg/cli/claude"
      tar -czf "dist/${artifact}.tar.gz" -C "dist/$artifact-pkg" . || fail "tar failed for $artifact."
      rm -rf "dist/$artifact-pkg"
      echo "  -> ${artifact}.tar.gz"
    fi
  done

  # SHA256SUMS — bare filenames (hash from inside dist/) so the upgrade client can
  # match on "<artifact>.<ext>". Standard sha256sum 2-space format. macOS lacks
  # sha256sum but has shasum; prefer it, fall back to sha256sum.
  [ -n "$HASH_CMD" ] || fail "neither shasum nor sha256sum found — cannot generate SHA256SUMS."
  ( cd dist && $HASH_CMD ppm-*.tar.gz ppm-*.zip > SHA256SUMS ) || fail "SHA256SUMS generation failed."
  [ -s dist/SHA256SUMS ] || fail "SHA256SUMS empty — no archives to hash."
  echo "  -> SHA256SUMS"
  # Lets --resume-from=npm upload these archives later without compiling again, and only for the
  # version and commit they were built from.
  printf 'ARCHIVES_VERSION=%s\nARCHIVES_COMMIT=%s\n' "$VERSION" "$HEAD_COMMIT" > "$ARCHIVES_MARKER" \
    || fail "could not write $ARCHIVES_MARKER."
fi

# ---------------------------------------------------------------------------
# 4b. Wait for npm to show the version (it reviews it first: "Validating")
# ---------------------------------------------------------------------------
# The tag and the GitHub release come after this on purpose (see "npm review" at the top): they
# are made only for a version npm users can install too.
if [ "$NPM_VISIBLE" = "1" ]; then
  echo "[npm] ${PKG_NAME}@${VERSION} is on npm"
elif [ "$DRY_RUN" = "1" ]; then
  echo "[npm] [dry-run] would ask npm for ${PKG_NAME}@${VERSION} every ${NPM_WAIT_INTERVAL_S}s for at most ${NPM_WAIT_MIN} min before tagging,"
  echo "      and stop before tagging (exit $EXIT_NPM_STILL_VALIDATING, resumable with --resume-from=npm) if it is still validating"
else
  echo "[npm] Waiting for npm to show ${PKG_NAME}@${VERSION} (every ${NPM_WAIT_INTERVAL_S}s, at most ${NPM_WAIT_MIN} min)..."
  bun scripts/release-npm-publish.ts wait "$PKG_NAME" "$VERSION" "$((NPM_WAIT_MIN * 60))" "$NPM_WAIT_INTERVAL_S"
  WAIT_CODE=$?
  if [ "$WAIT_CODE" = "0" ]; then
    echo "  -> ${PKG_NAME}@${VERSION} is on npm"
  elif [ "$WAIT_CODE" = "$EXIT_NPM_STILL_VALIDATING" ] || [ "$WAIT_CODE" = "$EXIT_NPM_UNREACHABLE" ]; then
    echo ""
    if [ "$WAIT_CODE" = "$EXIT_NPM_UNREACHABLE" ]; then
      echo "=== could not reach npm to check ${PKG_NAME}@${VERSION} (last error above) — the publish itself may be fine ==="
    elif [ "${PUBLISH_STATE:-}" = "unconfirmed" ]; then
      echo "=== ${PKG_NAME}@${VERSION} is not on npm after ${NPM_WAIT_MIN} min, and npm's log showed no accepted upload ==="
      echo "  The publish may not have happened at all, or npm đang duyệt (Validating) it. Read the npm log"
      echo "  below and Version History on https://www.npmjs.com/package/${PKG_NAME}?activeTab=versions"
    else
      echo "=== npm đang duyệt (Validating) ${PKG_NAME}@${VERSION} — this is not a failed publish ==="
      echo "  npm holds the upload but has not shown it after ${NPM_WAIT_MIN} min: its automated review is still"
      echo "  running. Check Version History on https://www.npmjs.com/package/${PKG_NAME}?activeTab=versions"
    fi
    [ -z "${PUBLISH_LOG:-}" ] || echo "  npm log of the publish: $PUBLISH_LOG"
    echo "  Do NOT publish again (npm answers 409 \"previously staged\") and do not bump the version."
    echo "  This run made no tag and no GitHub release."
    if [ "$GH_RELEASE_EXISTS" != "1" ] && [ -z "$RESUME_FROM" ]; then
      echo "  The archives are packaged in dist/ ($ARCHIVES_MARKER); keep them."
    fi
    echo "  Once npmjs.com shows $VERSION, finish with (from this same checkout and commit):"
    echo "    bash scripts/release.sh --resume-from=npm $VERSION"
    exit "$WAIT_CODE"
  else
    fail "could not ask npm whether ${PKG_NAME}@${VERSION} is published (exit $WAIT_CODE)."
  fi
fi

# ---------------------------------------------------------------------------
# 5. Tag
# ---------------------------------------------------------------------------
echo "[5/6] Tagging $TAG..."
if git rev-parse "$TAG" >/dev/null 2>&1; then
  echo "  -> tag exists locally"
else
  run git tag "$TAG" || fail "git tag failed."
fi
run git push origin "$TAG" || fail "pushing tag failed."

# ---------------------------------------------------------------------------
# 6. GitHub release + upload archives
# ---------------------------------------------------------------------------
# A beta is a pre-release, so it never becomes GitHub's "Latest" — which is what
# `scripts/install.sh` and `install.ps1` download (`/releases/latest`): a fresh binary
# install is always a stable. A stable is marked Latest explicitly, so a hotfix cut
# after a beta still becomes the release the installers pick.
if [ "$PRERELEASE" = "1" ]; then
  RELEASE_KIND=(--prerelease --latest=false)
else
  RELEASE_KIND=(--latest)
fi
echo "[6/6] Uploading binaries to GitHub $([ "$PRERELEASE" = "1" ] && echo "pre-release" || echo "release")..."
ARCHIVES=(dist/ppm-*.tar.gz dist/ppm-*.zip dist/SHA256SUMS)
if [ "$DRY_RUN" = "1" ] && [ "$GH_RELEASE_EXISTS" = "1" ]; then
  echo "  [dry-run] would keep $TAG's binaries and only run: gh release edit $TAG ${RELEASE_KIND[*]}"
elif [ "$DRY_RUN" = "1" ]; then
  echo "  [dry-run] would run: gh release create $TAG <archives + SHA256SUMS> --title $TAG --generate-notes ${RELEASE_KIND[*]}"
  echo "            (or, if $TAG already exists: gh release upload $TAG <archives> --clobber; gh release edit $TAG ${RELEASE_KIND[*]})"
elif [ "$GH_RELEASE_EXISTS" = "1" ]; then
  # Resuming: the binaries already released stay as they are; only the release's kind is fixed.
  echo "  -> resuming: $TAG keeps its binaries"
  gh release edit "$TAG" "${RELEASE_KIND[@]}" || fail "gh release edit failed."
elif gh release view "$TAG" >/dev/null 2>&1; then
  # Preflight did not see this release (gh failed then?); a resumed run never overwrites binaries.
  [ -z "$RESUME_FROM" ] || fail "GitHub release $TAG exists after all — a resumed run does not overwrite its binaries. Check it, then re-run."
  gh release upload "$TAG" "${ARCHIVES[@]}" --clobber || fail "gh release upload failed."
  # A re-run fixes the kind too, in case the first attempt created it as the wrong one.
  gh release edit "$TAG" "${RELEASE_KIND[@]}" || fail "gh release edit failed."
else
  gh release create "$TAG" "${ARCHIVES[@]}" --title "$TAG" --generate-notes "${RELEASE_KIND[@]}" \
    || fail "gh release create failed."
fi

REPO=$(gh repo view --json nameWithOwner -q .nameWithOwner 2>/dev/null || echo "$REPO_DEFAULT")
echo ""
if [ "$DRY_RUN" = "1" ]; then
  echo "=== Dry run finished: $TAG ($CHANNEL) — nothing was changed ==="
  if [ "$PREFLIGHT_PROBLEMS" != "0" ]; then
    echo "  A real run would have stopped at preflight ($PREFLIGHT_PROBLEMS problem(s) above)."
  else
    echo "  Preflight passed: a real run would go ahead."
  fi
  echo "  npm would be:    ${PKG_NAME}@${VERSION} → dist-tag '$DIST_TAG'"
  echo "  github would be: https://github.com/${REPO}/releases/tag/${TAG} ($([ "$PRERELEASE" = "1" ] && echo "pre-release" || echo "Latest release"))"
  exit 0
fi
echo "=== Done: $TAG ($CHANNEL) ==="
echo "  npm:    https://www.npmjs.com/package/${PKG_NAME}/v/${VERSION} (dist-tag '$DIST_TAG')"
echo "  github: https://github.com/${REPO}/releases/tag/${TAG}"
