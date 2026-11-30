#!/bin/sh
set -eu
case "$PWD" in
    /tmp/death-fixture-*) echo "$$" > "$PWD/cli.pid" ;;
esac
exec /tools/real-claude "$@"
