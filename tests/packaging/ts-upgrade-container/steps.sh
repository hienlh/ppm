#!/bin/bash
# The user's side of ts-upgrade-container.sh: run as `u` inside the container, one step per call, each printing
# `ok …` lines and failing with `FAIL: …`. A user who installed node (/opt/node, nvm-like) and bun (~/.bun/bin) by hand,
# whose npm installs globally into ~/.npm-global, and whose npm and bun both read the fake registry from their config.
#
#   steps.sh <step> [args]     T11_RS_VERSION names the 0.28 version under test, T11_TS_VERSION and T11_TS_SCHEMA the TS
#                              release it starts from, T11_CHANNEL the update channel set on it (empty: none, as 0.26 has)
set -u
PORT=18750
TS=${T11_TS_VERSION:-0.27.0}
export PATH=/home/u/.npm-global/bin:/home/u/.bun/bin:/opt/node/bin:/usr/bin
export NODE_EXTRA_CA_CERTS=/t11/peer.pem XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus
fail() { echo "FAIL: $*"; exit 1; }
ok() { echo "ok $*"; }
# Output with the access password and token lines left out: they are the container's own, but never printed.
quiet() { grep -v -i -E 'token|password|\[4[07]m' || true; }
health() { curl -fsS "http://127.0.0.1:$PORT/api/health" 2>/dev/null; }
wait_health() {
  for _ in $(seq "${1:-90}"); do health >/dev/null && return 0; sleep 1; done
  return 1
}
unit_exec() { systemctl --user cat ppm.service 2>/dev/null | sed -n 's/^ExecStart=//p'; }
main_pid() { systemctl --user show ppm.service -p MainPID --value; }

case "$1" in
prepare)
  mkdir -p ~/.bun/bin ~/.npm-global ~/.config/environment.d ~/proj
  cp /opt/bun ~/.bun/bin/bun
  printf 'registry=http://127.0.0.1:18741/\nprefix=/home/u/.npm-global\n' >~/.npmrc
  printf '[install]\nregistry = "http://127.0.0.1:18741/"\n' >~/.bunfig.toml
  # The service manager's environment, which is the one 0.27's server checks for updates with.
  printf 'NODE_EXTRA_CA_CERTS=/t11/peer.pem\n' >~/.config/environment.d/t11.conf
  systemctl --user daemon-reexec
  echo "# t11" >~/proj/README.md
  ok "user prepared"
  ;;

install)
  # 0.27 as each kind of user installed it. npm's own resolution of 0.27's tree loops on its peer dependencies
  # against a registry that holds one version per package (glide-data-grid wants react ≤18, 0.27 has 19), so its
  # install takes --legacy-peer-deps; 0.27 is published already and this is only the starting point.
  case "$2" in
  npm) npm i -g --legacy-peer-deps --no-audit --no-fund "@hienlh/ppm@$TS" >/tmp/install.log 2>&1 || { tail -20 /tmp/install.log; fail "npm install of $TS"; } ;;
  bun) bun i -g "@hienlh/ppm@$TS" >/tmp/install.log 2>&1 || { tail -20 /tmp/install.log; fail "bun install of $TS"; } ;;
  *) fail "install npm|bun" ;;
  esac
  v=$(ppm --version 2>/dev/null | tail -1)
  [ "$v" = "$TS" ] || fail "ppm --version after the $2 install is '$v'"
  ok "$TS installed with $2 ($(readlink -f "$(command -v ppm)"))"
  ;;

setup-027)
  ppm init -y >/tmp/init.log 2>&1 || { quiet </tmp/init.log | tail -5; fail "ppm init"; }
  mkdir -p ~/.ppm/bin && install -m 755 /t11/fake-cloudflared ~/.ppm/bin/cloudflared
  ppm projects add /home/u/proj --name t11proj 2>&1 | quiet >/dev/null
  if [ -n "${T11_CHANNEL:-}" ]; then ppm config set update_channel "$T11_CHANNEL" >/dev/null 2>&1 || fail "ppm config set update_channel $T11_CHANNEL"; fi
  ppm autostart enable -p "$PORT" -s 2>&1 | quiet >/tmp/autostart.log
  grep -q "Auto-start enabled" /tmp/autostart.log || { cat /tmp/autostart.log; fail "ppm autostart enable"; }
  wait_health || fail "0.27 did not answer on $PORT after autostart enable"
  case "$(unit_exec)" in *"/src/services/supervisor.ts __supervise__ $PORT 0.0.0.0 --share") ;; *) fail "0.27's unit runs: $(unit_exec)" ;; esac
  for _ in $(seq 30); do ppm status 2>&1 | grep -q 'Share:.*trycloudflare' && break; sleep 1; done
  ppm status 2>&1 | grep -q 'Share:.*trycloudflare' || fail "0.27's tunnel did not come up"
  ppm projects list 2>&1 | grep -q t11proj || fail "0.27 does not list the project"
  ok "$TS runs under systemd on $PORT with a project and a tunnel"
  ;;

setup-027-unmanaged)
  # 0.27 started by hand with no service manager: `ppm start` detaches its supervisor, which upgrades by starting its
  # own entry again and waiting for status.json to name the new supervisor.
  ppm init -y >/tmp/init.log 2>&1 || { quiet </tmp/init.log | tail -5; fail "ppm init"; }
  mkdir -p ~/.ppm/bin && install -m 755 /t11/fake-cloudflared ~/.ppm/bin/cloudflared
  ppm projects add /home/u/proj --name t11proj 2>&1 | quiet >/dev/null
  if [ -n "${T11_CHANNEL:-}" ]; then ppm config set update_channel "$T11_CHANNEL" >/dev/null 2>&1 || fail "ppm config set update_channel $T11_CHANNEL"; fi
  env -u INVOCATION_ID ppm start -p "$PORT" 2>&1 | quiet >/tmp/start.log
  wait_health || { cat /tmp/start.log; fail "0.27 did not answer on $PORT after ppm start"; }
  for _ in $(seq 30); do ppm status 2>&1 | grep -q 'Share:.*trycloudflare' && break; sleep 1; done
  ppm status 2>&1 | grep -q 'Share:.*trycloudflare' || fail "0.27's tunnel did not come up"
  ok "$TS runs from ppm start (no service manager) on $PORT with a project and a tunnel"
  ;;

upgrade-in-app)
  # Exactly what a user runs: 0.27's own `ppm upgrade`, which installs with the command 0.27 chooses.
  ppm upgrade 2>&1 | quiet >/tmp/upgrade.log
  grep -q "Upgraded to v$T11_RS_VERSION" /tmp/upgrade.log || { cat /tmp/upgrade.log; fail "ppm upgrade did not install $T11_RS_VERSION"; }
  sed -n 's/^\[upgrade\] //p' /tmp/upgrade.log | sed 's/^/   /'
  ok "$TS's ppm upgrade reports v$T11_RS_VERSION installed"
  ;;

npm-install-next)
  # What a user who installed with npm runs by hand: no flag added. [dist-tag, `next` by default]
  tag=${2:-next}
  npm i -g "@hienlh/ppm@$tag" >/tmp/npm-next.log 2>&1 || { tail -20 /tmp/npm-next.log; fail "npm i -g @hienlh/ppm@$tag"; }
  [ "$(ppm --version 2>/dev/null | tail -1)" = "$T11_RS_VERSION" ] || fail "ppm --version after npm i -g is not $T11_RS_VERSION"
  ok "npm i -g @hienlh/ppm@$tag installed $T11_RS_VERSION ($(tail -n 3 /tmp/npm-next.log | head -n 1))"
  ;;

ppm-restart)
  timeout 150 ppm restart 2>&1 | quiet >/tmp/restart.log
  code=${PIPESTATUS[0]}
  sed 's/^/   /' /tmp/restart.log | grep -v '^ *$'
  [ "$code" = 0 ] || fail "ppm restart exited $code"
  ok "ppm restart"
  ;;

ppm-restart-waits)
  # `ppm restart` (this build's CLI) with the TS supervisor running, on data too old to import: the new supervisor
  # waits, and the command says so at once rather than timing out.
  timeout 150 ppm restart >/tmp/restart.log 2>&1
  code=$?
  sed 's/^/   /' /tmp/restart.log | quiet | grep -v '^ *$' | head -6
  [ "$code" = 1 ] || fail "ppm restart exited $code, not 1"
  grep -q 'waiting' /tmp/restart.log && grep -q '@hienlh/ppm@0.27' /tmp/restart.log \
    || fail "ppm restart does not say PPM waits"
  ok "ppm restart reports the wait and its steps"
  ;;

expect-ts-027)
  wait_health || fail "nothing answers on $PORT"
  sleep 5
  v=$(ppm --version 2>/dev/null | tail -1)
  ok "after the restart the unit still runs: $(unit_exec)"
  ok "ppm --version: $v; bun's global folder holds $(sed -n 's/.*"version": "\(.*\)".*/\1/p' ~/.bun/install/global/node_modules/@hienlh/ppm/package.json 2>/dev/null | head -1)"
  [ "$v" = "$TS" ] || fail "expected $TS to be back (the 0.27 defect), got $v"
  ;;

expect-rust)
  # [unmanaged|systemd] [schema of the database imported, when not the starting release's]
  schema=${3:-${T11_TS_SCHEMA:-90}}
  wait_health 120 || fail "nothing answers on $PORT"
  sleep 5
  if [ "${2:-}" = unmanaged ]; then
    sup=$(sed -n 's/.*"supervisorPid": *\([0-9]*\).*/\1/p' ~/.ppm/status.json)
    exe=$(readlink "/proc/$sup/exe")
    case "$exe" in */@hienlh/ppm-linux-x64/ppm) ;; *) fail "the supervisor (PID $sup) runs $exe" ;; esac
    ok "the supervisor is now $exe"
  else
    exe=$(unit_exec)
    case "$exe" in *supervisor.ts* | *"bun "*) fail "the unit still runs 0.27's entry: $exe" ;; esac
    case "$exe" in *"/@hienlh/ppm-linux-x64/ppm __supervise__ $PORT 0.0.0.0 --share") ;; *) fail "the unit runs: $exe" ;; esac
    ok "unit now runs ${exe%% *}"
  fi
  v=$(ppm --version 2>/dev/null | tail -1)
  [ "$v" = "$T11_RS_VERSION" ] || fail "ppm --version is '$v'"
  ok "ppm --version $v"
  ppm status 2>&1 | grep -E '^ *(Supervisor|Server|Health|Tunnel|Share):' >/tmp/status.txt
  grep -q 'Health: *ok' /tmp/status.txt || { cat /tmp/status.txt; fail "ppm status health"; }
  grep -q 'Share: *https://t11-stand-in.trycloudflare.com' /tmp/status.txt || { cat /tmp/status.txt; fail "ppm status shows no tunnel"; }
  ok "ppm status: health ok, tunnel https://t11-stand-in.trycloudflare.com"
  ppm projects list 2>&1 | grep -q 't11proj.*/home/u/proj' || fail "the project is gone"
  if [ -n "${T11_CHANNEL:-}" ]; then
    ppm config get update_channel 2>/dev/null | sed 's/\x1b\[[0-9;]*m//g' | grep -qx "update_channel = $T11_CHANNEL" \
      || fail "update_channel is not $T11_CHANNEL any more: $(ppm config get update_channel 2>&1 | tail -1)"
  fi
  ok "project and update_channel kept"
  [ -f ~/.ppm/ppm-rs.db ] && ls ~/.ppm/ppm.db.bak-v"$schema"-* >/dev/null 2>&1 && [ ! -e ~/.ppm/ppm.db ] && [ -f ~/.ppm/ts-handover.json ] \
    || { ls ~/.ppm; fail "data home not as expected after the takeover"; }
  ok "$TS's database imported into ppm-rs.db and kept as $(cd ~/.ppm && ls ppm.db.bak-v* | head -1)"
  ;;

expect-waiting)
  # This build refused data too old to import: it waits, holding the port, instead of exiting into a restart loop.
  code=
  for _ in $(seq 120); do
    code=$(curl -s -o /tmp/health.json -w '%{http_code}' "http://127.0.0.1:$PORT/api/health" 2>/dev/null)
    [ "$code" = 503 ] && grep -q '"status":"waiting"' /tmp/health.json && break
    sleep 1
  done
  [ "$code" = 503 ] || fail "health answers $code, not the waiting 503"
  grep -q 'schema v'"$T11_TS_SCHEMA" /tmp/health.json && grep -q '@hienlh/ppm@0.27' /tmp/health.json \
    || { cat /tmp/health.json; fail "the waiting answer does not name the schema and the 0.27 step"; }
  ok "health: 503 waiting, naming schema v$T11_TS_SCHEMA and the 0.27 step"
  if [ "${2:-}" = unmanaged ]; then
    s1=$(sed -n 's/.*"supervisorPid": *\([0-9]*\).*/\1/p' ~/.ppm/status.json)
    sleep 12
    s2=$(sed -n 's/.*"supervisorPid": *\([0-9]*\).*/\1/p' ~/.ppm/status.json)
    [ -n "$s1" ] && [ "$s1" = "$s2" ] && kill -0 "$s1" 2>/dev/null || fail "the waiting supervisor changed or died: $s1 → $s2"
    exe=$(readlink "/proc/$s1/exe")
    case "$exe" in */@hienlh/ppm-linux-x64/ppm) ;; *) fail "the waiting supervisor runs $exe" ;; esac
    ok "supervisor $s1 waits on $exe, the same process after 12 s"
  else
    r1=$(systemctl --user show ppm.service -p NRestarts --value)
    sleep 12
    r2=$(systemctl --user show ppm.service -p NRestarts --value)
    [ "$(systemctl --user show ppm.service -p ActiveState --value)" = active ] && [ "$r1" = "$r2" ] \
      || fail "the unit is $(systemctl --user show ppm.service -p ActiveState --value), restarts $r1 → $r2"
    exe=$(readlink "/proc/$(main_pid)/exe")
    case "$exe" in */@hienlh/ppm-linux-x64/ppm) ;; *) fail "MainPID runs $exe" ;; esac
    ok "unit active on $exe, no restart in 12 s (NRestarts $r2)"
  fi
  curl -fsS "http://127.0.0.1:$PORT/" | grep -q 'cannot start yet' || fail "the page does not say why"
  ppm status >/tmp/status.txt 2>&1
  grep -q 'WAITING' /tmp/status.txt && grep -q 'npm i -g @hienlh/ppm@0.27' /tmp/status.txt && grep -q "@hienlh/ppm@$T11_RS_VERSION" /tmp/status.txt \
    || { cat /tmp/status.txt; fail "ppm status does not show the wait and its steps"; }
  ok "page and ppm status show the wait and both steps"
  timeout 30 ppm restart >/tmp/restart-wait.log 2>&1 && fail "ppm restart succeeded while waiting"
  grep -q 'waiting' /tmp/restart-wait.log || { cat /tmp/restart-wait.log; fail "ppm restart does not say PPM waits"; }
  ok "ppm restart refuses and prints the steps"
  pgrep -x cloudflared >/dev/null && fail "a tunnel runs while waiting"
  [ -f ~/.ppm/ppm.db ] && [ ! -e ~/.ppm/ppm-rs.db ] && ! ls ~/.ppm/ppm.db.bak-* >/dev/null 2>&1 \
    || { ls ~/.ppm; fail "the data was touched while waiting"; }
  v=$(/opt/bun -e 'const {Database}=require("bun:sqlite"); const d=new Database(process.argv[1],{readonly:true}); console.log(d.query("PRAGMA user_version").get().user_version)' ~/.ppm/ppm.db)
  [ "$v" = "$T11_TS_SCHEMA" ] || fail "ppm.db is at v$v"
  ok "no tunnel; ppm.db untouched at v$v, no ppm-rs.db"
  ;;

follow-waiting)
  # The steps the wait prints, as written there: the latest 0.27, which PPM restarts into by itself under a service
  # manager (with none, the wait ends and the user runs `ppm start`, as printed), then this build.
  # <bun|npm> [unmanaged]. npm's install of 0.27 takes --legacy-peer-deps against this registry (see `install`).
  case "$2" in
  bun) install_027() { bun i -g @hienlh/ppm@0.27; }; install_rs() { bun i -g "@hienlh/ppm@$T11_RS_VERSION"; } ;;
  npm) install_027() { npm i -g --legacy-peer-deps @hienlh/ppm@0.27; }; install_rs() { npm i -g "@hienlh/ppm@$T11_RS_VERSION"; } ;;
  *) fail "follow-waiting bun|npm" ;;
  esac
  waiting=$(sed -n 's/.*"supervisorPid": *\([0-9]*\).*/\1/p' ~/.ppm/status.json)
  install_027 >/tmp/install-027.log 2>&1 || { tail -20 /tmp/install-027.log; fail "$2 i -g @hienlh/ppm@0.27"; }
  if [ "${3:-}" = unmanaged ]; then
    for _ in $(seq 60); do kill -0 "$waiting" 2>/dev/null || break; sleep 1; done
    kill -0 "$waiting" 2>/dev/null && fail "the waiting supervisor $waiting did not exit after 0.27 was installed"
    ok "the wait ended by itself (supervisor $waiting exited)"
    # 0.26's `ppm start` registered a unit beside the supervisor it spawned, and 0.27's `ppm start` starts through a
    # registered unit; with it gone, 0.27 runs with no service manager, as on a machine with no systemd user manager.
    ppm autostart disable 2>&1 | quiet >/tmp/autostart-off.log
    env -u INVOCATION_ID ppm start -p "$PORT" 2>&1 | quiet >/tmp/start-027.log
    sup=$(sed -n 's/.*"supervisorPid": *\([0-9]*\).*/\1/p' ~/.ppm/status.json)
    tr '\0' '\n' <"/proc/$sup/environ" | grep -q '^INVOCATION_ID=' && fail "0.27's supervisor $sup runs under systemd"
    ok "0.27 started by ppm start, outside any unit (supervisor $sup)"
  fi
  for _ in $(seq 120); do
    health >/dev/null && case "$(ppm --version 2>/dev/null | tail -1)" in 0.27.*) break ;; esac
    sleep 1
  done
  health >/dev/null || fail "0.27 did not come up after the wait ended"
  v=$(ppm --version 2>/dev/null | tail -1)
  case "$v" in 0.27.*) ;; *) fail "ppm --version after $2 i -g @hienlh/ppm@0.27 is $v" ;; esac
  for _ in $(seq 30); do ppm status 2>&1 | grep -q 'Share:.*trycloudflare' && break; sleep 1; done
  ppm status 2>&1 | grep -q 'Share:.*trycloudflare' || fail "0.27's tunnel did not come up"
  ok "$2 i -g @hienlh/ppm@0.27: PPM $v runs, with its tunnel"
  date +%s%3N >~/.t11-027-back
  install_rs >/tmp/install-rs.log 2>&1 || { tail -20 /tmp/install-rs.log; fail "$2 i -g @hienlh/ppm@$T11_RS_VERSION"; }
  ok "$2 i -g @hienlh/ppm@$T11_RS_VERSION"
  ;;

expect-handover)
  # The start after 0.27 ran again took over from it as the first start did: the record is this start's, and 0.27's
  # edge and tunnel are gone (one cloudflared, this build's). [unmanaged: and it handed over from 0.27's supervisor]
  [ -f ~/.ppm/ts-handover.json ] || fail "no ts-handover.json"
  grep -E '^ +"(Stopped|Told|PPM)' ~/.ppm/ts-handover.json | sed 's/^ */   /'
  at=$(sed -n 's/^ *"at": *\([0-9]*\).*/\1/p' ~/.ppm/ts-handover.json)
  [ -n "$at" ] && [ "$at" -gt "$(cat ~/.t11-027-back)" ] \
    || fail "ts-handover.json was written at $at, before 0.27 ran again ($(cat ~/.t11-027-back)): the takeover was skipped"
  grep -q "Stopped PPM 0.27's" ~/.ppm/ts-handover.json || fail "the takeover stopped none of 0.27's processes"
  if [ "${2:-}" = unmanaged ]; then
    grep -q "Told PPM 0.27's supervisor" ~/.ppm/ts-handover.json || fail "no handoff from 0.27's supervisor"
  fi
  n=$(pgrep -x cloudflared | wc -l)
  [ "$n" = 1 ] || { ps -eo pid=,args= | grep '[c]loudflared'; fail "$n cloudflared processes, not 1"; }
  ps -eo args= | grep -E '[b]un .*__(edge|share_host)__' && fail "0.27's edge or share host still runs"
  ok "the takeover ran again: 0.27's processes stopped, one tunnel"
  ;;

second-restart)
  before=$(main_pid)
  systemctl --user restart ppm.service || fail "systemctl --user restart ppm"
  wait_health 120 || fail "nothing answers after the second restart"
  sleep 3
  m=$(main_pid)
  exe=$(readlink "/proc/$m/exe")
  case "$exe" in */@hienlh/ppm-linux-x64/ppm) ;; *) fail "MainPID $m runs $exe" ;; esac
  others=$(ps -eo pid=,args= | grep -E '[b]un ' | grep -v -E 'extension-host|/t11/' || true)
  [ -z "$others" ] || fail "a bun process outside the extension host after the second restart: $others"
  ok "second restart: MainPID $before → $m is $exe itself, no shim"
  timeout 120 ppm restart >/tmp/restart2.log 2>&1 || { cat /tmp/restart2.log; fail "ppm restart under this build"; }
  grep -q 'Restart complete' /tmp/restart2.log || fail "ppm restart under this build did not complete"
  ok "ppm restart under this build"
  ;;

*) fail "unknown step $1" ;;
esac
