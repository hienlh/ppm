#!/bin/sh
set -eu

state_dir="${FAKE_TS_STATE:-/scratch/fake-ts}"
mkdir -p "$state_dir/serve-ports" "$state_dir/services"

cmd="${1:-}"
shift || true

case "$cmd" in
  status)
    if [ -f "$state_dir/status-delay" ]; then
      sleep 0.15
    fi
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
  debug)
    if [ "${1:-}" = "prefs" ]; then
      if [ -f "$state_dir/prefs-fail" ]; then
        echo "debug prefs unavailable" >&2
        exit 1
      fi
      if [ -f "$state_dir/prefs.json" ]; then
        cat "$state_dir/prefs.json"
      else
        echo '{"OperatorUser":"","AdvertiseServices":[]}'
      fi
      exit 0
    fi
    echo "unsupported debug subcommand: ${1:-}" >&2
    exit 1
    ;;
  up)
    mode=""
    [ -f "$state_dir/up-mode" ] && mode=$(cat "$state_dir/up-mode")
    printf '%s\n' "$*" >> "$state_dir/up-calls.log"
    case "$mode" in
      needs-operator)
        echo "Access denied: up denied" >&2
        exit 1
        ;;
      error)
        echo "failed to bring tailscale up" >&2
        exit 1
        ;;
      revert-once)
        has_op=0
        for a in "$@"; do
          [ "$a" = "--operator=alice" ] && has_op=1
        done
        if [ "$has_op" -eq 0 ]; then
          printf 'Warning: changing settings via '\''tailscale up'\'' requires mentioning all\nnon-default flags.\n\n\ttailscale up --operator=alice --advertise-tags=tag:ppm\n' >&2
          exit 1
        fi
        printf '{"AuthURL":"https://login.tailscale.com/a/retried-ok"}\n'
        printf '{"BackendState":"Running"}\n'
        exit 0
        ;;
      invalid-utf8)
        printf '\377\n{"AuthURL":"https://login.tailscale.com/a/after-0xff"}\n'
        trap 'kill "$sp" 2>/dev/null || true; exit 0' TERM INT
        sleep 300 &
        sp=$!
        wait "$sp" || true
        exit 0
        ;;
      interactive)
        printf '{"AuthURL":"https://login.tailscale.com/a/fake-login-url"}\n'
        trap 'kill "$sp" 2>/dev/null || true; exit 0' TERM INT
        i=0
        while [ "$i" -lt 600 ]; do
          if [ -f "$state_dir/up-finish" ]; then
            fin=$(cat "$state_dir/up-finish")
            printf '{"BackendState":"%s"}\n' "$fin"
            exit 0
          fi
          sleep 0.05 &
          sp=$!
          wait "$sp" || exit 0
          i=$((i + 1))
        done
        exit 0
        ;;
      *)
        exit 0
        ;;
    esac
    ;;
  serve)
    if [ "${1:-}" = "status" ]; then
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
      printf '}}},"Services":{'
      first=1
      for f in "$state_dir/services"/*; do
        [ -e "$f" ] || continue
        svc=$(basename "$f")
        tgt=$(cat "$f")
        [ "$first" -eq 1 ] || printf ','
        first=0
        printf '"%s":{"Web":{"%s.tail-fixture.ts.net:443":{"Handlers":{"/":{"Proxy":"%s"}}}}}' "$svc" "${svc#svc:}" "$tgt"
      done
      printf '}}\n'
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
    if [ "$mode" = "must-be-tagged" ]; then
      echo "Error: host must be tagged to serve a service" >&2
      exit 1
    fi

    if [ "${1:-}" = "clear" ]; then
      svc="${2:-}"
      rm -f "$state_dir/services/$svc"
      exit 0
    fi

    svc_name=""
    serve_port="443"
    target=""
    for arg in "$@"; do
      case "$arg" in
        --service=*) svc_name="${arg#--service=}" ;;
        --https=*) serve_port="${arg#--https=}" ;;
        http://*|https://*) target="$arg" ;;
      esac
    done

    if [ -n "$svc_name" ]; then
      printf '%s' "$target" > "$state_dir/services/$svc_name"
      exit 0
    fi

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
