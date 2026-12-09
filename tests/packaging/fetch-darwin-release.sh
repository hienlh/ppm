#!/usr/bin/env bash
# scripts/fetch-darwin-release.sh against a fake `gh` whose draft release fills in while it waits: it waits for all four
# assets, unpacks both architectures, and refuses a wrong checksum, a wrong architecture and a release that never
# fills in. No network.
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

# A fake gh: `release view` lists $work/release, and on its second call moves $work/later in (the Mac's upload landing
# while the job waits); `release download` copies the release's files.
mkdir -p "$work/bin" "$work/release" "$work/later"
cat >"$work/bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
w=$FAKE_GH_WORK
case "$1 $2" in
  "release view")
    n=$(( $(cat "$w/views" 2>/dev/null || echo 0) + 1 )); echo "$n" >"$w/views"
    if [ "$n" -ge 2 ] && [ -n "$(ls -A "$w/later")" ]; then mv "$w/later"/* "$w/release"/; fi
    ls "$w/release" ;;
  "release download")
    shift 2; dest=; while [ $# -gt 0 ]; do case $1 in -D) dest=$2; shift ;; esac; shift; done
    cp "$w/release"/ppm-rs-darwin-* "$dest"/ ;;
  *) echo "fake gh: $*" >&2; exit 2 ;;
esac
EOF
chmod 755 "$work/bin/gh"
export PATH="$work/bin:$PATH" FAKE_GH_WORK=$work PPM_FETCH_POLL_SECONDS=0 PPM_RELEASE_REPO=example/ppm

# Mach-O headers `file` recognises: 64-bit magic, then the CPU type (arm64 0x0100000c, x86_64 0x01000007), executable.
macho() { printf '\xcf\xfa\xed\xfe%b\x00\x00\x00\x00\x02\x00\x00\x00' "$2" >"$1"; head -c 4096 /dev/zero >>"$1"; }
archive() { # <arch> <cpu bytes> <dir>
    local s=$work/s-$1; rm -rf "$s"; mkdir -p "$s"
    macho "$s/ppm" "$2"; macho "$s/ppm-walk" "$2"
    tar -czf "$3/ppm-rs-darwin-$1.tar.gz" -C "$s" ppm ppm-walk
    (cd "$3" && sha256sum "ppm-rs-darwin-$1.tar.gz" >"ppm-rs-darwin-$1.tar.gz.sha256")
}
arm='\x0c\x00\x00\x01'
x64='\x07\x00\x00\x01'

# 1. arm64 is up, x64 lands while the job waits.
archive arm64 "$arm" "$work/release"
archive x64 "$x64" "$work/later"
log=$("$repo/scripts/fetch-darwin-release.sh" v9.9.9 "$work/out" 1 2>&1) || fail "the fetch failed: $log"
grep -q 'waiting for ppm-rs-darwin-x64.tar.gz ppm-rs-darwin-x64.tar.gz.sha256' <<<"$log" || fail "it did not wait for x64: $log"
for a in arm64 x64; do for b in ppm ppm-walk; do [ -s "$work/out/bin-darwin-$a/$b" ] || fail "no bin-darwin-$a/$b"; done; done
echo "PASS waits for the Mac's upload and unpacks both architectures"

# 2. A checksum that does not match.
echo "0000000000000000000000000000000000000000000000000000000000000000  ppm-rs-darwin-x64.tar.gz" >"$work/release/ppm-rs-darwin-x64.tar.gz.sha256"
if log=$("$repo/scripts/fetch-darwin-release.sh" v9.9.9 "$work/out" 1 2>&1); then fail "a bad checksum passed"; fi
grep -q 'does not match its .sha256' <<<"$log" || fail "wrong refusal: $log"
echo "PASS refuses an archive that does not match its .sha256"

# 3. An arm64 binary in the x64 archive.
archive x64 "$arm" "$work/release"
if log=$("$repo/scripts/fetch-darwin-release.sh" v9.9.9 "$work/out" 1 2>&1); then fail "a wrong architecture passed"; fi
grep -q 'ppm-rs-darwin-x64.tar.gz: ppm is Mach-O 64-bit arm64' <<<"$log" || fail "wrong refusal: $log"
echo "PASS refuses a binary of the other architecture"

# 4. Nothing ever comes.
rm -f "$work/release"/*
if log=$("$repo/scripts/fetch-darwin-release.sh" v9.9.9 "$work/out" 0 2>&1); then fail "an empty release passed"; fi
{ grep -q 'still lacks ppm-rs-darwin-arm64.tar.gz' <<<"$log" && grep -q 'release-darwin.sh v9.9.9 --upload' <<<"$log"; } || fail "wrong refusal: $log"
echo "PASS gives up on a release the Mac never filled, saying what to run"
