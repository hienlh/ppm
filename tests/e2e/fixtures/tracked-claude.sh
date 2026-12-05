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
        # Rust's own spawn passes `--flag value`; the SDK (the SDK host, ai.claude_sdk_host) passes `--flag=value`.
        for arg do
            flag=$prev value=$arg
            case "$arg" in --permission-mode=*|--setting-sources=*) flag=${arg%%=*} value=${arg#*=} ;; esac
            case "$flag" in
                --permission-mode) case "$value" in default|plan|acceptEdits|auto|bypassPermissions|dontAsk) mode=$value;; esac ;;
                --setting-sources) case "$value" in '') sources=empty;; user,project,local) sources=all;; *) sources=other;; esac ;;
            esac
            prev=$arg
        done
        if [ "$mode" != unset ]; then printf '%s %s\n' "$mode" "$sources" >> /scratch/assistant-launch-modes; fi
        ;;
esac
exec /tools/real-claude "$@"
