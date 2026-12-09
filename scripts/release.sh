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
#   5. create + push the git tag
#   6. create/update the GitHub release and upload the archives + SHA256SUMS
#
# The npm version and the GitHub binary release always share the same version,
# so `curl … | sh` installs stay in sync with `bunx @hienlh/ppm`.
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
#
# --dry-run builds nothing, publishes nothing, tags nothing and pushes nothing. It still reads
# (git fetch, npm view), and it reports every preflight problem instead of stopping at the
# first, so it also runs on a feature branch or against a version package.json does not hold yet.

REPO_DEFAULT="hienlh/ppm"

DRY_RUN=0
VERSION=""
for arg in "$@"; do
  case "$arg" in
    --dry-run|-n) DRY_RUN=1 ;;
    -h|--help) sed -n '2,/^REPO_DEFAULT/p' "$0" | sed '$d'; exit 0 ;;
    -*) echo "✗ unknown option $arg" >&2; exit 64 ;;
    *) VERSION="$arg" ;;
  esac
done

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
case "$CHANNEL:$BRANCH" in
  *:main) ;;
  stable:release/*) ;;   # a hotfix on stable, cut from the stable line
  beta:*) refuse "on branch '$BRANCH', but a beta is released from 'main'." ;;
  *) refuse "on branch '$BRANCH', expected 'main' (or a 'release/*' branch for a stable hotfix)." ;;
esac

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
if git rev-parse --verify --quiet "origin/$BRANCH" >/dev/null; then
  BEHIND=$(git rev-list --count "HEAD..origin/$BRANCH")
  AHEAD=$(git rev-list --count "origin/$BRANCH..HEAD")
  [ "$BEHIND" = "0" ] || refuse "local is $BEHIND commit(s) behind origin/$BRANCH — pull/rebase first."
  [ "$AHEAD" = "0" ] || refuse "local is $AHEAD commit(s) ahead of origin/$BRANCH — push your source first."
else
  refuse "origin has no branch '$BRANCH' — push it first."
fi

# `bun build --compile` embeds the builder's own runtime in every binary, so a
# Bun known to leak on Windows would ship that leak to every binary install.
# That is anything before 1.4.4 (see bun-runtime-advisory.ts for the measurements).
bun -e "const { bunRuntimeAdvisory } = await import('./src/services/bun-runtime-advisory.ts'); process.exit(bunRuntimeAdvisory(Bun.version, 'win32') ? 1 : 0)" || \
  refuse "Bun $(bun --version) leaks memory on Windows and would be embedded in the binaries — run \`bun upgrade\` (1.4.4 or later) first."

if [ "$PREFLIGHT_PROBLEMS" = "0" ]; then
  echo "  ✓ on $BRANCH · clean · in sync with origin · version $VERSION ($CHANNEL)"
fi

# ---------------------------------------------------------------------------
# 1. Skill assets + frontend
# ---------------------------------------------------------------------------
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
  echo "  [dry-run] would commit + push regenerated assets/skills and the viewer package to origin/$BRANCH if they changed"
elif [ -n "$(git status --porcelain assets/skills native/ppm-console-host/ui native/ppm-console-host/ui-release.json native/ppm-console-host/ui-release.minisig)" ]; then
  echo "  -> skill assets changed — committing"
  # `-A` on the viewer package: a rebuild removes the old hashed files as well as adding new ones.
  git add assets/skills
  git add -A native/ppm-console-host/ui
  [ -f native/ppm-console-host/ui-release.json ] && git add native/ppm-console-host/ui-release.json native/ppm-console-host/ui-release.minisig
  git commit -q -m "chore: regenerate skill assets and the viewer package for $TAG"
  git push origin "$BRANCH" || fail "pushing skill-asset commit failed (remote moved?)."
fi

# ---------------------------------------------------------------------------
# 2. npm publish (idempotent) — betas to `next`, stables to `latest`
# ---------------------------------------------------------------------------
echo "[2/6] Publishing to npm (dist-tag '$DIST_TAG')..."
PUBLISHED=$(npm view "${PKG_NAME}@${VERSION}" version 2>/dev/null || true)
if [ "$PUBLISHED" = "$VERSION" ]; then
  echo "  -> ${PKG_NAME}@${VERSION} already published — skipping"
else
  # generate:skill + build:web already ran above; --ignore-scripts avoids a
  # redundant second frontend build via prepublishOnly. The tag is always named:
  # without it npm moves `latest`, which must never point at a beta.
  run npm publish --access public --ignore-scripts --tag "$DIST_TAG" || fail "npm publish failed."
  [ "$DRY_RUN" = "1" ] || echo "  -> published ${PKG_NAME}@${VERSION} as '$DIST_TAG'"
fi

# ---------------------------------------------------------------------------
# 3. Compile binaries (reuse dist/web from step 1)
# ---------------------------------------------------------------------------
echo "[3/6] Compiling binaries..."
if [ "$DRY_RUN" = "1" ]; then
  echo "  [dry-run] would compile ppm-darwin-arm64, ppm-darwin-x64, ppm-linux-x64, ppm-linux-arm64, ppm-windows-x64.exe"
  echo "[3b] Fetching per-platform Claude CLI..."
  echo "  [dry-run] would npm pack @anthropic-ai/claude-agent-sdk-<platform>@$(node -p "require('./package.json').dependencies['@anthropic-ai/claude-agent-sdk']" | tr -d '^~') for 5 platforms"
  echo "[4/6] Packaging..."
  echo "  [dry-run] would write dist/ppm-*.tar.gz, dist/ppm-windows-x64.zip and dist/SHA256SUMS"
else
  mkdir -p dist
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
  if command -v shasum >/dev/null 2>&1; then
    HASH_CMD="shasum -a 256"
  elif command -v sha256sum >/dev/null 2>&1; then
    HASH_CMD="sha256sum"
  else
    fail "neither shasum nor sha256sum found — cannot generate SHA256SUMS."
  fi
  ( cd dist && $HASH_CMD ppm-*.tar.gz ppm-*.zip > SHA256SUMS ) || fail "SHA256SUMS generation failed."
  [ -s dist/SHA256SUMS ] || fail "SHA256SUMS empty — no archives to hash."
  echo "  -> SHA256SUMS"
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
if [ "$DRY_RUN" = "1" ]; then
  echo "  [dry-run] would run: gh release create $TAG <archives + SHA256SUMS> --title $TAG --generate-notes ${RELEASE_KIND[*]}"
  echo "            (or, if $TAG already exists: gh release upload $TAG <archives> --clobber; gh release edit $TAG ${RELEASE_KIND[*]})"
elif gh release view "$TAG" >/dev/null 2>&1; then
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
