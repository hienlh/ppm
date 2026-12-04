#!/usr/bin/env bash
set -euo pipefail
umask 077
cd -- "$(dirname -- "$0")/.."
repo=$PWD
export PPM_RS_PORT=8291 PPM_RS_HOME="$HOME/.ppm-rs-try"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$repo/target}"
limits=(systemd-run --quiet --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 --)
if [[ -e $PPM_RS_HOME || -L $PPM_RS_HOME ]]; then
    echo "The trial needs a fresh directory. Move $PPM_RS_HOME aside to keep its data before starting another trial." >&2
    exit 1
fi
[[ -r dist/web/index.html ]] || { echo "Missing copied web UI at $repo/dist/web/index.html" >&2; exit 1; }
if ss -Hltn 'sport = :8291' | rg -q .; then
    echo 'Port 8291 is already occupied.' >&2
    exit 1
fi
systemctl --user is-active --quiet freeze-watch || { echo 'freeze-watch is inactive.' >&2; exit 1; }
"${limits[@]}" cargo build --release --locked -j 8 --bin ppm-server
binary="$CARGO_TARGET_DIR/release/ppm-server"
mkdir -m 700 -- "$PPM_RS_HOME"
# import-snapshot selects the newest regular .db and reads an allowlist from a temporary copy.
"${limits[@]}" "$binary" import-snapshot
unset CODEX_HOME CLAUDE_CONFIG_DIR PPM_RS_CLAUDE_CLI PPM_RS_CODEX_CLI
echo 'Open http://127.0.0.1:8291 and paste this trial token at Unlock:'
PPM_RS_DEV_DOORS=1 "$binary" token
echo 'Stop with Ctrl-C here or systemctl --user stop ppm-rs-try.scope from another terminal.'
exec systemd-run --quiet --user --scope --unit=ppm-rs-try --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -- "$binary"
