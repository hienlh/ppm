#!/bin/sh
# Paired TS (b22b8718) == Rust contract runner for p15-cli Slice (b1) lifecycle commands:
# start, stop, down, restart, init, open, upgrade, report.
# Strictly isolated inside bwrap (--unshare-all): scratch homes, odd ports, stub xdg-open
# (no real browser), loopback fake registry/release proxy (no real network), scratch binary copy.
#   PPM_RS_BINARY=<binary> [PPM_RS_PORT=8487] [PPM_TS_PORT=8489] tests/contracts/run-p15-cli-lifecycle.sh
set -eu
if [ "${1:-}" != --inside-scope ]; then
    exec systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- "$0" --inside-scope "$@"
fi
shift
repo=$(cd "$(dirname "$0")/../.." && pwd)
reference=${PPM_REFERENCE:-"$repo/../ppm"}
binary=${PPM_RS_BINARY:-"$repo/target/debug/ppm-server"}
rust_port=${PPM_RS_PORT:-8487}
ts_port=${PPM_TS_PORT:-8489}
[ -x "$binary" ] || { echo "no binary: $binary" >&2; exit 1; }
# `upgrade` reads the fake registry through PPM_RS_TEST_NPM_PACKAGE, which only a contract-test build reads.
grep -aqF PPM_RS_TEST_NPM_PACKAGE "$binary" || { echo "needs a ppm-server built with --features contract-tests: $binary" >&2; exit 1; }
for port in "$rust_port" "$ts_port"; do
    if ss -Hltn "sport = :$port" | rg -q .; then echo "Port $port is occupied" >&2; exit 1; fi
done

scratch=$(mktemp -d)
trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1], ignore_errors=True)" "$scratch"' EXIT
mkdir -p "$scratch/source/scripts/converters" "$scratch/source/node_modules" "$scratch/source/dist/web" \
    "$scratch/home" "$scratch/reference" "$scratch/rust" "$scratch/web" \
    "$scratch/bin" "$scratch/repos/demo-repo/.git" "$scratch/upgrade-stage/web"
git -C "$reference" archive b22b8718a85105537545ea20077409a2586a75a9 src packages assets package.json | tar -x -C "$scratch/source"
"$repo/tests/contracts/reference-version.sh" "$binary" "$scratch/source/package.json"
echo '<!doctype html>' >"$scratch/web/index.html"

# Stub xdg-open: records URLs into /scratch/xdg-open.log and never opens a real browser.
cat >"$scratch/bin/xdg-open" <<'EOF'
#!/bin/sh
printf '%s\n' "$1" >> /scratch/xdg-open.log
exit "${PPM_FAKE_XDG_OPEN_EXIT:-0}"
EOF
chmod +x "$scratch/bin/xdg-open"

# Stub cloudflared so TS ensureCloudflared() never attempts a GitHub download inside bwrap.
mkdir -p "$scratch/reference/bin" "$scratch/rust/bin"
cat >"$scratch/bin/cloudflared" <<'EOF'
#!/bin/sh
if [ "${1:-}" = "--version" ]; then
  echo "cloudflared version 2026.1.0"
  exit 0
fi
exec sleep 60
EOF
chmod +x "$scratch/bin/cloudflared"
cp "$scratch/bin/cloudflared" "$scratch/reference/bin/cloudflared"
cp "$scratch/bin/cloudflared" "$scratch/rust/bin/cloudflared"

# Allow fast tunnel-URL poll cutoff on scratch TS copy (defaults unchanged at 35_000 ms).
sed -i 's/tunnelWait < 35_000/tunnelWait < Number(process.env.PPM_START_TUNNEL_WAIT_MS || 35_000)/' \
    "$scratch/source/src/server/index.ts"

# Writable scratch install copy for testing `ppm upgrade` binary+web swap without touching any real binary.
cp "$binary" "$scratch/upgrade-stage/ppm-server"
chmod 755 "$scratch/upgrade-stage/ppm-server"
printf '<html>original</html>' >"$scratch/upgrade-stage/web/index.html"

# Self-signed cert for loopback upgrade-fake-peer.mjs (registry.npmjs.org + github.com).
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=registry.npmjs.org \
    -addext "subjectAltName=DNS:registry.npmjs.org,DNS:github.com" \
    -keyout "$scratch/upgrade-peer.key" -out "$scratch/upgrade-peer.pem" 2>/dev/null

bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
    --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
    --bind "$scratch" /scratch --ro-bind "$scratch/source" /oracle \
    --ro-bind "$reference/node_modules" /oracle/node_modules --ro-bind "$scratch/web" /oracle/dist/web \
    --ro-bind "$(command -v bun)" /tools/bun --ro-bind "$binary" /tools/ppm-server \
    --ro-bind "$repo/tests/contracts" /contracts \
    --chdir /oracle \
    --setenv SHELL /bin/bash \
    --setenv PPM_CONTRACT p15-cli-lifecycle \
    --setenv PATH /scratch/bin:/tools:/usr/bin \
    --setenv HOME /scratch/home \
    --setenv PPM_RS_PORT "$rust_port" \
    --setenv PPM_TS_PORT "$ts_port" \
    --setenv PPM_HOME /scratch/reference \
    --setenv PPM_RS_HOME /scratch/rust \
    --setenv PPM_START_TUNNEL_WAIT_MS 500 \
    --setenv CURL_CA_BUNDLE /scratch/upgrade-peer.pem \
    --setenv NODE_EXTRA_CA_CERTS /scratch/upgrade-peer.pem \
    --setenv HTTPS_PROXY http://127.0.0.1:18454 \
    --setenv https_proxy http://127.0.0.1:18454 \
    --setenv NO_PROXY localhost,127.0.0.1,::1 \
    --setenv no_proxy localhost,127.0.0.1,::1 \
    /bin/sh -c '
      /tools/bun /contracts/upgrade-fake-peer.mjs &
      fake_pid=$!
      trap "kill $fake_pid 2>/dev/null || true" EXIT
      ready=0
      for i in $(seq 1 100); do
        if curl -fs https://registry.npmjs.org/health >/dev/null 2>&1; then ready=1; break; fi
        sleep 0.05
      done
      if [ "$ready" -ne 1 ]; then echo "upgrade-fake-peer did not become ready" >&2; exit 1; fi
      /tools/bun /contracts/p15-cli-lifecycle.mjs
    '
