#!/bin/sh
# Paired TS (76b70b9d1) == Rust contract runner for `ppm db tables|schema|data|query|run` on a real server.
#   PPM_RS_BINARY=<binary> tests/contracts/run-p15-cli-db-servers.sh <postgres|mysql>
# The only external thing it touches is ONE disposable container it starts itself (db-driver/containers.sh),
# removed by its recorded id on every exit. The CLIs run in a private network namespace and reach that
# container through a unix-socket relay, so neither can see the host's loopback (a live PPM included).
set -eu
if [ "${1:-}" != --inside-scope ]; then
    exec systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- "$0" --inside-scope "$@"
fi
shift
engine=${1:?postgres|mysql}
repo=$(cd "$(dirname "$0")/../.." && pwd)
here=$repo/tests/contracts/db-driver
reference=${PPM_REFERENCE:-"$repo/../ppm"}
binary=${PPM_RS_BINARY:-"$repo/target/debug/ppm-server"}
[ -x "$binary" ] || { echo "no binary: $binary" >&2; exit 1; }
"$here/preflight.sh"

scratch=$(mktemp -d); chmod 700 "$scratch"
mkdir -p "$scratch/home" "$scratch/sock" "$scratch/state" "$scratch/source" "$scratch/web" "$scratch/reference" "$scratch/rust"
relay_pid=
cleanup() {
    [ -n "$relay_pid" ] && kill "$relay_pid" 2>/dev/null || true
    "$here/containers.sh" stop "$scratch/state" || true
    python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1], ignore_errors=True)" "$scratch"
}
trap cleanup EXIT

"$here/containers.sh" start "$engine" "$scratch/state"
. "$scratch/state/$engine.env"
printf '{"engine":"%s","port":%s,"password":"%s","image":"%s"}\n' "$engine" "$PORT" "$PASSWORD" "$IMAGE" > "$scratch/db.json"
chmod 600 "$scratch/db.json"
# One database per side, so the two seeds never meet.
for side in ts rs; do
    case "$engine" in
    postgres) docker exec "$CID" psql -U postgres -qc "CREATE DATABASE app_$side" ;;
    mysql) docker exec "$CID" mysql -uroot "-p$PASSWORD" -e "CREATE DATABASE app_$side" 2>/dev/null ;;
    esac
done
python3 "$here/relay.py" unix2tcp "$scratch/sock/db.sock" "$PORT" &
relay_pid=$!
for i in $(seq 1 50); do [ -S "$scratch/sock/db.sock" ] && break; sleep 0.1; done

git -C "$reference" archive 76b70b9d182749e427455d8c2b9d07eeff3a5d11 src packages assets package.json | tar -x -C "$scratch/source"
"$repo/tests/contracts/reference-version.sh" "$binary" "$scratch/source/package.json"
mkdir -p "$scratch/source/scripts/converters" "$scratch/source/node_modules" "$scratch/source/dist/web"
echo '<!doctype html>' > "$scratch/web/index.html"
# The MySQL driver is installed the way PPM would, from the pinned package, but without the network: bundled once here.
if [ "$engine" = mysql ]; then
    (cd "$reference" && bun build node_modules/mysql2/promise.js --target bun --format esm --outfile "$scratch/mysql-driver.js" >/dev/null)
    sha=$(sha256sum "$scratch/mysql-driver.js" | cut -d' ' -f1)
    bytes=$(stat -c %s "$scratch/mysql-driver.js")
    d=$scratch/reference/db-drivers/mysql; mkdir -p "$d"
    cp "$scratch/mysql-driver.js" "$d/driver-$(echo "$sha" | cut -c1-12).js"
    printf '{"id":"mysql","package":"mysql2","version":"3.24.4","file":"driver-%s.js","sha256":"%s","bytes":%s,"installedAt":"2026-01-01T00:00:00.000Z"}\n' "$(echo "$sha" | cut -c1-12)" "$sha" "$bytes" > "$d/driver.json"
fi

status=0
bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
    --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
    --bind "$scratch" /scratch --ro-bind "$scratch/source" /oracle \
    --ro-bind "$reference/node_modules" /oracle/node_modules --ro-bind "$scratch/web" /oracle/dist/web \
    --ro-bind "$(command -v bun)" /tools/bun --ro-bind "$binary" /tools/ppm-server \
    --ro-bind "$repo/tests/contracts" /contracts \
    --chdir /oracle \
    --setenv SHELL /bin/bash --setenv PATH /tools:/usr/bin --setenv HOME /scratch/home \
    --setenv PPM_HOME /scratch/reference --setenv PPM_RS_HOME /scratch/rust \
    --setenv DB_ENGINE "$engine" --setenv DB_RELAY_PORT 15432 \
    /bin/sh -ec '
    python3 /contracts/db-driver/relay.py tcp2unix $DB_RELAY_PORT /scratch/sock/db.sock &
    relay=$!
    trap "kill $relay 2>/dev/null || true" EXIT
    sleep 1
    /tools/bun /contracts/p15-cli-db-servers.mjs
' || status=1
exit $status
