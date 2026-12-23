#!/usr/bin/env bash
# The self-heal under real systemd, as 0.27 runs PPM on a Linux server: 0.27.3 installed with npm into node's own
# prefix, its user unit written and started by its own `ppm autostart enable` (Type=notify, NotifyAccess=all,
# TimeoutStartSec=60, Restart=always). Upgrade is pressed with the registry's 0.28.0 lacking this machine's platform
# package; 0.27.3 exits for systemd to restart it on the new code, and the 0.28 launcher must keep the unit starting
# (EXTEND_TIMEOUT_USEC) through a reinstall made to last past 60 s, then hand over to 0.27.4, which ends the start
# with READY=1. The unit must stay "activating" past 60 s and end active on 0.27.4, restarted once, never timed out.
#
# Runs as root inside a throwaway container booted with systemd (it uses root's home and the user manager of root):
#   docker run -d --name sd --privileged --cgroupns=host -v /sys/fs/cgroup:/sys/fs/cgroup:rw --tmpfs /run --tmpfs /run/lock \
#     -v <repo>:/repo:ro -v <dir with hienlh-ppm-0.28.0.tgz>:/t:ro -v <log dir>:/out <image: systemd, node, npm, bun, jq, git>
#   docker exec sd bash /repo/tests/packaging/npm-selfheal-systemd-e2e.sh /t /out
#   env: FROM_VERSION (0.27.3)  SLOW_MS (75000: how long the 0.27.4 tarball takes)
set -uo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
tarballs=$1
out=${2:-$(mktemp -d)}
from=${FROM_VERSION:-0.27.3}
target=0.27.4
slow=${SLOW_MS:-75000}
port=18419 reg=18751 proxy=18752 tls=18753 token=ppm418pw
case "$(uname -m)" in x86_64) plat=linux-x64 ;; aarch64) plat=linux-arm64 ;; *) echo "unsupported $(uname -m)" >&2; exit 2 ;; esac
newv=$(tar -xzOf "$(ls "$tarballs"/hienlh-ppm-0.*.tgz | head -1)" package/package.json | jq -r .version)
[ "$(id -u)" -eq 0 ] && [ -d /run/systemd/system ] || { echo "run as root in a container booted with systemd" >&2; exit 2; }

mkdir -p "$out"
exec > >(tee "$out/systemd-e2e.log") 2>&1
w=$(mktemp -d /tmp/selfheal-sd.XXXXXX)
passed=0 failed=0
say() { echo "[$(date -u +%H:%M:%S)] $*"; }
check() { if eval "$2"; then passed=$((passed + 1)); say "PASS $1"; else failed=$((failed + 1)); say "FAIL $1"; fi; }
api() { curl -s -m "${API_TIMEOUT:-20}" -H "Authorization: Bearer $token" "http://127.0.0.1:$port$1" "${@:2}"; }
unit() { systemctl --user show ppm.service -p "$1" --value; }

# root's user manager, which `systemctl --user` (and 0.27's autostart) talks to.
systemctl start user@0.service
export XDG_RUNTIME_DIR=/run/user/0 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/0/bus
export npm_config_registry=http://127.0.0.1:$reg/ npm_config_cache=$w/npm-cache npm_config_update_notifier=false npm_config_fund=false npm_config_audit=false
export PPM_HOME=$HOME/.ppm
say "machine $(uname -m), $(systemctl --version | head -1), node $(node --version), bun $(bun --version); 0.28 package withheld: @hienlh/ppm-$plat; the $target tarball takes ${slow} ms"

env -u HTTPS_PROXY bun "$repo/tests/packaging/fake-npm-registry.mjs" "$tarballs" "$reg" --passthrough --withhold "@hienlh/ppm-$plat" --slow "ppm-$target.tgz=$slow" >"$out/sd-registry.log" 2>&1 &
registry_pid=$!
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj /CN=registry.npmjs.org -addext "subjectAltName=DNS:registry.npmjs.org" \
  -keyout "$w/peer.key" -out "$w/peer.pem" 2>/dev/null
echo "{\"latest\":\"$newv\"}" >"$w/dist-tags.json"
DIST_TAGS_FILE=$w/dist-tags.json ASKED_LOG=$out/sd-dist-tags-asked.log bun "$repo/tests/packaging/npm-dist-tags-peer.mjs" "$proxy" "$tls" "$w/peer.pem" "$w/peer.key" >"$out/sd-peer.log" 2>&1 &
peer_pid=$!
trap 'systemctl --user stop ppm.service >/dev/null 2>&1; kill $registry_pid $peer_pid 2>/dev/null' EXIT
for _ in $(seq 1 50); do curl -fs "http://127.0.0.1:$reg/@hienlh%2fppm" >/dev/null && break; sleep 0.2; done
# What the unit's processes need: the fake registry, the HTTPS peer for 0.27's update check, and its certificate.
proxyenv=(HTTPS_PROXY=http://127.0.0.1:$proxy https_proxy=http://127.0.0.1:$proxy NO_PROXY=127.0.0.1,localhost no_proxy=127.0.0.1,localhost
  NODE_EXTRA_CA_CERTS=$w/peer.pem npm_config_registry=$npm_config_registry npm_config_cache=$npm_config_cache PPM_HOME=$PPM_HOME)
systemctl --user set-environment "${proxyenv[@]}"
export "${proxyenv[@]}"

say "=== 0.27.3 under its own systemd user unit"
npm install -g "@hienlh/ppm@$from" >"$out/sd-npm-install-$from.log" 2>&1 || { tail -20 "$out/sd-npm-install-$from.log"; exit 1; }
pkg=$(npm root -g)/@hienlh/ppm
check "installed $from into node's prefix ($(npm prefix -g))" '[ "$(jq -r .version "$pkg/package.json")" = "$from" ]'
ppm init -y -p "$port" --auth --password "$token" >"$out/sd-init.log" 2>&1
mkdir -p "$PPM_HOME/bin"
printf '#!/bin/sh\necho "$(date -u +%%FT%%TZ) INF |  https://ppm418-sd-tunnel.trycloudflare.com  |" >&2\nsleep 2000000 &\nc=$!\ntrap "kill $c; exit 0" TERM INT\nwait $c\n' >"$PPM_HOME/bin/cloudflared"
chmod +x "$PPM_HOME/bin/cloudflared"
ppm autostart enable >"$out/sd-autostart.log" 2>&1
cat ~/.config/systemd/user/ppm.service | tee "$out/sd-ppm.service" | grep -E "^(Type|NotifyAccess|ExecStart|TimeoutStartSec|Restart)="
for _ in $(seq 1 90); do curl -sf -m 3 "http://127.0.0.1:$port/api/health" >/dev/null && break; sleep 1; done
check "the unit is active on $from" '[ "$(unit ActiveState)" = active ] && [ "$(api /api/upgrade | jq -r .data.currentVersion)" = "$from" ]'
mkdir -p "$HOME/proj/alpha" && git -C "$HOME/proj/alpha" init -q && echo hi >"$HOME/proj/alpha/README.md" \
  && git -C "$HOME/proj/alpha" add . && git -C "$HOME/proj/alpha" -c user.email=t@example.invalid -c user.name=t418 commit -qm init
api /api/projects -H "Content-Type: application/json" -d "{\"path\":\"$HOME/proj/alpha\",\"name\":\"alpha418\"}" >/dev/null
check "offers $newv" '[ "$(api "/api/upgrade?refresh=1" | jq -r .data.availableVersion)" = "$newv" ]'
restarts0=$(unit NRestarts)

say "=== pressing Upgrade; watching the unit"
API_TIMEOUT=600 api /api/upgrade/apply -X POST >"$out/sd-apply.json"; cat "$out/sd-apply.json"; echo
# One line per change of the unit's state, until it is active again on another process (or 400 s pass).
mainpid0=$(unit MainPID) activating_at="" active_at="" last=""
for i in $(seq 1 400); do
  s="$(unit ActiveState)/$(unit SubState) main=$(unit MainPID) restarts=$(unit NRestarts) result=$(unit Result)"
  [ "$s" != "$last" ] && say "unit: $s" && last=$s
  case "$s" in activating/start*) [ -z "$activating_at" ] && activating_at=$(date +%s) ;; esac
  if [ -n "$activating_at" ] && [ "$(unit ActiveState)" = active ]; then active_at=$(date +%s); break; fi
  sleep 1
done
held=$(( ${active_at:-$(date +%s)} - ${activating_at:-$(date +%s)} ))
say "the unit was starting for ${held}s"
check "the unit stayed activating past 60 s (TimeoutStartSec=60), without being stopped for it" '[ -n "$activating_at" ] && [ "$held" -gt 60 ]'
check "it ended active" '[ -n "$active_at" ] && [ "$(unit ActiveState)" = active ]'
check "restarted once (the upgrade's exit), never for a timeout" '[ "$(( $(unit NRestarts) - restarts0 ))" -eq 1 ] && [ "$(unit Result)" = success ] && ! journalctl _SYSTEMD_USER_UNIT=ppm.service --no-pager | grep -qi "timed out"'
for _ in $(seq 1 60); do curl -sf -m 3 "http://127.0.0.1:$port/api/health" >/dev/null && break; sleep 1; done
check "the server reports $target" '[ "$(api /api/upgrade | jq -r .data.currentVersion)" = "$target" ]'
check "npm's package is $target" '[ "$(jq -r .version "$pkg/package.json")" = "$target" ]'
check "the project is still there; no 0.28 database" 'api /api/projects | jq -e "[.data[]?.name] | index(\"alpha418\") != null" >/dev/null && [ -f "$PPM_HOME/ppm.db" ] && [ ! -e "$PPM_HOME/ppm-rs.db" ]'
check "the marker says it worked" 'jq -e ".ok == true and .toVersion == \"$target\"" "$PPM_HOME/selfheal-0.28.json" >/dev/null'
check "0.27.4 started as an upgrade" 'grep -q "Startup: isUpgrade=true" "$PPM_HOME/ppm.log"'
say "unit processes:"; systemd-cgls --user-unit ppm.service --no-pager 2>/dev/null | head -12 | cut -c1-170
say "journal (selfheal and start lines):"; journalctl _SYSTEMD_USER_UNIT=ppm.service --no-pager | grep -E "selfheal|Going back|went back|Started|Starting|Stopped|timed out" | tail -10 | cut -c1-220

say "=== systemctl --user restart: one 0.27.4 start, no heal"
systemctl --user restart ppm.service
for _ in $(seq 1 90); do curl -sf -m 3 "http://127.0.0.1:$port/api/health" >/dev/null && break; sleep 1; done
check "active again on $target, the marker untouched" '[ "$(unit ActiveState)" = active ] && [ "$(api /api/upgrade | jq -r .data.currentVersion)" = "$target" ] && [ "$(grep -c "reinstalling @hienlh/ppm@" "$PPM_HOME/ppm.log")" -eq 1 ]'

say "RESULT: $passed passed, $failed failed (log $out/systemd-e2e.log)"
[ "$failed" -eq 0 ]
