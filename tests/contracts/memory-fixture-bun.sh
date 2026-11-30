#!/bin/sh
set -eu
case "$PWD" in
/scratch/rust/memory-embed)
    if [ "${1:-}" = add ]; then
        test "$2" = '@huggingface/transformers@4.3.2'
        test -s package.json
        echo packages >>/scratch/memory-install-steps
        exit 0
    fi
    if [ "${2:-}" = --warm ]; then
        test -s "$1"
        echo warm >>/scratch/memory-install-steps
        exit 0
    fi
    ;;
esac
exec /tools/bun "$@"
