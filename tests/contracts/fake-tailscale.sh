#!/bin/sh
set -eu

state_dir="${FAKE_TS_STATE:-/scratch/fake-ts}"
mkdir -p "$state_dir/serve-ports"

cmd="${1:-}"
shift || true

case "$cmd" in
  status)
    if [ -f "$state_dir/status-fail" ]; then
      echo "failed to connect to local tailscaled" >&2
      exit 1
    fi
    if [ -f "$state_dir/status.json" ]; then
      cat "$state_dir/status.json"
    else
      echo '{"BackendState":"Stopped"}'
    fi
    ;;
  serve)
    if [ "${1:-}" = "status" ]; then
      # Prune dead pids and print JSON with active foreground TCP ports + static ports
      ports=""
      if [ -f "$state_dir/static-serve-ports" ]; then
        for p in $(cat "$state_dir/static-serve-ports"); do
          ports="$ports $p"
        done
      fi
      fg_ports=""
      for f in "$state_dir/serve-ports"/*.pid; do
        [ -e "$f" ] || continue
        p=$(basename "$f" .pid)
        pid=$(cat "$f" 2>/dev/null || echo "")
        if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
          fg_ports="$fg_ports $p"
        else
          rm -f "$f"
        fi
      done
      printf '{"TCP":{'
      first=1
      for p in $ports; do
        [ "$first" -eq 1 ] || printf ','
        first=0
        printf '"%s":{"HTTPS":true}' "$p"
      done
      printf '},"Foreground":{"live":{"TCP":{'
      first=1
      for p in $fg_ports; do
        [ "$first" -eq 1 ] || printf ','
        first=0
        printf '"%s":{"HTTPS":true}' "$p"
      done
      printf '}}}}\n'
      exit 0
    fi

    mode=""
    [ -f "$state_dir/serve-mode" ] && mode=$(cat "$state_dir/serve-mode")
    if [ "$mode" = "access-denied" ]; then
      echo "Access denied: serve config denied" >&2
      exit 1
    fi
    if [ "$mode" = "not-enabled" ]; then
      echo "Serve is not enabled on your tailnet. Enable at https://login.tailscale.com/f/serve?node=fixture" >&2
      exit 1
    fi

    serve_port="443"
    target=""
    for arg in "$@"; do
      case "$arg" in
        --https=*) serve_port="${arg#--https=}" ;;
        http://*|https://*) target="$arg" ;;
      esac
    done

    dns="box.tail-fixture.ts.net"
    [ -f "$state_dir/dns-name" ] && dns=$(cat "$state_dir/dns-name")

    printf '%s' "$$" > "$state_dir/serve-ports/${serve_port}.pid"
    printf '%s\t%s\t%s\n' "$serve_port" "$target" "$$" >> "$state_dir/launches.log"
    if [ "$serve_port" = "443" ]; then
      url="https://${dns}/"
    else
      url="https://${dns}:${serve_port}/"
    fi
    printf 'Available within your tailnet:\n\n%s\n' "$url"

    trap 'rm -f "$state_dir/serve-ports/${serve_port}.pid"; kill "$sp" 2>/dev/null || true; exit 0' TERM INT
    sleep 300 &
    sp=$!
    wait "$sp" || true
    rm -f "$state_dir/serve-ports/${serve_port}.pid"
    ;;
  *)
    echo "unsupported fake tailscale command: $cmd" >&2
    exit 1
    ;;
esac
