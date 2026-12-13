#!/usr/bin/env bash
# Single-command full re-gate for ppm-rs:
#   1. Dynamically discovers every paired contract suite under tests/contracts/ (run-p1.sh suites,
#      run-p1.sh handoffs, standalone p8-telegram-*.mjs suites, and standalone paired runners).
#   2. Runs preflight host safety checks (netconsole, freeze-watch, disk/btrfs headroom) and sets
#      up every environment prerequisite (codex/cargo-xwin/ppm-rs-heavy on PATH, PLAYWRIGHT_DIR &
#      CHROMIUM_DIR, scratch copy with node_modules symlink and port rewriting on free scratch ports,
#      and a private locked-cargo.sh binary + ppm-server.build record).
#   3. Executes suites sequentially through ppm-rs-heavy (default timeout 1500 s, >= 900 s for
#      p8-assistant-tools-failed-card), writing a TSV (suite, status, steps, seconds) plus logs.
#   4. Checks the browser's WebSocket fields are all sent by a paired suite (ws-client-fields-gen.ts --check,
#      ws-client-fields-coverage.ts), then runs cargo test, Windows x86_64-pc-windows-gnu bin & test checks (with 8G-safe -j 2 /
#      codegen-units=256 / debug=1 flags), and Windows x86_64-pc-windows-msvc xwin check.
#
# Usage:
#   tests/contracts/run-full-gate.sh [options] [suite ...]
#
# Options:
#   --list                Print discovered suites (one per line) and exit 0
#   --suites s1,s2,...    Run only the comma-separated suites (same as positional args)
#   --out-dir <dir>       Output directory for gate.tsv, logs/, and built bin/ (default: /tmp/ppm-rs-full-gate-<ts>)
#   --tsv <path>          Explicit TSV path (default: <out-dir>/gate.tsv)
#   --binary <path>       Reuse an existing locked-cargo.sh ppm-server binary (skips build step)
#   --rust-port <port>    Scratch Rust port (TS port is always rust-port + 2; default: auto-picked free pair >= 8473)
#   --timeout <seconds>   Per-suite timeout in seconds (default: 1500; >= 900 required for p8-assistant-tools-failed-card)
#   --skip-checks         Skip post-suite cargo test / Windows gnu / MSVC xwin checks
#   --only-checks         Skip contract suites and run only cargo test / Windows gnu / MSVC xwin checks
#   -h, --help            Show this help text

set -euo pipefail

usage() {
    sed -n '2,29p' "$0" | sed 's/^# \{0,1\}//'
}

# Resolve repository checkout and main worktree root (for shared dist/web and node_modules).
repo=$(cd "$(dirname "$0")/../.." && pwd)
main_worktree=$(git -C "$repo" worktree list --porcelain 2>/dev/null | awk '/^worktree / && !found {print substr($0, 10); found=1}')
[ -n "$main_worktree" ] || main_worktree="$repo"

# Defaults
list_only=0
skip_checks=0
only_checks=0
out_dir=""
tsv_path=""
binary_arg="${PPM_RS_BINARY:-}"
rust_port_arg="${PPM_RS_PORT:-}"
suite_timeout="${PPM_SUITE_TIMEOUT:-1500}"
requested_suites=()

while [ "$#" -gt 0 ]; do
    case "$1" in
        --list) list_only=1; shift ;;
        --skip-checks) skip_checks=1; shift ;;
        --only-checks) only_checks=1; shift ;;
        --out-dir)
            [ "$#" -ge 2 ] || { echo "missing value for --out-dir" >&2; exit 2; }
            out_dir=$2; shift 2 ;;
        --tsv)
            [ "$#" -ge 2 ] || { echo "missing value for --tsv" >&2; exit 2; }
            tsv_path=$2; shift 2 ;;
        --binary)
            [ "$#" -ge 2 ] || { echo "missing value for --binary" >&2; exit 2; }
            binary_arg=$2; shift 2 ;;
        --rust-port)
            [ "$#" -ge 2 ] || { echo "missing value for --rust-port" >&2; exit 2; }
            rust_port_arg=$2; shift 2 ;;
        --timeout)
            [ "$#" -ge 2 ] || { echo "missing value for --timeout" >&2; exit 2; }
            suite_timeout=$2; shift 2 ;;
        --suites)
            [ "$#" -ge 2 ] || { echo "missing value for --suites" >&2; exit 2; }
            IFS=',' read -r -a _parts <<< "$2"
            for _s in "${_parts[@]}"; do
                [ -n "$_s" ] && requested_suites+=("$_s")
            done
            shift 2 ;;
        -h|--help) usage; exit 0 ;;
        --) shift; while [ "$#" -gt 0 ]; do requested_suites+=("$1"); shift; done ;;
        -*) echo "unknown option: $1" >&2; usage >&2; exit 2 ;;
        *) requested_suites+=("$1"); shift ;;
    esac
done

case "$suite_timeout" in
    ''|*[!0-9]*) echo "invalid --timeout: $suite_timeout" >&2; exit 2 ;;
esac
if [ "$suite_timeout" -lt 1 ]; then
    echo "invalid --timeout: must be >= 1" >&2
    exit 2
fi

# Dynamically derive every runnable paired contract suite from tests/contracts/.
# Prints lines of "<suite>\t<kind>\t<detail>":
#   run-p1         -> run from scratch copy with rewritten ports
#   run-p1-handoff -> run from real checkout via run-p1.sh (delegates to run-p8-telegram.sh)
#   telegram       -> run from real checkout via run-p8-telegram.sh with <detail> as PPM_PEER
#   standalone     -> run from real checkout via tests/contracts/<detail>
discover_suites() {
    python3 - "$repo" <<'PY'
import fnmatch
import glob
import os
import re
import sys

repo = sys.argv[1]
contracts_dir = os.path.join(repo, "tests", "contracts")
run_p1_path = os.path.join(contracts_dir, "run-p1.sh")
run_p1_text = open(run_p1_path, "r", encoding="utf-8").read()

# 1. Top-level handoffs in run-p1.sh before the `case "$suite"` check.
case_m = re.search(r'case\s+"\$suite"\s+in\s+([^\n;]+)\)', run_p1_text)
if not case_m:
    sys.exit("failed to parse case \"$suite\" patterns in tests/contracts/run-p1.sh")
pre_case = run_p1_text[: case_m.start()]
patterns = [p.strip() for p in case_m.group(1).split("|") if p.strip()]

suites = {}  # name -> (kind, detail)

for m in re.finditer(r'if\s+\[\s*"\$\{1:-\}"\s*=\s*([A-Za-z0-9._-]+)\s*\]', pre_case):
    name = m.group(1)
    suites[name] = ("run-p1-handoff", "run-p1.sh")

# 2. All tests/contracts/*.mjs matched by run-p1.sh `case "$suite"`, excluding *-lib helpers.
mjs_files = sorted(glob.glob(os.path.join(contracts_dir, "*.mjs")))
mjs_names = [os.path.basename(p)[:-4] for p in mjs_files]

for name in mjs_names:
    if name in suites or name.endswith("-lib"):
        continue
    if any(fnmatch.fnmatchcase(name, pat) for pat in patterns):
        suites[name] = ("run-p1", "run-p1.sh")

# 3. Literal (non-glob) run-p1.sh targets that have no same-named .mjs file (e.g. p1-ui-new).
for pat in patterns:
    if any(ch in pat for ch in "*?["):
        continue
    if pat not in suites:
        suites[pat] = ("run-p1", "run-p1.sh")

# 4. Standalone paired runners (run-*.sh with `--setenv PPM_CONTRACT <name>`, excluding
#    container-only DB drivers, host helpers, and duplicates already covered by run-p1.sh).
skip_runners = {
    "run-p1.sh",
    "run-full-gate.sh",
    "run-on-private-ports.sh",
    "run-p8-telegram.sh",
    "run-p6-provider.sh",
    "run-p7-host.sh",
}
for sh_path in sorted(glob.glob(os.path.join(contracts_dir, "run-*.sh"))):
    base = os.path.basename(sh_path)
    if base in skip_runners or base.startswith("run-p9-db-"):
        continue
    text = open(sh_path, "r", encoding="utf-8", errors="replace").read()
    m = re.search(r'--setenv\s+PPM_CONTRACT\s+([A-Za-z0-9._-]+)', text)
    if m:
        name = m.group(1)
        if name not in suites and os.path.isfile(os.path.join(contracts_dir, f"{name}.mjs")):
            suites[name] = ("standalone", base)
    # A runner that takes the suite as its first argument (`--setenv PPM_CONTRACT "$suite"`) lists
    # the suites it accepts in a `case "$suite" in a|b|c) ;;`; each runs as `<runner> <suite>`.
    elif re.search(r'--setenv\s+PPM_CONTRACT\s+"\$suite"', text):
        accepted = re.search(r'case\s+"\$suite"\s+in\s+([^\n)]+)\)\s*;;', text)
        if accepted:
            for name in (n.strip() for n in accepted.group(1).split("|")):
                if name and name not in suites and os.path.isfile(os.path.join(contracts_dir, f"{name}.mjs")):
                    suites[name] = ("standalone", f"{base} {name}")

# 5. Standalone p8-telegram-*.mjs suites not handled by run-p1.sh (driven by run-p8-telegram.sh).
for name in mjs_names:
    if name in suites or name.endswith("-lib"):
        continue
    if name.startswith("p8-telegram-"):
        body = open(os.path.join(contracts_dir, f"{name}.mjs"), "r", encoding="utf-8", errors="replace").read()
        if "telegram-connect-peer.ts" in body:
            peer = "telegram-connect-peer.ts"
        elif "telegram-bridge-peer.ts" in body or "/__push_callback" in body or "/__push" in body:
            peer = "telegram-bridge-peer.ts"
        else:
            peer = "notification-peers.ts"
        suites[name] = ("telegram", peer)

for name in sorted(suites):
    kind, detail = suites[name]
    print(f"{name}\t{kind}\t{detail}")
PY
}

declare -A suite_kind=()
declare -A suite_detail=()
discovered_suites=()
while IFS=$'\t' read -r _name _kind _detail; do
    [ -n "$_name" ] || continue
    discovered_suites+=("$_name")
    suite_kind["$_name"]=$_kind
    suite_detail["$_name"]=$_detail
done < <(discover_suites)

if [ "${#discovered_suites[@]}" -eq 0 ]; then
    echo "no contract suites discovered under $repo/tests/contracts" >&2
    exit 1
fi

if [ "$list_only" -eq 1 ]; then
    printf '%s\n' "${discovered_suites[@]}"
    exit 0
fi

# Validate requested suites (or select all discovered suites).
selected_suites=()
if [ "$only_checks" -eq 0 ]; then
    if [ "${#requested_suites[@]}" -gt 0 ]; then
        for s in "${requested_suites[@]}"; do
            if [ -z "${suite_kind[$s]+x}" ]; then
                echo "unknown contract suite: $s (run with --list to see discovered suites)" >&2
                exit 2
            fi
            selected_suites+=("$s")
        done
    else
        selected_suites=("${discovered_suites[@]}")
    fi
fi

# Enforce >= 900 s timeout when p8-assistant-tools-failed-card is included (waits 630 s grace window).
for s in "${selected_suites[@]}"; do
    if [ "$s" = "p8-assistant-tools-failed-card" ] && [ "$suite_timeout" -lt 900 ]; then
        echo "p8-assistant-tools-failed-card needs >= 900 s timeout (got $suite_timeout s)" >&2
        exit 2
    fi
done

# Trap 1: ensure ~/.local/bin (codex, ppm-rs-heavy) and ~/.cargo/bin (cargo-xwin) are on PATH.
export PATH="$HOME/.local/bin:$HOME/.cargo/bin:$PATH"

heavy_bin=$(command -v ppm-rs-heavy || true)
if [ -z "$heavy_bin" ] || [ ! -x "$heavy_bin" ]; then
    echo "ppm-rs-heavy not found on PATH (expected ~/.local/bin/ppm-rs-heavy)" >&2
    exit 1
fi

# Host safety preflight matching scripts/locked-cargo.sh and ~/.cache/p8v/win-check.sh.
preflight_guards() {
    local avail_home avail_tmp unalloc
    avail_home=$(df --output=avail -k /home | tail -1 | tr -d ' ')
    avail_tmp=$(df --output=avail -k /tmp | tail -1 | tr -d ' ')
    if [ "$avail_home" -lt $((20 * 1024 * 1024)) ]; then
        echo "GUARD_FAIL: /home has less than 20 GiB free (${avail_home} KiB)" >&2
        exit 1
    fi
    if [ "$avail_tmp" -lt $((4 * 1024 * 1024)) ]; then
        echo "GUARD_FAIL: /tmp has less than 4 GiB free (${avail_tmp} KiB)" >&2
        exit 1
    fi
    if [ "$(stat -f -c '%T' /home 2>/dev/null || true)" = "btrfs" ]; then
        unalloc=$(btrfs filesystem usage -b /home 2>/dev/null | awk '/Device unallocated:/ && !found {print $3; found=1}')
        case "$unalloc" in
            ''|*[!0-9]*)
                echo "GUARD_FAIL: cannot read /home btrfs unallocated bytes ('$unalloc')" >&2
                exit 1 ;;
        esac
        if [ "$unalloc" -lt 10737418240 ]; then
            echo "GUARD_FAIL: /home btrfs unallocated is $unalloc bytes (< 10 GiB)" >&2
            exit 1
        fi
    fi
    if ! grep -q '^netconsole ' /proc/modules; then
        echo "GUARD_FAIL: netconsole kernel module is not loaded" >&2
        exit 1
    fi
    if ! systemctl --user is-active --quiet freeze-watch; then
        echo "GUARD_FAIL: freeze-watch user service is not active" >&2
        exit 1
    fi
}

preflight_guards

# Output directory, logs, and TSV path (always canonicalized to absolute paths before any `cd`).
if [ -z "$out_dir" ]; then
    out_dir="${TMPDIR:-/tmp}/ppm-rs-full-gate-$(date +%Y%m%d-%H%M%S)"
fi
mkdir -p "$out_dir/logs"
out_dir=$(cd "$out_dir" && pwd)
if [ -z "$tsv_path" ]; then
    tsv_path="$out_dir/gate.tsv"
else
    mkdir -p "$(dirname "$tsv_path")"
    tsv_path="$(cd "$(dirname "$tsv_path")" && pwd)/$(basename "$tsv_path")"
fi

# Reference TS checkout and web dist.
reference="${PPM_REFERENCE:-$main_worktree/../ppm}"
if [ ! -d "$reference/.git" ] && [ ! -f "$reference/.git" ]; then
    if [ -d "$HOME/Projects/ppm/.git" ]; then
        reference="$HOME/Projects/ppm"
    else
        echo "reference TypeScript repo not found (set PPM_REFERENCE)" >&2
        exit 1
    fi
fi
reference=$(cd "$reference" && pwd)

web_dist="${PPM_WEB_DIST:-}"
if [ -z "$web_dist" ]; then
    if [ -f "$repo/dist/web/index.html" ]; then
        web_dist="$repo/dist/web"
    elif [ -f "$main_worktree/dist/web/index.html" ]; then
        web_dist="$main_worktree/dist/web"
    fi
fi
if [ -n "$web_dist" ] && [ -d "$web_dist" ]; then
    web_dist=$(cd "$web_dist" && pwd)
fi

# Check whether any selected suite needs Playwright / node_modules / codex / scratch copy.
need_playwright=0
need_node_modules=0
need_codex=0
need_scratch_repo=0
for s in "${selected_suites[@]}"; do
    if [ "${suite_kind[$s]}" = "run-p1" ]; then
        need_scratch_repo=1
    fi
    case "$s" in
        p1-ui-new|p7-extensions) need_playwright=1 ;;
    esac
    case "$s" in
        p7-http|p7-ext-api|p7-extensions) need_node_modules=1 ;;
    esac
    case "$s" in
        p7-http|p1-ui-new|p6-chat|p6-controls|p8-assistant|p8-telegram|p8-tab-tools|p8-valid-requests) need_codex=1 ;;
    esac
done

if [ "${#selected_suites[@]}" -gt 0 ]; then
    if [ -z "$web_dist" ] || [ ! -f "$web_dist/index.html" ]; then
        echo "dist/web/index.html not found (set PPM_WEB_DIST)" >&2
        exit 1
    fi
    if [ "$need_codex" -eq 1 ] && ! command -v codex >/dev/null 2>&1; then
        echo "codex binary not found on PATH (needed by run-p1.sh; expected ~/.local/bin/codex)" >&2
        exit 1
    fi
fi

# Trap 2: auto-detect PLAYWRIGHT_DIR and CHROMIUM_DIR when unset.
if [ -z "${PLAYWRIGHT_DIR:-}" ]; then
    for cand in \
        "$repo/node_modules/playwright-core" \
        "$main_worktree/node_modules/playwright-core" \
        "$reference/node_modules/playwright-core" \
        "$HOME/Desktop/Velox/node_modules/playwright-core"; do
        if [ -f "$cand/index.mjs" ]; then
            PLAYWRIGHT_DIR="$cand"
            break
        fi
    done
fi
if [ -z "${CHROMIUM_DIR:-}" ]; then
    # Pick the newest installed ms-playwright chromium binary directory.
    cand=$(ls -1d "$HOME"/.cache/ms-playwright/chromium-*/chrome-linux* 2>/dev/null | sort -V | tail -1 || true)
    if [ -n "$cand" ] && [ -x "$cand/chrome" ]; then
        CHROMIUM_DIR="$cand"
    fi
fi
if [ -n "${PLAYWRIGHT_DIR:-}" ] && [ -d "$PLAYWRIGHT_DIR" ]; then
    PLAYWRIGHT_DIR=$(cd "$PLAYWRIGHT_DIR" && pwd)
fi
if [ -n "${CHROMIUM_DIR:-}" ] && [ -d "$CHROMIUM_DIR" ]; then
    CHROMIUM_DIR=$(cd "$CHROMIUM_DIR" && pwd)
fi
export PLAYWRIGHT_DIR="${PLAYWRIGHT_DIR:-}"
export CHROMIUM_DIR="${CHROMIUM_DIR:-}"

if [ "$need_playwright" -eq 1 ]; then
    if [ -z "$PLAYWRIGHT_DIR" ] || [ ! -f "$PLAYWRIGHT_DIR/index.mjs" ]; then
        echo "PLAYWRIGHT_DIR not found (needed by p1-ui-new / p7-extensions; set PLAYWRIGHT_DIR)" >&2
        exit 1
    fi
    if [ -z "$CHROMIUM_DIR" ] || [ ! -x "$CHROMIUM_DIR/chrome" ]; then
        echo "CHROMIUM_DIR not found (needed by p1-ui-new / p7-extensions; set CHROMIUM_DIR)" >&2
        exit 1
    fi
fi

# Trap 3: resolve node_modules for worktrees / scratch copies (p7-http, p7-extensions).
node_modules_src=""
if [ -d "$repo/node_modules" ]; then
    node_modules_src="$repo/node_modules"
elif [ -d "$main_worktree/node_modules" ]; then
    if [ ! -f "$repo/package.json" ] || [ ! -f "$main_worktree/package.json" ] || cmp -s "$repo/package.json" "$main_worktree/package.json"; then
        node_modules_src="$main_worktree/node_modules"
    else
        echo "worktree has no node_modules and its package.json differs from $main_worktree/package.json" >&2
        if [ "$need_node_modules" -eq 1 ]; then
            exit 1
        fi
    fi
fi
if [ "$need_node_modules" -eq 1 ] && [ -z "$node_modules_src" ]; then
    echo "node_modules not found in $repo or $main_worktree (needed by p7-http / p7-extensions)" >&2
    exit 1
fi

# Pick a free scratch port pair (rust_port, ts_port = rust_port + 2) avoiding bound sockets
# and ports currently referenced by other running gate processes.
pick_scratch_ports() {
    python3 - "${rust_port_arg:-}" <<'PY'
import glob
import os
import re
import subprocess
import sys

explicit = sys.argv[1]

bound = set()
ss_out = subprocess.check_output(["ss", "-Hltn"], text=True, stderr=subprocess.DEVNULL)
for line in ss_out.splitlines():
    parts = line.split()
    if len(parts) < 4:
        continue
    local = parts[3]
    m = re.search(r":(\d+)$", local)
    if m:
        bound.add(int(m.group(1)))

in_use_env = set()
my_pid = os.getpid()
for entry in glob.glob("/proc/[0-9]*"):
    try:
        pid = int(os.path.basename(entry))
    except ValueError:
        continue
    if pid == my_pid:
        continue
    for fname in ("cmdline", "environ"):
        try:
            data = open(os.path.join(entry, fname), "rb").read().decode("latin1", "ignore")
        except OSError:
            continue
        for m in re.finditer(r"(?:PPM_RS_PORT|PPM_TS_PORT|PPM_REF_PORT|PORT_RUST|PORT_REFERENCE)=(\d+)", data):
            in_use_env.add(int(m.group(1)))

reserved = {3210, 8080, 8081, 8303, 8305, 8433, 8435} | bound | in_use_env

if explicit:
    try:
        rs = int(explicit)
    except ValueError:
        sys.exit(f"invalid --rust-port: {explicit}")
    if rs < 1024 or rs > 65533:
        sys.exit(f"invalid --rust-port: {rs}")
    ts = rs + 2
    if rs in bound or ts in bound:
        sys.exit(f"requested scratch port pair {rs}/{ts} is already bound")
    print(f"{rs} {ts}")
    sys.exit(0)

for rs in range(8473, 8994, 10):
    ts = rs + 2
    if rs not in reserved and ts not in reserved:
        print(f"{rs} {ts}")
        sys.exit(0)

sys.exit("failed to find a free scratch port pair in 8473..8995")
PY
}

rust_port=""
ts_port=""
if [ "${#selected_suites[@]}" -gt 0 ]; then
    read -r rust_port ts_port < <(pick_scratch_ports)
fi

# Fixed Cargo target dir + 8G-safe flags (m-95f480e2, m-ea79b398, m-092d4ccf).
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/ppm-rs-gate-target}"
mkdir -p "$CARGO_TARGET_DIR"
export CARGO_TARGET_DIR=$(cd "$CARGO_TARGET_DIR" && pwd)
export CARGO_INCREMENTAL=0

# Verify a private ppm-server binary and its ppm-server.build record using the same rules as
# tests/contracts/run-p8-telegram.sh (binary_sha256 + current Rust tree_sha256 on disk).
verify_binary_record() {
    local bin=$1
    local record actual_bin rec_bin actual_tree rec_tree rec_head cur_head
    record="$(dirname "$bin")/ppm-server.build"
    if [ ! -x "$bin" ] || [ ! -f "$record" ]; then
        echo "no private binary or build record (expected executable $bin and $record)" >&2
        exit 1
    fi
    actual_bin=$(sha256sum <"$bin" | cut -d' ' -f1)
    rec_bin=$(awk -F= '/^binary_sha256=/ && !f {print $2; f=1}' "$record")
    if [ -z "$rec_bin" ] || [ "$actual_bin" != "$rec_bin" ]; then
        echo "binary does not match its build record ($bin)" >&2
        exit 1
    fi
    # The recorded source tree must be the tree on disk now (covering uncommitted work too);
    # a different HEAD alone is only a note.
    actual_tree=$(cd "$repo" && git ls-files -co --exclude-standard -z ppm-server Cargo.toml Cargo.lock ppm-walk ppm-sdk-host | LC_ALL=C sort -z | xargs -0 sha256sum | sha256sum | cut -d' ' -f1)
    rec_tree=$(awk -F= '/^tree_sha256=/ && !f {print $2; f=1}' "$record")
    if [ -z "$rec_tree" ] || [ "$actual_tree" != "$rec_tree" ]; then
        echo "binary was built from a different source tree than the one on disk" >&2
        exit 1
    fi
    # p10-upgrade and p15-cli-lifecycle need the contract-test build; a record from before it is rebuilt, not reused.
    if ! grep -qx 'features=contract-tests' "$record"; then
        echo "binary was not built with --features contract-tests (rebuild with scripts/locked-cargo.sh build)" >&2
        exit 1
    fi
    rec_head=$(awk -F= '/^head=/ && !f {print $2; f=1}' "$record")
    cur_head=$(git -C "$repo" rev-parse HEAD)
    if [ "$rec_head" != "$cur_head" ]; then
        echo "note: build record names another HEAD (the source tree matches)" >&2
    fi
}

# Build or validate the private ppm-server binary when contract suites will run.
binary=""
if [ "${#selected_suites[@]}" -gt 0 ]; then
    if [ -n "$binary_arg" ]; then
        if [ ! -d "$(dirname "$binary_arg")" ]; then
            echo "no private binary or build record ($binary_arg)" >&2
            exit 1
        fi
        binary="$(cd "$(dirname "$binary_arg")" && pwd)/$(basename "$binary_arg")"
        verify_binary_record "$binary"
    else
        echo "[gate] building private binary via scripts/locked-cargo.sh build -> $out_dir/bin"
        build_log="$out_dir/logs/locked-build.log"
        if ! CARGO_PROFILE_DEV_CODEGEN_UNITS="${CARGO_PROFILE_DEV_CODEGEN_UNITS:-64}" CARGO_PROFILE_DEV_DEBUG=1 \
            "$heavy_bin" sh "$repo/scripts/locked-cargo.sh" build "$out_dir/bin" > "$build_log" 2>&1; then
            echo "[gate] locked-cargo.sh build failed (log: $build_log):" >&2
            tail -30 "$build_log" >&2 || true
            exit 1
        fi
        binary="$out_dir/bin/ppm-server"
        verify_binary_record "$binary"
        cat "$out_dir/bin/ppm-server.build"
    fi
fi

# Prepare a scratch checkout copy with word-bounded 8303/8305 port rewriting (excluding frozen
# db-driver/oracle JSON fixtures) and node_modules / dist / src / packages / scripts symlinks.
scratch_repo=""
cleanup() {
    if [ -n "$scratch_repo" ] && [ -d "$scratch_repo" ]; then
        rm -rf "$scratch_repo"
    fi
}
trap cleanup EXIT
trap 'cleanup; exit 130' INT
trap 'cleanup; exit 143' TERM

if [ "$need_scratch_repo" -eq 1 ]; then
    scratch_repo=$(mktemp -d "${TMPDIR:-/tmp}/ppm-rs-gate-repo.XXXXXX")
    mkdir -p "$scratch_repo/tests"
    cp -a "$repo/tests/contracts" "$repo/tests/e2e" "$scratch_repo/tests/"
    for entry in dist scripts src packages ppm-server ppm-walk Cargo.toml Cargo.lock package.json; do
        if [ -e "$repo/$entry" ]; then
            ln -s "$repo/$entry" "$scratch_repo/$entry"
        fi
    done
    if [ ! -e "$scratch_repo/dist" ] && [ -d "$main_worktree/dist" ]; then
        ln -s "$main_worktree/dist" "$scratch_repo/dist"
    fi
    if [ -n "$node_modules_src" ]; then
        ln -s "$node_modules_src" "$scratch_repo/node_modules"
    fi
    # Rewrite default 8303/8305 ports across tests/contracts and tests/e2e (including fixtures
    # like tests/e2e/fixtures/replay-codex.py), leaving UUIDs and db-driver/oracle JSON untouched.
    python3 - "$scratch_repo/tests" "$rust_port" "$ts_port" <<'PY'
import os
import re
import sys

root, rs_port, ts_port = sys.argv[1], sys.argv[2], sys.argv[3]
pat_rs = re.compile(r"\b8303\b")
pat_ts = re.compile(r"\b8305\b")

for dirpath, dirnames, filenames in os.walk(root):
    # Skip frozen DB export oracle payloads.
    rel = os.path.relpath(dirpath, root).replace(os.sep, "/")
    if rel == "contracts/db-driver/oracle" or rel.startswith("contracts/db-driver/oracle/"):
        dirnames[:] = []
        continue
    for fn in filenames:
        path = os.path.join(dirpath, fn)
        if os.path.islink(path):
            continue
        try:
            raw = open(path, "rb").read()
        except OSError:
            continue
        if b"\0" in raw:
            continue
        if b"8303" not in raw and b"8305" not in raw:
            continue
        text = raw.decode("utf-8", errors="surrogateescape")
        updated = pat_rs.sub(rs_port, text)
        updated = pat_ts.sub(ts_port, updated)
        if updated != text:
            with open(path, "wb") as f:
                f.write(updated.encode("utf-8", errors="surrogateescape"))
PY
fi

# Parse step counts from a suite or cargo-test log (mirrors ~/.cache/p8v/gate-table.py).
parse_steps() {
    python3 - "$1" "$2" <<'PY'
import re
import sys

log_path, kind = sys.argv[1], sys.argv[2]
text = open(log_path, "r", encoding="utf-8", errors="replace").read()

if kind == "cargo-test":
    results = re.findall(
        r"test result: [a-z]+\.\s+(\d+) passed;\s+(\d+) failed;\s+\d+ ignored;\s+\d+ measured;\s+(\d+) filtered out;",
        text,
    )
    # Exclude child re-exec lines like matches_croner_oracle (`1 passed; ... N filtered out`).
    unfiltered = [(int(p), int(f)) for p, f, filt in results if int(filt) == 0]
    chosen = unfiltered or [(int(p), int(f)) for p, f, _ in results]
    if chosen:
        p = sum(a for a, _ in chosen)
        f = sum(b for _, b in chosen)
        print(f"{p} pass / {f} fail")
    else:
        print("0 pass / 0 fail")
    sys.exit(0)

if kind == "check":
    print("check")
    sys.exit(0)

m = re.findall(r"SUMMARY[^\n]*?(\d+) pass, (\d+) fail", text)
if m:
    print(f"{m[-1][0]} pass / {m[-1][1]} fail")
    sys.exit(0)

m2 = re.search(r"\((\d+) paired checks?, (\d+) failures?\)", text)
if m2:
    print(f"{m2.group(1)} pass / {m2.group(2)} fail")
    sys.exit(0)

passes = re.findall(r"^PASS[^\n]*", text, re.M)
fails = len(re.findall(r"^FAIL", text, re.M))
n = 0
for p in passes:
    s = re.search(r"(\d+) (?:steps|checks)", p)
    n += int(s.group(1)) if s else 1
print(f"{n} pass / {fails} fail")
PY
}

# Initialize TSV header.
printf 'suite\tstatus\tsteps\tseconds\n' > "$tsv_path"

echo "[gate] repo=$repo"
echo "[gate] reference=$reference"
echo "[gate] ports=${rust_port:-none}/${ts_port:-none} timeout=${suite_timeout}s suites=${#selected_suites[@]} checks=$((1 - skip_checks))"
echo "[gate] tsv=$tsv_path logs=$out_dir/logs"

total_suites=0
passed_suites=0
failed_suites=0

for s in "${selected_suites[@]}"; do
    total_suites=$((total_suites + 1))
    log="$out_dir/logs/${s}.log"
    t0=$(date +%s)
    rc=0
    kind="${suite_kind[$s]}"
    detail="${suite_detail[$s]}"

    case "$kind" in
        run-p1)
            (
                cd "$scratch_repo"
                PPM_REFERENCE="$reference" \
                PPM_WEB_DIST="$web_dist" \
                PPM_RS_BINARY="$binary" \
                PPM_RS_PORT="$rust_port" \
                PPM_TS_PORT="$ts_port" \
                PLAYWRIGHT_DIR="$PLAYWRIGHT_DIR" \
                CHROMIUM_DIR="$CHROMIUM_DIR" \
                "$heavy_bin" timeout --kill-after=30 "$suite_timeout" sh tests/contracts/run-p1.sh "$s"
            ) > "$log" 2>&1 || rc=$?
            ;;
        run-p1-handoff)
            (
                cd "$repo"
                PPM_REFERENCE="$reference" \
                PPM_WEB_DIST="$web_dist" \
                PPM_RS_BINARY="$binary" \
                PORT_RUST="$rust_port" \
                PORT_REFERENCE="$ts_port" \
                "$heavy_bin" timeout --kill-after=30 "$suite_timeout" sh tests/contracts/run-p1.sh "$s"
            ) > "$log" 2>&1 || rc=$?
            ;;
        telegram)
            (
                cd "$repo"
                PPM_REFERENCE="$reference" \
                PPM_WEB_DIST="$web_dist" \
                PPM_RS_BINARY="$binary" \
                PPM_CONTRACT="$s" \
                PPM_PEER="$detail" \
                PORT_RUST="$rust_port" \
                PORT_REFERENCE="$ts_port" \
                "$heavy_bin" timeout --kill-after=30 "$suite_timeout" sh tests/contracts/run-p8-telegram.sh
            ) > "$log" 2>&1 || rc=$?
            ;;
        standalone)
            (
                cd "$repo"
                # A detail is a runner file, plus the suite name it takes when it runs several.
                runner_file=${detail%% *}
                runner_arg=${detail#"$runner_file"}
                runner_arg=${runner_arg# }
                PPM_REFERENCE="$reference" \
                PPM_WEB_DIST="$web_dist" \
                PPM_RS_BINARY="$binary" \
                PORT_RUST="$rust_port" \
                PORT_REFERENCE="$ts_port" \
                PPM_RS_PORT="$rust_port" \
                PPM_TS_PORT="$ts_port" \
                "$heavy_bin" timeout --kill-after=30 "$suite_timeout" sh "tests/contracts/$runner_file" ${runner_arg:+"$runner_arg"}
            ) > "$log" 2>&1 || rc=$?
            ;;
        *)
            echo "internal error: unknown runner kind '$kind' for suite '$s'" >&2
            exit 1
            ;;
    esac

    dt=$(( $(date +%s) - t0 ))
    steps=$(parse_steps "$log" "suite")
    if [ "$rc" -eq 0 ]; then
        status="PASS"
        passed_suites=$((passed_suites + 1))
    else
        status="FAIL"
        failed_suites=$((failed_suites + 1))
    fi
    printf '%s\t%s\t%s\t%s\n' "$s" "$status" "$steps" "$dt" >> "$tsv_path"
    echo "[suite ${total_suites}/${#selected_suites[@]}] ${s} ${status} (${steps}, ${dt}s, rc=${rc})"
done

# Post-suite checks: cargo test, Windows GNU bin + test, Windows MSVC xwin.
total_checks=0
passed_checks=0
failed_checks=0

run_check() {
    local name=$1
    local parse_kind=$2
    shift 2
    local log="$out_dir/logs/${name}.log"
    local t0 dt rc steps status
    total_checks=$((total_checks + 1))
    t0=$(date +%s)
    rc=0
    ( cd "$repo" && "$@" ) > "$log" 2>&1 || rc=$?
    dt=$(( $(date +%s) - t0 ))
    steps=$(parse_steps "$log" "$parse_kind")
    if [ "$rc" -eq 0 ]; then
        status="PASS"
        passed_checks=$((passed_checks + 1))
    else
        status="FAIL"
        failed_checks=$((failed_checks + 1))
    fi
    printf '%s\t%s\t%s\t%s\n' "$name" "$status" "$steps" "$dt" >> "$tsv_path"
    echo "[check] ${name} ${status} (${steps}, ${dt}s, rc=${rc})"
}

if [ "$skip_checks" -eq 0 ]; then
    # 0. The browser's /ws/chat and /ws/global fields (ppm/73): the list still matches the TypeScript, and every field
    #    is sent with a value by a paired suite or waits in the baseline with its reason. Seconds, no cargo.
    run_check "ws-client-fields-list" "check" \
        bun "$repo/tests/contracts/ws-client-fields-gen.ts" --reference "$reference" --check
    run_check "ws-client-fields-coverage" "check" \
        env PPM_REFERENCE="$reference" bun "$repo/tests/contracts/ws-client-fields-coverage.ts"

    # Re-verify guards before heavy cargo checks.
    preflight_guards

    # 1. Native Rust unit tests via locked-cargo.sh (already scopes MemoryMax=8G and -j 2).
    # Keep dev dep codegen-units=64 so cargo test reuses dev deps, raising only ppm-server.
    run_check "cargo-test" "cargo-test" \
        env CARGO_INCREMENTAL=0 \
            CARGO_TARGET_DIR="$CARGO_TARGET_DIR" \
            CARGO_PROFILE_DEV_CODEGEN_UNITS=64 \
            CARGO_PROFILE_DEV_DEBUG=1 \
            "$heavy_bin" sh "$repo/scripts/locked-cargo.sh" test \
            --config 'profile.test.package.ppm-server.codegen-units=256' \
            --config 'profile.test.package.ppm-server.debug=1'

    # 2. Windows GNU bin check (-D warnings, 8G-safe codegen flags).
    run_check "win-gnu-bin" "check" \
        env CARGO_INCREMENTAL=0 \
            CARGO_TARGET_DIR="$CARGO_TARGET_DIR" \
            CARGO_PROFILE_DEV_CODEGEN_UNITS=64 \
            "$heavy_bin" systemd-run --user --scope --slice=app.slice \
            -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- \
            cargo rustc --locked -j 2 -p ppm-server --bin ppm-server \
            --target x86_64-pc-windows-gnu \
            --config 'profile.dev.package.ppm-server.codegen-units=256' \
            --config 'profile.dev.package.ppm-server.debug=1' \
            -- -D warnings

    # 3. Windows GNU test check (--profile test, -D warnings, 8G-safe -j 2 + codegen-units=256 + debug=1).
    run_check "win-gnu-test" "check" \
        env CARGO_INCREMENTAL=0 \
            CARGO_TARGET_DIR="$CARGO_TARGET_DIR" \
            CARGO_PROFILE_DEV_CODEGEN_UNITS=64 \
            "$heavy_bin" systemd-run --user --scope --slice=app.slice \
            -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- \
            cargo rustc --locked -j 2 -p ppm-server --bin ppm-server --profile test \
            --target x86_64-pc-windows-gnu \
            --config 'profile.dev.package.ppm-server.codegen-units=256' \
            --config 'profile.dev.package.ppm-server.debug=1' \
            --config 'profile.test.package.ppm-server.codegen-units=256' \
            --config 'profile.test.package.ppm-server.debug=1' \
            -- -D warnings

    # 4. Windows MSVC xwin check (--bins --tests, -D warnings, 8G-safe flags).
    if ! command -v cargo-xwin >/dev/null 2>&1; then
        total_checks=$((total_checks + 1))
        failed_checks=$((failed_checks + 1))
        printf 'win-msvc-xwin\tFAIL\tmissing cargo-xwin\t0\n' >> "$tsv_path"
        echo "[check] win-msvc-xwin FAIL (cargo-xwin not found on PATH)" >&2
    else
        run_check "win-msvc-xwin" "check" \
            env CARGO_INCREMENTAL=0 \
                CARGO_TARGET_DIR="$CARGO_TARGET_DIR" \
                CARGO_PROFILE_DEV_CODEGEN_UNITS=64 \
                RUSTFLAGS="-D warnings" \
                "$heavy_bin" systemd-run --user --scope --slice=app.slice \
                -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- \
                cargo xwin check --locked -j 2 -p ppm-server --bins --tests \
                --target x86_64-pc-windows-msvc \
                --config 'profile.dev.package.ppm-server.codegen-units=256' \
                --config 'profile.dev.package.ppm-server.debug=1' \
                --config 'profile.test.package.ppm-server.codegen-units=256' \
                --config 'profile.test.package.ppm-server.debug=1'
    fi
fi

echo "[gate] DONE suites=${passed_suites}/${total_suites} checks=${passed_checks}/${total_checks} tsv=${tsv_path}"
if [ "$failed_suites" -gt 0 ] || [ "$failed_checks" -gt 0 ]; then
    exit 1
fi
