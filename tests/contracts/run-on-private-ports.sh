#!/bin/sh
# Run one paired contract suite on ports other than 8303/8305, so it can run beside another checkout's
# suite on the same machine. Copies tests/contracts and tests/e2e to a private directory with the two
# ports rewritten (everywhere, in the scripts and the fixtures), links the rest of the checkout, and
# hands over to run-p1.sh from there. Nothing in the checkout changes.
#
#   PPM_RS_BINARY=/path/to/the/exact/ppm-server tests/contracts/run-on-private-ports.sh <suite>
#
# PPM_RS_BINARY is required here (no default: a target directory shared with another checkout can hold
# that checkout's build). PPM_REFERENCE is the pinned TypeScript checkout (default ../ppm).
# PORT_RUST / PORT_REFERENCE default to 8333 / 8335 (h1); main uses 8303 / 8305, h2 its own pair.
set -eu
suite=${1:?usage: run-on-private-ports.sh <suite>}
: "${PPM_RS_BINARY:?set PPM_RS_BINARY to the ppm-server binary built from this checkout}"
repo=$(cd "$(dirname "$0")/../.." && pwd)
rust=${PORT_RUST:-8333}
reference=${PORT_REFERENCE:-8335}
work=$(mktemp -d)
trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1])" "$work"' EXIT
mkdir -p "$work/tests"
cp -r "$repo/tests/contracts" "$repo/tests/e2e" "$work/tests/"
for entry in dist scripts src packages node_modules ppm-server; do
    if [ -e "$repo/$entry" ]; then ln -s "$repo/$entry" "$work/$entry"; fi
done
grep -rlI -e 8303 -e 8305 "$work/tests" | xargs -r sed -i "s/8303/$rust/g; s/8305/$reference/g"
PPM_REFERENCE=${PPM_REFERENCE:-"$repo/../ppm"} sh "$work/tests/contracts/run-p1.sh" "$suite"
