#!/bin/sh
# Installs PPM on macOS and Linux with a package manager (`curl -fsSL https://ppm.sh/install | sh`).
#
# What it does: asks the npm registry which version to install, checks that version has a build for this machine,
# then runs `bun add -g` (or `npm install -g`) on `@hienlh/ppm`. A machine the target version has no build for
# (Linux arm64 today) gets FALLBACK_VERSION instead. It never edits a shell profile and never installs Bun.
#
# Options (environment):
#   PPM_CHANNEL=stable|beta   stable follows the `latest` dist-tag (default), beta follows `next`
#   PPM_VERSION=<x.y.z>       an exact version; wins over PPM_CHANNEL
#   PPM_INSTALLER=bun|npm     the package manager to run (default bun: PPM needs it at run time anyway)
#   PPM_FALLBACK_VERSION      what a machine with no build of the target gets (default below)
#   PPM_NPM_REGISTRY          another registry (tests); default https://registry.npmjs.org
#   PPM_DRY_RUN=1 or --dry-run   print what would run and change nothing
set -e

PACKAGE="@hienlh/ppm"
FALLBACK_VERSION="${PPM_FALLBACK_VERSION:-0.27.4}"
# The oldest Bun the Rust build runs under (npm-packages.ts README; docs/windows-switch.md has the Windows figure).
MIN_BUN="1.3.11"
# The oldest 0.27 that upgrades straight to 0.28: older ones can install the new build beside the running one and
# restart into the old one (docs/upgrade-from-0.27.md), so they go through FALLBACK_VERSION first.
MIN_TS_FOR_DIRECT_UPGRADE="0.27.3"
REGISTRY="${PPM_NPM_REGISTRY:-https://registry.npmjs.org}"
CHANNEL="${PPM_CHANNEL:-stable}"
INSTALLER="${PPM_INSTALLER:-bun}"
DRY_RUN="${PPM_DRY_RUN:-}"
for arg in "$@"; do
  case "$arg" in
    --dry-run) DRY_RUN=1 ;;
    -h|--help) sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown option: $arg"; exit 1 ;;
  esac
done

say() { printf '%s\n' "$*"; }
die() { printf 'ppm install: %s\n' "$*" >&2; exit 1; }

# True when version $1 is older than $2. Only the x.y.z part counts: 0.28.0-beta.3 compares as 0.28.0.
ppm_version_lt() {
  a=${1%%-*}; b=${2%%-*}
  a1=${a%%.*}; a=${a#*.}; a2=${a%%.*}; a3=${a#*.}
  b1=${b%%.*}; b=${b#*.}; b2=${b%%.*}; b3=${b#*.}
  [ "$a1" -lt "$b1" ] && return 0; [ "$a1" -gt "$b1" ] && return 1
  [ "$a2" -lt "$b2" ] && return 0; [ "$a2" -gt "$b2" ] && return 1
  [ "$a3" -lt "$b3" ]
}

# The dist-tag's version, or nothing. Reads the registry's dist-tags answer the way the app's own update check does.
# Usage: ppm_dist_tag <tag>
ppm_dist_tag() {
  tags=$(curl -fsSL "${REGISTRY}/-/package/@hienlh%2fppm/dist-tags") || die "could not read the registry's dist-tags"
  printf '%s' "$tags" | sed -n 's/.*"'"$1"'":"\([^"]*\)".*/\1/p'
}

# 0 when the version's manifest names a platform package for $2, 1 when it names others but not that one (a Rust build
# with no binary for this machine), 2 when it names none (a TS build, which runs wherever Bun does).
# Usage: ppm_platform_support <version> <platform>
ppm_platform_support() {
  manifest=$(curl -fsSL "${REGISTRY}/@hienlh%2fppm/$1") || die "the registry has no ${PACKAGE}@$1"
  if printf '%s' "$manifest" | grep -q "\"@hienlh/ppm-$2\""; then return 0; fi
  if printf '%s' "$manifest" | grep -q '"@hienlh/ppm-\(linux\|darwin\|win32\)-'; then return 1; fi
  return 2
}

case "$(uname -s)" in
  Linux*)  os="linux" ;;
  Darwin*) os="darwin" ;;
  *)       die "unsupported system $(uname -s). On Windows use install.ps1: irm https://ppm.sh/install.ps1 | iex" ;;
esac
case "$(uname -m)" in
  x86_64|amd64)  cpu="x64" ;;
  arm64|aarch64) cpu="arm64" ;;
  *)             die "unsupported processor $(uname -m)" ;;
esac
platform="${os}-${cpu}"
say "Detected: ${platform}"

# What to install
if [ -n "${PPM_VERSION:-}" ]; then
  target="$PPM_VERSION"
else
  case "$CHANNEL" in
    stable) tag="latest" ;;
    beta)   tag="next" ;;
    *)      die "PPM_CHANNEL is stable or beta, not ${CHANNEL}" ;;
  esac
  target=$(ppm_dist_tag "$tag")
  [ -n "$target" ] || die "the registry has no '${tag}' dist-tag for ${PACKAGE}"
fi
case "$target" in *[!0-9A-Za-z.+-]*|"") die "not a version: ${target}" ;; esac

support=0
ppm_platform_support "$target" "$platform" || support=$?
if [ "$support" = 1 ]; then
  say "PPM ${target} has no build for ${platform} yet. Installing ${FALLBACK_VERSION}, which keeps working here."
  target="$FALLBACK_VERSION"
fi

case "$INSTALLER" in bun|npm) ;; *) die "PPM_INSTALLER is bun or npm, not ${INSTALLER}" ;; esac
# Both lines of PPM run under Bun, so it has to be there whichever package manager installs them
command -v bun >/dev/null 2>&1 || die "Bun is not installed. PPM runs under it. Install it first: curl -fsSL https://bun.sh/install | bash"
command -v "$INSTALLER" >/dev/null 2>&1 || die "${INSTALLER} is not installed"
if [ "$support" = 0 ]; then
  bun_now=$(bun --version 2>/dev/null || true)
  if [ -n "$bun_now" ] && ppm_version_lt "$bun_now" "$MIN_BUN"; then
    die "Bun ${bun_now} is too old: PPM ${target} needs ${MIN_BUN} or newer. Run: bun upgrade"
  fi
fi

# What is installed now
current=""
if command -v ppm >/dev/null 2>&1; then current=$(ppm --version 2>/dev/null | head -n 1 || true); fi
case "$current" in [0-9]*.[0-9]*.[0-9]*) ;; *) current="" ;; esac
if [ -n "$current" ]; then
  if [ "$current" = "$target" ]; then say "Already installed: ppm ${current}"; exit 0; fi
  # Only a TS build (before 0.28) hands data over, and only from 0.26.52. Going through the fallback first is the
  # safe way for the oldest ones.
  if ppm_version_lt "$current" "0.28.0" && ! ppm_version_lt "$target" "0.28.0" && ppm_version_lt "$current" "$MIN_TS_FOR_DIRECT_UPGRADE"; then
    die "ppm ${current} is older than ${MIN_TS_FOR_DIRECT_UPGRADE}. Go to ${FALLBACK_VERSION} first, then run this again: PPM_VERSION=${FALLBACK_VERSION} sh install.sh"
  fi
  say "Upgrading: ppm ${current} -> ${target}. Stop PPM first if it is running (ppm down)."
else
  say "Installing: ppm ${target}"
fi

# The command: the same one the app's own upgrade runs (ops/upgrade.rs), pinned to the version chosen
if [ "$INSTALLER" = bun ]; then set -- add -g "${PACKAGE}@${target}"; else set -- install -g "${PACKAGE}@${target}"; fi
[ -z "${PPM_NPM_REGISTRY:-}" ] || set -- "$@" --registry "$REGISTRY"
if [ -n "$DRY_RUN" ]; then
  say "Dry run, nothing installed. Would run: ${INSTALLER} $*"
  exit 0
fi
"$INSTALLER" "$@"

if command -v ppm >/dev/null 2>&1; then
  say "Installed: ppm $(ppm --version 2>/dev/null | head -n 1)"
else
  bin_dir=$(bun pm bin -g 2>/dev/null || echo "$HOME/.bun/bin")
  say "Installed, but ppm is not on PATH yet. Add this to your shell profile, then open a new terminal:"
  say "  export PATH=\"${bin_dir}:\$PATH\""
fi
if [ -z "$current" ]; then
  say ""
  say "Next:  ppm init     set the port and password"
  say "       ppm start    start the server"
  say "       ppm open     open it in the browser"
  say "Docs: https://github.com/hienlh/ppm#readme"
fi
