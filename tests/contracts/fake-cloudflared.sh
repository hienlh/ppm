#!/bin/sh
set -eu
self_dir=$(cd "$(dirname "$0")" && pwd)
home_dir=$(cd "$self_dir/.." && pwd)

# Detect subcommand after optional global flags (--config X, --origincert Y)
args="$*"
sub=""
sub2=""
prev=""
origin_url=""
for arg in "$@"; do
  if [ "$prev" = "--url" ]; then
    origin_url="$arg"
    prev=""
    continue
  fi
  if [ "$prev" = "--config" ] || [ "$prev" = "--origincert" ]; then
    prev=""
    continue
  fi
  case "$arg" in
    --url|--config|--origincert) prev="$arg"; continue ;;
    -*) continue ;;
  esac
  if [ -z "$sub" ]; then
    sub="$arg"
  elif [ -z "$sub2" ]; then
    sub2="$arg"
  fi
done

if [ "$sub" = "tunnel" ] && [ "$sub2" = "login" ]; then
  printf 'login\t%s\n' "$$" >> "$home_dir/fake-cf-named.log"
  echo "Please open the following URL and log in with your Cloudflare account:" >&2
  echo "https://dash.cloudflare.com/argotunnel?aud=&callback=https%3A%2F%2Flogin.cloudflareaccess.org%2Ffixture" >&2
  login_mode=""
  [ -f "$home_dir/fake-cf-login-mode" ] && login_mode=$(cat "$home_dir/fake-cf-login-mode")
  if [ "$login_mode" = "auto-success" ]; then
    sleep 0.2
    echo "You have successfully logged in." >&2
    exit 0
  fi
  trap 'kill "$sp" 2>/dev/null || true; exit 0' TERM INT
  sleep 300 &
  sp=$!
  wait "$sp" || true
  exit 0
fi

if [ "$sub" = "tunnel" ] && [ "$sub2" = "create" ]; then
  printf 'create\t%s\n' "$args" >> "$home_dir/fake-cf-named.log"
  cmode=""
  [ -f "$home_dir/fake-cf-create-mode" ] && cmode=$(cat "$home_dir/fake-cf-create-mode")
  if [ "$cmode" = "fail" ]; then
    echo "ERR create failed" >&2
    exit 1
  fi
  if [ "$cmode" = "exists" ]; then
    echo "ERR tunnel already exists" >&2
    exit 1
  fi
  echo "Created tunnel"
  exit 0
fi

if [ "$sub" = "tunnel" ] && [ "$sub2" = "route" ]; then
  printf 'route\t%s\n' "$args" >> "$home_dir/fake-cf-named.log"
  rmode=""
  [ -f "$home_dir/fake-cf-route-mode" ] && rmode=$(cat "$home_dir/fake-cf-route-mode")
  if [ "$rmode" = "fail" ]; then
    echo "ERR route dns failed" >&2
    exit 1
  fi
  echo "Added CNAME"
  exit 0
fi

if [ "$sub" = "tunnel" ] && [ "$sub2" = "token" ]; then
  printf 'token\t%s\n' "$args" >> "$home_dir/fake-cf-named.log"
  tmode=""
  [ -f "$home_dir/fake-cf-token-mode" ] && tmode=$(cat "$home_dir/fake-cf-token-mode")
  if [ "$tmode" = "bad" ]; then
    echo "short-bad-token"
    exit 0
  fi
  # 120-char base64-shaped synthetic token matching TOKEN_SHAPE (/^[A-Za-z0-9+/=._-]{100,}$/)
  echo "RkFLRV9UVU5ORUxfVE9LRU5fMDEyMzQ1Njc4OWFiY2RlZmdoaWprbG1ub3BxcnN0dXZ3eHl6MDEyMzQ1Njc4OWFiY2RlZmdoaWprbG1ub3BxcnN0dXZ3eHl6=="
  exit 0
fi

# Default: quick tunnel (`tunnel --url ...`)
mode=""
if [ -f "$home_dir/fake-cf-mode" ]; then
  mode=$(cat "$home_dir/fake-cf-mode")
fi

if [ "$mode" = "fail-exit" ]; then
  echo "ERR failed to start quick tunnel" >&2
  exit 1
fi

seq_file="$home_dir/fake-cf-seq"
seq=0
if [ -f "$seq_file" ]; then
  seq=$(cat "$seq_file")
fi
seq=$((seq + 1))
printf '%s' "$seq" > "$seq_file"

if [ -f "$home_dir/fake-cf-url" ]; then
  url=$(cat "$home_dir/fake-cf-url")
else
  url="https://preview-tunnel-${seq}.trycloudflare.com"
fi

if [ "$mode" = "multibyte-stderr" ]; then
  i=0
  while [ "$i" -lt 220 ]; do
    printf '🔥 tiếng Việt cảnh báo đường hầm rất dài %03d 🚀 tiếng Việt cảnh báo đường hầm rất dài\n' "$i" >&2
    i=$((i + 1))
  done
fi

printf '%s\t%s\t%s\n' "$url" "$origin_url" "$$" >> "$home_dir/fake-cf-launches.log"
echo "2026-12-01T00:00:00Z INF +--------------------------------------------------------------------------------------------+" >&2
echo "2026-12-01T00:00:00Z INF |  Your quick Tunnel has been created! Visit it at (it may take some time to be reachable):  |" >&2
echo "2026-12-01T00:00:00Z INF |  ${url}                                                  |" >&2
echo "2026-12-01T00:00:00Z INF +--------------------------------------------------------------------------------------------+" >&2

if [ "$mode" = "short-lived" ]; then
  sleep 0.4
  exit 0
fi

# Keep /proc/<pid>/comm as "cloudflared" (do not exec sleep) while exiting promptly on SIGTERM.
trap 'kill "$sp" 2>/dev/null || true; exit 0' TERM INT
sleep 300 &
sp=$!
wait "$sp" || true
