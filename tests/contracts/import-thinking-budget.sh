#!/bin/sh
# ppm/30 G10: `import-snapshot` carries a chat's own thinking pick (TS `session_metadata.thinking_budget`) into
# `chat_thinking_budgets`. Builds a scratch TS database with the reference's own schema code, never ~/.ppm.
# Usage: PPM_RS_BINARY=<ppm-server> [PPM_REFERENCE=<ts checkout>] tests/contracts/import-thinking-budget.sh
set -eu
repo=$(cd "$(dirname "$0")/../.." && pwd)
ts_repo="${PPM_REFERENCE:-$repo/../ppm}"
bin="${PPM_RS_BINARY:?set PPM_RS_BINARY}"
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
mkdir "$scratch/ts-home" "$scratch/proj" "$scratch/home"
cat >"$scratch/seed.ts" <<EOF
import { getDb, setSessionThinking, setSessionModel, setSessionEffort } from "$ts_repo/src/services/db.service.ts";
const db = getDb();
db.run("INSERT INTO projects(path,name) VALUES(?,?)", ["$scratch/proj", "imp"]);
const ids = ["11111111-1111-4111-8111-111111111111", "22222222-2222-4222-8222-222222222222", "33333333-3333-4333-8333-333333333333"];
for (const id of ids) db.run("INSERT INTO session_metadata(session_id,project_name,project_path,provider_id) VALUES(?,?,?,'claude')", [id, "imp", "$scratch/proj"]);
setSessionThinking(ids[0], -1);
setSessionThinking(ids[1], 0);
// ppm/31 G11: the model and effort picks.
setSessionModel(ids[0], "claude-sonnet-5-5");
setSessionEffort(ids[0], "max");
setSessionEffort(ids[2], "low");
db.run("PRAGMA wal_checkpoint(TRUNCATE)");
EOF
(cd "$ts_repo" && PPM_HOME="$scratch/ts-home" bun "$scratch/seed.ts" >/dev/null)
env -i PATH=/usr/bin:/bin HOME="$scratch/home" PPM_RS_HOME="$scratch/rs-home" \
    "$bin" import-snapshot --from "$scratch/ts-home/ppm.db" --source-home "$scratch/ts-home" --json >/dev/null 2>"$scratch/err" \
    || { echo "FAIL import-snapshot exited non-zero" >&2; exit 1; }
got=$(sqlite3 "file:$scratch/rs-home/ppm-rs.db?mode=ro" "SELECT group_concat(substr(id,1,1)||':'||budget,',') FROM (SELECT * FROM chat_thinking_budgets ORDER BY id)" 2>&1) || true
if [ "$got" != "1:-1,2:0" ]; then
    echo "FAIL imported thinking picks: $got (want 1:-1,2:0)" >&2
    exit 1
fi
echo "PASS import-snapshot carries each chat's thinking pick (on, off, unset)"
got=$(sqlite3 "file:$scratch/rs-home/ppm-rs.db?mode=ro" "SELECT group_concat(substr(id,1,1)||':'||ifnull(model,'-')||':'||ifnull(effort,'-'),',') FROM (SELECT * FROM chat_model_picks ORDER BY id)" 2>&1) || true
if [ "$got" != "1:claude-sonnet-5-5:max,3:-:low" ]; then
    echo "FAIL imported model/effort picks: $got (want 1:claude-sonnet-5-5:max,3:-:low)" >&2
    exit 1
fi
echo "PASS import-snapshot carries each chat's model and effort picks"
