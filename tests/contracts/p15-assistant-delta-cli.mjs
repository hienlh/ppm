// Paired TS (76b70b9d1) == Rust (ppm-server) contract for the `ppm_cli_reference` delta since b22b8718:
// `ppm chat mode`, `ppm console-host`, the `defaultPermissionMode` example under `projects settings set`, and the two
// routing lists that name them. Everything from "Use the Assistant's tools instead" on is compared, so the routing
// lists, the group index with its counts, and each named group must read the same. The header above that line names
// this instance's folder and database, which differ by design.
import assert from "node:assert/strict";
import { assertNoCard, runPaired } from "./p8-assistant-tools-lib.mjs";

/** The schedule group's count in a group list, without the Rust-only `schedule logs`. */
function scheduleCountWithoutLogs(text) {
  return text.replace(/(- schedule: [^\n]*\()(\d+)( commands\))/, (_, a, n, b) => a + (Number(n) - 1) + b);
}

/** The routing list and the schedule group's count without the Rust-only `schedule logs`. */
function withoutScheduleLogs(text) {
  if (!text.includes(", ppm schedule logs")) return text;
  return scheduleCountWithoutLogs(text.replace(", ppm schedule logs", ""));
}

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

  // ppm/85: `ppm schedule logs` exists only in ppm-rs (docs/deviations.md). Rust lists it among the direct-allowed
  // commands and counts it in the schedule group; that is checked here, then taken out so the rest still reads the same.
  const index = await reference({}, "## Use the Assistant's tools instead");
  if (kit.label === "rust") {
    assert.ok(index.includes(", ppm schedule logs"), "rust routes schedule logs as a direct-allowed read");
  }
  rec("index, routing lists and group counts", withoutScheduleLogs(index));
  for (const group of ["chat", "projects", "console-host", "vault"]) {
    rec("group " + group, await reference({ group }, "## ppm " + group));
  }
  const unknown = await reference({ group: "nope" }, "No command group");
  rec("unknown group", kit.label === "rust" ? scheduleCountWithoutLogs(unknown) : unknown);
  return kit.log;
});
