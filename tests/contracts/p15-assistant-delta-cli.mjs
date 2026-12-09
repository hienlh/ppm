// Paired TS (76b70b9d1) == Rust (ppm-server) contract for the `ppm_cli_reference` delta since b22b8718:
// `ppm chat mode`, `ppm console-host`, the `defaultPermissionMode` example under `projects settings set`, and the two
// routing lists that name them. Everything from "Use the Assistant's tools instead" on is compared, so the routing
// lists, the group index with its counts, and each named group must read the same. The header above that line names
// this instance's folder and database, which differ by design.
import assert from "node:assert/strict";
import { assertNoCard, runPaired } from "./p8-assistant-tools-lib.mjs";

/** Commands only ppm-rs has (ppm/85, ppm/102, docs/deviations.md), as group and subcommand. */
const RUST_ONLY_DIRECT = [["schedule", "logs"], ["chat", "trace"], ["notify", "feed"], ["db", "history"]];
const RUST_ONLY_SERVER = [["spec", "reset"]];
const RUST_ONLY = [...RUST_ONLY_DIRECT, ...RUST_ONLY_SERVER];

/** A group list's counts without the Rust-only commands. */
function countsWithoutRustOnly(text) {
  for (const [group] of RUST_ONLY) {
    const re = new RegExp("(- " + group + ": [^\\n]*\\()(\\d+)( commands\\))");
    text = text.replace(re, (_, a, n, b) => a + (Number(n) - 1) + b);
  }
  return text;
}

/** The routing list and the group counts without the Rust-only commands. */
function withoutRustOnly(text) {
  if (!text.includes(", ppm schedule logs")) return text;
  for (const [group, sub] of RUST_ONLY) text = text.replace(", ppm " + group + " " + sub, "");
  return countsWithoutRustOnly(text);
}

/** A group's page without the entry of a Rust-only command (it runs to the next blank line). */
function withoutRustOnlyEntry(text) {
  for (const [group, sub] of RUST_ONLY) text = text.replace(new RegExp("\\n\\nppm " + group + " " + sub + "\\b[^]*?(?=\\n\\n|\\n```)"), "");
  return text;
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

  // ppm/85 & ppm/102: `ppm schedule logs`, `chat trace`, `notify feed`, `db history` (direct-allowed) and `spec reset`
  // (server) exist only in ppm-rs (docs/deviations.md). Rust lists them in their routing lists and counts them in
  // their groups; that is checked here, then they are taken out so the rest still reads the same.
  const index = await reference({}, "## Use the Assistant's tools instead");
  if (kit.label === "rust") {
    for (const [group, sub] of RUST_ONLY_DIRECT) {
      assert.ok(index.includes(", ppm " + group + " " + sub), "rust routes " + group + " " + sub + " as a direct-allowed read");
    }
    for (const [group, sub] of RUST_ONLY_SERVER) {
      assert.ok(index.includes(", ppm " + group + " " + sub), "rust routes " + group + " " + sub + " through the server");
    }
  }
  rec("index, routing lists and group counts", withoutRustOnly(index));
  for (const group of ["chat", "projects", "console-host", "vault", "spec"]) {
    const page = await reference({ group }, "## ppm " + group);
    if (kit.label === "rust" && group === "chat") assert.ok(page.includes("\nppm chat trace <session-id>\n"), "rust documents chat trace");
    if (kit.label === "rust" && group === "spec") assert.ok(page.includes("\nppm spec reset <slug> <task-id>\n"), "rust documents spec reset");
    rec("group " + group, kit.label === "rust" ? withoutRustOnlyEntry(page) : page);
  }
  const unknown = await reference({ group: "nope" }, "No command group");
  rec("unknown group", kit.label === "rust" ? countsWithoutRustOnly(unknown) : unknown);
  return kit.log;
});
