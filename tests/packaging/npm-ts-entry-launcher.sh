#!/usr/bin/env bash
# The TS build's entry files in the npm package (ppm/95 T2), run the way TS 0.27's autostart runs them, offline:
#   systemd/launchd  <bun> run <pkg>/src/services/supervisor.ts __supervise__ <port> <host> [profile] [--share]
#   Windows task     <bun> run <pkg>/src/index.ts __ensure_supervisor__
# where <pkg> is wherever `npm install -g` or `bun install -g` put @hienlh/ppm. The packages are laid out by
# scripts/npm-packages.ts, served by a fake registry on loopback, and installed both ways inside a network namespace
# of their own; nothing is published and no registry is reached.
#
# 1. With a stand-in binary (npm-ts-entry-fake-ppm.sh), for both installs and both files: the binary gets the
#    arguments unchanged, NOTIFY_SOCKET, PPM_SHIM_PID (the launcher) and PPM_SHIM_ENTRY (the file run); SIGTERM,
#    SIGINT, SIGHUP, SIGUSR1 and SIGUSR2 sent to the launcher reach it; the launcher ends with its exit code, or by the
#    same signal when it was killed by one.
# 2. With a real binary (PPM_RS_BINARY, an ordinary build), as systemd would start it: the supervisor's notification
#    is `MAINPID=<its pid>` and `READY=1`, naming the launcher's child, and a SIGTERM to the launcher stops it.
#
#   [PPM_RS_BINARY=<ordinary ppm-server>] bash tests/packaging/npm-ts-entry-launcher.sh
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
binary=${PPM_RS_BINARY:-}
port=${PPM_RS_PORT:-18531}
case "$(uname -m)" in x86_64) here=linux-x64 ;; aarch64) here=linux-arm64 ;; *) echo "unsupported host" >&2; exit 1 ;; esac
node_home=$(dirname "$(dirname "$(readlink -f "$(command -v node)")")")
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir -p "$scratch/web" "$scratch/fake" "$scratch/real" "$scratch/home" "$scratch/elsewhere"
printf '<html>web</html>' >"$scratch/web/index.html"
cp "$repo/tests/packaging/npm-ts-entry-fake-ppm.sh" "$scratch/fake-ppm"
chmod 755 "$scratch/fake-ppm"
pack() { # <binary> <web> <out>
  bun "$repo/scripts/npm-packages.ts" --bin "$here=$1" --web "$2" --out "$3" --dry-run >"$3.log" 2>&1 \
    || { cat "$3.log"; fail "packing $1"; }
  bash "$repo/tests/packaging/fake-registry-sdk.sh" "$3/tarballs" || fail "packing the SDK"
}
pack "$scratch/fake-ppm" "$scratch/web" "$scratch/fake/out"
if [ -n "$binary" ]; then
  [ -x "$binary" ] || fail "no binary: $binary"
  pack "$binary" "${PPM_WEB_DIST:-$scratch/web}" "$scratch/real/out"
fi

bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
    --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
    --bind "$scratch" /scratch --ro-bind "$(command -v bun)" /tools/bun \
    --ro-bind "$node_home" /tools/node \
    --ro-bind "$repo/tests/packaging/fake-npm-registry.mjs" /tools/registry.mjs \
    --chdir /scratch/elsewhere \
    --setenv PATH /tools:/tools/node/bin:/usr/bin \
    --setenv HOME /scratch/home --setenv PPM_RS_HOME /scratch/home/ppm-rs \
    --setenv NPM_CONFIG_USERCONFIG /dev/null --setenv npm_config_cache /scratch/npm-cache \
    --setenv BUN_INSTALL /scratch/bun --setenv PORT "$port" --setenv REAL "${binary:+1}" \
    /bin/bash -c '
      set -euo pipefail
      fail() { echo "FAIL: $*" >&2; exit 1; }
      pids=()
      trap "kill \${pids[*]} 2>/dev/null || true" EXIT

      # A fake registry per package set; npm and bun install @hienlh/ppm from it, as a TS install upgrades.
      install_both() { # <tarballs> <registry port> <npm prefix> <bun dir>
        bun /tools/registry.mjs "$1" "$2" >"$1.registry.log" 2>&1 &
        pids+=($!)
        for i in $(seq 1 50); do curl -fs "http://127.0.0.1:$2/@hienlh%2fppm" >/dev/null && break; sleep 0.1; done
        npm_config_registry="http://127.0.0.1:$2/" npm install -g --prefix "$3" --ignore-scripts --legacy-peer-deps \
          --no-audit --no-fund @hienlh/ppm >"$1.npm.log" 2>&1 || { cat "$1.npm.log"; fail "npm install -g @hienlh/ppm"; }
        BUN_INSTALL="$4" BUN_CONFIG_REGISTRY="http://127.0.0.1:$2/" NPM_CONFIG_REGISTRY="http://127.0.0.1:$2/" \
          bun install -g --no-cache @hienlh/ppm >"$1.bun.log" 2>&1 || { cat "$1.bun.log"; fail "bun install -g @hienlh/ppm"; }
      }

      # Waits until $1 holds a line matching $2.
      wait_for() {
        for i in $(seq 1 100); do grep -q "$2" "$1" 2>/dev/null && return 0; sleep 0.05; done
        echo "--- $1"; cat "$1" 2>/dev/null || true
        fail "no \"$2\" in $1"
      }

      install_both /scratch/fake/out/tarballs $((PORT + 1)) /scratch/fake/npm /scratch/fake/bun
      for pkg in /scratch/fake/npm/lib/node_modules/@hienlh/ppm /scratch/fake/bun/install/global/node_modules/@hienlh/ppm; do
        [ -f "$pkg/src/services/supervisor.ts" ] && [ -f "$pkg/src/index.ts" ] || fail "no TS entry files in $pkg"
        for entry in src/services/supervisor.ts src/index.ts; do
          file="$pkg/$entry"
          what="$entry ($pkg)"
          if [ "$entry" = src/index.ts ]; then args=(__ensure_supervisor__); else args=(__supervise__ 8080 0.0.0.0 dev --share); fi

          # Arguments, environment, signals passed on, the exit code of a binary that handles SIGTERM.
          log=/scratch/run.log; : >"$log"
          FAKE_LOG="$log" NOTIFY_SOCKET=/run/user/1000/systemd/notify bun run "$file" "${args[@]}" &
          shim=$!
          wait_for "$log" "^ready"
          grep -qx "start pid=[0-9]* ppid=$shim args=${args[*]} shim=$shim entry=$file notify=/run/user/1000/systemd/notify" "$log" \
            || { cat "$log"; fail "$what: the binary was not started by the launcher with its arguments and environment"; }
          for s in HUP USR1 USR2 INT; do
            kill -s "$s" "$shim"
            wait_for "$log" "^got-$s$"
          done
          kill -s TERM "$shim"
          set +e; wait "$shim"; code=$?; set -e
          grep -qx got-TERM "$log" || fail "$what: SIGTERM did not reach the binary"
          [ "$code" -eq 42 ] || fail "$what: the launcher ended with $code, the binary with 42"

          # A plain exit code.
          set +e; FAKE_LOG=/dev/null FAKE_MODE=exit7 bun run "$file" "${args[@]}"; code=$?; set -e
          [ "$code" -eq 7 ] || fail "$what: exit code $code, not 7"

          # A binary killed by a signal: the launcher ends by the same signal (a shell reads 128+15).
          set +e; FAKE_LOG=/dev/null FAKE_MODE=die bun run "$file" "${args[@]}"; code=$?; set -e
          [ "$code" -eq 143 ] || fail "$what: the binary died of SIGTERM, the launcher ended with $code"
        done
      done
      echo "PASS TS entry files: arguments, NOTIFY_SOCKET, signals and exit codes (npm and bun installs)"

      [ -n "$REAL" ] || { echo "SKIP the real binary (no PPM_RS_BINARY)"; exit 0; }
      install_both /scratch/real/out/tarballs $((PORT + 2)) /scratch/real/npm /scratch/real/bun
      pkg=/scratch/real/npm/lib/node_modules/@hienlh/ppm
      bin=$(readlink -f "$pkg/node_modules/@hienlh/ppm-'"$here"'/ppm")
      [ -x "$bin" ] || fail "no platform binary under $pkg"
      # systemd'"'"'s side of Type=notify: a datagram socket the supervisor reports to.
      python3 -I -c "
import socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
s.bind(sys.argv[1])
with open(sys.argv[2], \"ab\", buffering=0) as f:
    while True:
        f.write(s.recv(4096).replace(b\"\\n\", b\" \") + b\"\\n\")
" /scratch/notify.sock /scratch/notify.log &
      pids+=($!)
      for i in $(seq 1 50); do [ -S /scratch/notify.sock ] && break; sleep 0.05; done
      NOTIFY_SOCKET=/scratch/notify.sock INVOCATION_ID=p97-test bun run "$pkg/src/services/supervisor.ts" \
        __supervise__ "$PORT" 127.0.0.1 >/scratch/supervisor.out 2>&1 &
      shim=$!
      pids+=($shim)
      wait_for /scratch/notify.log "READY=1"
      line=$(grep -m1 "READY=1" /scratch/notify.log)
      case "$line" in "MAINPID="*" READY=1") ;; *) fail "the supervisor sent \"$line\", not MAINPID and READY=1" ;; esac
      main=${line#MAINPID=}; main=${main%% *}
      [ "$main" != "$shim" ] || fail "MAINPID names the launcher"
      [ "$(awk "{print \$4}" "/proc/$main/stat")" = "$shim" ] || fail "MAINPID $main is not the launcher'"'"'s child"
      [ "$(readlink -f "/proc/$main/exe")" = "$bin" ] || fail "MAINPID $main is not the platform binary"
      for i in $(seq 1 200); do curl -fs "http://127.0.0.1:$PORT/api/health" >/dev/null && break; sleep 0.1; done
      curl -fs "http://127.0.0.1:$PORT/api/health" >/dev/null || { tail -30 /scratch/supervisor.out; fail "the server did not answer"; }
      kill -s TERM "$shim"
      set +e; wait "$shim"; code=$?; set -e
      [ ! -e "/proc/$main" ] || fail "the supervisor outlived SIGTERM to the launcher"
      [ "$code" -eq 0 ] || { tail -30 /scratch/supervisor.out; fail "the launcher ended with $code after a stop"; }
      echo "PASS the supervisor under the TS entry file names itself MAINPID with READY=1 and stops on SIGTERM"
    '
echo "PASS npm TS entry launcher ($here, offline)"
