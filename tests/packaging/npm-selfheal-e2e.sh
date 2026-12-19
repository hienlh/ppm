#!/usr/bin/env bash
# End to end, in a throwaway Linux container: a TS 0.27.3 install (npm -g) is offered 0.28.0 whose platform package for
# this machine npm cannot get, presses Upgrade, and must end up running 0.27.4 with its data, through the 0.28 launcher's
# self-heal (scripts/npm-launcher/missing-platform-selfheal.cjs). Then, for real: `ppm --version` and `ppm stop` never
# heal, 0.28 data present, a reinstall that fails (and is not tried twice), a fresh machine (only the command to run),
# and `ppm start`'s own heal after the marker is cleared.
#
# The registry is tests/packaging/fake-npm-registry.mjs with --passthrough: it holds the 0.28.0 main package (repacked
# with this checkout's launchers by selfheal-repack-main.ts), withholds @hienlh/ppm-<this platform>, and reads 0.27.x
# and every dependency from registry.npmjs.org (read only). 0.27.3's update check reaches "registry.npmjs.org" through
# npm-dist-tags-peer.mjs, which says latest = 0.28.0. Nothing is published; everything lives under one scratch folder.
#
#   docker run --rm -v <repo>:/repo:ro -v <dir with hienlh-ppm-0.28.0.tgz>:/t:ro -v <log dir>:/out <image with node, npm,
#     bun, openssl, curl, git, jq>  bash /repo/tests/packaging/npm-selfheal-e2e.sh /t /out
#   env: FROM_VERSION (0.27.3)  PPM_PORT (18418)  UPGRADE_WAIT_STEPS (150 two-second polls; more under emulation)
set -uo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
tarballs=$1
out=${2:-$(mktemp -d)}
from=${FROM_VERSION:-0.27.3}
target=0.27.4
port=${PPM_PORT:-18418}
reg=18741 proxy=18742 tls=18743 token=ppm418pw
case "$(uname -m)" in x86_64) plat=linux-x64 ;; aarch64) plat=linux-arm64 ;; *) echo "unsupported $(uname -m)" >&2; exit 2 ;; esac
main_tgz=$(ls "$tarballs"/hienlh-ppm-0.*.tgz | head -1)
newv=$(tar -xzOf "$main_tgz" package/package.json | jq -r .version)

mkdir -p "$out"
exec > >(tee "$out/e2e.log") 2>&1
w=$(mktemp -d /tmp/selfheal.XXXXXX)
# Isolation: a scratch HOME, PPM_HOME and PPM_RS_HOME, all inside the run folder.
export HOME=$w/home PPM_HOME=$w/home/.ppm PPM_RS_HOME=$w/home/.ppm
export npm_config_registry=http://127.0.0.1:$reg/ npm_config_cache=$w/npm-cache npm_config_prefix=$w/npm-global
export npm_config_update_notifier=false npm_config_fund=false npm_config_audit=false
export PATH=$w/npm-global/bin:$PATH
mkdir -p "$HOME" "$w/npm-global"

passed=0 failed=0
say() { echo "[$(date -u +%H:%M:%S)] $*"; }
ok() { passed=$((passed + 1)); say "PASS $*"; }
bad() { failed=$((failed + 1)); say "FAIL $*"; }
check() { if eval "$2"; then ok "$1"; else bad "$1"; fi; }
api() { curl -s -m "${API_TIMEOUT:-20}" -H "Authorization: Bearer $token" "http://127.0.0.1:$port$1" "${@:2}"; }
pkgver() { jq -r .version "$w/npm-global/lib/node_modules/@hienlh/ppm/package.json" 2>/dev/null; }
wait_health() { for _ in $(seq 1 "$1"); do curl -sf -m 3 "http://127.0.0.1:$port/api/health" >/dev/null && return 0; sleep 1; done; return 1; }
wait_version() { # <version> <seconds>
  for _ in $(seq 1 "$2"); do
    [ "$(api /api/upgrade | jq -r '.data.currentVersion // empty' 2>/dev/null)" = "$1" ] && return 0
    sleep 2
  done
  return 1
}
supervisor_pid() { jq -r '.supervisorPid // empty' "$PPM_HOME/status.json" 2>/dev/null; }
# Stops this run's PPM by the exact supervisor PID it recorded, then waits for the port to close.
stop_ppm() {
  local pid; pid=$(supervisor_pid)
  [ -n "$pid" ] && kill "$pid" 2>/dev/null
  for _ in $(seq 1 30); do curl -sf -m 2 "http://127.0.0.1:$port/api/health" >/dev/null || return 0; sleep 1; done
}
procs() { ps -eo pid,ppid,args | grep -E "__supervise__|__serve__|__edge__|bin/ppm" | grep -v grep | cut -c1-200; }
# The seeded project and config value read back through PPM itself, 0.27's database in place, no 0.28 database.
data_intact() {
  local projects device
  projects=$(api /api/projects)
  # `ppm config get` prints `device_name = <value>` in colour.
  device=$(ppm config get device_name 2>/dev/null | tail -1 | sed 's/\x1b\[[0-9;]*m//g; s/^.*=//' | tr -d '[:space:]')
  echo "$projects" | jq -e '[.data[]?.name] | index("alpha418") != null' >/dev/null || { say "  projects: $(echo "$projects" | cut -c1-300)"; return 1; }
  [ "$device" = "ppm418-box" ] || { say "  device_name: '$device'"; return 1; }
  [ -f "$PPM_HOME/ppm.db" ] || { say "  no ppm.db"; return 1; }
  [ ! -e "$PPM_HOME/ppm-rs.db" ] || { say "  a ppm-rs.db exists"; return 1; }
  ! ls "$PPM_HOME"/ppm.db.bak-* >/dev/null 2>&1 || { say "  ppm.db was renamed"; return 1; }
}

say "machine $(uname -m), node $(node --version), npm $(npm --version), bun $(bun --version); $newv main package from $main_tgz; withheld @hienlh/ppm-$plat"
env -u HTTPS_PROXY -u https_proxy bun "$repo/tests/packaging/fake-npm-registry.mjs" "$tarballs" "$reg" --passthrough --withhold "@hienlh/ppm-$plat" >"$out/registry.log" 2>&1 &
registry_pid=$!
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj /CN=registry.npmjs.org -addext "subjectAltName=DNS:registry.npmjs.org" \
  -keyout "$w/peer.key" -out "$w/peer.pem" 2>/dev/null
echo "{\"latest\":\"$newv\"}" >"$w/dist-tags.json"
DIST_TAGS_FILE=$w/dist-tags.json ASKED_LOG=$out/dist-tags-asked.log bun "$repo/tests/packaging/npm-dist-tags-peer.mjs" "$proxy" "$tls" "$w/peer.pem" "$w/peer.key" >"$out/peer.log" 2>&1 &
peer_pid=$!
trap 'stop_ppm >/dev/null 2>&1; kill $registry_pid $peer_pid 2>/dev/null' EXIT
for _ in $(seq 1 50); do curl -fs "http://127.0.0.1:$reg/@hienlh%2fppm" >/dev/null && break; sleep 0.2; done
# Only PPM's own update check goes to the HTTPS peer; npm talks plain HTTP to the fake registry on loopback.
export HTTPS_PROXY=http://127.0.0.1:$proxy https_proxy=http://127.0.0.1:$proxy NO_PROXY=127.0.0.1,localhost no_proxy=127.0.0.1,localhost
export NODE_EXTRA_CA_CERTS=$w/peer.pem CURL_CA_BUNDLE=$w/peer.pem SSL_CERT_FILE=$w/peer.pem

say "=== A. 0.27.3 presses Upgrade to $newv, which has no binary here"
npm install -g "@hienlh/ppm@$from" >"$out/npm-install-$from.log" 2>&1 || { tail -20 "$out/npm-install-$from.log"; bad "install $from"; exit 1; }
check "installed $from" '[ "$(pkgver)" = "$from" ]'
ppm init -y -p "$port" --auth --password "$token" >"$out/init.log" 2>&1
# 0.27 always starts a quick tunnel: a stand-in cloudflared (as ppm/394's) prints a tunnel URL and idles, so nothing
# leaves the machine and nothing is downloaded.
mkdir -p "$PPM_HOME/bin"
cat >"$PPM_HOME/bin/cloudflared" <<'EOF'
#!/bin/sh
echo "$(date -u +%Y-%m-%dT%H:%M:%SZ) INF |  https://ppm418-fake-tunnel.trycloudflare.com  |" >&2
echo "$(date -u +%Y-%m-%dT%H:%M:%SZ) INF Registered tunnel connection connIndex=0" >&2
sleep 2000000 &
child=$!
trap 'kill $child 2>/dev/null; exit 0' TERM INT
wait $child
EOF
chmod +x "$PPM_HOME/bin/cloudflared"
ppm start >"$out/start.log" 2>&1
wait_health 90 || { tail -20 "$out/start.log"; bad "$from started"; exit 1; }
mkdir -p "$HOME/proj/alpha" && git -C "$HOME/proj/alpha" init -q && echo hi >"$HOME/proj/alpha/README.md" \
  && git -C "$HOME/proj/alpha" add . && git -C "$HOME/proj/alpha" -c user.email=t@example.invalid -c user.name=t418 commit -qm init
api /api/projects -H "Content-Type: application/json" -d "{\"path\":\"$HOME/proj/alpha\",\"name\":\"alpha418\"}" >/dev/null
ppm config set device_name ppm418-box >/dev/null 2>&1
check "seeded a project and a config value on $from" data_intact
offer=$(api "/api/upgrade?refresh=1")
say "offer: $offer"
check "$from offers $newv" '[ "$(echo "$offer" | jq -r .data.availableVersion)" = "$newv" ]'
old_sup=$(supervisor_pid)
say "pressing Upgrade (supervisor $old_sup)"
API_TIMEOUT=600 api /api/upgrade/apply -X POST | tee "$out/apply.json"; echo
if wait_version "$target" "${UPGRADE_WAIT_STEPS:-150}"; then ok "the server reports $target after the upgrade"; else bad "the server does not report $target"; fi
check "PPM answers health" 'wait_health 30'
check "npm's package is now $target" '[ "$(pkgver)" = "$target" ]'
check "0.27.4 started as an upgrade: it took over the tunnel the old supervisor kept" 'grep -q "Startup: isUpgrade=true" "$PPM_HOME/ppm.log"'
check "project, config and 0.27 database intact; no 0.28 database" data_intact
check "the marker says the heal worked" 'jq -e ".ok == true and .fromVersion == \"$newv\" and .toVersion == \"$target\" and .method == \"npm\"" "$PPM_HOME/selfheal-0.28.json" >/dev/null'
check "ppm.log says why" 'grep -q "\[selfheal\] 0.28 has no build for this machine yet; PPM went back to $target" "$PPM_HOME/ppm.log"'
say "ppm.log, selfheal and start lines:"; grep -E "selfheal|Startup|start reason|\[restart" "$PPM_HOME/ppm.log" | tail -8 | cut -c1-260
say "processes:"; procs
sup=$(supervisor_pid)
check "the old 0.27.3 supervisor is gone" '! kill -0 "$old_sup" 2>/dev/null'
check "the supervisor is a new one, started by the 0.28 launcher (its parent runs the same file)" \
  '[ -n "$sup" ] && [ "$sup" != "$old_sup" ] && kill -0 "$sup" && ps -o args= -p "$(ps -o ppid= -p "$sup" | tr -d " ")" | grep -q "src/services/supervisor.ts __supervise__"'
check "only the launcher and one supervisor run that file" '[ "$(ps -eo args | grep -c "[s]rc/services/supervisor.ts __supervise__")" -eq 2 ]'
check "ppm --version is $target" '[ "$(ppm --version 2>&1 | tail -1)" = "$target" ]'
stop_ppm

say "=== B. $newv installed again with 0.28 data present: no heal"
npm install -g "@hienlh/ppm@$newv" >"$out/npm-install-$newv.log" 2>&1
check "npm installed $newv without its platform package" '[ "$(pkgver)" = "$newv" ] && [ ! -e "$w/npm-global/lib/node_modules/@hienlh/ppm/node_modules/@hienlh/ppm-$plat" ]'
marker_before=$(cat "$PPM_HOME/selfheal-0.28.json")
outV=$(ppm --version 2>"$w/version.err"); codeV=$?
errV=$(cat "$w/version.err")
echo "$errV"; echo "stdout: $outV"
check "ppm --version: $newv on stdout, the install command on stderr, exit 0, nothing reinstalled or written" \
  '[ "$codeV" -eq 0 ] && [ "$outV" = "$newv" ] && echo "$errV" | grep -q "PPM $target runs here: npm install -g @hienlh/ppm@$target" && [ "$(pkgver)" = "$newv" ] && [ "$(cat "$PPM_HOME/selfheal-0.28.json")" = "$marker_before" ]'
outS=$(ppm stop 2>&1); codeS=$?
check "another command (ppm stop) does not run and does not heal: exit 1" '[ "$codeS" -ne 0 ] && echo "$outS" | grep -q "this command did not run" && [ "$(pkgver)" = "$newv" ]'
touch "$PPM_HOME/ppm-rs.db"
outB=$(ppm start 2>&1); codeB=$?
echo "$outB"
check "exit non-zero" '[ "$codeB" -ne 0 ]'
check "says 0.28 data is here and how to go back" 'echo "$outB" | grep -q "PPM 0.28 data is already here" && echo "$outB" | grep -q "npm install -g @hienlh/ppm@$target"'
check "nothing reinstalled" '[ "$(pkgver)" = "$newv" ]'
rm -f "$PPM_HOME/ppm-rs.db"

say "=== C. the reinstall fails: the manual command, once"
rm -f "$PPM_HOME/selfheal-0.28.json"
outC=$(PPM_SELFHEAL_VERSION=0.27.99 ppm start 2>&1); codeC=$?
echo "$outC" | tail -6
check "exit non-zero" '[ "$codeC" -ne 0 ]'
check "prints the manual command" 'echo "$outC" | grep -q "Run it by hand: npm install -g @hienlh/ppm@0.27.99"'
check "marker records the failure" 'jq -e ".ok == false" "$PPM_HOME/selfheal-0.28.json" >/dev/null'
t0=$(date +%s); outC2=$(ppm start 2>&1); codeC2=$?
echo "$outC2"
check "the next launch does not try again (exit non-zero, fast)" '[ "$codeC2" -ne 0 ] && [ $(( $(date +%s) - t0 )) -lt 10 ] && echo "$outC2" | grep -q "already failed once"'
check "still $newv: nothing half-installed" '[ "$(pkgver)" = "$newv" ]'

say "=== E. a fresh machine (no 0.27 data): ppm start says what to install, installs nothing"
outE=$(HOME=$w/fresh PPM_HOME=$w/fresh/.ppm PPM_RS_HOME=$w/fresh/.ppm ppm start 2>&1); codeE=$?
echo "$outE"
check "exit non-zero, the exact npm command" '[ "$codeE" -ne 0 ] && echo "$outE" | grep -q "PPM $target runs here: npm install -g @hienlh/ppm@$target" && echo "$outE" | grep -q "ppm init, ppm start"'
check "nothing reinstalled, no PPM folder made" '[ "$(pkgver)" = "$newv" ] && [ ! -e "$w/fresh/.ppm" ]'

say "=== D. marker removed by hand: \`ppm start\` heals through bin/ppm.js"
rm -f "$PPM_HOME/selfheal-0.28.json"
ppm start >"$out/start-D.log" 2>&1; codeD=$?
cat "$out/start-D.log" | tail -6
check "ppm start exits 0" '[ "$codeD" -eq 0 ]'
check "running $target" 'wait_health 90 && wait_version "$target" 60'
check "data intact after both heals" data_intact
stop_ppm

say "RESULT: $passed passed, $failed failed (log $out/e2e.log)"
[ "$failed" -eq 0 ]
