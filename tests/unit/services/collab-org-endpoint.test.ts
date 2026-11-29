/**
 * The agent org chart's tools through the ppm-sessions endpoint: absent from `tools/list` while the
 * chart is off and for a chat that cannot use them (an ordinary chat gets neither, the PPM Assistant
 * only the member change), a call to one that went off since refused with a plain message, and the
 * card coverage still seeing them (they are in the endpoint's own list).
 */
import { beforeEach, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { Hono } from "hono";
import { setSessionAssistant } from "../../../src/services/db.service.ts";
import { createSessionCollabMcpHandler, sessionToolOnFor } from "../../../src/services/session-collab/session-collab-endpoint.ts";
import { ORG_OFF_MESSAGE, ORG_SESSION_TOOLS } from "../../../src/shared/org-tools.ts";
import { createWorld } from "../../helpers/org-rules-world.ts";

const w = createWorld("endpoint");
beforeEach(() => w.reset());

function app() {
  const handler = createSessionCollabMcpHandler({
    resolveToken: (token) => (token ? { sessionId: token } : null),
    env: () => { throw new Error("an off tool never reaches the session tools' environment"); },
    enabled: sessionToolOnFor,
  });
  const a = new Hono();
  a.post("/mcp", handler);
  return a;
}

async function rpc(session: string, method: string, params?: unknown) {
  const res = await app().request("/mcp", {
    method: "POST",
    headers: { Authorization: `Bearer ${session}`, "Content-Type": "application/json", Accept: "application/json" },
    body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }),
  });
  return (await res.json()) as { result: { tools?: Array<{ name: string }>; isError?: boolean; content?: Array<{ text: string }> } };
}

const listed = async (session: string) => (await rpc(session, "tools/list")).result.tools!.map((t) => t.name);

describe("which chats are offered the org chart's tools", () => {
  it("offers a manager chat and an agent both, and an ordinary chat neither", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    for (const chat of [manager, lead]) {
      const names = await listed(chat);
      for (const tool of ORG_SESSION_TOOLS) expect(names).toContain(tool);
    }
    const names = await listed(w.chat());
    for (const tool of ORG_SESSION_TOOLS) expect(names).not.toContain(tool);
  });

  it("offers the PPM Assistant only the member change: it has no layer of its own to propose lines for", async () => {
    const assistant = w.chat();
    setSessionAssistant(assistant);
    const names = await listed(assistant);
    expect(names).toContain("org_member_update");
    expect(names).not.toContain("org_rules_propose");
  });

  it("offers none while the chart is off, and refuses a call a chat planned before it went off", async () => {
    const manager = w.manager();
    expect(await listed(manager)).toContain("org_rules_propose");
    w.setEnabled(false);
    const names = await listed(manager);
    for (const tool of ORG_SESSION_TOOLS) expect(names).not.toContain(tool);
    const call = await rpc(manager, "tools/call", { name: "org_rules_propose", arguments: { scope: "self", text: "- x", reason: "r" } });
    expect(call.result.isError).toBe(true);
    expect(call.result.content![0]!.text).toBe(ORG_OFF_MESSAGE);
  });
});
