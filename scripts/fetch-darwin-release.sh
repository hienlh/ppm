#!/usr/bin/env bash
# Waits for the darwin archives scripts/release-darwin.sh --upload puts on a tag's draft GitHub release, downloads
# them, checks each against its .sha256 and unpacks them as <out>/bin-darwin-<arch>/{ppm,ppm-walk}, the layout the
# Linux binaries have. Used by .github/workflows/build.yml (GH_TOKEN must be able to push: drafts are hidden from
# anything less).
#
#   scripts/fetch-darwin-release.sh <tag> <out> [<minutes to wait, default 180>]
#
# PPM_RELEASE_REPO (default GITHUB_REPOSITORY, else hienlh/ppm); PPM_FETCH_POLL_SECONDS (default 60).
set -euo pipefail
tag=${1:?usage: fetch-darwin-release.sh <tag> <out> [minutes]}
out=${2:?usage: fetch-darwin-release.sh <tag> <out> [minutes]}
minutes=${3:-180}
repo=${PPM_RELEASE_REPO:-${GITHUB_REPOSITORY:-hienlh/ppm}}
poll=${PPM_FETCH_POLL_SECONDS:-60}
want=(ppm-rs-darwin-arm64.tar.gz ppm-rs-darwin-arm64.tar.gz.sha256 ppm-rs-darwin-x64.tar.gz ppm-rs-darwin-x64.tar.gz.sha256)

deadline=$(( $(date +%s) + minutes * 60 ))
while :; do
    have=$(gh release view "$tag" -R "$repo" --json assets -q '.assets[].name' 2>/dev/null || true)
    missing=()
    for name in "${want[@]}"; do grep -qxF "$name" <<<"$have" || missing+=("$name"); done
    [ ${#missing[@]} -gt 0 ] || break
    if [ "$(date +%s)" -ge "$deadline" ]; then
        echo "::error::$tag on $repo still lacks ${missing[*]} after $minutes min. On the Mac: scripts/release-darwin.sh $tag --upload, then re-run this workflow." >&2
        exit 1
    fi
    echo "waiting for ${missing[*]} on the $tag release (run scripts/release-darwin.sh $tag --upload on the Mac)"
    sleep "$poll"
done

dl=$(mktemp -d)
trap 'rm -rf "$dl"' EXIT
gh release download "$tag" -R "$repo" -D "$dl" -p 'ppm-rs-darwin-*'
for arch in arm64 x64; do
    name=ppm-rs-darwin-$arch.tar.gz
    (cd "$dl" && sha256sum -c "$name.sha256") || { echo "::error::$name does not match its .sha256 (re-upload it from the Mac)" >&2; exit 1; }
    dir=$out/bin-darwin-$arch
    rm -rf "$dir"
    mkdir -p "$dir"
    tar -xzf "$dl/$name" -C "$dir" ppm ppm-walk
    case $arch in arm64) mach=arm64 ;; x64) mach=x86_64 ;; esac
    for bin in ppm ppm-walk; do
        file -b "$dir/$bin" | grep -q "^Mach-O 64-bit .*$mach" || { echo "::error::$name: $bin is $(file -b "$dir/$bin")" >&2; exit 1; }
    done
    ! grep -aqF PPM_RS_TEST_NPM_PACKAGE "$dir/ppm" || { echo "::error::$name holds a contract-tests build" >&2; exit 1; }
    echo "darwin-$arch: ppm $(wc -c <"$dir/ppm") bytes, ppm-walk $(wc -c <"$dir/ppm-walk") bytes"
done
