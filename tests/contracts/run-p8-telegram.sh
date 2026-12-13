#!/bin/sh
# Paired notification contract on ports 8333 (Rust) and 8335 (TypeScript) inside a private network namespace.
#   PPM_RS_BINARY=<dir>/ppm-server tests/contracts/run-h2-notifications.sh
# The binary must be the private copy that `scripts/locked-cargo.sh build <dir>` made: its sha256 has to match
# the record written beside it under the shared build/copy lock, so the tested bytes are provably this checkout's.
set -eu
if [ "${1:-}" != --inside-scope ]; then
    exec systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- "$0" --inside-scope "$@"
fi
shift
repo=$(cd "$(dirname "$0")/../.." && pwd)
reference=${PPM_REFERENCE:-"$repo/../ppm"}
binary=${PPM_RS_BINARY:?set PPM_RS_BINARY to the private copy made by scripts/locked-cargo.sh build}
record="$(dirname "$binary")/ppm-server.build"
[ -x "$binary" ] && [ -f "$record" ] || { echo "no private binary or build record" >&2; exit 1; }
[ "$(sha256sum <"$binary" | cut -d' ' -f1)" = "$(sed -n 's/^binary_sha256=//p' "$record")" ] || { echo "binary does not match its build record" >&2; exit 1; }
# The recorded source tree must be the tree on disk now (this covers uncommitted work too); a different HEAD alone is only a note.
tree=$(cd "$repo" && git ls-files -co --exclude-standard -z ppm-server Cargo.toml Cargo.lock ppm-walk ppm-sdk-host | LC_ALL=C sort -z | xargs -0 sha256sum | sha256sum | cut -d' ' -f1)
[ "$tree" = "$(sed -n 's/^tree_sha256=//p' "$record")" ] || { echo "binary was built from a different source tree than the one on disk" >&2; exit 1; }
[ "$(sed -n 's/^head=//p' "$record")" = "$(git -C "$repo" rev-parse HEAD)" ] || echo "note: build record names another HEAD (the source tree matches)" >&2
rust_port=${PORT_RUST:-8333}
reference_port=${PORT_REFERENCE:-8335}
for port in "$rust_port" "$reference_port"; do
    if ss -Hltn "sport = :$port" | rg -q .; then echo "Port $port is occupied" >&2; exit 1; fi
done
scratch=$(mktemp -d)
trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1])" "$scratch"' EXIT
mkdir -p "$scratch/source/scripts/converters" "$scratch/source/node_modules" "$scratch/source/dist/web" "$scratch/home" "$scratch/web"
# The TS the suite compares against: b22b8718, except the bridge, whose card files read what main changed after it (a file's caption has no
# link of its own, a card's files go in groups, "Bring the card down here"; TS f5b0bc1c2, 1aad36382, c0b73a8ec): origin/main 7b6a99815.
# local/test 62d8b6e2b has f5b0bc1c2 but not the others, so it is not enough. PPM_TS_REF overrides.
case "${PPM_CONTRACT:-p8-telegram-settings}" in
    p8-telegram-bridge) default_ts_ref=7b6a998155a3209f06d26b929e75a5e5352ba5f3 ;;
    *) default_ts_ref=b22b8718a85105537545ea20077409a2586a75a9 ;;
esac
git -C "$reference" archive "${PPM_TS_REF:-$default_ts_ref}" src packages package.json | tar -x -C "$scratch/source"
"$repo/tests/contracts/reference-version.sh" "$binary" "$scratch/source/package.json"
echo '<!doctype html>' >"$scratch/web/index.html"
# The Web Push peer speaks HTTPS, and both servers verify it against this one certificate (no verification is switched off).
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 2 -subj /CN=127.0.0.1 \
    -addext "subjectAltName=IP:127.0.0.1" -keyout "$scratch/push-key.pem" -out "$scratch/push-cert.pem" 2>/dev/null
bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
    --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
    --bind "$scratch" /scratch --ro-bind "$scratch/source" /oracle \
    --ro-bind "$reference/node_modules" /oracle/node_modules --ro-bind "$scratch/web" /oracle/dist/web \
    --ro-bind "$(command -v bun)" /tools/bun --ro-bind "$binary" /tools/ppm-server \
    --ro-bind /usr/bin/true /tools/claude \
    --ro-bind "$repo/tests/e2e" /fixtures --ro-bind "$repo/tests/contracts" /contracts --ro-bind "$repo/scripts/converters" /oracle/scripts/converters \
    --ro-bind "$scratch/web" /app/dist/web --ro-bind "$repo/src" /app/src --ro-bind "$repo/packages" /app/packages --ro-bind "$repo/scripts" /app/scripts --ro-bind "$reference/node_modules" /app/node_modules \
    --chdir /oracle \
    --setenv SHELL /bin/bash --setenv PPM_CONTRACT "${PPM_CONTRACT:-p8-telegram-settings}" --setenv PPM_PEER "${PPM_PEER:-notification-peers.ts}" --setenv PATH /tools:/usr/bin --setenv HOME /scratch/home \
    --setenv PPM_RS_PORT "$rust_port" --setenv PPM_REF_PORT "$reference_port" --setenv PPM_HOME /scratch/reference --setenv PPM_RS_HOME /scratch/rust \
    /bin/sh -ec '
    bun /fixtures/fixtures/$PPM_PEER &
    peers=$!
    for i in $(seq 1 100); do [ -s /scratch/peers.json ] && break; sleep .05; done
    port() { python3 -c "import json,sys;print(json.load(open(\"/scratch/peers.json\"))[sys.argv[1]][sys.argv[2]])" "$1" "$2"; }
    PPM_TELEGRAM_API_BASE=http://127.0.0.1:$(port ts telegram) PPM_FCM_OAUTH_BASE=http://127.0.0.1:$(port ts fcm) PPM_FCM_API_BASE=http://127.0.0.1:$(port ts fcm) \
        NODE_EXTRA_CA_CERTS=/scratch/push-cert.pem bun src/server/index.ts __serve__ "$PPM_REF_PORT" 127.0.0.1 >/scratch/reference.log 2>&1 &
    old=$!
    cd /app
    PPM_TELEGRAM_API_BASE=http://127.0.0.1:$(port rust telegram) PPM_FCM_OAUTH_BASE=http://127.0.0.1:$(port rust fcm) PPM_FCM_API_BASE=http://127.0.0.1:$(port rust fcm) \
        CURL_CA_BUNDLE=/scratch/push-cert.pem /tools/ppm-server >/scratch/rust.log 2>&1 &
    new=$!
    trap "kill $old $new $peers 2>/dev/null || true" EXIT
    for i in $(seq 1 100); do
      if curl -fs http://127.0.0.1:$PPM_REF_PORT/api/health >/dev/null && curl -fs http://127.0.0.1:$PPM_RS_PORT/api/health >/dev/null; then break; fi
      sleep 0.1
    done
    NODE_EXTRA_CA_CERTS=/scratch/push-cert.pem bun /contracts/$PPM_CONTRACT.mjs
  '
