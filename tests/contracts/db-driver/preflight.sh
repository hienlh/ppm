#!/bin/sh
# The hard preconditions for any build or suite run on this machine; stops with exit 90 when one fails.
set -eu
fail(){ echo "PREFLIGHT FAIL: $1" >&2; exit 90; }
[ -d /sys/module/netconsole ] || fail "netconsole module absent"
[ "$(systemctl --user is-active freeze-watch)" = active ] || fail "freeze-watch not active"
un=$(btrfs filesystem usage -b /home 2>/dev/null | awk '/Device unallocated/ {print $3}')
[ -n "$un" ] && [ "$un" -ge $((10*1024*1024*1024)) ] || fail "btrfs unallocated '$un' < 10 GiB"
h=$(df -B1 --output=avail /home | tail -1); [ "$h" -ge $((20*1024*1024*1024)) ] || fail "/home avail $h < 20 GiB"
t=$(df -B1 --output=avail /tmp | tail -1); [ "$t" -ge $((4*1024*1024*1024)) ] || fail "/tmp avail $t < 4 GiB"
echo "preflight ok: unallocated=$un home=$h tmp=$t"
