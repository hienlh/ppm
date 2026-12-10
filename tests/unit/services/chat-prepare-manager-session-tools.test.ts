/**
 * A manager chat always gets the session-tools server attached — it is how it will report to PPM
 * Assistant — even with every session tool switched off in Settings → Tools, while an ordinary
 * chat gets it only when a tool is on. The tools themselves follow the switches for every chat,
 * the manager included; `report_to_assistant` alone is listed for the manager whatever they say,
 * and `report_withdraw` (its own switch, on by default) for the manager alone.
 */
import { afterEach, beforeEach, expect, it } from "bun:test";
import { MEMORY_WAIT_TOOL } from "../../../src/shared/memory-wait-tool.ts";
import "../../test-setup.ts";
import { join } from "node:path";
import { chatService } from "../../../src/services/chat.service.ts";
import { providerRegistry } from "../../../src/providers/registry.ts";
import { configService } from "../../../src/services/config.service.ts";
import { setSessionAssistant, setSessionMetadata, setSessionProvider } from "../../../src/services/db.service.ts";
import { setServerListenAddress } from "../../../src/services/server-listen-address.ts";
import { managerChats } from "../../../src/services/assistant-managers/manager-chats.service.ts";
import { createSessionCollabMcpHandler, sessionToolOnFor } from "../../../src/services/session-collab/session-collab-endpoint.ts";
import { SESSION_TOOLS } from "../../../src/shared/ppm-tools.ts";
import { REPORT_TO_ASSISTANT_TOOL } from "../../../src/shared/session-collab.ts";
import { REPORT_WITHDRAW_TOOL } from "../../../src/shared/card-withdraw.ts";
import { OPEN_FOR_USER_TOOL } from "../../../src/shared/open-for-user.ts";
import { OPEN_FOR_USER_NOT_A_MANAGER } from "../../../src/services/open-for-user/open-for-user-tool.ts";
import { ppmToolOffMessage } from "../../../src/shared/ppm-tools.ts";
import { PPM_TASK_TOOLS } from "../../../src/shared/ppm-task-tools.ts";
import type { AIProvider } from "../../../src/types/chat.ts";

const project = { name: "mgr-tools", path: join(process.env.PPM_HOME!, "mgr-tools") };
const stub: AIProvider = {
  id: "claude", name: "Claude",
  async createSession() { return { id: "x", providerId: "claude", title: "", createdAt: "" }; },
  async resumeSession() { return { id: "x", providerId: "claude", title: "", createdAt: "" }; },
  async listSessions() { return []; },
  async deleteSession() {},
  async *sendMessage() {},
};
let original: AIProvider | undefined;
let projectsBefore = configService.get("projects");

beforeEach(() => {
  original = providerRegistry.get("claude");
  providerRegistry.register(stub);
  setServerListenAddress(8126, "0.0.0.0");
  projectsBefore = configService.get("projects");
  (configService as any).config.projects = [...projectsBefore, project];
  managerChats.unassign(project.name);
  // The task tools ride on the same server, and assigning a manager switches Tasks on for the
  // project: they are switched off too, so "every one switched off" holds.
  configService.get("ai").ppm_tools = Object.fromEntries([...SESSION_TOOLS, ...PPM_TASK_TOOLS].map((tool) => [tool, false]));
});
afterEach(() => {
  managerChats.unassign(project.name);
  delete (configService as any).config.ai.ppm_tools;
  (configService as any).config.projects = projectsBefore;
  if (original) providerRegistry.register(original);
  setServerListenAddress(0, "");
});

function chat(): string {
  const id = `chat-${crypto.randomUUID()}`;
  setSessionMetadata(id, project.name, project.path);
  setSessionProvider(id, "claude");
  return id;
}

it("attaches the session tools to a manager chat with every one switched off, and to no other chat", async () => {
  const manager = chat();
  const ordinary = chat();
  await managerChats.assign(project.name, manager);
  const forManager = await chatService.prepareSendOptions("claude", manager, "hi");
  expect(forManager.sessionCollabMcp?.url).toBe("http://127.0.0.1:8126/api/sessions-mcp");
  expect(await chatService.prepareSendOptions("claude", ordinary, "hi")).not.toHaveProperty("sessionCollabMcp");
  managerChats.unassign(project.name);
  expect(await chatService.prepareSendOptions("claude", manager, "hi")).not.toHaveProperty("sessionCollabMcp");
});

it("lists the tools by the switches for the manager as for any chat, plus the report tool for the manager alone", async () => {
  const manager = chat();
  const ordinary = chat();
  await managerChats.assign(project.name, manager);
  const handler = createSessionCollabMcpHandler({
    resolveToken: (token) => (token ? { sessionId: token } as never : null),
    env: () => { throw new Error("not called"); },
    enabled: sessionToolOnFor,
  });
  const list = async (sessionId: string) => {
    const { Hono } = await import("hono");
    const app = new Hono();
    app.post("/mcp", handler);
    const res = await app.request("/mcp", {
      method: "POST",
      headers: { authorization: `Bearer ${sessionId}`, "content-type": "application/json" },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/list" }),
    });
    return ((await res.json()) as { result: { tools: Array<{ name: string }> } }).result.tools.map((t) => t.name);
  };
  // `memory_wait` is on by default for every chat the server is attached to.
  // `open_for_user` follows its own switch (a new feature: off until the user answers it).
  expect((await list(manager)).sort()).toEqual([REPORT_TO_ASSISTANT_TOOL, REPORT_WITHDRAW_TOOL, MEMORY_WAIT_TOOL].sort());
  expect(await list(ordinary)).toEqual([MEMORY_WAIT_TOOL]);
  configService.get("ai").ppm_tools = { ...configService.get("ai").ppm_tools, ...Object.fromEntries(SESSION_TOOLS.map((tool) => [tool, true])) };
  expect((await list(manager)).sort()).toEqual([...SESSION_TOOLS, REPORT_TO_ASSISTANT_TOOL, REPORT_WITHDRAW_TOOL, MEMORY_WAIT_TOOL].sort());
  expect((await list(ordinary)).sort()).toEqual([...SESSION_TOOLS, MEMORY_WAIT_TOOL].sort());
  // Unassigned, the chat loses the report and withdraw tools at its next listing.
  managerChats.unassign(project.name);
  expect((await list(manager)).sort()).toEqual([...SESSION_TOOLS, MEMORY_WAIT_TOOL].sort());
});

it("attaches the server to an ordinary chat once its project has Tasks on and a task tool is on", async () => {
  const manager = chat();
  const ordinary = chat();
  // Assigning the manager switches Tasks on for the project.
  await managerChats.assign(project.name, manager);
  expect(await chatService.prepareSendOptions("claude", ordinary, "hi")).not.toHaveProperty("sessionCollabMcp");
  configService.get("ai").ppm_tools = { ...configService.get("ai").ppm_tools, ppm_task_list: true };
  expect((await chatService.prepareSendOptions("claude", ordinary, "hi")).sessionCollabMcp?.url).toBe("http://127.0.0.1:8126/api/sessions-mcp");
});

/** A session-tools endpoint whose token is the session id, answering `tools/list` and `tools/call`. */
function endpoint() {
  const handler = createSessionCollabMcpHandler({
    resolveToken: (token) => (token ? { sessionId: token } as never : null),
    env: () => { throw new Error("not called"); },
    enabled: sessionToolOnFor,
  });
  const rpc = async (sessionId: string, method: string, params?: unknown) => {
    const { Hono } = await import("hono");
    const app = new Hono();
    app.post("/mcp", handler);
    const res = await app.request("/mcp", {
      method: "POST",
      headers: { authorization: `Bearer ${sessionId}`, "content-type": "application/json" },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, ...(params ? { params } : {}) }),
    });
    return (await res.json()) as { result: { tools?: Array<{ name: string }>; content?: Array<{ text: string }>; isError?: boolean } };
  };
  return {
    list: async (sessionId: string) => (await rpc(sessionId, "tools/list")).result.tools!.map((t) => t.name),
    call: async (sessionId: string, args: unknown) => {
      const { result } = await rpc(sessionId, "tools/call", { name: OPEN_FOR_USER_TOOL, arguments: args });
      return { text: result.content?.[0]?.text ?? "", isError: result.isError === true };
    },
  };
}

it("open_for_user: listed and callable for the manager alone, and only while its switch is on", async () => {
  const manager = chat();
  const ordinary = chat();
  const assistant = chat();
  setSessionAssistant(assistant);
  await managerChats.assign(project.name, manager);
  const ep = endpoint();
  // Unanswered, the new feature is off: not listed, and a call says so.
  expect(await ep.list(manager)).not.toContain(OPEN_FOR_USER_TOOL);
  expect(await ep.call(manager, { chat: ordinary })).toEqual({ text: ppmToolOffMessage(OPEN_FOR_USER_TOOL), isError: true });
  configService.get("ai").ppm_tools = { ...configService.get("ai").ppm_tools, [OPEN_FOR_USER_TOOL]: true };
  expect(await ep.list(manager)).toContain(OPEN_FOR_USER_TOOL);
  // An ordinary chat and the PPM Assistant neither list it nor may call it, whatever they name.
  for (const caller of [ordinary, assistant]) {
    expect(await ep.list(caller)).not.toContain(OPEN_FOR_USER_TOOL);
    expect(await ep.call(caller, { chat: manager })).toEqual({ text: OPEN_FOR_USER_NOT_A_MANAGER, isError: true });
  }
  // Switched off again, the manager loses it at its next listing.
  configService.get("ai").ppm_tools = { ...configService.get("ai").ppm_tools, [OPEN_FOR_USER_TOOL]: false };
  expect(await ep.list(manager)).not.toContain(OPEN_FOR_USER_TOOL);
  expect((await ep.call(manager, { chat: ordinary })).isError).toBe(true);
});
