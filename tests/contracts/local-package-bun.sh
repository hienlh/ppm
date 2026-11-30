#!/bin/sh
# Exercise the normal package manager and install directory with a local package.
if [ "$1" = add ] && [ "$2" = ppm-install-fixture ]; then
    exec /tools/bun add --offline file:/scratch/ppm-install-fixture
fi
exec /tools/bun "$@"
