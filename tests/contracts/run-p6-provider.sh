#!/bin/sh
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
binary=$(readlink -f "$(command -v codex)")
exec systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -- \
    bwrap --unshare-all --die-with-parent --clearenv \
    --ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --proc /proc --dev /dev --tmpfs /tmp --dir /scratch/home --dir /scratch/codex --dir /scratch/project \
    --setenv HOME /scratch/home --setenv CODEX_HOME /scratch/codex --setenv PATH /usr/bin \
    --chdir /scratch/project --ro-bind "$binary" /tools/codex \
    --ro-bind "$root/tests/contracts/p6-app-server.py" /fixture.py timeout 40 python3 /fixture.py
