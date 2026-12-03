// Paired Linux fixture: fake `codex` and `agy` executables on PATH.
// Verifies GET/PUT /api/settings/ai auto-populate and GET /api/project/:name/chat/providers
// ordering match TS b22b8718 ([claude, antigravity, codex]).
import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
import { compare, compareSides, finish } from "/contracts/basic-lib.mjs";

const roots = { ts: "/scratch/p1-providers-path/ts", rs: "/scratch/p1-providers-path/rs" };
mkdirSync(roots.ts, { recursive: true });
mkdirSync(roots.rs, { recursive: true });

await compareSides(
  "register project",
  "/api/projects",
  "POST",
  { ts: { name: "providers-fx", path: roots.ts }, rs: { name: "providers-fx", path: roots.rs } },
  { normalize: ({ status }) => ({ status }) },
);

const [, aiRs] = await compare("GET /api/settings/ai with codex + agy on PATH", "/api/settings/ai");
assert.deepEqual(Object.keys(aiRs.body.data.providers), ["claude", "antigravity", "codex"]);
assert.deepEqual(aiRs.body.data.providers.antigravity, {
  type: "cli",
  cli_command: "agy",
  permission_mode: "bypassPermissions",
});
assert.deepEqual(aiRs.body.data.providers.codex, {
  type: "cli",
  cli_command: "codex",
  permission_mode: "bypassPermissions",
});

await compare("PUT /api/settings/ai preserves auto-populated providers", "/api/settings/ai", "PUT", {
  providers: { claude: { api_key: "fixture-only-1234" } },
});
await compare("GET /api/settings/ai after PUT", "/api/settings/ai");

const [, listRs] = await compare(
  "GET /api/project/providers-fx/chat/providers order matches TS",
  "/api/project/providers-fx/chat/providers",
);
assert.deepEqual(
  listRs.body.data.map((p) => p.id),
  ["claude", "antigravity", "codex"],
);

finish("p1-providers-path");
