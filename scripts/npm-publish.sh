#!/usr/bin/env bash
# Publishes the tarballs `scripts/npm-packages.ts --pack` made (ppm/95 T9), as `.github/workflows/publish.yml` runs it:
# every platform package first, then the main package, so the registry never holds a main package naming a platform
# package it does not have. All of them go to one dist-tag: `next` for a prerelease (0.28.0-beta.N), `latest`
# otherwise, which is what the updater reads for the beta and stable channels (`ops/upgrade.rs` `channel_target`).
#
# NPM_DIST_TAG puts a prerelease on another dist-tag instead of `next`, one no update channel follows (TS 0.27's or
# this build's), so it is installed only by name: a build handed to a tester while every 0.27 machine on the beta
# channel stays where it is. A prerelease is never put on `latest`, which `npm install -g @hienlh/ppm` installs, and a
# release always goes to `latest`.
#
# A version the registry already has is skipped, so a re-run after a partial publish finishes the rest. A tarball whose
# integrity differs from the published one (another build of the same version) stops the run before anything more is
# published: npm never lets a version be published twice, and the rest would mix two builds under one version.
#
#   bash scripts/npm-publish.sh <tarball dir> [--dry-run]
#
# The registry and its token come from npm's own configuration (`NODE_AUTH_TOKEN` through the `.npmrc`
# actions/setup-node writes, in the workflow). NPM_PUBLISH_PROVENANCE=1 adds `--provenance`, which only works inside a
# GitHub Actions job with `id-token: write`. `--dry-run` passes npm's own `--dry-run`: nothing is uploaded.
set -euo pipefail
dir=$(cd "${1:?tarball dir}" && pwd)
dry=
case "${2:-}" in '') ;; --dry-run) dry=--dry-run ;; *) echo "unknown argument $2" >&2; exit 2 ;; esac

manifest() { tar -xzOf "$1" package/package.json; }
field() { node -e 'const m = JSON.parse(require("fs").readFileSync(0, "utf8")); process.stdout.write(String(m[process.argv[1]] ?? ""))' "$1"; }

shopt -s nullglob
tarballs=("$dir"/*.tgz)
[ ${#tarballs[@]} -gt 0 ] || { echo "no .tgz in $dir" >&2; exit 1; }

platforms=()
main=
version=
for t in "${tarballs[@]}"; do
    m=$(manifest "$t")
    name=$(field name <<<"$m")
    v=$(field version <<<"$m")
    [ -z "$version" ] || [ "$v" = "$version" ] || { echo "$t is $name@$v, the others are $version" >&2; exit 1; }
    version=$v
    if [[ "$name" =~ -(linux|darwin|win32)-(x64|arm64)$ ]]; then
        platforms+=("$t")
    else
        [ -z "$main" ] || { echo "two main packages: $main and $t" >&2; exit 1; }
        main=$t
    fi
done
[ -n "$main" ] || { echo "no main package in $dir" >&2; exit 1; }
[ ${#platforms[@]} -gt 0 ] || { echo "no platform package in $dir" >&2; exit 1; }
# Every platform package the main package names must be here: npm skips a missing optional dependency silently.
named=$(manifest "$main" | node -e 'const m = JSON.parse(require("fs").readFileSync(0, "utf8")); console.log(Object.keys(m.optionalDependencies ?? {}).sort().join("\n"))')
have=$(for t in "${platforms[@]}"; do manifest "$t" | field name; echo; done | sort)
[ "$named" = "$have" ] || { printf 'the main package names:\n%s\nbut the platform tarballs are:\n%s\n' "$named" "$have" >&2; exit 1; }

case "$version" in
    *-*)
        tag=${NPM_DIST_TAG:-next}
        # npm refuses a dist-tag that parses as a semver range, so a plain lowercase name is all this takes.
        [[ "$tag" =~ ^[a-z][a-z0-9-]{0,39}$ ]] || { echo "NPM_DIST_TAG $tag: not a dist-tag name (lowercase, a-z0-9-)" >&2; exit 1; }
        [ "$tag" != latest ] || { echo "$version is a prerelease: it never goes to latest" >&2; exit 1; }
        ;;
    *)
        tag=latest
        [ -z "${NPM_DIST_TAG:-}" ] || [ "$NPM_DIST_TAG" = latest ] \
            || { echo "$version is a release: it goes to latest, not NPM_DIST_TAG $NPM_DIST_TAG" >&2; exit 1; }
        ;;
esac
flags=(--access public --tag "$tag")
[ "${NPM_PUBLISH_PROVENANCE:-}" != 1 ] || flags+=(--provenance)
[ -z "$dry" ] || flags+=("$dry")
echo "publishing $version to dist-tag $tag${dry:+ (dry run)}: ${#platforms[@]} platform package(s), then the main package"

publish() {
    local t=$1 m name want published
    m=$(manifest "$t")
    name=$(field name <<<"$m")
    want="sha512-$(openssl dgst -sha512 -binary "$t" | openssl base64 -A)"
    # `npm view` answers nothing (E404) for a version that is not there.
    published=$(npm view "$name@$version" dist.integrity 2>/dev/null || true)
    if [ -n "$published" ]; then
        if [ "$published" = "$want" ]; then
            echo "  $name@$version is already published: skipped"
        else
            # Going on would put two builds under one version (and the main package over the other build's binary).
            echo "  $name@$version is already published from another build ($published, this one $want): stopping," \
                "nothing more is published; release a new version" >&2
            exit 1
        fi
        return
    fi
    npm publish "$t" "${flags[@]}"
    echo "  $name@$version published"
}

for t in "${platforms[@]}"; do publish "$t"; done
publish "$main"
