#!/bin/bash
# ppm/98 — the CLI as TS 0.27 answers it, checked against a built ppm-server in a scratch home on an odd port.
# Nothing here reads or writes the real ~/.ppm-rs: HOME, PPM_RS_HOME and PATH are scratch, `env -i`.
#   PPM_RS_BINARY=<binary> [PPM_P98_PORT=18463] tests/contracts/p98-cli-compat.sh
# Expectations that come from TS were read off `bun src/index.ts <args>` at 76b70b9d1 (stderr text, exit codes).
set -u
BIN=${PPM_RS_BINARY:?set PPM_RS_BINARY to a ppm-server binary}
PORT=${PPM_P98_PORT:-18463}
PORT2=$((PORT + 1))
for p in "$PORT" "$PORT2"; do
    case "$p" in 3210|8080|8081|8291|3291) echo "refusing port $p"; exit 2 ;; esac
    if ss -Hltn "sport = :$p" | grep -q .; then echo "port $p is occupied" >&2; exit 2; fi
done

S=$(mktemp -d)
PIDS=()
cleanup() {
    for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null; done
    # a daemon the test started on purpose is stopped by `down` below; this is the safety net by saved pid
    for f in "$S"/rs/status.json; do
        [ -f "$f" ] || continue
        for k in supervisorPid pid tunnelPid edgePid; do
            p=$(python3 - "$f" "$k" <<'PY'
import json, sys
try: print(json.load(open(sys.argv[1])).get(sys.argv[2]) or "")
except Exception: print("")
PY
)
            [ -n "$p" ] && kill "$p" 2>/dev/null
        done
    done
    python3 -c 'import shutil,sys; shutil.rmtree(sys.argv[1], ignore_errors=True)' "$S"
}
trap cleanup EXIT

mkdir -p "$S/home" "$S/bin" "$S/repos/demo/.git"
ln -s "$(command -v uname)" "$S/bin/uname"
passed=0
failed=0
ok() { # name, condition result (0 = pass), detail
    if [ "$2" = 0 ]; then passed=$((passed + 1)); echo "PASS $1"; else failed=$((failed + 1)); echo "FAIL $1 :: ${3:-}"; fi
}
# run <args…>: stdout in $OUT, stderr in $ERR, exit code in $CODE
run() {
    OUT=$(env -i HOME="$S/home" PATH="$S/bin" LANG=C PPM_RS_HOME="$S/rs" "$BIN" "$@" 2>"$S/err")
    CODE=$?
    ERR=$(cat "$S/err")
}
plain() { printf '%s' "$1" | sed 's/\x1b\[[0-9;]*m//g'; }
eq() { [ "$2" = "$3" ]; ok "$1" $? "got [$2] want [$3]"; }
has() { case "$2" in *"$3"*) ok "$1" 0 ;; *) ok "$1" 1 "[$2] lacks [$3]" ;; esac; }
lacks() { case "$2" in *"$3"*) ok "$1" 1 "[$2] has [$3]" ;; *) ok "$1" 0 ;; esac; }
wait_port() { for _ in $(seq 1 60); do ss -Hltn "sport = :$1" | grep -q . && return 0; sleep 0.5; done; return 1; }
json() { python3 -c 'import json,sys; d=json.loads(sys.argv[1]); print(d.get(sys.argv[2], "<absent>"))' "$1" "$2"; }

echo "== T13/C5 status"
run status --json
eq "status --json with nothing running: TS key order, nulls" "$OUT" \
    '{"minimalMode":false,"running":false,"pid":null,"port":null,"host":null,"shareUrl":null,"tunnelPid":null,"tunnelAlive":false,"supervisorPid":null,"supervisorAlive":false,"state":null,"pausedAt":null,"pauseReason":null,"lastCrashError":null,"healthy":false}'
run status
has "status with nothing running" "$OUT" "PPM is not running."

run init --yes --port "$PORT" --scan "$S/repos" --password p98-scratch-pw
eq "init --yes (scratch)" "$CODE" 0 "$ERR"
run config set tunnel.enabled false
eq "config set tunnel.enabled false" "$CODE" 0 "$ERR"

env -i HOME="$S/home" PATH="$S/bin" LANG=C PPM_RS_HOME="$S/rs" "$BIN" __serve__ "$PORT" 127.0.0.1 >"$S/serve.log" 2>&1 &
SERVE=$!
PIDS+=("$SERVE")
wait_port "$PORT"; ok "a supervisorless __serve__ listens" $? "$(tail -3 "$S/serve.log")"
ls "$S/rs" | grep -q '^status.json$'; eq "no status.json for __serve__ (the T13 case)" $? 1
run status --json
eq "status --json finds it: running" "$(json "$OUT" running)" True
eq "status --json: pid is the server" "$(json "$OUT" pid)" "$SERVE"
eq "status --json: port" "$(json "$OUT" port)" "$PORT"
eq "status --json: supervisorPid stays null" "$(json "$OUT" supervisorPid)" None
eq "status --json: healthy" "$(json "$OUT" healthy)" True
eq "status --json: keys in the order TS gives a process it found by pid file" "$(python3 -c 'import json,sys; print(list(json.loads(sys.argv[1]))[:2])' "$OUT")" "['minimalMode', 'running']"
run status
has "status human: server running" "$OUT" "Server:  running (PID: $SERVE)"
has "status human: says there is no supervisor" "$OUT" "no supervisor"
has "status human: local url" "$OUT" "Local:   http://localhost:$PORT/"
kill "$SERVE"; wait "$SERVE" 2>/dev/null
run status
has "after the server stops, status says so" "$OUT" "PPM is not running."

echo "== C13 Commander-style refusals (no banner, stderr, exit 1)"
for c in start stop down restart open upgrade report init; do
    run "$c" --bogus
    eq "$c --bogus: stderr" "$ERR" "error: unknown option '--bogus'"
    eq "$c --bogus: exit" "$CODE" 1
    eq "$c --bogus: stdout empty" "$OUT" ""
done
run start --minimul
eq "start --minimul: did you mean" "$ERR" "error: unknown option '--minimul'
(Did you mean --minimal?)"
run stop now
eq "stop now: surplus operand" "$ERR" "error: too many arguments for 'stop'. Expected 0 arguments but got 1."
run restart --reason
eq "restart --reason without a value" "$ERR" "error: option '--reason <text>' argument missing"
run init -s "$S/repos"
eq "init -s is not an option in TS" "$ERR" "error: unknown option '-s'"
run stop --help
has "stop --help on stdout" "$OUT" "Usage: ppm stop [options]"
eq "stop --help exit" "$CODE" 0

echo "== C9 config"
run config
eq "bare config: exit 1" "$CODE" 1
has "bare config: help on stderr" "$ERR" "Usage: ppm config [options] [command]"
eq "bare config: nothing on stdout" "$OUT" ""
run config frobnicate
eq "config frobnicate" "$ERR" "error: unknown command 'frobnicate'"
run config get
eq "config get without key" "$ERR" "error: missing required argument 'key'"
run config get port
has "config get: bold key, green value, even piped" "$OUT" $'\x1b[1mport\x1b[0m = \x1b[32m'"$PORT"$'\x1b[0m'
run config get no.such.key
eq "config get missing: exit" "$CODE" 1
eq "config get missing: red Error on stderr" "$ERR" $'\x1b[31mError:\x1b[0m Config key "no.such.key" not found'
has "config get missing: Available keys on stdout" "$OUT" "Available keys:"
has "config get missing: keys in cyan" "$OUT" $'  \x1b[36mport\x1b[0m'
run config get tunnel
has "config get object: JSON" "$OUT" '"enabled": false'
run config set port "$PORT2"
has "config set (no server): green Updated" "$OUT" $'\x1b[32mUpdated:\x1b[0m port = '"$PORT2"
has "config set (no server): cyan Saved to" "$OUT" $'\x1b[36mSaved to:\x1b[0m '"$S/rs/ppm-rs.db"
lacks "config set (no server): no Note for port" "$OUT" "Note:"
run config set auth.token leaked
eq "config set secret: red Error, exit 1" "$CODE" 1

echo "== C12 report"
printf '%s\n' '[2026-12-09T10:00:00.000Z] [INFO] hello-info' '[2026-12-09T10:00:01.000Z] [DEBUG] SECRETDEBUGPAYLOAD' >"$S/rs/ppm.log"
run report
has "report falls back to the URL without a browser" "$OUT" "Could not open browser. Copy this URL"
has "report keeps info lines" "$OUT" "hello-info"
lacks "report drops DEBUG lines" "$OUT" "SECRETDEBUGPAYLOAD"
printf '%s\n' '[2026-12-09T10:00:01.000Z] [DEBUG] only-debug' >"$S/rs/ppm.log"
run report
has "report says (empty) when nothing is at info or above" "$OUT" "(empty)"

echo "== T10d PPM_HOME"
A="$S/alias"
env -i HOME="$S/home" PATH="$S/bin" LANG=C PPM_HOME="$A" "$BIN" config set device_name via-ppm-home >/dev/null 2>&1
[ -f "$A/ppm-rs.db" ]; ok "PPM_HOME alone isolates the run (ppm-rs.db lands there)" $?
env -i HOME="$S/home" PATH="$S/bin" LANG=C PPM_HOME="$A" PPM_RS_HOME="$S/rs" "$BIN" config set device_name via-own >/dev/null 2>&1
eq "PPM_RS_HOME wins over PPM_HOME" "$(env -i HOME="$S/home" PATH="$S/bin" LANG=C PPM_RS_HOME="$S/rs" "$BIN" config get device_name 2>/dev/null | sed 's/\x1b\[[0-9;]*m//g' | tail -1)" "device_name = via-own"
env -i HOME="$S/home" PATH="$S/bin" LANG=C PPM_HOME="$S/home/.ppm" "$BIN" config set device_name ts-folder >/dev/null 2>&1
[ ! -e "$S/home/.ppm" ]; ok "PPM_HOME naming TS's own .ppm is never written" $?
[ -f "$S/home/.ppm-rs/ppm-rs.db" ]; ok "…the default ~/.ppm-rs is used instead" $?
# TS's own tests point PPM_HOME at <tmp>/.ppm: that is isolation, never the real folder. The data-path
# guard then refuses any `.ppm` folder, so the run stops with an error and writes nowhere.
rm -f "$S/home/.ppm-rs/ppm-rs.db"
OUT=$(env -i HOME="$S/home" PATH="$S/bin" LANG=C PPM_HOME="$S/scratch/.ppm" "$BIN" config set device_name scratch-ppm 2>&1); CODE=$?
[ "$CODE" -ne 0 ]; ok "a scratch PPM_HOME named .ppm is refused (exit $CODE)" $?
has "…by the data-path guard" "$OUT" "live and symlinked data paths are forbidden"
[ ! -e "$S/home/.ppm-rs/ppm-rs.db" ] && [ ! -e "$S/scratch/.ppm/ppm-rs.db" ]; ok "…and nothing is written, the default ~/.ppm-rs included" $?

echo "== C8 restart of a server that has no supervisor"
run status >/dev/null
env -i HOME="$S/home" PATH="$S/bin" LANG=C PPM_RS_HOME="$S/rs" "$BIN" __serve__ "$PORT2" 127.0.0.1 >"$S/serve2.log" 2>&1 &
OLD=$!
PIDS+=("$OLD")
wait_port "$PORT2"; ok "second __serve__ listens" $? "$(tail -3 "$S/serve2.log")"
printf '{"pid":%s,"port":%s,"host":"127.0.0.1"}' "$OLD" "$PORT2" >"$S/rs/status.json"
run restart
eq "restart: exit" "$CODE" 0 "$ERR"
has "restart: banner lines" "$OUT" "Restarting PPM server..."
has "restart: result" "$OUT" "✓  Restart complete (PID: "
NEW=$(cat "$S/rs/ppm.pid" 2>/dev/null)
PIDS+=("$NEW")
[ -n "$NEW" ] && [ "$NEW" != "$OLD" ]; ok "restart: a new server pid is recorded" $? "old=$OLD new=$NEW"
kill -0 "$OLD" 2>/dev/null; eq "restart: the old server is gone" $? 1
curl -fsS "http://127.0.0.1:$PORT2/api/health" >/dev/null; ok "restart: the new server answers" $?
kill "$NEW" 2>/dev/null
rm -f "$S/rs/status.json" "$S/rs/ppm.pid"
printf '{"port":%s}' "$PORT2" >"$S/rs/status.json"
run restart
has "restart with no pid at all" "$OUT" "No server PID found. Use 'ppm stop && ppm start' instead."
eq "restart with no pid: exit" "$CODE" 1
rm -f "$S/rs/status.json"

echo "== C7 stop --all"
sleep 300 & A1=$!
sleep 300 & A2=$!
PIDS+=("$A1" "$A2")
printf '{"supervisorPid":%s,"pid":%s,"port":1}' "$A1" "$A2" >"$S/rs/status.json"
run stop --all
has "stop --all: header" "$OUT" "Stopping all PPM and cloudflared processes..."
has "stop --all: counts what it went after" "$OUT" "Done. Killed 0 cloudflared + 2 PPM process(es)."
sleep 0.5
kill -0 "$A1" 2>/dev/null; eq "stop --all: supervisor pid stopped" $? 1
kill -0 "$A2" 2>/dev/null; eq "stop --all: server pid stopped" $? 1
[ ! -e "$S/rs/status.json" ]; ok "stop --all: status.json removed" $?

echo "== C4/C8 a real start and down in the scratch home"
run start --port "$PORT"
eq "start: exit" "$CODE" 0 "$ERR | $OUT"
has "start: supervisor line" "$OUT" "Supervisor started (PID: "
has "start: local url" "$OUT" "➜  Local:   http://localhost:$PORT/"
has "start: Commands block" "$OUT" "  Commands:
    ppm restart   Reload config (keeps tunnel URL)
    ppm stop      Stop server & tunnel
    ppm logs -f   Follow server logs"
has "start: tunnel warning (the tunnel is off here)" "$ERR" "Tunnel started but URL not detected yet. Check: ppm status"
run status --json
eq "status: running with a supervisor" "$(json "$OUT" running)" True
run start --port "$PORT"
has "start again: already running" "$OUT" "PPM is already running"
run down
has "down" "$OUT" "PPM stopped."
run status
has "after down" "$OUT" "PPM is not running."

echo
echo "passed=$passed failed=$failed"
[ "$failed" = 0 ]
