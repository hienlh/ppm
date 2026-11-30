#!/bin/sh
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
exec systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -- \
  bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr --symlink usr/bin /bin \
  --symlink usr/lib /lib --symlink usr/lib /lib64 --proc /proc --dev /dev --tmpfs /tmp \
  --dir /home/test --setenv HOME /home/test --setenv PATH /tools:/usr/bin \
  --ro-bind "$(command -v bun)" /tools/bun --ro-bind "$root/scripts" /app/scripts \
  --ro-bind "$root/src" /app/src --ro-bind "$root/packages" /app/packages \
  --ro-bind "$root/node_modules" /app/node_modules --ro-bind "$root/tests/contracts" /contracts \
  --chdir /app timeout 20 python3 /contracts/p7-extension-host.py
