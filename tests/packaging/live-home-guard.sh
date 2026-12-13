#!/bin/bash
# Which folder a ppm-rs server runs in for each mix of PPM_RS_HOME / PPM_HOME, and that a server started by hand
# refuses a folder whose database a live PPM already holds (ppm/271).
#
# The 13/12/2026 case: a live PPM started with PPM_RS_HOME=~/.ppm-rs hands that variable to every chat and terminal it
# spawns; a script there that isolates itself with PPM_HOME=$(mktemp -d) still landed in the live folder, because
# PPM_RS_HOME wins. Here the "live" PPM is a server in a scratch folder of this run, never the user's.
#
#   1. PPM_RS_HOME only      -> runs in PPM_RS_HOME
#   2. PPM_HOME only         -> runs in PPM_HOME
#   3. neither               -> runs in $HOME/.ppm (HOME is a scratch folder)
#   4. both, nothing live    -> runs in PPM_RS_HOME, PPM_HOME untouched
#   5. both, PPM_RS_HOME live (the 13/12 case) -> refused, the message names both variables; neither folder changes
#   6. PPM_HOME only, naming the live folder   -> refused
#   7. PPM_ALLOW_PROD_DB=1 with case 5          -> starts
#   8. the `token` dev door on the live folder  -> answers (the contract suites ask a running scratch server)
#
# Usage: tests/packaging/live-home-guard.sh <ppm-server binary>. Touches nothing outside its own temp folder and kills
# only the pids it started.
set -u
bin=${1:?usage: live-home-guard.sh <ppm-server binary>}
bin=$(cd "$(dirname "$bin")" && pwd)/$(basename "$bin")
# realpath: macOS /tmp is a link, and ppm-rs refuses a PPM_RS_HOME reached through one.
work=$(cd "$(mktemp -d "${TMPDIR:-/tmp}/ppm-live-guard.XXXXXX")" && pwd -P)
pids=()
cleanup() { for p in ${pids[@]+"${pids[@]}"}; do kill "$p" 2>/dev/null; done; sleep 0.5; rm -rf "$work"; }
trap cleanup EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
mkdir -p "$work/user"

# Starts `__serve__ <port>` with the given VAR=value words in a clean environment (nothing of the caller's PPM leaks
# in) and echoes its pid. `env` is started directly, not through a shell function, so that `$!` is the server itself
# (env execs it): a backgrounded function would put a subshell's pid in `$!` and leave the server orphaned on cleanup.
start_server() {
    port=$1; log=$2; shift 2
    env -i HOME="$work/user" PATH="/usr/bin:/bin" "$@" "$bin" __serve__ "$port" 127.0.0.1 >"$log" 2>&1 &
    echo $!
}

# Waits until `<dir>/server-endpoint.ppm-rs.db.<pid>.json` exists (the server is up) or the pid exits.
wait_up() {
    dir=$1; pid=$2
    for _ in $(seq 1 600); do
        [ -e "$dir/server-endpoint.ppm-rs.db.$pid.json" ] && return 0
        kill -0 "$pid" 2>/dev/null || return 1
        sleep 0.1
    done
    return 1
}

# Waits up to 30 s for a pid to exit (a refused server first waits 10 s for the holder to go); echoes `exited` or `running`. (Started inside `$(...)`, it is not this shell's
# child, so `wait` cannot reap it: the log says why it stopped.)
wait_exit() {
    pid=$1
    for _ in $(seq 1 300); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
    if kill -0 "$pid" 2>/dev/null; then echo running; else echo exited; fi
}

stop() {
    kill "$1" 2>/dev/null
    for _ in $(seq 1 50); do kill -0 "$1" 2>/dev/null || return 0; sleep 0.1; done
}

# Runs a server that must start in <expect dir>; checks nothing appeared in <untouched dirs...>.
expect_starts() {
    name=$1 port=$2 expect=$3; shift 3
    untouched=(); envs=()
    while [ $# -gt 0 ] && [ "$1" != -- ]; do envs+=("$1"); shift; done
    [ $# -gt 0 ] && shift
    untouched=("$@")
    pid=$(start_server "$port" "$work/$name.log" ${envs[@]+"${envs[@]}"}); pids+=("$pid")
    wait_up "$expect" "$pid" || fail "$name: server did not come up in $expect: $(tail -5 "$work/$name.log")"
    [ -e "$expect/ppm-rs.db" ] || fail "$name: no ppm-rs.db in $expect"
    for d in ${untouched[@]+"${untouched[@]}"}; do
        [ -z "$(ls -A "$d" 2>/dev/null)" ] || fail "$name: $d was written: $(ls -A "$d")"
    done
    stop "$pid"
    echo "ok $name"
}

mkdir -p "$work/p1rs" "$work/p2ppm" "$work/p4rs" "$work/p4ppm"
expect_starts 1-rs-only 18431 "$work/p1rs" PPM_RS_HOME="$work/p1rs" -- "$work/user/.ppm"
expect_starts 2-ppm-only 18433 "$work/p2ppm" PPM_HOME="$work/p2ppm" -- "$work/user/.ppm"
expect_starts 3-neither 18435 "$work/user/.ppm"
expect_starts 4-both 18437 "$work/p4rs" PPM_RS_HOME="$work/p4rs" PPM_HOME="$work/p4ppm" -- "$work/p4ppm"

# The "live" PPM of this run.
live="$work/live"; scratch="$work/scratch"
mkdir -p "$live" "$scratch"
lpid=$(start_server 18439 "$work/live.log" PPM_RS_HOME="$live"); pids+=("$lpid")
wait_up "$live" "$lpid" || fail "the live server did not come up: $(tail -5 "$work/live.log")"
snapshot() { (cd "$live" && find . -type f ! -name '*.log' ! -name '*-wal' ! -name '*-shm' | sort); }
before=$(snapshot)

# 5. The 13/12 case.
spid=$(start_server 18441 "$work/5.log" PPM_RS_HOME="$live" PPM_HOME="$scratch")
rc=$(wait_exit "$spid")
[ "$rc" = exited ] || { kill "$spid" 2>/dev/null; fail "5: the scratch server started in the live folder (rc=$rc)"; }
grep -q "refusing to start: a running PPM (pid $lpid)" "$work/5.log" || fail "5: no refusal naming the live pid: $(cat "$work/5.log")"
grep -q "PPM_HOME is set to $scratch, but PPM_RS_HOME is set too and wins" "$work/5.log" || fail "5: the refusal does not explain the variables: $(cat "$work/5.log")"
[ ! -e "$live/server-endpoint.ppm-rs.db.$spid.json" ] || fail "5: the refused server published an endpoint in the live folder"
[ "$(snapshot)" = "$before" ] || fail "5: the live folder changed: $(diff <(echo "$before") <(snapshot))"
[ -z "$(ls -A "$scratch")" ] || fail "5: the scratch folder was written"
echo "ok 5-both-live-refused"

# 6. PPM_HOME alone naming the live folder.
spid=$(start_server 18443 "$work/6.log" PPM_HOME="$live")
rc=$(wait_exit "$spid")
[ "$rc" = exited ] || { kill "$spid" 2>/dev/null; fail "6: started in the live folder (rc=$rc)"; }
grep -q "refusing to start" "$work/6.log" || fail "6: no refusal: $(cat "$work/6.log")"
[ "$(snapshot)" = "$before" ] || fail "6: the live folder changed"
echo "ok 6-ppm-home-live-refused"

# 7. The escape hatch.
opid=$(start_server 18445 "$work/7.log" PPM_RS_HOME="$live" PPM_HOME="$scratch" PPM_ALLOW_PROD_DB=1); pids+=("$opid")
wait_up "$live" "$opid" || fail "7: PPM_ALLOW_PROD_DB=1 did not let the server start: $(tail -5 "$work/7.log")"
stop "$opid"
echo "ok 7-override"

# 8. The token dev door reads the live database's token and is not refused.
tok=$(env -i HOME="$work/user" PATH="/usr/bin:/bin" PPM_RS_HOME="$live" PPM_RS_DEV_DOORS=1 "$bin" token 2>"$work/8.log") \
    || fail "8: the token door was refused: $(cat "$work/8.log")"
[ -n "$tok" ] || fail "8: the token door printed nothing"
echo "ok 8-token-door"

stop "$lpid"
echo "PASS live-home-guard"
