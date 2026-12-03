// Paired TS (76b70b9d1) == Rust (ppm-server) contract for the instruction block every PPM Assistant turn carries
// (`buildAssistantInstructions`): the base rules, the five tool sections (the Assistant's tools, the screen, changing
// things, git/schedules/tunnels, the notebook), the mode section, the user's MCP servers, the persona and the user's own
// text. Each variant is one Assistant turn against the fake Anthropic API, and what compares is the whole system text from
// "# PPM Assistant" to its end, byte for byte, so a section that is missing, reordered or reworded fails here.
// Claude and Codex build the block with the same function; only Claude has a fake API to read it from.
import assert from "node:assert/strict";
import { assertNoCard, runPaired } from "./p8-assistant-tools-lib.mjs";

const FIXTURE = "http://127.0.0.1:8295";
const START = "# PPM Assistant";

await runPaired("p15 assistant instructions", async (kit) => {
  const { call, rec, turn } = kit;
  const systems = async () => (await (await fetch(FIXTURE + "/requests")).json()).requests.map((r) => r.system ?? "");

  const base = (await call("GET", "/api/assistant/settings"))[1].data.settings;
  const persona = {
    name: "Mi",
    address_forms: [{ user: "sếp", self: "em", when: "urgent" }, { user: "anh", self: "", when: "" }],
    soul: "Warm and sharp.\n\nDirect on risks.",
  };
  const peer = [{ id: "peer", name: "slack", enabled: true, transport: "http", url: "http://127.0.0.1:1/none", headers: {} }];
  const plain = { ...base, act_on_own: false, permission_mode: "ask", persona: base.persona, instructions: "", mcp_servers: [] };
  const extras = { persona, instructions: "  Prefer concise answers.  ", mcp_servers: peer };

  const variants = [
    ["default", {}],
    ["act on its own", { act_on_own: true }],
    ["full mode", { permission_mode: "full" }],
    ["full mode and act on its own", { permission_mode: "full", act_on_own: true }],
    ["persona, own text and a user MCP server, act on its own", { ...extras, act_on_own: true }],
    ["persona, own text and a user MCP server, full mode", { ...extras, permission_mode: "full" }],
  ];
  for (const [name, change] of variants) {
    const [status, body] = await call("PUT", "/api/assistant/settings", { ...plain, ...change });
    assert.equal(status, 200, name + ": " + JSON.stringify(body));
    const before = (await systems()).length;
    const out = await turn("tool ppm_cli_reference {}");
    assertNoCard(out, name + " asks nobody");
    const sent = (await systems()).slice(before).filter((s) => s.includes(START));
    assert.ok(sent.length > 0, name + ": a request carried the instructions");
    const text = sent.at(-1);
    rec(name, text.slice(text.indexOf(START)));
  }
  await call("PUT", "/api/assistant/settings", plain);
  return kit.log;
});
