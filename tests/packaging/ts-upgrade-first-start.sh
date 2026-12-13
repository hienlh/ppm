#!/usr/bin/env bash
# The first start of this build on a machine that ran PPM 0.27 (ppm/95 T3 + T4), with the real binary, offline, in a
# namespace of its own where HOME is a scratch folder: the real ~/.ppm, ~/.ppm-rs, systemd and autostart are never
# reachable. 0.27's folder holds a v90 WAL database with a row only its WAL has, as a killed server leaves it. A start
# that takes over then imports it (ppm/100): `ppm-rs.db` holds that row, and ppm.db and its -wal/-shm are only renamed
# to `ppm.db.bak-v90-<date>`, byte for byte. A start that does not take over leaves them in place, byte for byte.
# The takeover runs only when this build's data home is 0.27's folder (PPM_HOME, else ~/.ppm), which is its default
# home since ppm/100. The service manager's entry is only rewritten for the default home, so 0.27's folder is ~/.ppm,
# named by PPM_HOME as 0.27's unit and supervisor name it.
#
# A. systemd: 0.27's unit runs `bun run <pkg>/src/services/supervisor.ts __supervise__ …`, 0.27 exited for the upgrade
#    (status `upgrading`), its edge holds the port and its cloudflared runs. Started through a launcher parent that
#    names itself in PPM_SHIM_PID, as the npm package's entry file does: 0.27's edge and tunnel are stopped and a
#    process merely named in its status is not, the takeover is recorded in the data home, this build's own edge
#    serves the port, READY names this process MAINPID, the unit now runs this binary (daemon-reload and enable only:
#    no restart), no child inherits PPM_SHIM_*, and 0.27's folder is unchanged.
# B. no service manager: a 0.27 supervisor waits for status.json to name another supervisor, as `selfReplace` does.
#    It is told (its status.json changes in that one key and nothing else) and exits.
# C. 0.27's server still runs: the start exits 1 and records no takeover; 0.27's status, database and server are
#    untouched.
# D. this build on a home of its own (PPM_RS_HOME, the side-by-side ~/.ppm-rs) beside a running 0.27 in ~/.ppm: nothing of 0.27's
#    is stopped or refused, and nothing is recorded.
#
#   PPM_RS_BINARY=<ppm-server> bash tests/packaging/ts-upgrade-first-start.sh
set -euo pipefail
binary=$(readlink -f "${PPM_RS_BINARY:?set PPM_RS_BINARY to a ppm-server build}")
port=${PPM_RS_PORT:-18571}
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
[ -x "$binary" ] || fail "no binary: $binary"

# 0.27's folder: 0.27.0's schema (v90) in WAL mode, with a row only the WAL holds (checkpoints off, the process gone
# without closing it).
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$scratch/seed" "$scratch/bin"
python3 -I - "$scratch/seed/ppm.db" "$here/../../ppm-server/src/import/ts_fixtures/ts_schema_v90.sql" <<'EOF'
import os, sqlite3, sys
db = sqlite3.connect(sys.argv[1], isolation_level=None)
db.executescript(open(sys.argv[2]).read())
db.execute("PRAGMA user_version=90")
db.execute("PRAGMA journal_mode=WAL")
db.execute("INSERT INTO projects(path,name,sort_order) VALUES('/scratch/main','mainonly',0)")
# A Secure vault item with one attachment (its file is written below), as 0.27 stores them: values stay sealed.
db.execute("INSERT INTO vault_keys VALUES('secure','argon2id','{}',x'00',x'00',x'00',1,0,0)")
db.execute("INSERT INTO vault_items VALUES('i-1','secure','api-key','other',NULL,x'00',x'00',1,1)")
db.execute("INSERT INTO vault_attachments VALUES('a-1','i-1','secure','id','image/png',4,'0123456789abcdef0123456789abcdef',x'00',x'00',1,1)")
db.execute("PRAGMA wal_checkpoint(TRUNCATE)")
db.execute("PRAGMA wal_autocheckpoint=0")
db.execute("INSERT INTO projects(path,name,sort_order) VALUES('/scratch/wal','walonly',1)")
os._exit(0)
EOF
[ -s "$scratch/seed/ppm.db-wal" ] || fail "the seed left nothing in the WAL"
# The rest of a used 0.27 folder (ppm/100 plan §7.2): the attachment's file, an extension's data folder under 0.27's
# name for `@demo/ext`, and a script schedule's run folder.
mkdir -p "$scratch/seed/vault-files" "$scratch/seed/extension-data/__demo__ext" "$scratch/seed/schedule-runs/ppm/7"
printf 'seal' >"$scratch/seed/vault-files/0123456789abcdef0123456789abcdef.bin"
echo '{"written":"by 0.27"}' >"$scratch/seed/extension-data/__demo__ext/data.json"
echo 'export default async () => {}' >"$scratch/seed/schedule-runs/ppm/7/script-0.mjs"

# Stand-ins for the service manager: they record what they were asked and do nothing.
for tool in systemctl loginctl systemd-run; do
  printf '#!/bin/sh\necho "%s $*" >>/scratch/calls.log\n' "$tool" >"$scratch/bin/$tool"
  chmod 755 "$scratch/bin/$tool"
done
cp /usr/bin/sleep "$scratch/bin/cloudflared"
cp "$binary" "$scratch/bin/ppm"

bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
    --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
    --bind "$scratch" /scratch \
    --ro-bind "$scratch/bin/systemctl" /usr/bin/systemctl \
    --ro-bind "$scratch/bin/loginctl" /usr/bin/loginctl \
    --ro-bind "$scratch/bin/systemd-run" /usr/bin/systemd-run \
    --chdir /scratch \
    --setenv PATH /usr/bin --setenv PORT "$port" \
    /bin/bash -c '
      set -euo pipefail
      fail() { echo "FAIL: $*" >&2; exit 1; }
      pids=()
      trap "kill \${pids[*]} 2>/dev/null || true" EXIT
      bin=/scratch/bin/ppm

      wait_for() { # <file> <pattern> [tenths]
        for i in $(seq 1 "${3:-600}"); do grep -q "$2" "$1" 2>/dev/null && return 0; sleep 0.1; done
        echo "--- $1"; tail -40 "$1" 2>/dev/null || true
        fail "no \"$2\" in $1"
      }
      health() { # <port>
        for i in $(seq 1 600); do curl -fs "http://127.0.0.1:$1/api/health" >/dev/null && return 0; sleep 0.1; done
        return 1
      }
      gone() { for i in $(seq 1 100); do [ -e "/proc/$1" ] || return 0; sleep 0.1; done; return 1; }
      # 0.27'"'"'s database files: mode, size, mtime and sha256 of each.
      ts_db() { (cd "$1" && stat -c "%n %a %s %Y" ppm.db* && sha256sum ppm.db*); }
      # After the import: the same files under their backup names, named back so they compare with ts_db.
      ts_backup() { (cd "$1" && [ ! -e ppm.db ] && [ ! -e ppm.db-wal ] && stat -c "%n %a %s %Y" ppm.db.bak-v90-* \
        && sha256sum ppm.db.bak-v90-*) | sed -E "s/ppm\.db\.bak-v90-[0-9]{8}/ppm.db/"; }
      # The import read the WAL: the row only the WAL had is in this build'"'"'s database.
      imported() { python3 -I -c "import sqlite3,sys; c=sqlite3.connect(\"file:\"+sys.argv[1]+\"?mode=ro\", uri=True)
sys.exit(0 if c.execute(\"SELECT count(*) FROM projects WHERE name IN (\x27mainonly\x27,\x27walonly\x27)\").fetchone()[0]==2 else 1)" "$1/ppm-rs.db"; }
      new_home() { # <home>: a copy of the seeded 0.27 folder at <home>/.ppm
        mkdir -p "$1"; cp -a /scratch/seed "$1/.ppm"
      }
      # A process named as one of 0.27'"'"'s modes: `$0` is the mode word, and `wait` keeps sh from exec'"'"'ing sleep.
      ts_mode() { sh -c "sleep 600 & wait" "$@" & pids+=($!); }

      # ── A. systemd ────────────────────────────────────────────────────────────────────────────────────────────
      H=/scratch/a; new_home $H
      mkdir -p $H/.config/systemd/user
      cat >$H/.config/systemd/user/ppm.service <<UNIT
[Service]
Type=notify
NotifyAccess=all
ExecStart=/usr/bin/bun run /pkg/node_modules/@hienlh/ppm/src/services/supervisor.ts __supervise__ $PORT 127.0.0.1
Restart=always
TimeoutStartSec=60
KillMode=mixed
Environment=PPM_HOME=$H/.ppm
WorkingDirectory=$H/.ppm
UNIT
      # 0.27'"'"'s edge on the port (a listener named __edge__), its tunnel, and a stranger its status still names.
      python3 -I -c "
import socket, time
s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind((\"127.0.0.1\", int(__import__(\"sys\").argv[2]))); s.listen(); time.sleep(600)
" __edge__ "$PORT" &
      edge=$!; pids+=($edge)
      /scratch/bin/cloudflared 600 & tunnel=$!; pids+=($tunnel)
      sleep 600 & stranger=$!; pids+=($stranger)
      for i in $(seq 1 50); do (echo >/dev/tcp/127.0.0.1/$PORT) 2>/dev/null && break; sleep 0.1; done
      cat >$H/.ppm/status.json <<JSON
{"supervisorPid":4194000,"pid":4194001,"state":"upgrading","port":$PORT,"edgePid":$edge,"tunnelPid":$tunnel,
 "shareUrl":"https://example.trycloudflare.com","tunnelPort":$PORT,"shareHostPid":$stranger}
JSON
      ts_db $H/.ppm >/scratch/a.before
      python3 -I -c "
import socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
s.bind(sys.argv[1])
with open(sys.argv[2], \"ab\", buffering=0) as f:
    while True:
        f.write(s.recv(4096).replace(b\"\\n\", b\" \") + b\"\\n\")
" /scratch/notify.sock /scratch/notify.log &
      pids+=($!)
      for i in $(seq 1 50); do [ -S /scratch/notify.sock ] && break; sleep 0.05; done
      # The launcher: a parent that names itself, as the entry file does (`; exit` keeps bash from exec'"'"'ing).
      env -i PATH=/usr/bin HOME=$H PPM_HOME=$H/.ppm NOTIFY_SOCKET=/scratch/notify.sock INVOCATION_ID=p97b-test \
        PPM_DB_BACKUP_START_DELAY_MS=300 \
        bash -c "export PPM_SHIM_PID=\$\$ PPM_SHIM_ENTRY=/pkg/src/services/supervisor.ts; \"\$@\"; exit \$?" launcher \
        $bin __supervise__ "$PORT" 127.0.0.1 >/scratch/a.out 2>&1 &
      shim=$!; pids+=($shim)
      wait_for /scratch/notify.log "READY=1"
      line=$(grep -m1 "READY=1" /scratch/notify.log)
      main=${line#MAINPID=}; main=${main%% *}
      case "$line" in "MAINPID="*" READY=1") ;; *) fail "A: the supervisor sent \"$line\"" ;; esac
      [ "$(awk "{print \$4}" /proc/$main/stat)" = "$shim" ] || fail "A: MAINPID $main is not the launcher'"'"'s child"
      health "$PORT" || { tail -30 /scratch/a.out; fail "A: this build does not serve port $PORT"; }
      gone $edge || fail "A: 0.27'"'"'s edge is still running"
      gone $tunnel || fail "A: 0.27'"'"'s cloudflared is still running"
      [ -e /proc/$stranger ] || fail "A: a process merely named in 0.27'"'"'s status was stopped"
      grep -q "Stopped PPM 0.27'"'"'s edge forwarder (PID $edge)" $H/.ppm/ppm.log || fail "A: no edge line in ppm.log"
      grep -q "Stopped PPM 0.27'"'"'s tunnel (PID $tunnel)" $H/.ppm/ppm.log || fail "A: no tunnel line in ppm.log"
      grep -q "shareHostPid $stranger is now another process" $H/.ppm/ppm.log || fail "A: the stranger was not reported"
      grep -q "Stopped PPM 0.27'"'"'s edge forwarder (PID $edge)" $H/.ppm/ts-handover.json \
        || { cat $H/.ppm/ts-handover.json; fail "A: the takeover was not recorded"; }
      unit=$H/.config/systemd/user/ppm.service
      grep -qx "ExecStart=$bin __supervise__ $PORT 127.0.0.1" $unit || { cat $unit; fail "A: the unit was not pointed at this binary"; }
      grep -qx "WorkingDirectory=-$H/.ppm/work" $unit || { cat $unit; fail "A: the unit does not point WorkingDirectory to -$H/.ppm/work"; }
      [ -d $H/.ppm/work ] || fail "A: $H/.ppm/work was not created"
      ! grep -q supervisor.ts $unit || fail "A: the unit still names the TS entry"
      grep -q "Autostart entry $unit ran PPM 0.27" $H/.ppm/ppm.log || fail "A: no autostart line in ppm.log"
      grep -qx "systemctl --user daemon-reload" /scratch/calls.log || fail "A: no daemon-reload"
      grep -qx "systemctl --user enable ppm.service" /scratch/calls.log || fail "A: no enable"
      ! grep -Eq "systemctl .*(restart|start|stop)|systemd-run" /scratch/calls.log || { cat /scratch/calls.log; fail "A: the service was restarted"; }
      for child in $(awk -v p=$main "\$4 == p {print FILENAME}" /proc/[0-9]*/stat 2>/dev/null | cut -d/ -f3); do
        ! tr "\0" "\n" </proc/$child/environ | grep -q "^PPM_SHIM_" || fail "A: child $child inherited PPM_SHIM_*"
        children=1
      done
      [ -n "${children:-}" ] || fail "A: the supervisor has no children to check"
      # The supervisor imports after its takeover, and says so (a mode word never reaches the CLI'"'"'s import).
      imp=$(grep -n "Imported PPM 0.27" $H/.ppm/ppm.log | cut -d: -f1); stop=$(grep -n "Stopped PPM 0.27" $H/.ppm/ppm.log | tail -1 | cut -d: -f1)
      [ -n "$imp" ] || { tail -5 $H/.ppm/ppm.log; fail "A: no import line in ppm.log"; }
      [ "$imp" -gt "$stop" ] || fail "A: the import ran before the takeover"
      imported $H/.ppm || fail "A: ppm-rs.db does not hold 0.27'"'"'s projects"
      ts_backup $H/.ppm >/scratch/a.after
      diff /scratch/a.before /scratch/a.after >&2 || fail "A: 0.27'"'"'s database was not kept byte for byte as its backup"
      # The folders both builds use: the attachment is in this build'"'"'s vault folder, its first snapshot keeps it in a
      # pool of its own (0.27'"'"'s snapshots prune ~/.ppm-backups/vault-files), the extension'"'"'s data stays under the
      # name 0.27 gave it, and 0.27'"'"'s run folder is left as it was.
      fid=0123456789abcdef0123456789abcdef
      [ -f $H/.ppm/vault-files/$fid.bin ] || fail "A: the vault attachment is not in this build'"'"'s vault folder"
      for i in $(seq 1 300); do [ -f $H/.ppm-backups/vault-files.ppm-rs/$fid.bin ] && break; sleep 0.1; done
      [ -f $H/.ppm-backups/vault-files.ppm-rs/$fid.bin ] || { ls -R $H/.ppm-backups 2>&1 | head; fail "A: the start snapshot kept no vault file in vault-files.ppm-rs"; }
      [ ! -e $H/.ppm-backups/vault-files ] || fail "A: this build wrote into 0.27'"'"'s vault pool"
      [ -f $H/.ppm/extension-data/__demo__ext/data.json ] && [ ! -e $H/.ppm/extension-data/@demo ] \
        || fail "A: the extension data folder was moved or doubled"
      [ "$(cat $H/.ppm/schedule-runs/ppm/7/script-0.mjs)" = "export default async () => {}" ] || fail "A: 0.27'"'"'s run folder changed"
      kill -TERM $main; gone $main || fail "A: the supervisor did not stop"
      echo "PASS A: systemd first start stops 0.27'"'"'s edge and tunnel, records it, takes over its unit, imports its database, keeps its vault, extension and run folders"

      # ── B. no service manager: the handoff ───────────────────────────────────────────────────────────────────
      H=/scratch/b; new_home $H
      PB=$((PORT + 2))
      # 0.27'"'"'s supervisor mid-upgrade: writes its status, starts the entry, waits up to 30 s for another supervisorPid.
      env -i PATH=/usr/bin HOME=$H PPM_HOME=$H/.ppm python3 -I -c "
import json, os, subprocess, sys, time
status = sys.argv[2] + \"/.ppm/status.json\"
json.dump({\"supervisorPid\": os.getpid(), \"state\": \"upgrading\", \"port\": int(sys.argv[3])}, open(status, \"w\"))
launcher = [\"bash\", \"-c\", \"export PPM_SHIM_PID=\$\$; \\\"\$@\\\"; exit \$?\", \"launcher\", sys.argv[1], \"__supervise__\", sys.argv[3], \"127.0.0.1\"]
child = subprocess.Popen(launcher, stdout=open(\"/scratch/b.out\", \"w\"), stderr=subprocess.STDOUT, start_new_session=True)
for _ in range(30):
    time.sleep(1)
    if child.poll() is not None: print(\"exited\", child.returncode); sys.exit(0)
    pid = json.load(open(status)).get(\"supervisorPid\")
    if pid != os.getpid(): print(\"replaced\", pid); sys.exit(0)
child.kill(); print(\"timeout\")
" $bin $H $PB __supervise__ $PB 0.0.0.0 >/scratch/b.ts 2>&1 &
      ts=$!; pids+=($ts)
      wait_for /scratch/b.ts "replaced\|exited\|timeout" 400
      grep -q "^replaced [0-9]" /scratch/b.ts || { cat /scratch/b.ts /scratch/b.out; fail "B: 0.27 was not told: $(cat /scratch/b.ts)"; }
      rs=$(awk "{print \$2}" /scratch/b.ts)
      gone $ts || fail "B: 0.27'"'"'s supervisor did not exit"
      health $PB || { tail -30 /scratch/b.out; fail "B: this build does not serve port $PB"; }
      grep -q "Told PPM 0.27'"'"'s supervisor (PID $ts) that this one takes over" $H/.ppm/ppm.log || fail "B: no handoff line in ppm.log"
      [ -e $H/.ppm/ts-handover.json ] || fail "B: the takeover was not recorded"
      imported $H/.ppm || fail "B: ppm-rs.db does not hold 0.27'"'"'s projects"
      ts_backup $H/.ppm >/scratch/b.after; ts_db /scratch/seed >/scratch/b.before
      diff /scratch/b.before /scratch/b.after >&2 || fail "B: 0.27'"'"'s database was not kept byte for byte as its backup"
      kill -TERM $rs; gone $rs || fail "B: the supervisor did not stop"
      echo "PASS B: outside a service manager 0.27 is told through supervisorPid and exits"

      # ── C. 0.27 still running ────────────────────────────────────────────────────────────────────────────────
      H=/scratch/c; new_home $H
      ts_mode __serve__ 0 127.0.0.1; server=${pids[-1]}
      printf "{\"supervisorPid\":4194002,\"pid\":%s,\"state\":\"running\"}" $server >$H/.ppm/status.json
      { ts_db $H/.ppm; sha256sum $H/.ppm/status.json; } >/scratch/c.before
      set +e; env -i PATH=/usr/bin HOME=$H PPM_HOME=$H/.ppm timeout 60 $bin __supervise__ $((PORT + 4)) 127.0.0.1 >/scratch/c.out 2>&1; code=$?; set -e
      [ "$code" -eq 1 ] || { cat /scratch/c.out; fail "C: the start ended with $code, not 1"; }
      grep -q "PPM 0.27'"'"'s server is still running (PID $server)" /scratch/c.out || { cat /scratch/c.out; fail "C: no reason given"; }
      [ ! -e $H/.ppm/ts-handover.json ] || fail "C: a refused takeover was recorded"
      grep -q "Not starting: PPM 0.27'"'"'s server is still running" $H/.ppm/ppm.log || fail "C: no reason in ppm.log"
      [ -e /proc/$server ] || fail "C: 0.27'"'"'s server was stopped"
      { ts_db $H/.ppm; sha256sum $H/.ppm/status.json; } >/scratch/c.after
      diff /scratch/c.before /scratch/c.after >&2 || fail "C: 0.27'"'"'s status or database changed"
      echo "PASS C: with 0.27'"'"'s server alive the start refuses and records nothing"

      # ── D. a home of its own beside a running 0.27 ───────────────────────────────────────────────────────────
      H=/scratch/d; new_home $H
      PD=$((PORT + 6))
      ts_mode __serve__ 0 127.0.0.1; server=${pids[-1]}
      ts_mode __edge__ $((PORT + 8)) 127.0.0.1; edge=${pids[-1]}
      printf "{\"supervisorPid\":4194003,\"pid\":%s,\"state\":\"running\",\"edgePid\":%s}" $server $edge >$H/.ppm/status.json
      { ts_db $H/.ppm; sha256sum $H/.ppm/status.json; } >/scratch/d.before
      env -i PATH=/usr/bin HOME=$H PPM_RS_HOME=$H/.ppm-rs $bin __supervise__ $PD 127.0.0.1 >/scratch/d.out 2>&1 & rs=$!; pids+=($rs)
      health $PD || { tail -30 /scratch/d.out; fail "D: this build does not serve port $PD"; }
      [ -e /proc/$server ] && [ -e /proc/$edge ] || fail "D: 0.27'"'"'s server or edge was stopped"
      [ ! -e $H/.ppm-rs/ts-handover.json ] || fail "D: a takeover was recorded in a home of its own"
      ! grep -q "PPM 0.27" $H/.ppm-rs/ppm.log || fail "D: ppm.log mentions 0.27"
      { ts_db $H/.ppm; sha256sum $H/.ppm/status.json; } >/scratch/d.after
      diff /scratch/d.before /scratch/d.after >&2 || fail "D: 0.27'"'"'s folder changed"
      kill -TERM $rs; gone $rs || fail "D: the supervisor did not stop"
      echo "PASS D: on a home of its own this build leaves a running 0.27 alone"
    '
echo "PASS first start after PPM 0.27 (offline, scratch HOME)"
