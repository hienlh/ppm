#!/bin/sh
set -eu
case "$PWD" in
    /tmp/death-fixture-*) echo "$$" > "$PWD/cli.pid" ;;
esac
case "$PWD" in
    */assistant/ppm)
        prev=
        mode=unset
        sources=unset
        for arg do
            case "$prev" in
                --permission-mode) case "$arg" in default|plan|acceptEdits|auto|bypassPermissions|dontAsk) mode=$arg;; esac ;;
                --setting-sources) case "$arg" in '') sources=empty;; user,project,local) sources=all;; *) sources=other;; esac ;;
            esac
            prev=$arg
        done
        if [ "$mode" != unset ]; then printf '%s %s\n' "$mode" "$sources" >> /scratch/assistant-launch-modes; fi
        ;;
esac
exec /tools/real-claude "$@"
