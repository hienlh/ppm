#!/usr/bin/env bash
# Cheap negative and discovery checks for tests/contracts/run-full-gate.sh.
# Runs in < 2 s without cargo, containers, or heavy slots.
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
runner="$repo/tests/contracts/run-full-gate.sh"
tmp=$(mktemp -d "${TMPDIR:-/tmp}/test-run-full-gate.XXXXXX")
trap 'rm -rf "$tmp"' EXIT

# 1. Syntax & dynamic suite discovery checks.
bash -n "$runner"
list_file="$tmp/suites.txt"
"$runner" --list > "$list_file"
for required in \
    p7-http p1-ui-new p8-telegram-tasks p8-telegram-connect \
    p8-ppm-task-tools p8-design-screenshot p8-schedule-providers \
    p8-assistant-tools-manager-specs p8-allowed-tools p8-notifications p9-comments-notify \
    p15-assistant-delta-rules p15-assistant-delta-org p15-assistant-delta-cards \
    p15-assistant-delta-cli p15-assistant-delta-instructions; do
    grep -qxF "$required" "$list_file" || { echo "FAIL: --list missing $required" >&2; exit 1; }
done
for excluded in basic-lib p8-assistant-tools-lib account-retry; do
    if grep -qxF "$excluded" "$list_file"; then
        echo "FAIL: --list unexpectedly included helper $excluded" >&2
        exit 1
    fi
done
echo "PASS discovery ($(wc -l < "$list_file") suites)"

# 2. Timeout and unknown-suite validation.
rc=0
out=$("$runner" --timeout 60 p8-assistant-tools-failed-card 2>&1) || rc=$?
[ "$rc" -eq 2 ] || { echo "FAIL: short timeout for failed-card expected rc=2, got rc=$rc ($out)" >&2; exit 1; }
rc=0
out=$("$runner" no-such-suite-xyz 2>&1) || rc=$?
[ "$rc" -eq 2 ] || { echo "FAIL: unknown suite expected rc=2, got rc=$rc ($out)" >&2; exit 1; }
echo "PASS CLI validation"

# Helper: assert ordinary suite p7-http refuses a reused --binary BEFORE creating gate.tsv.
expect_binary_refusal() {
    local label=$1
    local bin=$2
    local expect_substr=$3
    local out_dir="$tmp/out-$label"
    local rc=0
    local out
    out=$("$runner" --binary "$bin" --skip-checks --out-dir "$out_dir" p7-http 2>&1) || rc=$?
    if [ "$rc" -eq 0 ]; then
        echo "FAIL ($label): expected refusal, got exit 0 ($out)" >&2
        exit 1
    fi
    if ! printf '%s' "$out" | grep -qF "$expect_substr"; then
        echo "FAIL ($label): expected '$expect_substr' in output, got: $out" >&2
        exit 1
    fi
    if [ -e "$out_dir/gate.tsv" ]; then
        echo "FAIL ($label): gate.tsv should not be written when --binary verification fails" >&2
        exit 1
    fi
    echo "PASS negative: $label"
}

tree_sha=$(cd "$repo" && git ls-files -co --exclude-standard -z ppm-server Cargo.toml Cargo.lock ppm-walk ppm-sdk-host | LC_ALL=C sort -z | xargs -0 sha256sum | sha256sum | cut -d' ' -f1)
head_sha=$(git -C "$repo" rev-parse HEAD)

# 3. Missing ppm-server.build record on an ordinary suite (p7-http).
mkdir -p "$tmp/case-missing"
printf '#!/bin/sh\nexit 0\n' > "$tmp/case-missing/ppm-server"
chmod 755 "$tmp/case-missing/ppm-server"
expect_binary_refusal "missing-record" "$tmp/case-missing/ppm-server" "no private binary or build record"

# 4. Wrong binary_sha256 on an ordinary suite (p7-http).
mkdir -p "$tmp/case-wrong-bin"
printf '#!/bin/sh\nexit 0\n' > "$tmp/case-wrong-bin/ppm-server"
chmod 755 "$tmp/case-wrong-bin/ppm-server"
cat > "$tmp/case-wrong-bin/ppm-server.build" <<EOF
binary_sha256=0000000000000000000000000000000000000000000000000000000000000000
head=$head_sha
tree_sha256=$tree_sha
EOF
expect_binary_refusal "wrong-binary" "$tmp/case-wrong-bin/ppm-server" "binary does not match its build record"

# 5. Wrong tree_sha256 on an ordinary suite (p7-http).
mkdir -p "$tmp/case-wrong-tree"
printf '#!/bin/sh\nexit 0\n' > "$tmp/case-wrong-tree/ppm-server"
chmod 755 "$tmp/case-wrong-tree/ppm-server"
real_bin_sha=$(sha256sum < "$tmp/case-wrong-tree/ppm-server" | cut -d' ' -f1)
cat > "$tmp/case-wrong-tree/ppm-server.build" <<EOF
binary_sha256=$real_bin_sha
head=$head_sha
tree_sha256=ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff
EOF
expect_binary_refusal "wrong-tree" "$tmp/case-wrong-tree/ppm-server" "binary was built from a different source tree than the one on disk"

echo "ALL_TESTS_PASSED"
