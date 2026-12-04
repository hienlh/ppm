#!/bin/sh
# Paired PostgreSQL / MySQL driver fixtures: TypeScript oracle on PPM_TS_PORT (8365) against Rust on PPM_RS_PORT (8363).
#   PPM_RS_BINARY=<own target>/ppm-server PPM_REFERENCE=<ppm checkout> tests/contracts/run-p9-db-driver.sh <postgres|mysql> <suite|all> [oracle|paired|check]
# Suites: connections introspection query-edit rollback exports audit mcp.
# The only external thing it touches is ONE disposable container it starts itself (db-driver/containers.sh), which is
# removed by its recorded id on every exit. The servers run in a private network namespace and reach that container through
# a unix-socket relay, so neither can see the host's loopback (a live PPM included).
set -eu
if [ "${1:-}" != --inside-scope ]; then
    exec systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- "$0" --inside-scope "$@"
fi
shift
engine=${1:?postgres|mysql|sqlite}; want=${2:-all}; mode=${3:-oracle}
repo=$(cd "$(dirname "$0")/../.." && pwd)
here=$repo/tests/contracts/db-driver
reference=${PPM_REFERENCE:-"$repo/../ppm"}
binary=${PPM_RS_BINARY:?set PPM_RS_BINARY}
rust_port=${PPM_RS_PORT:-8363}
ts_port=${PPM_TS_PORT:-8365}
all_suites="connections introspection query-edit rollback exports audit mcp structure-edit"
[ "$engine" = sqlite ] && all_suites="sqlite-saved sqlite-query-edit sqlite-structure exports audit rollback sqlite-file-door sqlite-door-edges structure-edit"
[ "$want" = all ] && want="$all_suites structure-commands job-exports job-imports"
[ -x "$binary" ] || { echo "no binary" >&2; exit 1; }
"$here/preflight.sh"
for port in "$rust_port" "$ts_port"; do
    if ss -Hltn "sport = :$port" | rg -q .; then echo "Port $port is occupied" >&2; exit 1; fi
done
scratch=$(mktemp -d); chmod 700 "$scratch"
mkdir -p "$scratch/home" "$scratch/sock" "$scratch/state" "$scratch/out" "$scratch/source" "$scratch/web"
relay_pid=
cleanup() {
    [ -n "$relay_pid" ] && kill "$relay_pid" 2>/dev/null || true
    "$here/containers.sh" stop "$scratch/state" || true
    python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1])" "$scratch"
}
trap cleanup EXIT
if [ "$engine" != sqlite ]; then
"$here/containers.sh" start "$engine" "$scratch/state"
. "$scratch/state/$engine.env"
printf '{"engine":"%s","port":%s,"password":"%s","image":"%s"}\n' "$engine" "$PORT" "$PASSWORD" "$IMAGE" > "$scratch/db.json"
chmod 600 "$scratch/db.json"
python3 "$here/relay.py" unix2tcp "$scratch/sock/db.sock" "$PORT" &
relay_pid=$!
for i in $(seq 1 50); do [ -S "$scratch/sock/db.sock" ] && break; sleep 0.1; done
fi
git -C "$reference" archive b22b8718a85105537545ea20077409a2586a75a9 src packages package.json | tar -x -C "$scratch/source"
"$repo/tests/contracts/reference-version.sh" "$binary" "$scratch/source/package.json"
mkdir -p "$scratch/source/scripts/converters" "$scratch/source/node_modules" "$scratch/source/dist/web"
echo '<!doctype html>' > "$scratch/web/index.html"
# The MySQL driver is installed the way PPM would, from the pinned package, but without the network: bundled once here.
sha=; bytes=
if [ "$engine" = mysql ]; then
(cd "$reference" && bun build node_modules/mysql2/promise.js --target bun --format esm --outfile "$scratch/mysql-driver.js" >/dev/null)
sha=$(sha256sum "$scratch/mysql-driver.js" | cut -d' ' -f1)
bytes=$(stat -c %s "$scratch/mysql-driver.js")
fi
status=0
for suite in $want; do
    echo "=== $engine/$suite ($mode)"
    rm -rf "$scratch/reference" "$scratch/rust"
    mkdir -p "$scratch/reference" "$scratch/rust"
    if [ "$engine" = mysql ]; then
        d=$scratch/reference/db-drivers/mysql; mkdir -p "$d"
        cp "$scratch/mysql-driver.js" "$d/driver-$(echo "$sha" | cut -c1-12).js"
        printf '{"id":"mysql","package":"mysql2","version":"3.24.4","file":"driver-%s.js","sha256":"%s","bytes":%s,"installedAt":"2026-01-01T00:00:00.000Z"}\n' "$(echo "$sha" | cut -c1-12)" "$sha" "$bytes" > "$d/driver.json"
    fi
    set --
    if [ "$suite" = mcp ]; then
        set -- --ro-bind "$repo/tests/e2e" /fixtures --ro-bind "$reference/node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude" /tools/claude --setenv PPM_CONTRACT p9-db-mcp
    fi
    bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
        --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
        --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
        --bind "$scratch" /scratch --ro-bind "$scratch/source" /oracle \
        --ro-bind "$reference/node_modules" /oracle/node_modules --ro-bind "$reference/node_modules" /node_modules --ro-bind "$scratch/web" /oracle/dist/web \
        --ro-bind "$(command -v bun)" /tools/bun --ro-bind "$binary" /tools/ppm-server \
        --ro-bind "$here" /contracts/db-driver --ro-bind "$repo/scripts/converters" /oracle/scripts/converters \
        --ro-bind "$scratch/web" /app/dist/web --ro-bind "$repo/src" /app/src --ro-bind "$repo/packages" /app/packages --ro-bind "$repo/scripts" /app/scripts --ro-bind "$reference/node_modules" /app/node_modules \
        --chdir /oracle \
        --setenv SHELL /bin/bash --setenv PATH /tools:/usr/bin --setenv HOME /scratch/home \
        --setenv PPM_RS_PORT "$rust_port" --setenv PPM_TS_PORT "$ts_port" --setenv PPM_HOME /scratch/reference --setenv PPM_RS_HOME /scratch/rust \
        --setenv DB_RELAY_PORT 15432 \
        "$@" /bin/sh -ec '
        relay=
        if [ -S /scratch/sock/db.sock ]; then python3 /contracts/db-driver/relay.py tcp2unix $DB_RELAY_PORT /scratch/sock/db.sock & relay=$!; fi
        if [ "${PPM_CONTRACT:-}" = p9-db-mcp ]; then
            bun /fixtures/start-chat-fixture.ts &
            fake=$!
            trap "kill $fake $relay 2>/dev/null || true" EXIT
            for i in $(seq 1 100); do [ -s /scratch/fixture-url ] && break; sleep .05; done
            ANTHROPIC_BASE_URL=$(cat /scratch/fixture-url)
            export ANTHROPIC_BASE_URL ANTHROPIC_API_KEY=fixture-only-key CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1
        fi
        bun src/server/index.ts __serve__ $PPM_TS_PORT 127.0.0.1 >/scratch/reference.log 2>&1 &
        old=$!
        cd /app
        /tools/ppm-server >/scratch/rust.log 2>&1 &
        new=$!
        trap "kill $old $new $relay ${fake:-} 2>/dev/null || true" EXIT
        for i in $(seq 1 150); do
          if curl -fs http://127.0.0.1:$PPM_TS_PORT/api/health >/dev/null && curl -fs http://127.0.0.1:$PPM_RS_PORT/api/health >/dev/null; then break; fi
          sleep 0.2
        done
        cd /oracle
        bun /contracts/db-driver/harness.mjs '"$engine $suite $mode"'
      ' || status=1
    if [ "$mode" = oracle ]; then cp "$scratch"/out/*.json "$here/oracle/" 2>/dev/null || true; fi
    # Logs of a failed suite stay readable next to the results.
    [ "$status" = 0 ] || { tail -n 20 "$scratch/reference.log" "$scratch/rust.log" 2>/dev/null | cut -c1-300 || true; }
done
exit $status
