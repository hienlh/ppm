#!/bin/sh
# Paired supervisor / autostart / watchdog / tunnels / share-host / cloud-ws / recycle contract runner inside a private bwrap namespace.
#   PPM_RS_BINARY=<binary> [PPM_RS_PORT=8413] [PPM_TS_PORT=8415] tests/contracts/run-p15-supervisor.sh [p15-supervisor-core|p15-supervisor-tunnels|p15-supervisor-share-host|p15-serve-share-host|p15-supervisor-cloud-ws|p15-supervisor-recycle|p15-autostart|p15-watchdog]
set -eu
if [ "${1:-}" != --inside-scope ]; then
    exec systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- "$0" --inside-scope "$@"
fi
shift
suite=${1:-p15-supervisor-core}
repo=$(cd "$(dirname "$0")/../.." && pwd)
reference=${PPM_REFERENCE:-"$repo/../ppm"}
binary=${PPM_RS_BINARY:-"$repo/target/debug/ppm-server"}
rust_port=${PPM_RS_PORT:-8413}
ts_port=${PPM_TS_PORT:-8415}
[ -x "$binary" ] || { echo "no binary: $binary" >&2; exit 1; }
for port in "$rust_port" "$ts_port"; do
    if ss -Hltn "sport = :$port" | rg -q .; then echo "Port $port is occupied" >&2; exit 1; fi
done

scratch=$(mktemp -d)
trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1], ignore_errors=True)" "$scratch"' EXIT
mkdir -p "$scratch/source/scripts/converters" "$scratch/source/node_modules" "$scratch/source/dist/web" \
    "$scratch/home" "$scratch/reference" "$scratch/rust" "$scratch/web"
git -C "$reference" archive b22b8718a85105537545ea20077409a2586a75a9 src assets packages package.json | tar -x -C "$scratch/source"
"$repo/tests/contracts/reference-version.sh" "$binary" "$scratch/source/package.json"
echo '<!doctype html>' >"$scratch/web/index.html"

# Allow supervisor core contract timing knobs to run fast on the scratch TS copy (defaults unchanged).
if [ "$suite" = p15-supervisor-core ]; then
    sed -i \
        -e 's/^const MAX_RESTARTS = 10;$/const MAX_RESTARTS = Number(process.env.PPM_SUPERVISOR_MAX_RESTARTS || 10);/' \
        -e 's/^const BACKOFF_BASE_MS = 1000;$/const BACKOFF_BASE_MS = Number(process.env.PPM_SUPERVISOR_BACKOFF_BASE_MS || 1000);/' \
        -e 's/^const SERVER_HEALTH_INTERVAL_MS = 30_000;$/const SERVER_HEALTH_INTERVAL_MS = Number(process.env.PPM_SUPERVISOR_HEALTH_INTERVAL_MS || 30_000);/' \
        -e 's/signal: AbortSignal.timeout(5000),/signal: AbortSignal.timeout(Number(process.env.PPM_SUPERVISOR_HEALTH_TIMEOUT_MS || 5000)),/' \
        "$scratch/source/src/services/supervisor.ts"
fi

if [ "$suite" = p15-supervisor-tunnels ] || [ "$suite" = p15-supervisor-share-host ]; then
    sed -i \
        -e 's/^const TUNNEL_PROBE_INTERVAL_MS = 30_000;.*$/const TUNNEL_PROBE_INTERVAL_MS = Number(process.env.PPM_SUPERVISOR_TUNNEL_PROBE_INTERVAL_MS || 30_000);/' \
        -e 's/^const TUNNEL_ZOMBIE_THRESHOLD = 10;.*$/const TUNNEL_ZOMBIE_THRESHOLD = Number(process.env.PPM_SUPERVISOR_TUNNEL_ZOMBIE_THRESHOLD || 10);/' \
        -e 's/^const NETWORK_WAIT_MS = 60_000;$/const NETWORK_WAIT_MS = Number(process.env.PPM_SUPERVISOR_NETWORK_WAIT_MS ?? 60_000);/' \
        -e 's/timeoutMs: 30_000,/timeoutMs: Number(process.env.PPM_SUPERVISOR_TUNNEL_TIMEOUT_MS || 30_000),/g' \
        -e 's/timeoutMs: 5_000, intervalMs: 1_000/timeoutMs: Math.min(5_000, Number(process.env.PPM_SUPERVISOR_NETWORK_WAIT_MS ?? 5_000)), intervalMs: 200/' \
        -e 's#${tunnelUrl}/api/health#${process.env.PPM_SUPERVISOR_TUNNEL_PROBE_BASE_URL || tunnelUrl}/api/health#g' \
        -e 's/^const BACKOFF_BASE_MS = 1000;$/const BACKOFF_BASE_MS = Number(process.env.PPM_SUPERVISOR_BACKOFF_BASE_MS || 1000);/' \
        "$scratch/source/src/services/supervisor.ts"
    sed -i \
        -e 's/^export const NAMED_RETRY_DELAYS_MS = \[60_000, 300_000, 900_000\] as const;$/export const NAMED_RETRY_DELAYS_MS: readonly number[] = process.env.PPM_SUPERVISOR_NAMED_RETRY_DELAYS_MS ? process.env.PPM_SUPERVISOR_NAMED_RETRY_DELAYS_MS.split(",").map(Number) : [60_000, 300_000, 900_000];/' \
        "$scratch/source/src/services/named-tunnel/named-tunnel-retry.ts"
    sed -i \
        -e 's#^const PROBE_URL = "https://api.cloudflare.com/client/v4/";$#const PROBE_URL = process.env.PPM_SUPERVISOR_CF_PROBE_URL || "https://api.cloudflare.com/client/v4/";#' \
        "$scratch/source/src/services/named-tunnel/network-ready.ts"
    sed -i \
        -e 's/^const READY_TIMEOUT_MS = 30_000;$/const READY_TIMEOUT_MS = Number(process.env.PPM_SUPERVISOR_TUNNEL_TIMEOUT_MS || 30_000);/' \
        "$scratch/source/src/services/share-host/share-host-connector.ts"
fi

if [ "$suite" = p15-supervisor-cloud-ws ]; then
    sed -i \
        -e 's/^const BACKOFF_STEPS = \[1000, 2000, 4000, 8000, 15000, 30000, 60000\];$/const BACKOFF_STEPS = process.env.PPM_CLOUD_WS_BACKOFF_MS ? process.env.PPM_CLOUD_WS_BACKOFF_MS.split(",").map(Number) : [1000, 2000, 4000, 8000, 15000, 30000, 60000];/' \
        -e 's/^const HEARTBEAT_INTERVAL_MS = 60_000;.*$/const HEARTBEAT_INTERVAL_MS = Number(process.env.PPM_CLOUD_WS_HEARTBEAT_INTERVAL_MS || 60_000);/' \
        -e 's/}, 500); \/\/ 500ms for DB auth round-trip/}, Number(process.env.PPM_CLOUD_WS_AUTH_DELAY_MS || 500));/' \
        "$scratch/source/src/services/cloud-ws.service.ts"
    sed -i \
        -e 's/^const BACKOFF_BASE_MS = 1000;$/const BACKOFF_BASE_MS = Number(process.env.PPM_SUPERVISOR_BACKOFF_BASE_MS || 1000);/' \
        -e 's/^  const CLOUD_MONITOR_INTERVAL_MS = 60_000;.*$/  const CLOUD_MONITOR_INTERVAL_MS = Number(process.env.PPM_CLOUD_MONITOR_INTERVAL_MS || 60_000);/' \
        "$scratch/source/src/services/supervisor.ts"
fi

if [ "$suite" = p15-supervisor-recycle ]; then
    sed -i \
        -e 's/^export const RECYCLE_QUIET_MS = 5 \* 60_000;$/export const RECYCLE_QUIET_MS = Number(process.env.PPM_RECYCLE_QUIET_MS || 5 * 60_000);/' \
        -e 's/^export const RECYCLE_COOLDOWN_MS = 30 \* 60_000;$/export const RECYCLE_COOLDOWN_MS = Number(process.env.PPM_RECYCLE_COOLDOWN_MS || 30 * 60_000);/' \
        -e 's/^  platform: NodeJS.Platform = process.platform,$/  platform: NodeJS.Platform = (process.env.PPM_RECYCLE_FORCE_PLATFORM as NodeJS.Platform) || process.platform,/' \
        "$scratch/source/src/services/process-recycle-policy.ts"
    sed -i \
        -e 's/^export const EDGE_RECYCLE_CHECK_MS = 60_000;$/export const EDGE_RECYCLE_CHECK_MS = Number(process.env.PPM_EDGE_RECYCLE_CHECK_MS || 60_000);/' \
        -e 's/^  platform: NodeJS.Platform = process.platform,$/  platform: NodeJS.Platform = (process.env.PPM_RECYCLE_FORCE_PLATFORM as NodeJS.Platform) || process.platform,/' \
        "$scratch/source/src/services/edge-recycle-policy.ts"
    sed -i \
        -e 's/^export const SERVER_ACTIVITY_INTERVAL_MS = 30_000;$/export const SERVER_ACTIVITY_INTERVAL_MS = Number(process.env.PPM_SERVER_ACTIVITY_INTERVAL_MS || 30_000);/' \
        "$scratch/source/src/services/server-activity-file.ts"
    sed -i \
        -e 's/^const PROCESS_RECYCLE_INTERVAL_MS = 60_000;$/const PROCESS_RECYCLE_INTERVAL_MS = Number(process.env.PPM_PROCESS_RECYCLE_INTERVAL_MS || 60_000);/' \
        -e 's/^const BACKOFF_BASE_MS = 1000;$/const BACKOFF_BASE_MS = Number(process.env.PPM_SUPERVISOR_BACKOFF_BASE_MS || 1000);/' \
        "$scratch/source/src/services/supervisor.ts"
    sed -i \
        -e 's/^  if (platform !== "win32" || !Number.isInteger(pid) || pid <= 0) return undefined;$/  if (process.env.PPM_RECYCLE_FORCE_PLATFORM === "win32" \&\& Number.isInteger(pid) \&\& pid > 0) { try { return parseProcStatus(readFileSync(`\/proc\/${pid}\/status`, "utf8")).privateMB; } catch { return undefined; } }\n  if (platform !== "win32" || !Number.isInteger(pid) || pid <= 0) return undefined;/' \
        "$scratch/source/src/services/memory-diagnostics-native.ts"
fi

bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
    --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
    --bind "$scratch" /scratch --ro-bind "$scratch/source" /oracle \
    --ro-bind "$reference/node_modules" /oracle/node_modules --ro-bind "$scratch/web" /oracle/dist/web \
    --ro-bind "$(command -v bun)" /tools/bun --ro-bind "$binary" /tools/ppm-server \
    --ro-bind "$repo/tests/contracts" /contracts \
    --chdir /oracle \
    --setenv SHELL /bin/bash \
    --setenv PPM_CONTRACT "$suite" \
    --setenv PATH /tools:/usr/bin \
    --setenv HOME /scratch/home \
    --setenv PPM_RS_PORT "$rust_port" \
    --setenv PPM_TS_PORT "$ts_port" \
    --setenv PPM_HOME /scratch/reference \
    --setenv PPM_RS_HOME /scratch/rust \
    /tools/bun "/contracts/$suite.mjs"
