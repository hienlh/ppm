#!/bin/sh
set -eu
self_dir=$(cd "$(dirname "$0")" && pwd)
home_dir=$(cd "$self_dir/.." && pwd)

mode=""
if [ -f "$home_dir/fake-cf-mode" ]; then
  mode=$(cat "$home_dir/fake-cf-mode")
fi

# Parse args
origin_url=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--url" ]; then
    origin_url="$arg"
  fi
  prev="$arg"
done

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

printf '%s\t%s\t%s\n' "$url" "$origin_url" "$$" >> "$home_dir/fake-cf-launches.log"
echo "2026-12-01T00:00:00Z INF +--------------------------------------------------------------------------------------------+" >&2
echo "2026-12-01T00:00:00Z INF |  Your quick Tunnel has been created! Visit it at (it may take some time to be reachable):  |" >&2
echo "2026-12-01T00:00:00Z INF |  ${url}                                                  |" >&2
echo "2026-12-01T00:00:00Z INF +--------------------------------------------------------------------------------------------+" >&2

if [ "$mode" = "short-lived" ]; then
  sleep 0.4
  exit 0
fi

exec sleep 300
