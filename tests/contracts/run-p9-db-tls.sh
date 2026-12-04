#!/bin/sh
# Paired PostgreSQL / MySQL TLS fixtures: TypeScript oracle on PPM_TS_PORT (8355) against Rust on PPM_RS_PORT (8353).
#   PPM_RS_BINARY=<own target>/ppm-server PPM_REFERENCE=<ppm checkout> tests/contracts/run-p9-db-tls.sh <postgres|mysql> [oracle|paired|check]
# Starts two disposable containers of its own (one that can serve TLS with swappable throwaway certificates, one that never
# offers it; tls-containers.sh) and removes them by their recorded ids on every exit. The servers run in a private network
# namespace and reach the containers through unix-socket relays on the host; those relays record whether each connection was
# really encrypted. Server and CA keys stay outside the sandbox. The clients see only public certificates and their disposable encrypted client key.
set -eu
if [ "${1:-}" != --inside-scope ]; then
    exec systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- "$0" --inside-scope "$@"
fi
shift
engine=${1:?postgres|mysql}; mode=${2:-oracle}
repo=$(cd "$(dirname "$0")/../.." && pwd)
here=$repo/tests/contracts/db-tls
driver=$repo/tests/contracts/db-driver
reference=${PPM_REFERENCE:-"$repo/../ppm"}
binary=${PPM_RS_BINARY:?set PPM_RS_BINARY}
rust_port=${PPM_RS_PORT:-8353}
ts_port=${PPM_TS_PORT:-8355}
[ -x "$binary" ] || { echo "no binary" >&2; exit 1; }
"$driver/preflight.sh"
for port in "$rust_port" "$ts_port"; do
    if ss -Hltn "sport = :$port" | rg -q .; then echo "Port $port is occupied" >&2; exit 1; fi
done
scratch=$(mktemp -d); chmod 700 "$scratch"
priv=$(mktemp -d); chmod 700 "$priv"
mkdir -p "$scratch/home" "$scratch/sock" "$scratch/state" "$scratch/out" "$scratch/source" "$scratch/web" "$scratch/capture" "$scratch/reference" "$scratch/rust"
pids=
cleanup() {
    for p in $pids; do kill "$p" 2>/dev/null || true; done
    "$here/tls-containers.sh" stop "$scratch/state" || true
    python3 -c "import shutil,sys; [shutil.rmtree(p, ignore_errors=True) for p in sys.argv[1:]]" "$scratch" "$priv"
}
trap cleanup EXIT
"$here/certs.sh" "$priv" "$scratch/tls-public"
"$here/tls-containers.sh" start "$engine" "$scratch/state" "$priv"
tls_env=$scratch/state/$engine-tls.env; plain_env=$scratch/state/$engine-plain.env
port_tls=$(sed -n 's/^PORT=//p' "$tls_env"); port_plain=$(sed -n 's/^PORT=//p' "$plain_env")
password=$(sed -n 's/^PASSWORD=//p' "$tls_env"); image=$(sed -n 's/^IMAGE=//p' "$tls_env")
printf '{"engine":"%s","password":"%s","image":"%s"}\n' "$engine" "$password" "$image" > "$scratch/tls.json"
chmod 600 "$scratch/tls.json"
python3 "$here/tls-relay.py" "$scratch/sock/tls.sock" "$port_tls" "$scratch/capture/events.jsonl" tls "$engine" & pids="$pids $!"
python3 "$here/tls-relay.py" "$scratch/sock/plain.sock" "$port_plain" "$scratch/capture/events.jsonl" plain "$engine" & pids="$pids $!"
TLS_PUBLIC_DIR="$scratch/tls-public" python3 "$here/tls-control.py" serve "$scratch/state" "$priv" "$engine" "$scratch/sock/ctl.sock" & pids="$pids $!"
for s in tls plain ctl; do for i in $(seq 1 50); do [ -S "$scratch/sock/$s.sock" ] && break; sleep 0.1; done; done
git -C "$reference" archive b22b8718a85105537545ea20077409a2586a75a9 src packages package.json | tar -x -C "$scratch/source"
"$repo/tests/contracts/reference-version.sh" "$binary" "$scratch/source/package.json"
mkdir -p "$scratch/source/scripts/converters" "$scratch/source/node_modules" "$scratch/source/dist/web"
echo '<!doctype html>' > "$scratch/web/index.html"
if [ "$engine" = mysql ]; then
    (cd "$reference" && bun build node_modules/mysql2/promise.js --target bun --format esm --outfile "$scratch/mysql-driver.js" >/dev/null)
    sha=$(sha256sum "$scratch/mysql-driver.js" | cut -d' ' -f1); bytes=$(stat -c %s "$scratch/mysql-driver.js")
    d=$scratch/reference/db-drivers/mysql; mkdir -p "$d"
    cp "$scratch/mysql-driver.js" "$d/driver-$(echo "$sha" | cut -c1-12).js"
    printf '{"id":"mysql","package":"mysql2","version":"3.24.4","file":"driver-%s.js","sha256":"%s","bytes":%s,"installedAt":"2026-01-01T00:00:00.000Z"}\n' "$(echo "$sha" | cut -c1-12)" "$sha" "$bytes" > "$d/driver.json"
fi
status=0
echo "=== $engine/tls ($mode)"
bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
    --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
    --bind "$scratch" /scratch --ro-bind "$scratch/source" /oracle \
    --ro-bind "$reference/node_modules" /oracle/node_modules --ro-bind "$reference/node_modules" /node_modules --ro-bind "$scratch/web" /oracle/dist/web \
    --ro-bind "$(command -v bun)" /tools/bun --ro-bind "$binary" /tools/ppm-server \
    --ro-bind "$here" /contracts/db-tls --ro-bind "$repo/scripts/converters" /oracle/scripts/converters \
    --ro-bind "$driver/relay.py" /tools/relay.py \
    --ro-bind "$scratch/web" /app/dist/web --ro-bind "$repo/src" /app/src --ro-bind "$repo/packages" /app/packages --ro-bind "$repo/scripts" /app/scripts --ro-bind "$reference/node_modules" /app/node_modules \
    --chdir /oracle \
    --setenv SHELL /bin/bash --setenv PATH /tools:/usr/bin --setenv HOME /scratch/home \
    --setenv PPM_RS_PORT "$rust_port" --setenv PPM_TS_PORT "$ts_port" --setenv PPM_HOME /scratch/reference --setenv PPM_RS_HOME /scratch/rust \
    --setenv DB_RELAY_TLS_PORT 15432 --setenv DB_RELAY_PLAIN_PORT 15433 \
    /bin/sh -ec '
    python3 /tools/relay.py tcp2unix $DB_RELAY_TLS_PORT /scratch/sock/tls.sock &
    r1=$!
    python3 /tools/relay.py tcp2unix $DB_RELAY_PLAIN_PORT /scratch/sock/plain.sock &
    r2=$!
    bun src/server/index.ts __serve__ $PPM_TS_PORT 127.0.0.1 >/scratch/reference.log 2>&1 &
    old=$!
    cd /app
    /tools/ppm-server >/scratch/rust.log 2>&1 &
    new=$!
    trap "kill $old $new $r1 $r2 2>/dev/null || true" EXIT
    for i in $(seq 1 150); do
      if curl -fs http://127.0.0.1:$PPM_TS_PORT/api/health >/dev/null && curl -fs http://127.0.0.1:$PPM_RS_PORT/api/health >/dev/null; then break; fi
      sleep 0.2
    done
    cd /oracle
    bun /contracts/db-tls/harness.mjs '"$engine $mode"'
  ' || status=1
mkdir -p "$here/oracle"
if [ "$mode" = oracle ]; then cp "$scratch"/out/*.json "$here/oracle/" 2>/dev/null || true; fi
[ "$status" = 0 ] || { tail -n 20 "$scratch/reference.log" "$scratch/rust.log" 2>/dev/null | cut -c1-300 || true; }
exit $status
