#!/bin/bash
# The self-heal under launchd on macOS, in the npm-processing gap: the registry has 0.28's main package but not yet this
# Mac's platform package. 0.27.3 (npm, a scratch prefix) runs as a launchd job from the plist its own generator writes,
# presses Upgrade, exits for KeepAlive to start it again on the new code, and the 0.28 launcher must go back to 0.27.4.
#
# Never the Mac's real PPM: everything lives under $T with a scratch HOME, the job runs under the test label
# com.hienlh.ppm418-t (never com.hienlh.ppm or com.hienlh.ppm-rs), and only a job loaded from this run's own plist is
# ever booted out. As ppm/394 did, the job gets XPC_SERVICE_NAME=com.hienlh.ppm (through a `sh -c export … exec`
# wrapper, since launchd sets it to the job's label), which is how 0.27 knows launchd runs it.
#
#   bash npm-selfheal-launchd-e2e.sh <dir with hienlh-ppm-0.28.0.tgz> <dir with fake-npm-registry.mjs, npm-dist-tags-peer.mjs>
#   env: FROM_VERSION (0.27.3)  KEEP=1 keeps the scratch home
set -uo pipefail
tarballs=$1 tools=$2
from=${FROM_VERSION:-0.27.3} target=0.27.4
REAL_HOME=/Users/$(id -un)
T=$REAL_HOME/ppm418-run
export HOME=$T/home
case "$HOME" in "$T"/*) ;; *) echo "REFUSING: HOME is not under $T" >&2; exit 2 ;; esac
LABEL=com.hienlh.ppm418-t PPM_LABEL=com.hienlh.ppm UIDN=$(id -u)
port=19418 reg=19751 proxy=19752 tls=19753 token=ppm418pw
PB=/usr/libexec/PlistBuddy
PLIST=$HOME/Library/LaunchAgents/$PPM_LABEL.plist
mkdir -p "$HOME" "$T/bin" "$T/logs" "$T/run"
# A private bin folder: node, npm, bun and openssl only. The real Mac's `ppm` and cloudflared stay off PATH.
for b in node npm npx; do ln -sf "$REAL_HOME/.nvm/versions/node/v20.19.4/bin/$b" "$T/bin/$b"; done
ln -sf "$REAL_HOME/.bun/bin/bun" "$T/bin/bun"
ln -sf /opt/homebrew/bin/openssl "$T/bin/openssl"
export PATH=$HOME/npm-global/bin:$T/bin:/usr/bin:/bin:/usr/sbin:/sbin
export npm_config_prefix=$HOME/npm-global npm_config_registry=http://127.0.0.1:$reg/ npm_config_cache=$T/run/npm-cache
export npm_config_update_notifier=false npm_config_fund=false npm_config_audit=false PPM_HOME=$HOME/.ppm
exec > >(tee "$T/logs/launchd-e2e.log") 2>&1

passed=0 failed=0
say() { echo "[$(date -u +%H:%M:%S)] $*"; }
check() { if eval "$2"; then passed=$((passed + 1)); say "PASS $1"; else failed=$((failed + 1)); say "FAIL $1"; fi; }
api() { curl -s -m "${API_TIMEOUT:-20}" -H "Authorization: Bearer $token" "http://127.0.0.1:$port$1" "${@:2}"; }
json() { bun -e "const d=JSON.parse(await Bun.stdin.text()); const v=($1); console.log(v===undefined||v===null?'':v)"; }
pkgver() { json d.version <"$HOME/npm-global/lib/node_modules/@hienlh/ppm/package.json" 2>/dev/null; }
server_version() { api /api/upgrade | json 'd.data&&d.data.currentVersion' 2>/dev/null; }
wait_health() { for _ in $(seq 1 "$1"); do curl -sf -m 3 "http://127.0.0.1:$port/api/health" >/dev/null && return 0; sleep 1; done; return 1; }
loaded() { launchctl print "gui/$UIDN/$LABEL" >/dev/null 2>&1; }
ours() { launchctl print "gui/$UIDN/$LABEL" 2>/dev/null | grep -F "path = " | head -1 | grep -qF "$PLIST"; }
job_down() {
  if loaded; then
    if ours; then launchctl bootout "gui/$UIDN/$LABEL"; else say "ABORT: $LABEL is loaded from a plist that is not this run's"; exit 1; fi
  fi
}
job_pid() { launchctl print "gui/$UIDN/$LABEL" 2>/dev/null | awk '/^\tpid = /{print $3}'; }
cleanup() {
  job_down 2>/dev/null
  kill "${registry_pid:-}" "${peer_pid:-}" 2>/dev/null
  [ -n "${KEEP:-}" ] || rm -rf "$HOME" "$T/run" "$T/bin"
}
trap cleanup EXIT

say "real Mac PPM before (names only):"; launchctl list | grep -i ppm
job_down
rm -rf "$HOME" && mkdir -p "$HOME"
newv=$(tar -xzOf "$(ls "$tarballs"/hienlh-ppm-0.*.tgz | head -1)" package/package.json | json d.version)
plat=darwin-$(uname -m | sed 's/x86_64/x64/')
say "macOS $(sw_vers -productVersion) $(uname -m), node $(node --version), bun $(bun --version); $newv without @hienlh/ppm-$plat"

env -u HTTPS_PROXY bun "$tools/fake-npm-registry.mjs" "$tarballs" "$reg" --passthrough --withhold "@hienlh/ppm-$plat" >"$T/logs/registry.log" 2>&1 &
registry_pid=$!
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj /CN=registry.npmjs.org -addext "subjectAltName=DNS:registry.npmjs.org" \
  -keyout "$T/run/peer.key" -out "$T/run/peer.pem" 2>/dev/null
echo "{\"latest\":\"$newv\"}" >"$T/run/dist-tags.json"
DIST_TAGS_FILE=$T/run/dist-tags.json ASKED_LOG=$T/logs/dist-tags-asked.log bun "$tools/npm-dist-tags-peer.mjs" "$proxy" "$tls" "$T/run/peer.pem" "$T/run/peer.key" >"$T/logs/peer.log" 2>&1 &
peer_pid=$!
for _ in $(seq 1 50); do curl -fs "http://127.0.0.1:$reg/@hienlh%2fppm" >/dev/null && break; sleep 0.2; done
export HTTPS_PROXY=http://127.0.0.1:$proxy https_proxy=http://127.0.0.1:$proxy NO_PROXY=127.0.0.1,localhost no_proxy=127.0.0.1,localhost
export NODE_EXTRA_CA_CERTS=$T/run/peer.pem

say "=== 0.27.3 as a launchd job"
npm install -g "@hienlh/ppm@$from" >"$T/logs/npm-install-$from.log" 2>&1 || { tail -20 "$T/logs/npm-install-$from.log"; exit 1; }
check "installed $from" '[ "$(pkgver)" = "$from" ]'
case "$(command -v ppm)" in "$HOME"/npm-global/bin/ppm) ;; *) say "REFUSING: ppm on PATH is $(command -v ppm)"; exit 1 ;; esac
ppm init -y -p "$port" --auth --password "$token" >"$T/logs/init.log" 2>&1
mkdir -p "$PPM_HOME/bin"
printf '#!/bin/sh\necho "$(date -u +%%FT%%TZ) INF |  https://ppm418-mac-tunnel.trycloudflare.com  |" >&2\nsleep 2000000 &\nc=$!\ntrap "kill $c; exit 0" TERM INT\nwait $c\n' >"$PPM_HOME/bin/cloudflared"
chmod +x "$PPM_HOME/bin/cloudflared"
# The plist 0.27.3's own generator writes, given the test label, the launchd marker and the run's environment.
mkdir -p "$HOME/Library/LaunchAgents"
bun -e "
  import { generatePlist } from '$HOME/npm-global/lib/node_modules/@hienlh/ppm/src/services/autostart-generator.ts';
  await Bun.write('$PLIST', generatePlist({ port: $port, host: '127.0.0.1', share: true }));
" || exit 1
$PB -c "Set :Label $LABEL" "$PLIST"
$PB -c "Add :ProgramArguments:0 string sh" -c "Add :ProgramArguments:0 string export XPC_SERVICE_NAME=$PPM_LABEL; exec \"\$@\"" \
    -c "Add :ProgramArguments:0 string -c" -c "Add :ProgramArguments:0 string /bin/sh" "$PLIST"
for kv in "HOME=$HOME" "PATH=$PATH" "PPM_HOME=$PPM_HOME" "HTTPS_PROXY=$HTTPS_PROXY" "https_proxy=$HTTPS_PROXY" "NO_PROXY=$NO_PROXY" \
          "NODE_EXTRA_CA_CERTS=$NODE_EXTRA_CA_CERTS" "npm_config_registry=$npm_config_registry" "npm_config_cache=$npm_config_cache" \
          "npm_config_update_notifier=false"; do
  $PB -c "Delete :EnvironmentVariables:${kv%%=*}" "$PLIST" >/dev/null 2>&1
  $PB -c "Add :EnvironmentVariables:${kv%%=*} string ${kv#*=}" "$PLIST"
done
[ "$($PB -c 'Print :EnvironmentVariables:HOME' "$PLIST")" = "$HOME" ] && [ "$($PB -c 'Print :Label' "$PLIST")" = "$LABEL" ] || { say "ABORT: plist not scratch"; exit 1; }
say "job: $($PB -c 'Print :ProgramArguments' "$PLIST" | tr -s ' \n' ' ' | cut -c1-240)"
launchctl bootstrap "gui/$UIDN" "$PLIST"
wait_health 90 || { tail -20 "$PPM_HOME/ppm.log"; exit 1; }
check "the job runs $from" '[ "$(server_version)" = "$from" ] && ours'
mkdir -p "$HOME/proj/alpha" && git -C "$HOME/proj/alpha" init -q && echo hi >"$HOME/proj/alpha/README.md" \
  && git -C "$HOME/proj/alpha" add . && git -C "$HOME/proj/alpha" -c user.email=t@example.invalid -c user.name=t418 commit -qm init
api /api/projects -H "Content-Type: application/json" -d "{\"path\":\"$HOME/proj/alpha\",\"name\":\"alpha418\"}" >/dev/null
check "offers $newv" '[ "$(api "/api/upgrade?refresh=1" | json "d.data&&d.data.availableVersion")" = "$newv" ]'
pid0=$(job_pid)

say "=== pressing Upgrade (job pid $pid0)"
API_TIMEOUT=600 api /api/upgrade/apply -X POST; echo
for _ in $(seq 1 200); do [ "$(server_version)" = "$target" ] && break; sleep 2; done
check "the server reports $target" '[ "$(server_version)" = "$target" ]'
check "npm's package is $target, no @hienlh/ppm-$plat" '[ "$(pkgver)" = "$target" ]'
check "launchd started the job again (a new pid), loaded from this run's plist" '[ -n "$(job_pid)" ] && [ "$(job_pid)" != "$pid0" ] && ours'
check "the project is still there; no 0.28 database" 'api /api/projects | json "(d.data||[]).some(p=>p.name===\"alpha418\")" | grep -q true && [ -f "$PPM_HOME/ppm.db" ] && [ ! -e "$PPM_HOME/ppm-rs.db" ]'
check "the marker says it worked (npm, $plat)" 'json "d.ok===true&&d.toVersion===\"$target\"&&d.method===\"npm\"" <"$PPM_HOME/selfheal-0.28.json" | grep -q true'
check "0.27.4 started as an upgrade" 'grep -q "Startup: isUpgrade=true" "$PPM_HOME/ppm.log"'
say "selfheal lines:"; grep selfheal "$PPM_HOME/ppm.log" | cut -c1-220

say "=== launchctl kickstart -k: 0.27.4 again, no second heal"
launchctl kickstart -k "gui/$UIDN/$LABEL"
sleep 5; wait_health 90
check "back on $target, one reinstall in the log" '[ "$(server_version)" = "$target" ] && [ "$(grep -c "reinstalling @hienlh/ppm@" "$PPM_HOME/ppm.log")" -eq 1 ]'

say "real Mac PPM after (names only):"; launchctl list | grep -i ppm
say "RESULT: $passed passed, $failed failed (log $T/logs/launchd-e2e.log)"
[ "$failed" -eq 0 ]
