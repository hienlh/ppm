#!/bin/sh
# Stands in for systemctl, journalctl, findmnt and xdg-user-dir in the basic-system-info suite (installed under those names in
# /scratch/bin, first on PATH for both servers). It answers from fixed tables and runs nothing else.
name=$(basename "$0")
home=${HOME:-/scratch/home}

self_unit() {
  sed -n 's/.*\/\([^/]*\.\(scope\|service\)\)$/\1/p' /proc/self/cgroup | tail -1
}

case "$name" in
xdg-user-dir)
  case "$1" in
    DESKTOP) echo "$home/Desktop" ;;
    DOCUMENTS) echo "$home/Documents" ;;
    DOWNLOAD) echo "$home/Downloads" ;;
    PICTURES) echo "$home/Pictures" ;;
    MUSIC) echo "$home" ;;
    *) exit 1 ;;
  esac
  ;;
findmnt)
  cat <<'JSON'
{"filesystems":[{"target":"/","source":"/dev/sda1","fstype":"ext4"},{"target":"/mnt/data","source":"/dev/sdb1","fstype":"ext4"},{"target":"/media/usb stick","source":"/dev/sdc1","fstype":"vfat"},{"target":"/run/media/me/BACKUP","source":"/dev/sdd1","fstype":"btrfs"},{"target":"/boot","source":"/dev/sda2","fstype":"vfat"},{"target":"/mnt/","source":"/dev/x","fstype":"x"}]}
JSON
  ;;
journalctl)
  unit=""
  for a in "$@"; do case "$a" in --unit=*) unit=${a#--unit=} ;; esac; done
  case "$unit" in
    ok.service)
      echo '{"MESSAGE":"started ok","__REALTIME_TIMESTAMP":"1700000000123456"}'
      echo '{"MESSAGE":[104,105,255,300],"__REALTIME_TIMESTAMP":"1700000001999999"}'
      echo 'not json'
      echo ''
      echo '{"MESSAGE":"no stamp"}'
      echo '{"MESSAGE":"bad stamp","__REALTIME_TIMESTAMP":"soon"}'
      echo '{"MESSAGE":42,"__REALTIME_TIMESTAMP":"1"}'
      echo '{"__REALTIME_TIMESTAMP":"1"}'
      ;;
    quiet.service) exit 1 ;;
    *) echo '{"MESSAGE":"line for '"$unit"'","__REALTIME_TIMESTAMP":"2500"}' ;;
  esac
  ;;
systemctl)
  user=0; verb=""; after=0; units=""
  for a in "$@"; do
    if [ "$after" = 1 ]; then units="$units $a"; continue; fi
    case "$a" in
      --user) user=1 ;;
      --) after=1 ;;
      list-units|show|start|stop|restart|enable|disable) [ -z "$verb" ] && verb=$a ;;
    esac
  done
  me=$(self_unit)
  case "$verb" in
  list-units)
    if [ "$user" = 1 ]; then
      echo "  user-ok.service loaded active running A user service"
      echo "  user-ok.socket loaded active listening"
      exit 0
    fi
    echo "  ok.service loaded active running OK service"
    echo "● failing.service loaded failed failed Failing thing   with spaces"
    echo "  dbus.service loaded active running D-Bus System Message Bus"
    echo "  -.mount loaded active mounted Root Mount"
    echo "  nodesc.service loaded active running"
    echo "  gone.service not-found inactive dead gone.service"
    echo "  tick.timer loaded active waiting A timer"
    echo "  short.service loaded"
    echo ""
    [ -n "$me" ] && echo "  $me loaded active running The unit PPM runs in"
    ;;
  show)
    case "$units" in
      *error.service*) echo "Failed to get properties: Access denied" >&2; exit 1 ;;
      *broken-show.service*) echo "Broken pipe" >&2; exit 1 ;;
    esac
    first=1
    for u in $units; do
      [ "$first" = 1 ] || echo ""
      first=0
      case "$u" in
        ok.service) printf 'Id=ok.service\nDescription=OK service from show\nLoadState=loaded\nActiveState=active\nSubState=running\nUnitFileState=enabled\nMainPID=4242\nUser=svc\nGroup=svc\nFragmentPath=/etc/systemd/system/ok.service\n' ;;
        failing.service) printf 'Id=failing.service\nDescription=Failing\nLoadState=loaded\nActiveState=failed\nSubState=failed\nUnitFileState=disabled\nMainPID=0\nUser=\nGroup=\nFragmentPath=\n' ;;
        nodesc.service) printf 'Id=nodesc.service\nDescription=Described only by show\nLoadState=loaded\nActiveState=activating\nSubState=start\nUnitFileState=\nMainPID=abc\n' ;;
        nope.service) printf 'Id=nope.service\nDescription=nope.service\nLoadState=not-found\nActiveState=inactive\nSubState=dead\nUnitFileState=\nMainPID=0\nUser=\nGroup=\nFragmentPath=\n' ;;
        quiet.service) printf 'Id=quiet.service\nDescription=No log\nLoadState=loaded\nActiveState=inactive\nSubState=dead\nUnitFileState=static\nMainPID=0\n' ;;
        noid.service) printf 'Description=No id here\nLoadState=loaded\n' ;;
        *) printf 'Id=%s\nDescription=Unit %s\nLoadState=loaded\nActiveState=active\nSubState=running\nUnitFileState=enabled\nMainPID=7\nUser=u\nGroup=g\nFragmentPath=/x/%s\n' "$u" "$u" "$u" ;;
      esac
    done
    ;;
  start|stop|restart|enable|disable)
    case "$units" in
      *auth.service*) echo "Failed to $verb auth.service: Interactive authentication required." >&2; exit 1 ;;
      *bad.service*) echo "Failed to $verb bad.service: Unit bad.service not found." >&2; exit 1 ;;
      *silent.service*) exit 3 ;;
      *outonly.service*) echo "only on stdout"; exit 1 ;;
    esac
    exit 0
    ;;
  *) echo "unsupported: $*" >&2; exit 2 ;;
  esac
  ;;
esac
