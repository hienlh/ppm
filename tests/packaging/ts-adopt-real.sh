#!/bin/sh
# The first start of ppm-rs in PPM 0.27's folder, against the real TS builds (ppm/100), and the way back.
#
# For each published TS schema — v0.26.52 (v88), v0.27.0-beta.4 (v89), v0.27.0 (v90) — in a scratch PPM_HOME:
#   1. TS's own CLI creates its database and adds a project and a config value (no server runs);
#   2. this build's CLI refuses to read the projects and changes nothing (ppm/262); `ppm start` adopts TS's
#      database: the project is there, `ppm-rs.db` exists, `ppm.db` is now `ppm.db.bak-v<schema>-<date>`, byte for
#      byte what TS left;
#   3. the way back (docs/upgrade-from-0.27.md): this build's database moved aside, the backup renamed back, and
#      TS's CLI of the same version reads its project and config value again;
#   4. the failed case: a database too old (schema forced to v87) is refused and nothing in the folder changes;
#   5. with PPM_RS_HOME set, no `.ppm` folder is touched (PPM_HOME's nor the user's).
#
# Usage: tests/packaging/ts-adopt-real.sh <ppm-server binary> [ts repo, default ~/Projects/ppm]
# Needs bun and the TS repository's node_modules. Touches nothing outside its own temp folder.
set -eu
bin=${1:?usage: ts-adopt-real.sh <ppm-server binary> [ts repo]}
ts_repo=${2:-$HOME/Projects/ppm}
bin=$(cd "$(dirname "$bin")" && pwd)/$(basename "$bin")
work=$(mktemp -d "${TMPDIR:-/tmp}/ppm-ts-adopt.XXXXXX")
trap 'rm -rf "$work"' EXIT
date=$(date -u +%Y%m%d)
fail() { echo "FAIL: $*" >&2; exit 1; }
# `config get` prints `port = 488`, with colours from TS's CLI: keep the value only.
plain() { sed 's/\x1b\[[0-9;]*m//g; s/^port = //'; }

# A clean environment: nothing of the caller's PPM (PPM_RS_HOME, PPM_PROFILE, an instance id) leaks in.
run_in() { home=$1; shift; env -i HOME="$work/user" PATH="$PATH" PPM_HOME="$home" "$@"; }
# Only `ppm start` moves 0.27's data in (ppm/262): any other command refuses and changes nothing. `start` imports
# before it starts the server in the background, so the server is stopped again at once.
adopt_by_start() {
    a_home=$1; a_port=$2
    a_out=$(run_in "$a_home" "$bin" start -p "$a_port" 2>&1); a_rc=$?
    run_in "$a_home" "$bin" stop >/dev/null 2>&1 || true
    echo "$a_out"
    return $a_rc
}

for pair in v0.26.52:88 v0.27.0-beta.4:89 v0.27.0:90; do
    tag=${pair%%:*}
    schema=${pair##*:}
    src="$work/ts-$schema"
    mkdir -p "$src" "$work/user"
    git -C "$ts_repo" archive "$tag" src assets package.json tsconfig.json | tar -x -C "$src"
    ln -s "$ts_repo/node_modules" "$src/node_modules"
    ts() { home=$1; shift; (cd "$src" && run_in "$home" bun src/index.ts "$@"); }

    home="$work/home-$schema/.ppm"   # a scratch `.ppm`, as TS's own tests use: PPM_HOME is followed there
    mkdir -p "$home" "$work/proj-$schema"
    ts "$home" projects add "$work/proj-$schema" --name "alpha-$schema" >/dev/null 2>&1 || fail "$tag: TS could not add a project"
    ts "$home" config set port 4$schema >/dev/null 2>&1 || fail "$tag: TS could not set the port"
    got=$(sqlite3 -readonly "$home/ppm.db" 'PRAGMA user_version')
    [ "$got" = "$schema" ] || fail "$tag: TS built schema v$got, expected v$schema"
    before=$(cat "$home/ppm.db" | sha256sum)

    listing=$(ls -a "$home" | tr '\n' ' ')
    if out=$(run_in "$home" "$bin" projects list --json 2>&1); then fail "$tag: a CLI command ran before ppm start: $out"; fi
    echo "$out" | grep -q 'run `ppm start`' || fail "$tag: the refusal does not say to run ppm start: $out"
    [ "$(ls -a "$home" | tr '\n' ' ')" = "$listing" ] && [ "$(cat "$home/ppm.db" | sha256sum)" = "$before" ] \
        || fail "$tag: a refused CLI command changed the folder: $(ls -a "$home" | tr '\n' ' ')"
    out=$(adopt_by_start "$home" "3${schema}7") || fail "$tag: ppm start failed: $out"
    out=$(run_in "$home" "$bin" projects list --json 2>&1) || fail "$tag: ppm-rs projects list failed: $out"
    echo "$out" | grep -q "\"alpha-$schema\"" || fail "$tag: the project is not in ppm-rs: $out"
    [ -f "$home/ppm-rs.db" ] || fail "$tag: no ppm-rs.db"
    [ ! -e "$home/ppm.db" ] || fail "$tag: ppm.db was not renamed"
    backup="ppm.db.bak-v$schema-$date"
    [ -f "$home/$backup" ] || fail "$tag: no $backup ($(ls -a "$home" | tr '\n' ' '))"
    [ "$(cat "$home/$backup" | sha256sum)" = "$before" ] || fail "$tag: the backup differs from what TS left"
    port=$(run_in "$home" "$bin" config get port 2>&1 | tail -1 | plain)
    [ "$port" = "4$schema" ] || fail "$tag: ppm-rs reads port '$port'"

    # The way back to 0.27, as docs/upgrade-from-0.27.md says.
    mv "$home/ppm-rs.db" "$home/ppm-rs.db.after-0.28"
    for s in "" -wal -shm; do [ ! -e "$home/$backup$s" ] || mv "$home/$backup$s" "$home/ppm.db$s"; done
    back=$(ts "$home" projects list --json 2>&1) || fail "$tag: TS cannot read its data after the way back: $back"
    echo "$back" | grep -q "\"alpha-$schema\"" || fail "$tag: TS lost its project after the way back: $back"
    port=$(ts "$home" config get port 2>&1 | tail -1 | plain)
    [ "$port" = "4$schema" ] || fail "$tag: TS reads port '$port' after the way back"
    echo "ok $tag (v$schema): imported, kept as $backup, and read again by TS after the way back"
done

# Too old: refused, and the folder is left exactly as it was.
home="$work/home-old"
mkdir -p "$home"
cp "$work/home-90/.ppm/ppm.db" "$home/ppm.db"
sqlite3 "$home/ppm.db" 'PRAGMA user_version=87'
state() { (cd "$home" && ls -a | grep -v '\.adopt\.lock$' && cat ppm.db) | sha256sum; }
before=$(state)
if out=$(adopt_by_start "$home" 3877); then fail "a v87 database was accepted: $out"; fi
echo "$out" | grep -q '0.26.52' || fail "the refusal does not say what to do: $out"
[ "$(state)" = "$before" ] || fail "a refused import changed the folder: $(ls -a "$home" | tr '\n' ' ')"
[ ! -e "$home/ppm-rs.db" ] || fail "a refused import left ppm-rs.db"
[ -z "$(ls -a "$home" | grep importing || true)" ] || fail "a refused import left a stage folder"
echo "ok v87: refused ($out)"

# ppm/112: `ppm backup` and `ppm restore` take the same path as every other command. On data too old to import (the
# supervisor waits on it), a restore would put a ppm-rs.db beside ppm.db, and the next start would never import it.
snap="$work/snap-ppm-rs.db"
cp "$work/home-90/.ppm/ppm-rs.db.after-0.28" "$snap"
for cmd in "restore $snap" "restore --force $snap" "backup"; do
    # shellcheck disable=SC2086 # the command's words
    if out=$(run_in "$home" "$bin" $cmd 2>&1); then fail "ppm $cmd went ahead on a v87 database: $out"; fi
    echo "$out" | grep -q '0.26.52' || fail "ppm $cmd does not say what to do: $out"
    [ "$(state)" = "$before" ] && [ ! -e "$home/ppm-rs.db" ] || fail "ppm $cmd changed the folder: $(ls -a "$home" | tr '\n' ' ')"
done
out=$(run_in "$home" "$bin" restore --list 2>&1) || fail "ppm restore --list failed on a v87 database: $out"
echo "ok v87: ppm restore and ppm backup refused, restore --list answers"

# While PPM 0.27 runs, nothing takes its data over; a restore must not put a ppm-rs.db beside it either. 0.27's server
# is a stand-in that only looks like one (`… __serve__`), named in its status.json.
home="$work/home-running"
mkdir -p "$home"
cp "$work/home-90/.ppm/ppm.db" "$home/ppm.db"
sh -c 'sleep 60; :' __serve__ 4290 &
ts_server=$!
printf '{"pid": %s, "port": 4290}\n' "$ts_server" >"$home/status.json"
before=$(state)
out=$(run_in "$home" "$bin" restore "$snap" 2>&1) && { kill "$ts_server"; fail "ppm restore went ahead while 0.27 runs: $out"; }
kill "$ts_server"
echo "$out" | grep -q 'still running' || fail "ppm restore does not say 0.27 runs: $out"
[ "$(state)" = "$before" ] && [ ! -e "$home/ppm-rs.db" ] || fail "ppm restore changed the folder: $(ls -a "$home" | tr '\n' ' ')"
echo "ok v90 with 0.27 running: ppm restore refused"

# PPM_RS_HOME keeps this build in a folder of its own: no `.ppm` is touched, not PPM_HOME's, not ~/.ppm.
ts_like="$work/user/.ppm"
mkdir -p "$ts_like" "$work/rs"
cp "$work/home-old/ppm.db" "$ts_like/ppm.db"
before=$(cd "$work/user" && find .ppm -type f | sort | xargs sha256sum)
out=$(env -i HOME="$work/user" PATH="$PATH" PPM_RS_HOME="$work/rs" PPM_HOME="$ts_like" "$bin" projects list --json 2>&1) \
    || fail "a run with PPM_RS_HOME failed: $out"
[ "$(cd "$work/user" && find .ppm -type f | sort | xargs sha256sum)" = "$before" ] || fail "PPM_RS_HOME touched a .ppm folder"
[ ! -e "$ts_like/ppm-rs.db" ] || fail "PPM_RS_HOME wrote into PPM_HOME"
echo "ok PPM_RS_HOME: no .ppm touched"
echo PASS
