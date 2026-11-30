#!/bin/sh
if [ "$1" = /app/scripts/extension-host/main.ts ]; then
    echo "$$" > /scratch/extension-child.pid
fi
exec /tools/bun "$@"
