#!/usr/bin/env bash
# Builds the macOS binaries of a release on anh's Mac, fat LTO (anh, 2026-12-09: GitHub's macOS runners are not used
# for releases), and uploads them to the tag's GitHub release as a draft, where `.github/workflows/publish.yml` waits
# for them. Run it in a clone of the repository on the Mac (Apple silicon), after the tag is pushed:
#
#   scripts/release-darwin.sh v0.28.0-beta.2            build and check only; the archives are left in dist/release-darwin/<tag>/
#   scripts/release-darwin.sh v0.28.0-beta.2 --upload   then upload them (gh, an account with push access to the repository)
#
# Both architectures are built from a worktree of the tag, never from the working tree: `aarch64-apple-darwin` and
# `x86_64-apple-darwin` (cross-compiled; the Apple SDK has both), with `[profile.release]`, the ordinary features and
# macOS 11 as the oldest system. Each archive, `ppm-rs-darwin-<arch>.tar.gz`, holds `ppm` (ppm-server) and `ppm-walk`,
# with a `.sha256` beside it. The names keep clear of `ppm-<os>-<arch>.tar.gz`, which TS 0.27's binary installs
# download from a release.
#
# Environment: PPM_DARWIN_TARGET_DIR (default ~/.cache/ppm-rs-darwin-target, kept between releases; each architecture
# builds in <dir>-<arch>), PPM_DARWIN_JOBS (cargo -j per architecture, default 4, at nice 10: the Mac is in use),
# PPM_DARWIN_PARALLEL (default 0: one architecture after the other; 1 builds both at once, for a Mac with 32 GB),
# PPM_DARWIN_PROFILE (default release; release-fast for a test build, refused with --upload),
# PPM_RELEASE_REPO (default hienlh/ppm).
#
# Both at once overlaps two fat-LTO builds that each keep one core busy (docs/release-ci.md, "Where the time goes"),
# but on the shared 16 GB M1 Pro it swapped up to 12.6 GB and was slower than one after the other, so it is off by default.
set -euo pipefail
tag=${1:?usage: scripts/release-darwin.sh <tag> [--upload]}
upload=
case "${2:-}" in '') ;; --upload) upload=1 ;; *) echo "unknown argument $2" >&2; exit 2 ;; esac
die() { echo "release-darwin: $*" >&2; exit 1; }

# The toolchain the Linux builds use (.github/workflows/build.yml RUST_TOOLCHAIN).
toolchain=1.100.1
deployment_target=11.0
gh_repo=${PPM_RELEASE_REPO:-hienlh/ppm}
target_dir=${PPM_DARWIN_TARGET_DIR:-$HOME/.cache/ppm-rs-darwin-target}
jobs=${PPM_DARWIN_JOBS:-4}
parallel=${PPM_DARWIN_PARALLEL:-0}
profile=${PPM_DARWIN_PROFILE:-release}
[ "$profile" = release ] || [ -z "$upload" ] || die "only a [profile.release] build is uploaded (PPM_DARWIN_PROFILE=$profile)"
repo=$(cd "$(dirname "$0")/.." && pwd)
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"

[ "$(uname -s)" = Darwin ] && [ "$(uname -m)" = arm64 ] || die "run this on the Apple silicon Mac"
commit=$(git -C "$repo" rev-parse --verify --quiet "$tag^{commit}") || die "no tag $tag here (git fetch --tags)"
if [ -n "$upload" ]; then
    command -v gh >/dev/null || die "gh is not installed"
    remote=$(git -C "$repo" ls-remote "https://github.com/$gh_repo.git" "refs/tags/$tag^{}" "refs/tags/$tag" | awk 'NR==1 {print $1}')
    [ "$remote" = "$commit" ] || die "$tag is $commit here but ${remote:-missing} on $gh_repo: push the tag first"
fi

rustup toolchain install "$toolchain" --profile minimal --target aarch64-apple-darwin --target x86_64-apple-darwin >/dev/null

work=$(mktemp -d "${TMPDIR:-/tmp}/ppm-release-darwin.XXXXXX")
cleanup() {
    git -C "$repo" worktree remove "$work/src" 2>/dev/null || true
    rm -rf "$work"
}
trap cleanup EXIT
git -C "$repo" worktree add --detach --quiet "$work/src" "$commit"
src=$work/src
version=$(sed -n '/^\[package\]/,/^\[/s/^version *= *"\(.*\)"$/\1/p' "$src/ppm-server/Cargo.toml")
[ "$tag" = "v$version" ] || die "$tag does not name ppm-server/Cargo.toml's version $version"

out=$repo/dist/release-darwin/$tag
[ "$profile" = release ] || out=$out-$profile
rm -rf "$out"
mkdir -p "$out"
triple_of() { case $1 in arm64) echo aarch64-apple-darwin ;; x64) echo x86_64-apple-darwin ;; esac; }

# Builds one architecture into its own target directory (two cargo runs cannot share one: cargo locks it).
build_arch() {
    local arch=$1 triple started
    triple=$(triple_of "$arch")
    echo "== darwin-$arch ($triple, $profile, -j $jobs) $(date -u +%FT%TZ)"
    started=$(date +%s)
    (cd "$src" && MACOSX_DEPLOYMENT_TARGET=$deployment_target CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=$target_dir-$arch \
        nice -n 10 cargo "+$toolchain" build --locked --profile "$profile" -j "$jobs" -p ppm-server -p ppm-walk --target "$triple")
    echo "   darwin-$arch built in $(( $(date +%s) - started ))s"
}

if [ "$parallel" = 1 ]; then
    build_arch arm64 >"$work/build-arm64.log" 2>&1 & arm_pid=$!
    build_arch x64 >"$work/build-x64.log" 2>&1 & x64_pid=$!
    arm_rc=0; x64_rc=0
    wait "$arm_pid" || arm_rc=$?
    wait "$x64_pid" || x64_rc=$?
    for arch in arm64 x64; do tail -n 3 "$work/build-$arch.log"; done
    [ $arm_rc -eq 0 ] || { cat "$work/build-arm64.log" >&2; die "darwin-arm64 failed"; }
    [ $x64_rc -eq 0 ] || { cat "$work/build-x64.log" >&2; die "darwin-x64 failed"; }
else
    build_arch arm64
    build_arch x64
fi

for arch in arm64 x64; do
    case $arch in arm64) lipo_arch=arm64 ;; x64) lipo_arch=x86_64 ;; esac
    built=$target_dir-$arch/$(triple_of "$arch")/$profile
    stage=$work/stage-$arch
    mkdir -p "$stage"
    cp "$built/ppm-server" "$stage/ppm"
    cp "$built/ppm-walk" "$stage/ppm-walk"
    chmod 755 "$stage/ppm" "$stage/ppm-walk"
    for bin in ppm ppm-walk; do
        [ "$(lipo -archs "$stage/$bin")" = "$lipo_arch" ] || die "$bin is $(lipo -archs "$stage/$bin"), not $lipo_arch"
        minos=$(otool -l "$stage/$bin" | awk '/LC_BUILD_VERSION/ {f=1} f && $1 == "minos" {print $2; exit}')
        [ "$minos" = "$deployment_target" ] || die "$bin needs macOS ${minos:-?}, not $deployment_target"
    done
    ! grep -aqF PPM_RS_TEST_NPM_PACKAGE "$stage/ppm" || die "a contract-tests build"
    if [ $arch = arm64 ] || arch -x86_64 /usr/bin/true 2>/dev/null; then
        got=$(cd "$work" && "$stage/ppm" --version)
        [ "$got" = "$version" ] || die "darwin-$arch ppm --version says $got"
        echo "   ppm --version: $got"
    else
        echo "   (no Rosetta: darwin-x64 not run)"
    fi
    name=ppm-rs-darwin-$arch.tar.gz
    # No Apple metadata (com.apple.provenance xattrs): GNU tar on the runner warns about every one.
    COPYFILE_DISABLE=1 tar --no-mac-metadata -czf "$out/$name" -C "$stage" ppm ppm-walk
    (cd "$out" && shasum -a 256 "$name" >"$name.sha256")
    ls -l "$stage" "$out/$name"
done
if [ -z "$upload" ]; then
    echo "Built $version for darwin-arm64 and darwin-x64 in $out. Nothing was uploaded (add --upload)."
    exit 0
fi
if draft=$(gh release view "$tag" -R "$gh_repo" --json isDraft -q .isDraft 2>/dev/null); then
    # A published release's archives are the ones its npm packages were made from: never replace them.
    [ "$draft" = true ] || die "the $tag release is already published; its darwin archives stay as they are"
else
    gh release create "$tag" -R "$gh_repo" --draft --verify-tag --title "PPM $version" \
        --notes "Draft: the release workflow publishes it once every platform's binaries are here."
fi
gh release upload "$tag" -R "$gh_repo" --clobber "$out"/ppm-rs-darwin-*.tar.gz "$out"/ppm-rs-darwin-*.tar.gz.sha256
echo "Uploaded the darwin binaries of $version to the draft release $tag on $gh_repo."
