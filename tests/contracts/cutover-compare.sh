#!/bin/sh
# Rehearsal comparison between pinned TS PPM (b22b8718) on a read-only SQLite backup
# of ~/.ppm and staged ppm-rs on an import-snapshot copy.
#
# Safety guarantees:
# - Never writes to ~/.ppm or ~/.ppm-rs:
#   - Live ~/.ppm/ppm.db is read strictly via `sqlite3 -readonly ... ".backup ..."`.
#   - Companion files/dirs are snapshotted once (read-only `--reflink=auto` copy) into
#     a 0700 Btrfs-backed scratch directory; both TS and Rust consume that same snapshot.
#   - BOTH `import-snapshot` AND the dual TS/Rust servers execute inside
#     `bwrap --unshare-net --die-with-parent` with host FS mounted read-only and
#     `--ro-bind "$scratch/source-snapshot" "$source_home"`, making writes to live
#     ~/.ppm physically impossible.
# - Outward triggers are disabled symmetrically on both disposable DB copies before boot,
#   in addition to loopback-only kernel network isolation.
# - Never prints secrets, tokens, passwords, private keys, or raw importer stderr.
set -eu

if [ "${1:-}" != "--inside-scope" ]; then
    exec systemd-run --user --scope --slice=app.slice \
        -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- \
        "$0" --inside-scope "$@"
fi
shift

repo=$(cd "$(dirname "$0")/../.." && pwd)
source_home="${PPM_SOURCE_HOME:-$HOME/.ppm}"
ppm_repo="${PPM_REFERENCE:-$repo/../ppm}"
ts_ref="${PPM_TS_REF:-b22b8718a85105537545ea20077409a2586a75a9}"
release_root="${PPM_RS_RELEASE_DIR:-$HOME/.local/share/ppm-rs-release}"
stage_dir="${PPM_RS_STAGE:-}"
rs_bin_override="${PPM_RS_BINARY:-}"
ts_port="${PPM_TS_PORT:-8571}"
rs_port="${PPM_RS_PORT:-8573}"

usage() {
    cat <<'EOF'
Usage: tests/contracts/cutover-compare.sh [options]
  --release-dir <dir>   Staged ppm-rs release dir (default: newest under ~/.local/share/ppm-rs-release)
  --binary <path>       Override ppm-server binary path (still runs with cwd=<release-dir>)
  --source-home <dir>   Source TS PPM home (default: ~/.ppm; read-only)
  --ppm-repo <dir>      TS reference git repo containing b22b8718 (default: ../ppm)
  --ts-ref <sha>        Pinned TS commit (default: b22b8718a85105537545ea20077409a2586a75a9)
  --ts-port <port>      Scratch port for TS listener (default: 8571)
  --rs-port <port>      Scratch port for Rust listener (default: 8573)
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --release-dir) stage_dir="${2:?missing --release-dir value}"; shift 2 ;;
        --binary) rs_bin_override="${2:?missing --binary value}"; shift 2 ;;
        --source-home) source_home="${2:?missing --source-home value}"; shift 2 ;;
        --ppm-repo) ppm_repo="${2:?missing --ppm-repo value}"; shift 2 ;;
        --ts-ref) ts_ref="${2:?missing --ts-ref value}"; shift 2 ;;
        --ts-port) ts_port="${2:?missing --ts-port value}"; shift 2 ;;
        --rs-port) rs_port="${2:?missing --rs-port value}"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) echo "Unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
done

for cmd in sqlite3 bwrap bun curl git tar ss; do
    if ! command -v "$cmd" >/dev/null 2>&1; then
        echo "ERROR: required command not found: $cmd" >&2
        exit 1
    fi
done

if [ -z "$stage_dir" ]; then
    if [ -d "$release_root" ]; then
        for cand in $(ls -1dt "$release_root"/*/ 2>/dev/null || true); do
            cand="${cand%/}"
            if [ -x "$cand/ppm-server" ] && [ -f "$cand/dist/web/index.html" ]; then
                stage_dir="$cand"
                break
            fi
        done
    fi
fi

if [ -z "$stage_dir" ] || [ ! -d "$stage_dir" ]; then
    echo "ERROR: no staged release directory found under $release_root (pass --release-dir <dir>)" >&2
    exit 1
fi
stage_dir=$(cd "$stage_dir" && pwd)
rs_bin="${rs_bin_override:-$stage_dir/ppm-server}"

if [ ! -x "$rs_bin" ]; then
    echo "ERROR: ppm-server binary is not executable: $rs_bin" >&2
    exit 1
fi
if [ ! -f "$stage_dir/dist/web/index.html" ]; then
    echo "ERROR: staged dist/web/index.html missing under $stage_dir" >&2
    exit 1
fi
if [ ! -f "$source_home/ppm.db" ]; then
    echo "ERROR: source database not found: $source_home/ppm.db" >&2
    exit 1
fi
if [ ! -d "$ppm_repo/.git" ] && [ ! -f "$ppm_repo/.git" ]; then
    echo "ERROR: TS reference git repo not found: $ppm_repo" >&2
    exit 1
fi
if [ ! -d "$ppm_repo/node_modules" ]; then
    echo "ERROR: TS reference node_modules not found: $ppm_repo/node_modules" >&2
    exit 1
fi
if [ "$ts_port" = "$rs_port" ]; then
    echo "ERROR: --ts-port and --rs-port must differ ($ts_port)" >&2
    exit 1
fi

for port in "$ts_port" "$rs_port"; do
    case "$port" in
        ''|*[!0-9]*) echo "ERROR: invalid port: $port" >&2; exit 2 ;;
    esac
    if ss -Hltn "sport = :$port" | grep -q .; then
        echo "ERROR: port $port is already occupied on host" >&2
        exit 1
    fi
done

# Use a disk-backed scratch dir (e.g. ~/.cache on Btrfs) rather than /tmp tmpfs so
# large companion dirs (e.g. 2.6 GB codex-accounts) use COW reflinks and stay under MemoryMax=8G.
scratch_parent="${PPM_COMPARE_WORKDIR:-${XDG_CACHE_HOME:-$HOME/.cache}}"
mkdir -p "$scratch_parent"
scratch=$(mktemp -d "$scratch_parent/ppm-cutover-compare.XXXXXX")
chmod 700 "$scratch"
trap 'rm -rf "$scratch"' EXIT

# Do NOT pre-create "$scratch/rs-home": atomic import-snapshot refuses an existing
# destination directory and publishes "$scratch/rs-home" via rename().
mkdir -p "$scratch/source-snapshot" "$scratch/ts-home" "$scratch/ts-src" \
    "$scratch/tmp" "$scratch/cache" "$scratch/run" "$scratch/blocked-bin"
chmod 700 "$scratch/source-snapshot" "$scratch/ts-home"

# Snapshot the Rust binary into scratch so concurrent rebuilds cannot replace it mid-run.
cp -f --reflink=auto "$rs_bin" "$scratch/ppm-server"
chmod 700 "$scratch/ppm-server"
rs_run_bin="$scratch/ppm-server"

echo "=== Cutover Rehearsal Compare ==="
echo "Source home : $source_home (read-only snapshot)"
echo "TS reference: $ts_ref"
echo "Staged Rust : $stage_dir"
if [ -n "$rs_bin_override" ]; then
    echo "Rust binary : $rs_bin (override)"
fi
echo "Scratch ports: TS=$ts_port RS=$rs_port (isolated network namespace)"
echo

# 1. Read-only SQLite online backup of ~/.ppm/ppm.db into scratch (never relay raw sqlite3 stderr).
bak_rc=0
sqlite3 -readonly "$source_home/ppm.db" ".backup '$scratch/source-backup.db'" 2>"$scratch/backup.err" || bak_rc=$?
if [ "$bak_rc" -ne 0 ]; then
    bun "$repo/tests/contracts/cutover-compare.mjs" --phase classify-error --kind backup --exit-code "$bak_rc" <"$scratch/backup.err" >&2 || \
        echo "ERROR: backup failed (category=sqlite_error, exit=$bak_rc)" >&2
    exit 1
fi
if [ ! -s "$scratch/source-backup.db" ]; then
    echo "ERROR: backup failed (category=empty_snapshot, exit=1): sqlite3 -readonly .backup produced an empty snapshot" >&2
    exit 1
fi
chmod 600 "$scratch/source-backup.db"

# Snapshot companion files/directories ONCE (read-only from source_home) so both TS
# and the Rust importer consume the exact same immutable companion snapshot.
for item in \
    account.key design-share.key \
    codex-accounts antigravity-accounts memory avatars uploads assistant \
    card-files schedule-runs vault-files app-icons designs themes extensions; do
    if [ -e "$source_home/$item" ]; then
        cp -a --reflink=auto "$source_home/$item" "$scratch/source-snapshot/$item"
    fi
done

# Give TS its own writable working copy from that same immutable snapshot + backup DB.
cp -f --reflink=auto "$scratch/source-backup.db" "$scratch/ts-home/ppm.db"
chmod 600 "$scratch/ts-home/ppm.db"
for item in \
    account.key design-share.key \
    codex-accounts antigravity-accounts memory avatars uploads assistant \
    card-files schedule-runs vault-files app-icons designs themes extensions; do
    if [ -e "$scratch/source-snapshot/$item" ]; then
        cp -a --reflink=auto "$scratch/source-snapshot/$item" "$scratch/ts-home/$item"
    fi
done

# Extra sandbox masks for any other live PPM directories on host.
set --
if [ -d "$HOME/.ppm-rs" ]; then
    set -- "$@" --tmpfs "$HOME/.ppm-rs"
fi
if [ -d "$HOME/.ppm-backups" ]; then
    set -- "$@" --tmpfs "$HOME/.ppm-backups"
fi

# 2. Run Rust import-snapshot INSIDE bwrap with host FS read-only and source_home
#    read-only bound to our immutable companion snapshot (physically preventing any
#    write to live ~/.ppm, including creating missing keyfiles).
#    Never relay raw or regex-scrubbed importer stderr; emit only a fixed category + exit code.
imp_rc=0
bwrap \
    --unshare-net \
    --die-with-parent \
    --ro-bind / / \
    --dev /dev \
    --proc /proc \
    --tmpfs /tmp \
    --bind "$scratch" "$scratch" \
    --ro-bind "$scratch/source-snapshot" "$source_home" \
    "$@" \
    --setenv TMPDIR "$scratch/tmp" \
    --setenv PPM_RS_HOME "$scratch/rs-home" \
    "$rs_run_bin" import-snapshot \
        --from "$scratch/source-backup.db" \
        --source-home "$source_home" \
        --json >"$scratch/import-report.json" 2>"$scratch/import.err" || imp_rc=$?
if [ "$imp_rc" -ne 0 ]; then
    bun "$repo/tests/contracts/cutover-compare.mjs" --phase classify-error --kind import-snapshot --exit-code "$imp_rc" <"$scratch/import.err" >&2 || \
        echo "ERROR: import-snapshot failed (category=unknown_error, exit=$imp_rc)" >&2
    exit 1
fi

if [ ! -s "$scratch/rs-home/ppm-rs.db" ]; then
    echo "ERROR: import-snapshot succeeded without creating $scratch/rs-home/ppm-rs.db" >&2
    exit 1
fi

# 3. Record pre-neutralization parity (auth token match, enabled flags, assistant_watches)
#    and disable every outward trigger symmetrically on BOTH disposable DB copies.
bun "$repo/tests/contracts/cutover-compare.mjs" \
    --phase pre-boot \
    --ts-db "$scratch/ts-home/ppm.db" \
    --rs-db "$scratch/rs-home/ppm-rs.db" \
    --import-report "$scratch/import-report.json" \
    --out "$scratch/pre-boot.json"

# 4. Extract pinned TS source and create blocked outward-CLI stubs.
git -C "$ppm_repo" archive "$ts_ref" src packages package.json | tar -x -C "$scratch/ts-src"
mkdir -p "$scratch/ts-src/node_modules" "$scratch/ts-src/dist/web"

# Block outward-network / desktop-notification CLIs (kernel --unshare-net also blocks all
# non-loopback traffic; AI provider CLIs remain visible so TS provider bootstrap lists
# local sessions identically while no turns are ever started).
for blocked in cloudflared tailscale notify-send; do
    printf '#!/bin/sh\nexit 1\n' > "$scratch/blocked-bin/$blocked"
    chmod 700 "$scratch/blocked-bin/$blocked"
done

# 5. Boot both TS and Rust inside bwrap --unshare-net (loopback-only, read-only host FS,
#    source_home read-only bound to the immutable companion snapshot without ppm.db)
#    and run authenticated GET comparison.
bun_dir=$(dirname "$(command -v bun)")

bwrap \
    --unshare-net \
    --die-with-parent \
    --ro-bind / / \
    --dev /dev \
    --proc /proc \
    --tmpfs /tmp \
    --bind "$scratch" "$scratch" \
    --ro-bind "$scratch/source-snapshot" "$source_home" \
    "$@" \
    --ro-bind "$ppm_repo/node_modules" "$scratch/ts-src/node_modules" \
    --ro-bind "$stage_dir/dist/web" "$scratch/ts-src/dist/web" \
    --setenv PATH "$scratch/blocked-bin:$bun_dir:$HOME/.bun/bin:$HOME/.local/bin:/usr/bin:/bin" \
    --setenv TMPDIR "$scratch/tmp" \
    --setenv XDG_CACHE_HOME "$scratch/cache" \
    --setenv XDG_RUNTIME_DIR "$scratch/run" \
    --setenv PPM_TS_PORT "$ts_port" \
    --setenv PPM_RS_PORT "$rs_port" \
    --setenv PPM_COMPARE_SCRATCH "$scratch" \
    --setenv PPM_COMPARE_STAGE "$stage_dir" \
    --setenv PPM_COMPARE_RS_BIN "$rs_run_bin" \
    --setenv PPM_COMPARE_SOURCE_HOME "$source_home" \
    --setenv PPM_COMPARE_SCRIPT "$repo/tests/contracts/cutover-compare.mjs" \
    /bin/sh -eu -c '
        # Verify kernel-level network isolation (loopback only).
        ifaces=$(awk "NR>2{print \$1}" /proc/net/dev | tr -d : | tr "\n" " " | xargs)
        if [ "$ifaces" != "lo" ]; then
            echo "ERROR: expected isolated loopback-only network namespace, got: $ifaces" >&2
            exit 1
        fi

        (
            cd "$PPM_COMPARE_SCRATCH/ts-src"
            exec env \
                PPM_HOME="$PPM_COMPARE_SCRATCH/ts-home" \
                TUNNEL_ORIGIN_CERT="$PPM_COMPARE_SCRATCH/ts-home/origin-cert.pem" \
                bun src/server/index.ts __serve__ "$PPM_TS_PORT" 127.0.0.1
        ) >"$PPM_COMPARE_SCRATCH/ts.log" 2>&1 &
        ts_pid=$!

        (
            cd "$PPM_COMPARE_STAGE"
            exec env \
                PPM_RS_HOME="$PPM_COMPARE_SCRATCH/rs-home" \
                PPM_RS_PORT="$PPM_RS_PORT" \
                TUNNEL_ORIGIN_CERT="$PPM_COMPARE_SCRATCH/rs-home/origin-cert.pem" \
                "$PPM_COMPARE_RS_BIN"
        ) >"$PPM_COMPARE_SCRATCH/rs.log" 2>&1 &
        rs_pid=$!

        cleanup() {
            kill "$ts_pid" "$rs_pid" 2>/dev/null || true
            wait "$ts_pid" 2>/dev/null || true
            wait "$rs_pid" 2>/dev/null || true
        }
        trap cleanup EXIT

        ts_ready=0
        rs_ready=0
        for i in $(seq 1 300); do
            if [ "$ts_ready" -eq 0 ]; then
                if ! kill -0 "$ts_pid" 2>/dev/null; then
                    ts_rc=0
                    wait "$ts_pid" 2>/dev/null || ts_rc=$?
                    bun "$PPM_COMPARE_SCRIPT" --phase classify-error --kind ts-server --exit-code "$ts_rc" <"$PPM_COMPARE_SCRATCH/ts.log" >&2 || \
                        echo "ERROR: ts-server failed (category=unknown_error, exit=$ts_rc)" >&2
                    exit 1
                fi
                if curl -fsS "http://127.0.0.1:$PPM_TS_PORT/api/health" >/dev/null 2>&1; then
                    ts_ready=1
                fi
            fi
            if [ "$rs_ready" -eq 0 ]; then
                if ! kill -0 "$rs_pid" 2>/dev/null; then
                    rs_rc=0
                    wait "$rs_pid" 2>/dev/null || rs_rc=$?
                    bun "$PPM_COMPARE_SCRIPT" --phase classify-error --kind rs-server --exit-code "$rs_rc" <"$PPM_COMPARE_SCRATCH/rs.log" >&2 || \
                        echo "ERROR: rs-server failed (category=unknown_error, exit=$rs_rc)" >&2
                    exit 1
                fi
                if curl -fsS "http://127.0.0.1:$PPM_RS_PORT/api/health" >/dev/null 2>&1; then
                    rs_ready=1
                fi
            fi
            if [ "$ts_ready" -eq 1 ] && [ "$rs_ready" -eq 1 ]; then
                break
            fi
            sleep 0.1
        done

        if [ "$ts_ready" -ne 1 ] || [ "$rs_ready" -ne 1 ]; then
            echo "ERROR: timeout waiting for health (ts_ready=$ts_ready rs_ready=$rs_ready)" >&2
            exit 1
        fi

        bun "$PPM_COMPARE_SCRIPT" \
            --phase compare \
            --ts-port "$PPM_TS_PORT" \
            --rs-port "$PPM_RS_PORT" \
            --ts-home "$PPM_COMPARE_SCRATCH/ts-home" \
            --rs-home "$PPM_COMPARE_SCRATCH/rs-home" \
            --source-home "$PPM_COMPARE_SOURCE_HOME" \
            --pre-boot "$PPM_COMPARE_SCRATCH/pre-boot.json" \
            --import-report "$PPM_COMPARE_SCRATCH/import-report.json"
    '
