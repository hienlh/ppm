#!/bin/sh
# Paired TS (76b70b9d1) == Rust (ppm-server) runner for p15-assistant-delta (P3-a, P3-b, P4, cli reference, instructions).
# Uses fake Anthropic + fake Telegram peers inside an unshared bwrap sandbox (zero real network/credentials).
set -eu
if [ "${1:-}" != --inside-scope ]; then
    exec systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -- "$0" --inside-scope "$@"
fi
shift
repo=$(cd "$(dirname "$0")/../.." && pwd)
suite=${1:-p15-assistant-delta-rules}
case "$suite" in
    p15-assistant-delta-rules|p15-assistant-delta-org|p15-assistant-delta-cards|p15-assistant-delta-cli|p15-assistant-delta-instructions) ;;
    *) echo "Unknown suite: $suite" >&2; exit 2 ;;
esac
reference=${PPM_REFERENCE:-"$repo/../ppm"}
default_ts_ref=76b70b9d182749e427455d8c2b9d07eeff3a5d11
# p15-assistant-delta-org reads ppm/8 (option A: the project layer is the manager's own rules, so its lines skip the
# duty check), which is on ~/Projects/ppm local/test only (b29023558, not pushed): archived locally, never fetched.
if [ "$suite" = p15-assistant-delta-org ]; then default_ts_ref=b29023558e65c00e8d37662b9763a580e5009de6; fi
ts_ref=${PPM_TS_REF:-$default_ts_ref}
binary=${PPM_RS_BINARY:-"${CARGO_TARGET_DIR:-$repo/target}/debug/ppm-server"}
rust_port=${PPM_RS_PORT:-8483}
ts_port=${PPM_TS_PORT:-8485}
dist=${PPM_WEB_DIST:-"$repo/dist/web"}
test -f "$dist/index.html"
test -x "$binary"

scratch=$(mktemp -d)
trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1])" "$scratch"' EXIT
mkdir -p "$scratch/source/scripts/converters" "$scratch/source/node_modules" "$scratch/source/dist/web" "$scratch/home" "$scratch/reference" "$scratch/rust"
git -C "$reference" archive "$ts_ref" src packages package.json | tar -x -C "$scratch/source"
"$repo/tests/contracts/reference-version.sh" "$binary" "$scratch/source/package.json"

bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
  --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
  --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
  --bind "$scratch" /scratch --ro-bind "$scratch/source" /oracle \
  --ro-bind "$reference/node_modules" /oracle/node_modules --ro-bind "$dist" /oracle/dist/web \
  --ro-bind "$(command -v bun)" /tools/bun --ro-bind "$binary" /tools/ppm-server \
  --ro-bind "$repo/tests/e2e" /fixtures \
  --ro-bind "$reference/node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude" /tools/claude \
  --ro-bind "$repo/scripts/converters" /oracle/scripts/converters \
  --ro-bind "$repo/tests/contracts" /contracts --chdir /oracle \
  --setenv SHELL /bin/bash --setenv PPM_CONTRACT "$suite" --setenv PATH /tools:/usr/bin --setenv HOME /scratch/home \
  --setenv PPM_RS_PORT "$rust_port" --setenv PPM_REF_PORT "$ts_port" --setenv PPM_TS_PORT "$ts_port" \
  --setenv PPM_HOME /scratch/reference --setenv PPM_RS_HOME /scratch/rust \
  /bin/sh -ec '
    bun /fixtures/start-chat-fixture.ts &
    fake=$!
    for i in $(seq 1 100); do [ -s /scratch/fixture-url ] && break; sleep .05; done
    export ANTHROPIC_BASE_URL=$(cat /scratch/fixture-url)
    export ANTHROPIC_API_KEY=fixture-only-key CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1

    bun /fixtures/fixtures/telegram-bridge-peer.ts &
    peer_fake=$!
    for i in $(seq 1 100); do [ -s /scratch/peers.json ] && break; sleep .05; done
    ts_tg_port=$(python3 -c "import json; print(json.load(open(\"/scratch/peers.json\"))[\"ts\"][\"telegram\"])")
    rs_tg_port=$(python3 -c "import json; print(json.load(open(\"/scratch/peers.json\"))[\"rust\"][\"telegram\"])")

    start_both() {
      env PPM_TELEGRAM_API_BASE="http://127.0.0.1:$ts_tg_port" \
        bun src/server/index.ts __serve__ "$PPM_TS_PORT" 127.0.0.1 >>/scratch/reference.log 2>&1 &
      old=$!
      env PPM_TELEGRAM_API_BASE="http://127.0.0.1:$rs_tg_port" \
        ppm-server >>/scratch/rust.log 2>&1 &
      new=$!
      trap "kill $old $new $fake $peer_fake 2>/dev/null || true" EXIT
      for i in $(seq 1 150); do
        if curl -fs "http://127.0.0.1:$PPM_TS_PORT/api/health" >/dev/null && curl -fs "http://127.0.0.1:$PPM_RS_PORT/api/health" >/dev/null; then
          return 0
        fi
        sleep 0.1
      done
      echo "Servers did not become ready" >&2
      tail -40 /scratch/reference.log /scratch/rust.log >&2 || true
      exit 1
    }

    start_both
    bun "/contracts/$PPM_CONTRACT.mjs"

    if [ "$PPM_CONTRACT" = p15-assistant-delta-rules ]; then
      kill "$old" "$new"
      wait "$old" || true
      wait "$new" || true
      start_both
      RESTARTED=1 bun "/contracts/$PPM_CONTRACT.mjs"
    fi
  '
