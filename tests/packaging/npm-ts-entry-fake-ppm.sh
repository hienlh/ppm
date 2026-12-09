#!/bin/sh
# A stand-in for the platform binary in npm-ts-entry-launcher.sh: it records how it was started and which signals
# reached it in $FAKE_LOG, then ends the way FAKE_MODE says.
log=${FAKE_LOG:-/dev/null}
echo "start pid=$$ ppid=$PPID args=$* shim=$PPM_SHIM_PID entry=$PPM_SHIM_ENTRY notify=$NOTIFY_SOCKET" >>"$log"
case "$FAKE_MODE" in
exit7) exit 7 ;;
die) kill -TERM $$ ;;
esac
for s in HUP USR1 USR2 INT; do
  # shellcheck disable=SC2064 # the signal's name is fixed when the trap is set
  trap "echo got-$s >>'$log'" "$s"
done
trap 'echo got-TERM >>"$log"; exit 42' TERM
echo ready >>"$log"
i=0
while [ "$i" -lt 300 ]; do
  sleep 0.1
  i=$((i + 1))
done
exit 3
