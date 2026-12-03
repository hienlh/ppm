// Paired TS (76b70b9d1) == Rust (ppm-server) contract for the `ppm_cli_reference` delta since b22b8718:
// `ppm chat mode`, `ppm console-host`, the `defaultPermissionMode` example under `projects settings set`, and the two
// routing lists that name them. Everything from "Use the Assistant's tools instead" on is compared, so the routing
// lists, the group index with its counts, and each named group must read the same. The header above that line names
// this instance's folder and database, which differ by design.
import assert from "node:assert/strict";
import { assertNoCard, runPaired } from "./p8-assistant-tools-lib.mjs";

await runPaired("p15 assistant cli reference", async (kit) => {
  const { rec, turn } = kit;
  const tool = (name, input = {}) => "tool " + name + " " + JSON.stringify(input);
  const me = await kit.chat();
  assert.equal((await kit.call("PUT", "/api/assistant/main-session", { sessionId: me }))[0], 200);

  const reference = async (input, from) => {
    const out = await turn(tool("ppm_cli_reference", input), undefined, undefined, { chatId: me });
    assertNoCard(out, "ppm_cli_reference asks nobody");
    const text = out.results[0];
    const at = text.indexOf(from);
    assert.ok(at >= 0, from + " is in the answer");
    return text.slice(at);
  };

  rec("index, routing lists and group counts", await reference({}, "## Use the Assistant's tools instead"));
  for (const group of ["chat", "projects", "console-host", "vault"]) {
    rec("group " + group, await reference({ group }, "## ppm " + group));
  }
  rec("unknown group", await reference({ group: "nope" }, "No command group"));
  return kit.log;
});
