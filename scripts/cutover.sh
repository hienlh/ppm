#!/usr/bin/env bash
# Cutover & rollback script for migrating live PPM from TypeScript (ppm.service, ~/.ppm)
# to Rust (ppm-rs.service, ~/.ppm-rs) on port 3210.
#
# Usage:
#   scripts/cutover.sh precheck [options]
#   scripts/cutover.sh cutover  [--detach] [options]
#   scripts/cutover.sh rollback [--detach] [options]
#   scripts/cutover.sh --rollback [--detach] [options]
#
# Launch detached outside ppm.service's cgroup (required when called from a PPM chat/terminal):
#   env -u NOTIFY_SOCKET systemd-run --user --slice=app.slice --unit=ppm-cutover \
#     --same-dir --collect -- ./scripts/cutover.sh cutover
#
# Never prints auth tokens, database secrets, or environment values.
# Never modifies TS_HOME (~/.ppm); rollback restores ppm.service directly against it.

set -euo pipefail
umask 077

SCRIPT_PATH="$(realpath "${BASH_SOURCE[0]}")"
REPO_DIR="$(cd -- "$(dirname -- "$SCRIPT_PATH")/.." && pwd)"

# Defaults (all overrideable via env or CLI flags for scratch dry-runs)
TS_UNIT="${TS_UNIT:-ppm.service}"
RS_UNIT="${RS_UNIT:-ppm-rs.service}"
TS_HOME="${TS_HOME:-$HOME/.ppm}"
RS_HOME="${RS_HOME:-$HOME/.ppm-rs}"
BACKUP_DIR="${BACKUP_DIR:-$HOME/.ppm-backups}"
RELEASE_DIR="${RELEASE_DIR:-$HOME/.local/share/ppm-rs-release/current}"
UNIT_TEMPLATE="${UNIT_TEMPLATE:-$REPO_DIR/scripts/ppm-rs.service}"
INSTALL_UNIT="${INSTALL_UNIT:-0}"
PORT="${PORT:-3210}"
HEALTH_HOST="${HEALTH_HOST:-127.0.0.1}"
TAILSCALE_SERVICE="${TAILSCALE_SERVICE:-ppm}"
SKIP_TAILSCALE="${SKIP_TAILSCALE:-0}"
INCLUDE_LARGE_DBS="${INCLUDE_LARGE_DBS:-0}"
ALLOW_ACTIVE_CHATS="${ALLOW_ACTIVE_CHATS:-0}"
ALLOW_TMPFS="${ALLOW_TMPFS:-0}"
ALLOW_IN_SERVICE_CGROUP="${ALLOW_IN_SERVICE_CGROUP:-0}"
IMPORTER_CMD="${IMPORTER_CMD:-}"
HEALTH_TIMEOUT="${HEALTH_TIMEOUT:-30}"
STOP_TIMEOUT="${STOP_TIMEOUT:-20}"
DETACH="${DETACH:-0}"
DETACH_UNIT="${DETACH_UNIT:-ppm-cutover}"
LOG_FILE="${LOG_FILE:-}"

MODE=""
ORIG_ARGS=("$@")

usage() {
    cat <<'EOF'
Usage: scripts/cutover.sh <precheck|cutover|rollback> [options]

Modes:
  precheck                 Run non-destructive pre-checks and take a hot backup
  cutover                  Run pre-checks, switch TS -> Rust, post-check, auto-rollback on error
  rollback, --rollback     One-command rollback: stop Rust, re-enable & start TS, check Tailscale

Options:
  --detach                 Relaunch outside ppm.service via systemd-run --user --slice=app.slice
  --detach-unit NAME       Transient unit name for --detach (default: ppm-cutover)
  --ts-unit NAME           TypeScript systemd user unit (default: ppm.service)
  --rs-unit NAME           Rust systemd user unit (default: ppm-rs.service)
  --ts-home DIR            TypeScript data directory, read-only (default: ~/.ppm)
  --rs-home DIR            Rust data directory (default: ~/.ppm-rs)
  --backup-dir DIR         SQLite backup directory (default: ~/.ppm-backups)
  --release-dir DIR        Staged Rust release directory (default: ~/.local/share/ppm-rs-release/current)
  --unit-template FILE     Unit template used by --install-unit (default: scripts/ppm-rs.service)
  --install-unit           Install UNIT_TEMPLATE to ~/.config/systemd/user/<RS_UNIT>
  --port PORT              Listening port to check (default: 3210)
  --health-host HOST       Loopback host for HTTP checks (default: 127.0.0.1)
  --tailscale-service NAME Tailscale Serve service name without svc: (default: ppm)
  --skip-tailscale         Skip Tailscale Serve verification/restore (for scratch dry-runs)
  --include-large-dbs      Pass --include-large-dbs to import-snapshot
  --allow-active-chats     Proceed even if /api/chat/sessions/running reports running chats
  --allow-tmpfs            Allow backup/target dirs on tmpfs (not recommended for real cutover)
  --importer-cmd CMD       Override importer command (testing/dry-run harness only)
  --health-timeout SEC     Seconds to wait for health/post-checks (default: 30)
  --stop-timeout SEC       Seconds to wait for service stop + port release (default: 20)
  --log-file PATH          Append timestamped cutover output to PATH
  --allow-in-service-cgroup Bypass cgroup self-kill guard (dangerous on live ppm.service)
  -h, --help               Show this help
EOF
}

while (($# > 0)); do
    case "$1" in
        precheck|cutover|rollback)
            if [[ -n "$MODE" ]]; then
                echo "Error: multiple modes specified ($MODE and $1)" >&2
                exit 2
            fi
            MODE="$1"
            shift
            ;;
        --rollback)
            MODE="rollback"
            shift
            ;;
        --detach) DETACH=1; shift ;;
        --detach-unit) DETACH_UNIT="$2"; shift 2 ;;
        --ts-unit) TS_UNIT="$2"; shift 2 ;;
        --rs-unit) RS_UNIT="$2"; shift 2 ;;
        --ts-home) TS_HOME="$2"; shift 2 ;;
        --rs-home) RS_HOME="$2"; shift 2 ;;
        --backup-dir) BACKUP_DIR="$2"; shift 2 ;;
        --release-dir) RELEASE_DIR="$2"; shift 2 ;;
        --unit-template) UNIT_TEMPLATE="$2"; shift 2 ;;
        --install-unit) INSTALL_UNIT=1; shift ;;
        --port) PORT="$2"; shift 2 ;;
        --health-host) HEALTH_HOST="$2"; shift 2 ;;
        --tailscale-service) TAILSCALE_SERVICE="$2"; shift 2 ;;
        --skip-tailscale) SKIP_TAILSCALE=1; shift ;;
        --include-large-dbs) INCLUDE_LARGE_DBS=1; shift ;;
        --allow-active-chats) ALLOW_ACTIVE_CHATS=1; shift ;;
        --allow-tmpfs) ALLOW_TMPFS=1; shift ;;
        --allow-in-service-cgroup) ALLOW_IN_SERVICE_CGROUP=1; shift ;;
        --importer-cmd) IMPORTER_CMD="$2"; shift 2 ;;
        --health-timeout) HEALTH_TIMEOUT="$2"; shift 2 ;;
        --stop-timeout) STOP_TIMEOUT="$2"; shift 2 ;;
        --log-file) LOG_FILE="$2"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *)
            echo "Error: unknown argument: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [[ -z "$MODE" ]]; then
    usage >&2
    exit 2
fi

log() {
    local ts
    ts="$(date -Iseconds)"
    printf '[%s] [cutover] %s\n' "$ts" "$*"
}

warn() {
    local ts
    ts="$(date -Iseconds)"
    printf '[%s] [cutover] WARNING: %s\n' "$ts" "$*" >&2
}

die() {
    local ts
    ts="$(date -Iseconds)"
    printf '[%s] [cutover] ERROR: %s\n' "$ts" "$*" >&2
    exit 1
}

if [[ "$DETACH" == "1" ]]; then
    if [[ "$MODE" == "precheck" ]]; then
        die "--detach is for cutover or rollback, not precheck"
    fi
    if systemctl --user is-active --quiet "${DETACH_UNIT}.service" 2>/dev/null; then
        die "Detached unit ${DETACH_UNIT}.service is already running; inspect with: journalctl --user -u ${DETACH_UNIT}.service -f"
    fi
    systemctl --user reset-failed "${DETACH_UNIT}.service" 2>/dev/null || true

    relaunch_args=()
    skip_next=0
    for arg in "${ORIG_ARGS[@]}"; do
        if [[ "$skip_next" == "1" ]]; then
            skip_next=0
            continue
        fi
        case "$arg" in
            --detach) continue ;;
            --detach-unit) skip_next=1; continue ;;
            *) relaunch_args+=("$arg") ;;
        esac
    done

    if [[ -z "$LOG_FILE" ]]; then
        mkdir -p -m 700 "$BACKUP_DIR"
        LOG_FILE="$BACKUP_DIR/cutover-$(date +%Y%m%d-%H%M%S).log"
        relaunch_args+=(--log-file "$LOG_FILE")
    fi

    log "Launching detached unit ${DETACH_UNIT}.service in app.slice (outside ${TS_UNIT}/${RS_UNIT})..."
    env -u NOTIFY_SOCKET systemd-run --user --slice=app.slice \
        --unit="$DETACH_UNIT" --same-dir --collect \
        -- "$SCRIPT_PATH" "${relaunch_args[@]}"
    log "Detached unit started."
    log "Follow systemd journal: journalctl --user -u ${DETACH_UNIT}.service -f"
    log "Follow cutover log:     tail -f ${LOG_FILE}"
    exit 0
fi

if [[ -n "$LOG_FILE" ]]; then
    mkdir -p -m 700 "$(dirname -- "$LOG_FILE")"
    touch "$LOG_FILE"
    chmod 600 "$LOG_FILE"
    exec > >(tee -a "$LOG_FILE") 2>&1
fi

guard_not_in_service_cgroup() {
    if [[ "$ALLOW_IN_SERVICE_CGROUP" == "1" ]]; then
        return 0
    fi
    if [[ -r /proc/self/cgroup ]]; then
        local cg ts_re rs_re
        cg="$(cat /proc/self/cgroup)"
        ts_re="${TS_UNIT//./\\.}"
        rs_re="${RS_UNIT//./\\.}"
        if grep -qE "/(${ts_re}|${rs_re})(\$|\.|/)" <<<"$cg"; then
            printf 'ERROR: Refusing to run %s from inside %s/%s cgroup (stopping the service would kill this script).\n' \
                "$MODE" "$TS_UNIT" "$RS_UNIT" >&2
            printf 'Run detached outside the service cgroup instead:\n' >&2
            printf '  env -u NOTIFY_SOCKET systemd-run --user --slice=app.slice --unit=%s --same-dir --collect -- %q %s\n' \
                "$DETACH_UNIT" "$SCRIPT_PATH" "$MODE" >&2
            printf 'Or add --detach to this command.\n' >&2
            exit 2
        fi
    fi
}

require_cmd() {
    command -v "$1" >/dev/null 2>&1 || die "Required command not found on PATH: $1"
}

check_not_tmpfs() {
    local target="$1"
    local label="$2"
    if [[ "$ALLOW_TMPFS" == "1" ]]; then
        return 0
    fi
    local probe="$target"
    while [[ ! -e "$probe" && "$probe" != "/" ]]; do
        probe="$(dirname -- "$probe")"
    done
    local fstype
    fstype="$(stat -f -c %T "$probe" 2>/dev/null || echo unknown)"
    if [[ "$fstype" == "tmpfs" || "$fstype" == "ramfs" ]]; then
        die "$label ($target) is on $fstype (RAM). Place it on disk (e.g. under \$HOME on Btrfs), or pass --allow-tmpfs for tiny tests."
    fi
    log "$label filesystem check ok ($probe: $fstype)"
}

validate_rs_home() {
    local dir="$1"
    local real_home
    real_home="$(realpath "$HOME")"
    [[ "$dir" = /* ]] || die "RS_HOME must be an absolute path: $dir"
    [[ "$dir" != "$HOME" && "$dir" != "$real_home" ]] || die "RS_HOME must be a dedicated subdirectory, not \$HOME"
    case "/$dir/" in
        */../*) die "RS_HOME must not contain '..': $dir" ;;
        */.ppm/*) die "RS_HOME must not contain a '.ppm' component (matches storage::data_home guard): $dir" ;;
    esac
    # Reject symlinks anywhere along existing ancestors (matches storage::data_home).
    local cur="$dir"
    while :; do
        if [[ -L "$cur" ]]; then
            die "RS_HOME or an ancestor is a symlink (forbidden by storage::data_home): $cur"
        fi
        [[ "$cur" == "/" ]] && break
        cur="$(dirname -- "$cur")"
    done
    log "RS_HOME path validation ok ($dir)"
}

port_listening() {
    ss -Hltn "sport = :$PORT" 2>/dev/null | grep -q .
}

wait_unit_stopped_and_port_free() {
    local unit="$1"
    local deadline=$((SECONDS + STOP_TIMEOUT))
    while ((SECONDS < deadline)); do
        if ! systemctl --user is-active --quiet "$unit" 2>/dev/null && ! port_listening; then
            return 0
        fi
        sleep 0.5
    done
    return 1
}

http_get_with_optional_token() {
    # Usage: http_get_with_optional_token <url> <token-or-empty> <body-out-file>
    # Prints HTTP status code to stdout. Passes Authorization header via stdin (-K -) so token never enters argv.
    local url="$1"
    local token="$2"
    local out_file="$3"
    if [[ -n "$token" ]]; then
        local safe_tok
        safe_tok="$(printf '%s' "$token" | tr -d '\r\n')"
        safe_tok="${safe_tok//\\/\\\\}"
        safe_tok="${safe_tok//\"/\\\"}"
        curl -s --max-time 5 -o "$out_file" -w '%{http_code}' -K - "$url" 2>/dev/null <<EOF || echo "000"
header = "Authorization: Bearer ${safe_tok}"
EOF
    else
        curl -s --max-time 5 -o "$out_file" -w '%{http_code}' "$url" 2>/dev/null || echo "000"
    fi
}

read_ts_auth_token() {
    # Reads TS auth token silently from TS_HOME/ppm.db if auth is enabled. Never prints to logs.
    local db="$TS_HOME/ppm.db"
    [[ -r "$db" ]] || return 0
    python3 - "$db" <<'PY' 2>/dev/null || true
import json, sqlite3, sys
uri = f"file:{sys.argv[1]}?mode=ro"
try:
    con = sqlite3.connect(uri, uri=True, timeout=5)
    row = con.execute("SELECT value FROM config WHERE key = 'auth'").fetchone()
    con.close()
    if not row:
        sys.exit(0)
    data = json.loads(row[0])
    if data.get("enabled", True) and data.get("token"):
        sys.stdout.write(str(data["token"]))
except Exception:
    pass
PY
}

read_rs_auth_token() {
    # Reads Rust auth token silently from RS_HOME/ppm-rs.db. Never prints to logs.
    local db="$RS_HOME/ppm-rs.db"
    [[ -r "$db" ]] || return 0
    sqlite3 -readonly -cmd ".timeout 5000" "$db" "SELECT token FROM auth LIMIT 1;" 2>/dev/null | tr -d '\r\n' || true
}

take_sqlite_backup() {
    local src_db="$1"
    local dst_db="$2"
    local label="$3"
    [[ "$dst_db" != *"'"* ]] || die "Backup path must not contain single quotes: $dst_db"
    mkdir -p -m 700 "$(dirname -- "$dst_db")"
    rm -f "$dst_db"
    sqlite3 "$src_db" ".timeout 10000" ".backup '$dst_db'"
    chmod 600 "$dst_db"
    local ic
    ic="$(sqlite3 -readonly "$dst_db" "PRAGMA integrity_check;")"
    [[ "$ic" == "ok" ]] || die "$label failed PRAGMA integrity_check: $ic"
    local sz
    sz="$(stat -c %s "$dst_db")"
    log "$label ok: $dst_db (${sz} bytes, integrity_check=ok)"
}

check_active_chats_idle() {
    if ! systemctl --user is-active --quiet "$TS_UNIT" 2>/dev/null; then
        log "TS unit $TS_UNIT is not currently active; skipping live running-chat check."
        return 0
    fi
    local tmp_body
    tmp_body="$(mktemp)"
    # shellcheck disable=SC2064
    trap "rm -f '$tmp_body'" RETURN

    local token
    token="$(read_ts_auth_token)"
    local code
    code="$(http_get_with_optional_token "http://${HEALTH_HOST}:${PORT}/api/chat/sessions/running" "$token" "$tmp_body")"
    if [[ "$code" != "200" ]]; then
        if [[ "$ALLOW_ACTIVE_CHATS" == "1" ]]; then
            warn "GET /api/chat/sessions/running returned HTTP $code; continuing because --allow-active-chats is set."
            return 0
        fi
        die "GET /api/chat/sessions/running returned HTTP $code on active $TS_UNIT (pass --allow-active-chats to override)."
    fi

    local status_out
    if ! status_out="$(python3 - "$tmp_body" <<'PY'
import json, sys
with open(sys.argv[1], "r", encoding="utf-8") as f:
    payload = json.load(f)
if not payload.get("ok"):
    print("ERR:response ok!=true")
    sys.exit(2)
items = payload.get("data")
if not isinstance(items, list):
    print("ERR:data is not a list")
    sys.exit(2)
print(f"COUNT:{len(items)}")
for item in items[:20]:
    if isinstance(item, dict):
        sid = item.get("sessionId") or item.get("id") or "?"
        proj = item.get("projectName") or item.get("project") or "?"
        print(f"ACTIVE:{proj}/{sid}")
    else:
        print(f"ACTIVE:{item}")
PY
    )"; then
        if [[ "$ALLOW_ACTIVE_CHATS" == "1" ]]; then
            warn "Could not parse /api/chat/sessions/running; continuing because --allow-active-chats is set."
            return 0
        fi
        die "Failed to parse /api/chat/sessions/running response (pass --allow-active-chats to override)."
    fi

    local count
    count="$(awk -F: '/^COUNT:/ {print $2; exit}' <<<"$status_out")"
    if [[ "${count:-0}" != "0" ]]; then
        warn "Found $count active chat turn(s) in flight:"
        grep '^ACTIVE:' <<<"$status_out" | sed 's/^ACTIVE:/  - /' >&2 || true
        if [[ "$ALLOW_ACTIVE_CHATS" == "1" ]]; then
            warn "Continuing despite active chat turns because --allow-active-chats is set."
            return 0
        fi
        die "Refusing to cut over while $count chat turn(s) are running. Wait for them to go idle, or pass --allow-active-chats."
    fi
    log "Active chats check ok: 0 running turns on http://${HEALTH_HOST}:${PORT}"
}

check_tailscale_serve() {
    local allow_restore="${1:-1}"
    if [[ "$SKIP_TAILSCALE" == "1" ]]; then
        log "Tailscale check skipped (--skip-tailscale)."
        return 0
    fi
    require_cmd tailscale
    local status
    status="$(tailscale serve status 2>&1 || true)"
    if grep -q "127.0.0.1:${PORT}" <<<"$status" && { [[ -z "$TAILSCALE_SERVICE" ]] || grep -q "svc:${TAILSCALE_SERVICE}" <<<"$status"; }; then
        log "Tailscale serve check ok (svc:${TAILSCALE_SERVICE} -> http://127.0.0.1:${PORT})"
        return 0
    fi
    if [[ "$allow_restore" != "1" ]]; then
        warn "Tailscale serve does not currently list svc:${TAILSCALE_SERVICE} -> 127.0.0.1:${PORT}."
        return 1
    fi
    warn "Tailscale serve missing svc:${TAILSCALE_SERVICE} -> 127.0.0.1:${PORT}; restoring..."
    tailscale serve --service="svc:${TAILSCALE_SERVICE}" --https=443 --bg --yes "http://127.0.0.1:${PORT}"
    status="$(tailscale serve status 2>&1 || true)"
    grep -q "127.0.0.1:${PORT}" <<<"$status" || {
        warn "Tailscale serve still missing 127.0.0.1:${PORT} after restore."
        return 1
    }
    log "Tailscale serve restored (svc:${TAILSCALE_SERVICE} -> http://127.0.0.1:${PORT})"
    return 0
}

install_rs_unit_if_requested() {
    local user_unit_dir="$HOME/.config/systemd/user"
    local dst="$user_unit_dir/$RS_UNIT"
    if [[ "$INSTALL_UNIT" == "1" ]]; then
        [[ -r "$UNIT_TEMPLATE" ]] || die "Unit template not readable: $UNIT_TEMPLATE"
        mkdir -p "$user_unit_dir"
        install -m 644 "$UNIT_TEMPLATE" "$dst"
        systemctl --user daemon-reload
        log "Installed unit template $UNIT_TEMPLATE -> $dst"
    fi
    systemctl --user cat "$RS_UNIT" >/dev/null 2>&1 || die "Systemd user unit $RS_UNIT not found (install scripts/ppm-rs.service or pass --install-unit)."
    log "Systemd unit check ok ($RS_UNIT)"
}

run_prechecks() {
    log "=== Pre-checks (TS=$TS_UNIT, RS=$RS_UNIT, port=$PORT) ==="
    require_cmd systemctl
    require_cmd sqlite3
    require_cmd curl
    require_cmd ss
    require_cmd python3

    if command -v bun >/dev/null 2>&1 || [[ -x "$HOME/.bun/bin/bun" ]] || [[ -x "$HOME/.local/bin/bun" ]]; then
        log "bun runtime check ok"
    else
        die "bun not found on PATH, ~/.bun/bin/bun, or ~/.local/bin/bun (required for extension host)"
    fi

    [[ -f "$TS_HOME/ppm.db" && -r "$TS_HOME/ppm.db" ]] || die "TypeScript database not found or unreadable: $TS_HOME/ppm.db"
    validate_rs_home "$RS_HOME"
    check_not_tmpfs "$RS_HOME" "RS_HOME"
    check_not_tmpfs "$BACKUP_DIR" "BACKUP_DIR"

    [[ -d "$RELEASE_DIR" ]] || die "Release directory does not exist: $RELEASE_DIR"
    local resolved_release
    resolved_release="$(realpath "$RELEASE_DIR")"
    [[ -x "$RELEASE_DIR/ppm-server" ]] || die "Missing executable ppm-server in $RELEASE_DIR"
    [[ -x "$RELEASE_DIR/ppm-walk" ]] || die "Missing executable ppm-walk in $RELEASE_DIR"
    [[ -r "$RELEASE_DIR/dist/web/index.html" ]] || die "Missing dist/web/index.html in $RELEASE_DIR"
    [[ -d "$RELEASE_DIR/dist/web/assets/monaco" ]] || die "Missing dist/web/assets/monaco in $RELEASE_DIR"
    [[ -d "$RELEASE_DIR/scripts/extension-host" ]] || die "Missing scripts/extension-host in $RELEASE_DIR"
    [[ -d "$RELEASE_DIR/packages/ext-git-graph" ]] || die "Missing packages/ext-git-graph in $RELEASE_DIR"
    log "Release directory sanity check ok ($RELEASE_DIR -> $resolved_release)"

    install_rs_unit_if_requested

    if [[ "$TS_UNIT" == "ppm.service" ]] && systemctl --user is-active --quiet ppm-auto-retrigger.timer 2>/dev/null; then
        warn "ppm-auto-retrigger.timer is active (read-only on ~/.ppm/ppm.log; safe during cutover, update or pause after cutover settles)."
    fi

    check_active_chats_idle

    if [[ "$SKIP_TAILSCALE" != "1" ]]; then
        check_tailscale_serve 0 || warn "Tailscale serve is not currently pointing at 127.0.0.1:${PORT}; post-check will attempt restore."
    fi

    local pre_backup="$BACKUP_DIR/ppm-pre-cutover-$(date +%Y%m%d-%H%M%S).db"
    take_sqlite_backup "$TS_HOME/ppm.db" "$pre_backup" "Pre-stop hot backup"
    log "=== Pre-checks passed ==="
}

verify_rs_postchecks() {
    local deadline=$((SECONDS + HEALTH_TIMEOUT))
    local tmp_health tmp_projects tmp_root tmp_monaco
    tmp_health="$(mktemp)"
    tmp_projects="$(mktemp)"
    tmp_root="$(mktemp)"
    tmp_monaco="$(mktemp)"
    # shellcheck disable=SC2064
    trap "rm -f '$tmp_health' '$tmp_projects' '$tmp_root' '$tmp_monaco'" RETURN

    local health_ok=0
    while ((SECONDS < deadline)); do
        if systemctl --user is-active --quiet "$RS_UNIT" 2>/dev/null; then
            local code
            code="$(http_get_with_optional_token "http://${HEALTH_HOST}:${PORT}/api/health" "" "$tmp_health")"
            if [[ "$code" == "200" ]] && python3 - "$tmp_health" <<'PY' >/dev/null 2>&1
import json, sys
with open(sys.argv[1], "r", encoding="utf-8") as f:
    d = json.load(f)
assert d.get("ok") is True and d.get("data", {}).get("status") == "running"
PY
            then
                health_ok=1
                break
            fi
        fi
        sleep 0.5
    done

    if [[ "$health_ok" != "1" ]]; then
        warn "Post-check failed: $RS_UNIT did not answer healthy on http://${HEALTH_HOST}:${PORT}/api/health within ${HEALTH_TIMEOUT}s"
        return 1
    fi
    log "Post-check 1/5 ok: $RS_UNIT active and GET /api/health == 200 (status=running)"

    local token
    token="$(read_rs_auth_token)"
    if [[ -z "$token" ]]; then
        warn "Post-check failed: could not read auth token from $RS_HOME/ppm-rs.db"
        return 1
    fi
    local pcode
    pcode="$(http_get_with_optional_token "http://${HEALTH_HOST}:${PORT}/api/projects" "$token" "$tmp_projects")"
    if [[ "$pcode" != "200" ]]; then
        warn "Post-check failed: authenticated GET /api/projects returned HTTP $pcode"
        return 1
    fi
    local proj_count
    proj_count="$(python3 - "$tmp_projects" <<'PY' 2>/dev/null || echo "ERR"
import json, sys
with open(sys.argv[1], "r", encoding="utf-8") as f:
    d = json.load(f)
assert d.get("ok") is True and isinstance(d.get("data"), list)
print(len(d["data"]))
PY
    )"
    if [[ "$proj_count" == "ERR" ]]; then
        warn "Post-check failed: GET /api/projects did not return {ok:true, data:[...]}"
        return 1
    fi
    log "Post-check 2/5 ok: authenticated GET /api/projects == 200 (${proj_count} project(s))"

    local rcode
    rcode="$(http_get_with_optional_token "http://${HEALTH_HOST}:${PORT}/" "" "$tmp_root")"
    if [[ "$rcode" != "200" ]] || ! grep -qiE '<!doctype|<html|<div' "$tmp_root"; then
        warn "Post-check failed: GET / returned HTTP $rcode or non-HTML body"
        return 1
    fi
    log "Post-check 3/5 ok: GET / == 200 (web UI HTML served)"

    if [[ -f "$RELEASE_DIR/dist/web/assets/monaco/vs/loader.js" ]]; then
        local mcode
        mcode="$(http_get_with_optional_token "http://${HEALTH_HOST}:${PORT}/assets/monaco/vs/loader.js" "" "$tmp_monaco")"
        if [[ "$mcode" != "200" ]]; then
            warn "Post-check failed: GET /assets/monaco/vs/loader.js returned HTTP $mcode"
            return 1
        fi
        log "Post-check 4/5 ok: GET /assets/monaco/vs/loader.js == 200"
    else
        log "Post-check 4/5 ok: dist/web/assets/monaco present (no vs/loader.js to probe)"
    fi

    if ! check_tailscale_serve 1; then
        warn "Post-check failed: Tailscale serve verification/restore failed"
        return 1
    fi
    log "Post-check 5/5 ok: Tailscale check passed"
    return 0
}

do_rollback() {
    log "=== Rollback: stopping $RS_UNIT and restoring $TS_UNIT on untouched $TS_HOME ==="
    systemctl --user stop "$RS_UNIT" 2>/dev/null || true
    systemctl --user disable "$RS_UNIT" 2>/dev/null || true

    if ! wait_unit_stopped_and_port_free "$RS_UNIT"; then
        warn "$RS_UNIT or port $PORT did not clear cleanly within ${STOP_TIMEOUT}s; continuing TS restore."
    fi

    [[ -f "$TS_HOME/ppm.db" ]] || {
        warn "TS database missing at $TS_HOME/ppm.db — cannot restore TS!"
        return 1
    }

    systemctl --user daemon-reload
    systemctl --user enable --now "$TS_UNIT"

    local tmp_body
    tmp_body="$(mktemp)"
    # shellcheck disable=SC2064
    trap "rm -f '$tmp_body'" RETURN

    local deadline=$((SECONDS + HEALTH_TIMEOUT))
    local ts_ok=0
    while ((SECONDS < deadline)); do
        if systemctl --user is-active --quiet "$TS_UNIT" 2>/dev/null; then
            local code
            code="$(http_get_with_optional_token "http://${HEALTH_HOST}:${PORT}/api/health" "" "$tmp_body")"
            if [[ "$code" == "200" ]]; then
                ts_ok=1
                break
            fi
        fi
        sleep 0.5
    done

    if [[ "$ts_ok" != "1" ]]; then
        warn "Rollback ERROR: $TS_UNIT did not pass GET /api/health within ${HEALTH_TIMEOUT}s!"
        return 1
    fi
    log "Rollback health check ok: $TS_UNIT active and GET /api/health == 200"

    if ! check_tailscale_serve 1; then
        warn "Rollback WARNING: Tailscale serve verification/restore failed; TS is running locally on 127.0.0.1:${PORT}."
        return 1
    fi

    log "=== Rollback complete: $TS_UNIT restored on untouched $TS_HOME ==="
    return 0
}

run_cutover() {
    guard_not_in_service_cgroup
    run_prechecks

    log "=== Step 1/5: Stopping and disabling $TS_UNIT ==="
    systemctl --user stop "$TS_UNIT"
    systemctl --user disable "$TS_UNIT" 2>/dev/null || true
    if ! wait_unit_stopped_and_port_free "$TS_UNIT"; then
        warn "Step 1 failed: $TS_UNIT did not stop or port $PORT remained busy after ${STOP_TIMEOUT}s."
        do_rollback || true
        die "Cutover aborted during Step 1 (rollback attempted)."
    fi
    log "Step 1/5 ok: $TS_UNIT stopped & disabled, port $PORT is free"

    local final_backup="$BACKUP_DIR/ppm-final-cutover-$(date +%Y%m%d-%H%M%S).db"
    log "=== Step 2/5: Taking final quiescent SQLite backup ==="
    if ! ( take_sqlite_backup "$TS_HOME/ppm.db" "$final_backup" "Final quiescent backup" ); then
        warn "Step 2 failed: final backup failed."
        do_rollback || true
        die "Cutover aborted during Step 2 (rollback attempted)."
    fi

    log "=== Step 3/5: Importing snapshot into $RS_HOME ($TS_HOME remains untouched) ==="
    mkdir -p -m 700 "$RS_HOME"
    if [[ -n "$IMPORTER_CMD" ]]; then
        if ! FINAL_BACKUP="$final_backup" TS_HOME="$TS_HOME" RS_HOME="$RS_HOME" \
            RELEASE_DIR="$RELEASE_DIR" INCLUDE_LARGE_DBS="$INCLUDE_LARGE_DBS" \
            bash -c "$IMPORTER_CMD"; then
            warn "Step 3 failed: custom importer command exited non-zero."
            do_rollback || true
            die "Cutover aborted during Step 3 (rollback attempted)."
        fi
    else
        local imp_args=(import-snapshot --from "$final_backup" --source-home "$TS_HOME" --force --json)
        if [[ "$INCLUDE_LARGE_DBS" == "1" ]]; then
            imp_args+=(--include-large-dbs)
        fi
        if ! PPM_RS_HOME="$RS_HOME" "$RELEASE_DIR/ppm-server" "${imp_args[@]}"; then
            warn "Step 3 failed: import-snapshot exited non-zero."
            do_rollback || true
            die "Cutover aborted during Step 3 (rollback attempted)."
        fi
    fi

    if [[ ! -r "$RS_HOME/ppm-rs.db" ]] || [[ "$(sqlite3 -readonly "$RS_HOME/ppm-rs.db" "PRAGMA integrity_check;")" != "ok" ]]; then
        warn "Step 3 failed: $RS_HOME/ppm-rs.db missing or failed PRAGMA integrity_check."
        do_rollback || true
        die "Cutover aborted during Step 3 (rollback attempted)."
    fi
    log "Step 3/5 ok: imported $RS_HOME/ppm-rs.db (integrity_check=ok)"

    log "=== Step 4/5: Enabling and starting $RS_UNIT ==="
    systemctl --user daemon-reload
    if ! systemctl --user enable --now "$RS_UNIT"; then
        warn "Step 4 failed: systemctl enable --now $RS_UNIT failed."
        do_rollback || true
        die "Cutover aborted during Step 4 (rollback attempted)."
    fi

    log "=== Step 5/5: Running post-checks ==="
    if ! verify_rs_postchecks; then
        warn "Step 5 failed: post-checks did not pass; initiating automatic rollback..."
        if do_rollback; then
            die "Cutover failed post-checks and rolled back cleanly to $TS_UNIT."
        else
            die "Cutover failed post-checks AND automatic rollback failed — manual intervention required!"
        fi
    fi

    log "=== CUTOVER SUCCEEDED ==="
    log "Active service: $RS_UNIT (port $PORT, home $RS_HOME)"
    log "Final TS backup: $final_backup"
    log "Untouched TS home: $TS_HOME"
    log "One-command rollback: env -u NOTIFY_SOCKET systemd-run --user --slice=app.slice --unit=ppm-rollback --same-dir --collect -- $SCRIPT_PATH rollback"
}

case "$MODE" in
    precheck)
        run_prechecks
        ;;
    cutover)
        run_cutover
        ;;
    rollback)
        guard_not_in_service_cgroup
        do_rollback
        ;;
esac
