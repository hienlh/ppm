#!/bin/sh
# Make the TS reference report the version of the Rust binary it is compared with, so a paired suite sees the
# same version on both sides (the banner, `--version`, `/api/info`, the upgrade check): the rc's version comes from
# ppm-server/Cargo.toml and is above every TS release on purpose (docs/deviations.md).
#   tests/contracts/reference-version.sh <rust binary> <reference package.json>
set -eu
home=$(mktemp -d)
version=$(PPM_HOME="$home" PPM_RS_HOME="$home" "$1" --version)
python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1], ignore_errors=True)" "$home"
case "$version" in
    '' | *[!0-9A-Za-z.+-]*) echo "unexpected --version from $1: $version" >&2; exit 1 ;;
esac
sed -i "0,/\"version\": \"[^\"]*\"/s//\"version\": \"$version\"/" "$2"
grep -q "\"version\": \"$version\"" "$2" || { echo "no version field in $2" >&2; exit 1; }
