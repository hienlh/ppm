#!/bin/sh
# The first start of ppm-rs on a PPM 0.26.52 / 0.27 folder that has been used (ppm/100, plan §7.2 item 5).
#
# ts-adopt-real.sh proves the adoption on one project and one setting; this one fills each TS build's folder the way a
# user's looks — with that tag's own CLI and its own server (`__serve__`), never a copy of anyone's `~/.ppm`:
#   three projects, a tag, two chats, two SQLite connections, a script schedule and a prompt schedule, a public and a
#   Secure vault item with an attachment, and a dev-linked extension that writes into its data folder and saves a
#   `globalState` value. The server is stopped with the newest rows still in `ppm.db-wal`, as a running 0.27 leaves them.
# Then this build's CLI adopts the folder, and for each tag:
#   - every group has the same number of rows on both sides (TS's counted from a copy of `ppm.db` + `-wal`);
#   - the vault attachment's file is in this build's vault folder, the extension's data folder is where both builds
#     look for it (`extension-data/__<scope>__<name>`), its saved value crossed, and the script schedule kept its code;
#   - `import-snapshot --json` on a copy of the same data reports no warning and skips nothing but the one obsolete
#     config flag.
#
# Usage: tests/packaging/ts-adopt-rich.sh <ppm-server binary> [ts repo, default ~/Projects/ppm]
# Needs bun, curl, sqlite3, python3 and the TS repository's node_modules. Touches nothing outside its own temp folder;
# the TS server it starts is stopped by the PID it saved.
set -eu
bin=${1:?usage: ts-adopt-rich.sh <ppm-server binary> [ts repo]}
ts_repo=${2:-$HOME/Projects/ppm}
bin=$(cd "$(dirname "$bin")" && pwd)/$(basename "$bin")
work=$(mktemp -d "${TMPDIR:-/tmp}/ppm-ts-adopt-rich.XXXXXX")
server_pid=
stop_server() {
    if [ -n "$server_pid" ]; then
        kill "$server_pid" 2>/dev/null || true
        wait "$server_pid" 2>/dev/null || true
        server_pid=
    fi
}
trap 'stop_server; rm -rf "$work"' EXIT
date=$(date -u +%Y%m%d)
fail() { echo "FAIL: $*" >&2; exit 1; }
plain() { sed 's/\x1b\[[0-9;]*m//g'; }
free_port() { python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'; }
run_in() { home=$1; shift; env -i HOME="$work/user" PATH="$PATH" PPM_HOME="$home" "$@"; }
count() { sqlite3 "$1" "SELECT count(*) FROM $2" 2>/dev/null || echo 0; }

# The extension every tag links: it writes into its data folder and saves a value, as real extensions do.
ext="$work/ext-demo"
mkdir -p "$ext" "$work/user"
cat > "$ext/package.json" <<'EOF'
{ "name": "@p100c/ext-demo", "version": "1.0.0", "main": "index.js", "engines": { "ppm": ">=0.1.0" },
  "ppm": { "displayName": "Demo" }, "activationEvents": ["*"] }
EOF
cat > "$ext/index.js" <<'EOF'
const { writeFileSync, mkdirSync } = require("node:fs");
exports.activate = async function (context) {
  mkdirSync(context.globalStoragePath, { recursive: true });
  writeFileSync(context.globalStoragePath + "/data.json", JSON.stringify({ written: "by 0.27" }));
  await context.globalState.update("count", 3);
};
EOF
echo 'export default async (ctx) => { await ctx.state.set({ n: 1 }); }' > "$work/tick.mjs"
python3 -c "import base64,sys; sys.stdout.buffer.write(base64.b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=='))" > "$work/dot.png"

# TS table -> ppm-rs table, compared row for row.
groups="projects:projects session_metadata:chat_sessions connections:saved_sqlite schedules:schedules
project_tags:project_tags vault_keys:vault_keys vault_items:vault_items vault_attachments:vault_attachments
extension_storage:extension_state"

for pair in v0.26.52:88 v0.27.0-beta.4:89 v0.27.0:90; do
    tag=${pair%%:*}
    schema=${pair##*:}
    src="$work/ts-$schema"
    mkdir -p "$src"
    git -C "$ts_repo" archive "$tag" src assets package.json tsconfig.json | tar -x -C "$src"
    ln -s "$ts_repo/node_modules" "$src/node_modules"
    # TS's CLI; its output is kept for the failure message, and its exit status is the command's.
    ts() { home=$1; shift; (cd "$src" && run_in "$home" bun src/index.ts "$@") >"$work/ts.out" 2>&1 \
        || fail "$tag: ppm $*: $(plain <"$work/ts.out" | tail -3)"; }
    home="$work/home-$schema/.ppm"
    mkdir -p "$home"

    # 1. With no server running, TS's CLI writes its database directly.
    for p in alpha beta gamma; do
        mkdir -p "$work/proj-$schema/$p"
        ts "$home" projects add "$work/proj-$schema/$p" --name "$p-$schema"
    done
    ts "$home" config set port 4$schema
    ts "$home" tags add work -p "alpha-$schema"
    ts "$home" chat create -p "alpha-$schema" --provider claude -t "First chat"
    ts "$home" chat create -p "beta-$schema" --provider claude -t "Second chat"
    for n in one two; do
        ts "$home" db add -n "sqlite-$n" -t sqlite -f "$work/$n-$schema.sqlite"
    done
    ts "$home" schedule add --name tick --cron "0 * * * *" --project "alpha-$schema" --script "$work/tick.mjs"
    ts "$home" schedule add --name agent --cron "0 7 * * *" --project "beta-$schema" --prompt "say hi"
    got=$(sqlite3 -readonly "$home/ppm.db" 'PRAGMA user_version')
    [ "$got" = "$schema" ] || fail "$tag: TS built schema v$got, expected v$schema"

    # 2. TS's own server for what only it can write: the vault and a linked extension.
    port=$(free_port)
    (cd "$src" && exec env -i HOME="$work/user" PATH="$PATH" PPM_HOME="$home" bun src/index.ts __serve__ "$port" 127.0.0.1) \
        >"$work/serve-$schema.log" 2>&1 &
    server_pid=$!
    up=
    for _ in $(seq 1 120); do
        if curl -fs "http://127.0.0.1:$port/api/health" >/dev/null 2>&1; then up=1; break; fi
        sleep 0.5
    done
    [ -n "$up" ] || fail "$tag: TS server did not start: $(tail -5 "$work/serve-$schema.log")"
    token=$(sqlite3 -readonly "$home/ppm.db" "SELECT json_extract(value,'\$.token') FROM config WHERE key='auth'")
    api() { curl -fsS -H "Authorization: Bearer $token" "$@"; }
    base="http://127.0.0.1:$port/api/vault"
    pw='correct horse battery'
    api -H 'Content-Type: application/json' -X POST "$base/tiers/secure/enable" -d "{\"password\":\"$pw\"}" >/dev/null \
        || fail "$tag: enable the Secure tier"
    api -H 'Content-Type: application/json' -X POST "$base/items" \
        -d '{"tier":"public","name":"pub-key","kind":"other","value":"plain value"}' >/dev/null || fail "$tag: public item"
    item=$(api -H 'Content-Type: application/json' -X POST "$base/items" \
        -d "{\"tier\":\"secure\",\"name\":\"api-key\",\"kind\":\"other\",\"value\":\"s3cr3t-value\",\"password\":\"$pw\"}" \
        | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["id"])') || fail "$tag: secure item"
    api -X POST "$base/items/$item/files" -F "file=@$work/dot.png;type=image/png" --form-string "password=$pw" >/dev/null \
        || fail "$tag: attachment"
    ts "$home" ext dev "$ext"
    saved=
    for _ in $(seq 1 60); do
        if [ -f "$home/extension-data/__p100c__ext-demo/data.json" ] \
            && [ "$(sqlite3 -readonly "$home/ppm.db" "SELECT count(*) FROM extension_storage" 2>/dev/null)" = 1 ]; then
            saved=1; break
        fi
        sleep 0.5
    done
    [ -n "$saved" ] || fail "$tag: the extension did not activate: $(ls -R "$home/extension-data" 2>&1 | tr '\n' ' ')"
    stop_server

    # 3. TS's numbers, from a copy of the database with its -wal (a read must not touch what is adopted).
    mkdir -p "$work/count-$schema"
    cp "$home/ppm.db" "$work/count-$schema/ppm.db"
    [ ! -f "$home/ppm.db-wal" ] || cp "$home/ppm.db-wal" "$work/count-$schema/ppm.db-wal"
    tsdb="$work/count-$schema/ppm.db"
    ts_ext=$(sqlite3 "$tsdb" "SELECT count(*) FROM extensions WHERE id <> '@ppm/ext-git-graph'")
    [ "$(count "$tsdb" vault_attachments)" = 1 ] && [ "$ts_ext" = 1 ] || fail "$tag: TS's folder is not filled as expected"

    # import-snapshot on another copy of the same data: no warning, nothing skipped.
    mkdir -p "$work/snap-$schema/user"
    cp -a "$home" "$work/snap-$schema/user/.ppm"
    report=$(env -i HOME="$work/snap-$schema/user" PATH="$PATH" PPM_RS_HOME="$work/snap-$schema/rs" "$bin" import-snapshot \
        --from "$work/snap-$schema/user/.ppm/ppm.db" --source-home "$work/snap-$schema/user/.ppm" --json 2>&1) \
        || fail "$tag: import-snapshot failed: $report"
    echo "$report" | python3 -c '
import json, sys
t = sys.stdin.read(); d = json.loads(t[t.find("{"):])
# config_obsolete is the ppmbot_migrated flag of 0.27, which nothing in 0.28 reads (settings_config.rs).
other = {k: v for k, v in (d.get("skipped") or {}).items() if k != "config_obsolete"}
if d.get("warnings") or other:
    sys.exit("warnings=%s skipped=%s" % (d.get("warnings"), d.get("skipped")))' || fail "$tag: import-snapshot reported problems"

    # 4. This build adopts the folder: only `ppm start` does (ppm/262), and the server it starts is stopped again.
    out=$(run_in "$home" "$bin" start -p "3${schema}8" 2>&1) || fail "$tag: ppm start failed: $out"
    run_in "$home" "$bin" stop >/dev/null 2>&1 || true
    out=$(run_in "$home" "$bin" projects list --json 2>&1) || fail "$tag: ppm-rs projects list failed: $out"
    [ -f "$home/ppm-rs.db" ] && [ -f "$home/ppm.db.bak-v$schema-$date" ] || fail "$tag: not adopted ($(ls -a "$home" | tr '\n' ' '))"
    rs="$home/ppm-rs.db"
    line=""
    for g in $groups; do
        a=$(count "$tsdb" "${g%%:*}")
        b=$(sqlite3 -readonly "$rs" "SELECT count(*) FROM ${g##*:}")
        [ "$a" = "$b" ] || fail "$tag: ${g%%:*}=$a in TS but ${g##*:}=$b in ppm-rs"
        [ "$a" != 0 ] || fail "$tag: ${g%%:*} is empty, so it proves nothing"
        line="$line ${g##*:}=$b"
    done
    rs_ext=$(sqlite3 -readonly "$rs" "SELECT count(*) FROM extension_catalog WHERE id <> '@ppm/ext-git-graph'")
    [ "$rs_ext" = "$ts_ext" ] || fail "$tag: extensions=$ts_ext in TS but $rs_ext in ppm-rs"
    port_now=$(run_in "$home" "$bin" config get port 2>&1 | tail -1 | plain | sed 's/^port = //')
    [ "$port_now" = "4$schema" ] || fail "$tag: ppm-rs reads port '$port_now'"

    for fid in $(sqlite3 -readonly "$rs" "SELECT file_id FROM vault_attachments"); do
        [ -f "$home/vault-files/$fid.bin" ] || fail "$tag: vault file $fid is not in ppm-rs's vault folder"
    done
    value=$(sqlite3 -readonly "$rs" "SELECT value FROM extension_state WHERE id='@p100c/ext-demo' AND scope='global' AND key='count'")
    [ "$value" = 3 ] || fail "$tag: the extension's saved value reads '$value'"
    [ -f "$home/extension-data/__p100c__ext-demo/data.json" ] || fail "$tag: the extension's data folder moved"
    [ ! -e "$home/extension-data/@p100c" ] || fail "$tag: a second data folder under the raw id appeared"
    sqlite3 -readonly "$rs" "SELECT script FROM schedules WHERE name='tick'" | grep -q 'ctx.state.set' \
        || fail "$tag: the script schedule lost its code"
    echo "ok $tag (v$schema):$line extensions=$rs_ext; vault file, extension data and value, schedule code kept; no import warning"
done
echo PASS
