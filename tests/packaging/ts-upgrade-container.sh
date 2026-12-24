#!/usr/bin/env bash
# The upgrade from PPM 0.27 (TS) to this build as a user lives it (ppm/95 T11), end to end, in a Linux container with a
# real systemd user manager and no network: the released 0.27.0 installed globally from a fake npm registry, autostart
# on, a project and a tunnel (a stand-in cloudflared); then the 0.28 packages scripts/npm-packages.ts lays out from
# PPM_RS_BINARY are published to that registry under `next`, and the machine is upgraded the way 0.27 lets it be.
#
# A. bun i -g 0.27 → 0.27's own `ppm upgrade`: the supervisor comes back as this build, which imports 0.27's data,
#    rewrites the unit to run its binary and keeps the tunnel; a second restart runs the binary with no shim.
# B. npm i -g 0.27 → 0.27's own `ppm upgrade`: 0.27 runs under bun (`#!/usr/bin/env bun`), takes itself for a bun
#    install (`getInstallMethod`) and installs 0.28 with `bun install -g`, beside the npm package the unit runs, so it
#    comes back as 0.27. This asserts that known 0.27 defect, so a fixed 0.27.x turns this scenario red.
# C. then, as the release notes tell an npm user: `npm i -g @hienlh/ppm@next` and `ppm restart` (now this build's CLI,
#    with 0.27's supervisor still running): the supervisor comes back as this build, as in A.
# D. bun i -g 0.27 started with `ppm start` (no service manager) → 0.27's `ppm upgrade`: 0.27 starts its entry again
#    (now this build's launcher) and hands over through status.json.
# E. as A from PPM_TS_OLD_TAG (v0.26.52, the last 0.26 stable and the oldest schema this build imports): 0.26 has no
#    update channels and only ever asks for `latest`, so this build is published as `latest` there, as a stable 0.28.
# F. bun i -g PPM_TS_TOO_OLD_TAG (v0.26.30, schema v79, older than this build imports) → its `ppm upgrade` to this
#    build as `latest`: the supervisor waits instead of exiting (no restart loop, no import, no tunnel), saying so on
#    the port and in `ppm status`; then the user follows its two steps as printed (`bun i -g @hienlh/ppm@0.27`, which
#    ends the wait by itself, then this build and `ppm restart`) and lands here with 0.27's schema imported.
# F-npm. as F for an npm install: 0.26's `ppm upgrade` would install with bun (B's defect, as old as 0.17.23), so the
#    user installs this build by hand (`npm i -g @hienlh/ppm@latest`, `ppm restart`, which reports the wait); then
#    `npm i -g @hienlh/ppm@0.27` ends the wait (the platform package is nested in the main one under npm), and the
#    start after 0.27 takes over again, stopping 0.27's edge and tunnel.
# G. as F with no service manager (`ppm start`): the wait ends once 0.27 is installed, the user runs `ppm start`, and
#    this build's `ppm restart` makes 0.27 hand over to it, which needs the takeover the first start did to run again.
#    0.27's `ppm start` would start through the unit 0.26's `ppm start` registered, so autostart is disabled first.
#
# A, D and E depend on the stubs scripts/npm-packages.ts puts in the main package (TS_IMPORT_STANDINS): without them the TS
# supervisor hangs on its way out and nothing answers on the port.
#
# Each scenario runs in a fresh container of localhost/ppm-t11-systemd (built here from the local archlinux:latest,
# offline), under app.slice with a memory cap; node and bun are this host's, mounted read-only. Each TS release and its
# whole dependency tree are packed from PPM_TS_CHECKOUT (its tag's bun.lock, its node_modules and bun's cache) by
# pack-ts-release.ts, one registry folder per tag. Nothing reaches the real npm registry, the real ~/.ppm or the host's
# systemd.
#
#   PPM_RS_BINARY=<ordinary ppm-server> PPM_WEB_DIST=dist/web bash tests/packaging/ts-upgrade-container.sh [A|B|C|D|E ...]
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
here="$repo/tests/packaging/ts-upgrade-container"
binary=${PPM_RS_BINARY:-"$repo/target/debug/ppm-server"}
web=${PPM_WEB_DIST:-"$repo/dist/web"}
ts_checkout=${PPM_TS_CHECKOUT:-"$repo/../ppm"}
ts_tag=${PPM_TS_TAG:-v0.27.0}
old_tag=${PPM_TS_OLD_TAG:-v0.26.52}
too_old_tag=${PPM_TS_TOO_OLD_TAG:-v0.26.30}
work=${PPM_T11_WORK:-"$HOME/.cache/ppm-t11"}
memory=${PPM_T11_MEMORY:-6g}
image=localhost/ppm-t11-systemd:1
scenarios=("$@")
[ ${#scenarios[@]} -gt 0 ] || scenarios=(A C D E F F-npm G)
fail() { echo "FAIL: $*" >&2; exit 1; }
[ -x "$binary" ] || fail "no binary: $binary"
[ -f "$web/index.html" ] || fail "no web UI at $web (set PPM_WEB_DIST)"
if grep -aqF PPM_RS_TEST_NPM_PACKAGE "$binary"; then fail "a contract-tests build; give an ordinary one: $binary"; fi
[ "$(uname -m)" = x86_64 ] || fail "the container scenario is written for linux-x64"
command -v podman >/dev/null || fail "podman is needed"
node_home=$(dirname "$(dirname "$(readlink -f "$(command -v node)")")")
bun_bin=$(readlink -f "$(command -v bun)")
mkdir -p "$work"

# --- the image: Arch with systemd as PID 1, a user `u` lingering, dbus-daemon in place of dbus-broker (which fails
# in a rootless container), userdbd off (it cannot resolve the user there) ---
podman image exists "$image" || podman build --network=none -q -t "$image" -f "$here/Containerfile" "$here" >/dev/null

# --- this build's packages, packed once ---
rm -rf "$work/rs" && mkdir -p "$work/rs/tgz"
bun "$repo/scripts/npm-packages.ts" --bin "linux-x64=$binary" --web "$web" --out "$work/rs/out" >"$work/rs/pack.log" 2>&1 \
  || { cat "$work/rs/pack.log"; fail "laying out this build's packages"; }
rs_version=$(node -p 'require(process.argv[1]).version' "$work/rs/out/packages/ppm/package.json")
for p in ppm ppm-linux-x64; do
  (cd "$work/rs/out/packages/$p" && npm pack --offline --ignore-scripts --pack-destination "$work/rs/tgz" >/dev/null 2>&1) || fail "packing $p"
done
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj /CN=registry.npmjs.org -addext subjectAltName=DNS:registry.npmjs.org \
  -keyout "$work/rs/peer.key" -out "$work/rs/peer.pem" 2>/dev/null

# --- per TS release: a registry holding it, its tree and this build (plus, for F, the release named second and its
# tree); and what the container mounts at /t11. A release with update channels (0.27) is offered this build under
# `next`, one without (0.26) under `latest`. Sets reg, t11, ts_version, ts_schema and ts_channel for the containers
# booted after it. ---
pack_release() {
  local dir="$work/registry-$1"
  if [ ! -f "$dir/.packed" ]; then
    rm -rf "$dir" && mkdir -p "$dir"
    bun "$repo/tests/packaging/pack-ts-release.ts" "$ts_checkout" "$1" "$dir" || fail "packing $1"
    touch "$dir/.packed"
  fi
}
prepare_release() {
  local tag=$1 also=${2:-}
  pack_release "$tag"
  reg="$work/registry-$tag"
  if [ -n "$also" ]; then
    pack_release "$also"
    reg="$work/registry-$tag+$also"
    rm -rf "$reg" && mkdir -p "$reg"
    cp -l "$work/registry-$also"/*.tgz "$reg/"
    cp -lf "$work/registry-$tag"/*.tgz "$reg/"
  fi
  rm -f "$reg"/hienlh-ppm-0.28* "$reg"/hienlh-ppm-linux-x64-*
  cp "$work/rs/tgz"/*.tgz "$reg/"
  ts_version=${tag#v}
  ts_schema=$(git -C "$ts_checkout" show "$tag:src/services/db.service.ts" | sed -n 's/.*CURRENT_SCHEMA_VERSION = \([0-9]*\).*/\1/p' | head -1)
  [ -n "$ts_schema" ] || fail "no CURRENT_SCHEMA_VERSION in $tag"
  local tags
  if git -C "$ts_checkout" show "$tag:src/services/upgrade.service.ts" | grep -q NPM_DIST_TAGS_URL; then
    ts_channel=beta
    tags=$(printf '{"latest":"%s","next":"%s"}' "$ts_version" "$rs_version")
  else
    ts_channel=
    tags=$(printf '{"latest":"%s"}' "$rs_version")
  fi
  t11="$work/t11-$tag"
  rm -rf "$t11" && mkdir -p "$t11"
  cp "$here"/{root-setup.sh,steps.sh,fake-cloudflared} "$repo/tests/packaging/fake-npm-registry.mjs" \
    "$repo/tests/packaging/npm-dist-tags-peer.mjs" "$work/rs/peer.key" "$work/rs/peer.pem" "$t11/"
  echo "$tags" >"$t11/dist-tags.json"
  printf '{"@hienlh/ppm":%s}\n' "$tags" >"$t11/registry-tags.json"
  chmod -R a+rX "$t11"
}

containers=()
cleanup() { for c in "${containers[@]}"; do podman rm -f "$c" >/dev/null 2>&1 || true; done; }
[ -n "${PPM_T11_KEEP:-}" ] || trap cleanup EXIT

declare -A env_of
boot() {
  local name=$1
  podman rm -f "$name" >/dev/null 2>&1 || true
  podman run -d --name "$name" --network=none --systemd=always --cgroup-parent=app.slice --memory="$memory" \
    -v "$node_home:/opt/node:ro" -v "$bun_bin:/opt/bun:ro" -v "$reg:/reg:ro" -v "$t11:/t11:ro" \
    "$image" /usr/lib/systemd/systemd >/dev/null
  containers+=("$name")
  env_of[$name]="T11_TS_VERSION=$ts_version T11_TS_SCHEMA=$ts_schema T11_CHANNEL=$ts_channel"
  for _ in $(seq 60); do
    podman exec "$name" systemctl is-active -q user@1000.service 2>/dev/null && break
    sleep 1
  done
  podman exec "$name" bash /t11/root-setup.sh || fail "$name: registry did not start"
  step "$name" prepare
}
step() {
  local name=$1 e
  shift
  local -a envs=(-e "T11_RS_VERSION=$rs_version")
  for e in ${env_of[$name]}; do envs+=(-e "$e"); done
  podman exec -u u "${envs[@]}" "$name" bash /t11/steps.sh "$@" | sed "s/^/[$name] /"
  return "${PIPESTATUS[0]}"
}

for s in "${scenarios[@]}"; do
  case "$s" in
  A)
    prepare_release "$ts_tag"
    boot t11-bun
    step t11-bun install bun && step t11-bun setup-027 && step t11-bun upgrade-in-app \
      && step t11-bun expect-rust && step t11-bun second-restart || fail "scenario A"
    echo "PASS A: bun install → $ts_version's ppm upgrade → $rs_version, data kept, unit on the binary, no shim on the next restart"
    ;;
  B | C)
    if [[ " ${containers[*]} " != *" t11-npm "* ]]; then
      prepare_release "$ts_tag"
      boot t11-npm
      step t11-npm install npm && step t11-npm setup-027 && step t11-npm upgrade-in-app && step t11-npm expect-ts-027 \
        || fail "scenario B"
      echo "PASS B: npm install → $ts_version's ppm upgrade installs $rs_version with bun and comes back as $ts_version (0.27 defect)"
    fi
    if [ "$s" = C ]; then
      step t11-npm npm-install-next && step t11-npm ppm-restart && step t11-npm expect-rust && step t11-npm second-restart \
        || fail "scenario C"
      echo "PASS C: npm i -g @hienlh/ppm@next + ppm restart → $rs_version, data kept, unit on the binary, no shim"
    fi
    ;;
  D)
    prepare_release "$ts_tag"
    boot t11-manual
    step t11-manual install bun && step t11-manual setup-027-unmanaged && step t11-manual upgrade-in-app \
      && step t11-manual expect-rust unmanaged && step t11-manual ppm-restart || fail "scenario D"
    echo "PASS D: bun install, ppm start by hand → $ts_version's ppm upgrade → $rs_version through its handoff, data kept"
    ;;
  E)
    prepare_release "$old_tag"
    boot t11-old
    step t11-old install bun && step t11-old setup-027 && step t11-old upgrade-in-app \
      && step t11-old expect-rust && step t11-old second-restart || fail "scenario E"
    echo "PASS E: bun install of $ts_version (schema v$ts_schema, no channels) → its ppm upgrade to $rs_version as latest, data kept"
    ;;
  F)
    prepare_release "$too_old_tag" "$ts_tag"
    boot t11-too-old
    step t11-too-old install bun && step t11-too-old setup-027 && step t11-too-old upgrade-in-app \
      && step t11-too-old expect-waiting && step t11-too-old follow-waiting bun && step t11-too-old ppm-restart \
      && step t11-too-old expect-rust systemd 90 && step t11-too-old expect-handover && step t11-too-old second-restart || fail "scenario F"
    echo "PASS F: $ts_version (schema v$ts_schema) → $rs_version waits instead of looping; bun i -g @hienlh/ppm@0.27 ends the wait, then $rs_version takes over 0.27's data"
    ;;
  F-npm)
    prepare_release "$too_old_tag" "$ts_tag"
    boot t11-too-old-npm
    step t11-too-old-npm install npm && step t11-too-old-npm setup-027 && step t11-too-old-npm npm-install-next latest \
      && step t11-too-old-npm ppm-restart-waits && step t11-too-old-npm expect-waiting \
      && step t11-too-old-npm follow-waiting npm && step t11-too-old-npm ppm-restart \
      && step t11-too-old-npm expect-rust systemd 90 && step t11-too-old-npm expect-handover \
      && step t11-too-old-npm second-restart || fail "scenario F-npm"
    echo "PASS F-npm: npm install of $ts_version → npm i -g @hienlh/ppm@latest + ppm restart waits; npm i -g @hienlh/ppm@0.27 ends the wait, then $rs_version takes over again"
    ;;
  G)
    prepare_release "$too_old_tag" "$ts_tag"
    boot t11-too-old-manual
    step t11-too-old-manual install bun && step t11-too-old-manual setup-027-unmanaged \
      && step t11-too-old-manual upgrade-in-app && step t11-too-old-manual expect-waiting unmanaged \
      && step t11-too-old-manual follow-waiting bun unmanaged && step t11-too-old-manual ppm-restart \
      && step t11-too-old-manual expect-rust unmanaged 90 && step t11-too-old-manual expect-handover unmanaged \
      || fail "scenario G"
    echo "PASS G: $ts_version from ppm start (no service manager) → waits; 0.27 + ppm start, then ppm restart hands over from 0.27 again"
    ;;
  *) fail "unknown scenario $s (A, B, C, D, E, F, F-npm or G)" ;;
  esac
done
echo "PASS ts-upgrade-container ${scenarios[*]} ($ts_tag, $old_tag, $too_old_tag → $rs_version, offline, systemd user in a container)"
