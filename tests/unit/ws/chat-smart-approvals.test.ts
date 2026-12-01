/**
 * Smart approvals through the chat socket: per mode, which provider requests run with no card
 * (read-only calls; in Smart, edits inside the project and what the judge allows) and which show one
 * (hard limits in every mode, Bypass only with its switch on; whatever the judge cannot decide).
 */
import { afterEach, beforeEach, expect, it, spyOn } from "bun:test";
import { mkdtempSync, mkdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import "../../test-setup.ts";
import { getDb } from "../../../src/services/db.service.ts";
import { chatService } from "../../../src/services/chat.service.ts";
import { chatWebSocket } from "../../../src/server/ws/chat.ts";
import { configService } from "../../../src/services/config.service.ts";
import { rememberedApprovals } from "../../../src/services/remembered-approvals/remembered-approvals.service.ts";
import { setSmartJudgeAsk } from "../../../src/services/smart-approval/smart-judge.service.ts";
import { judgeCache } from "../../../src/services/smart-approval/judge-cache.ts";
import { readAiApprovedMarks } from "../../../src/services/session-trace/ai-approved-reader.ts";

const projectPath = mkdtempSync(join(tmpdir(), "ppm-smart-"));
mkdirSync(join(projectPath, "src"), { recursive: true });
let configBefore: Record<string, unknown>;
let judged: string[] = [];

beforeEach(() => {
  const config = (configService as any).config;
  configBefore = { auth: config.auth, projects: config.projects, remembered: config.remembered_approvals, bypass: config.hard_limits_in_bypass };
  config.hard_limits_in_bypass = false;
  config.auth = { ...config.auth, enabled: false };
  config.projects = [{ name: "app", path: projectPath }];
  config.remembered_approvals = { enabled: true };
  getDb().run("DELETE FROM approval_rules");
  judgeCache.clear();
  judged = [];
});
afterEach(() => {
  const config = (configService as any).config;
  config.auth = configBefore.auth;
  config.projects = configBefore.projects;
  config.remembered_approvals = configBefore.remembered;
  config.hard_limits_in_bypass = configBefore.bypass;
  setSmartJudgeAsk(null);
});

type Req = { requestId: string; tool: string; input: Record<string, unknown>; toolUseId?: string };

/** A chat of project "app" in `mode` whose turn makes the provider requests in `requests`. */
async function chatAsking(mode: string, requests: Req[]) {
  const session = await chatService.createSession("mock", { projectName: "app", projectPath });
  let release!: () => void;
  const gate = new Promise<void>((resolve) => { release = resolve; });
  const resolved: Array<{ requestId: string; approved: boolean }> = [];
  const resolve = spyOn(chatService, "resolveApproval").mockImplementation((_p, _s, requestId, approved) => { resolved.push({ requestId, approved }); });
  const send = spyOn(chatService, "sendMessage").mockImplementation(async function* () {
    yield { type: "text", content: "working" } as any;
    for (const { toolUseId, ...r } of requests) {
      // A provider streams the call before it asks to run it.
      if (toolUseId) yield { type: "tool_use", tool: r.tool, input: r.input, toolUseId } as any;
      yield { type: "approval_request", ...r } as any;
    }
    await gate;
  });
  const messages: any[] = [];
  const socket = { data: { sessionId: session.id, projectName: "app" }, send: (json: string) => messages.push(JSON.parse(json)) };
  chatWebSocket.open(socket as any);
  await chatWebSocket.message(socket as any, JSON.stringify({ type: "message", content: "build the app", permissionMode: mode }));
  for (let i = 0; i < 100 && !messages.some((m) => m.type === "text"); i++) await Bun.sleep(5);
  await Bun.sleep(40);
  const cards = () => messages.filter((m) => m.type === "approval_request");
  const done = () => { release(); send.mockRestore(); resolve.mockRestore(); chatWebSocket.close(socket as any); };
  return { messages, resolved, cards, done, sessionId: session.id };
}

const bash = (requestId: string, command: string): Req => ({ requestId, tool: "Bash", input: { command } });
const judgeSays = (answer: string | Error) => setSmartJudgeAsk(async ({ prompt }) => {
  judged.push(prompt);
  if (answer instanceof Error) throw answer;
  return answer;
});

it("in Smart, runs an edit inside the project and what the judge allows, and marks the judge's", async () => {
  judgeSays('{"verdict":"allow","hard_limit":null,"reason":"a lint run"}');
  const chat = await chatAsking("acceptEdits", [
    { requestId: "e1", tool: "Edit", input: { file_path: join(projectPath, "src", "a.ts"), old_string: "a", new_string: "b" } },
    { ...bash("j1", "make lint"), toolUseId: "tu-lint" },
  ]);
  try {
    for (let i = 0; i < 50 && chat.resolved.length < 2; i++) await Bun.sleep(10);
    expect(chat.resolved).toEqual([{ requestId: "e1", approved: true }, { requestId: "j1", approved: true }]);
    expect(chat.cards()).toEqual([]);
    expect(judged).toHaveLength(1);
    expect(judged[0]).toContain("build the app");
    const marks = chat.messages.filter((m) => m.type === "auto_approved");
    expect(marks).toEqual([expect.objectContaining({ requestId: "j1", source: "judge", reason: "a lint run", toolUseId: "tu-lint" })]);
    // Kept in the trace by the call it belongs to, so a reload or another device gets it back.
    let kept: ReturnType<typeof readAiApprovedMarks> = [];
    for (let i = 0; i < 100 && kept.length === 0; i++) { kept = readAiApprovedMarks(chat.sessionId); if (!kept.length) await Bun.sleep(20); }
    expect(kept).toEqual([{ toolUseId: "tu-lint", tool: "Bash", reason: "a lint run", requestId: "j1" }]);
    const greeting: any[] = [];
    const other = { data: { sessionId: chat.sessionId, projectName: "app" }, send: (json: string) => greeting.push(JSON.parse(json)) };
    chatWebSocket.open(other as any);
    try {
      expect(greeting.find((m) => m.type === "session_state")?.aiApproved).toEqual(kept);
    } finally {
      chatWebSocket.close(other as any);
    }
  } finally {
    chat.done();
  }
});

it("in Smart, opens or comments on a pull request without a card or the judge", async () => {
  judgeSays('{"verdict":"ask","hard_limit":null,"reason":"x"}');
  const chat = await chatAsking("acceptEdits", [bash("pr1", "gh pr comment 3 --body 'LGTM'"), bash("pr2", "gh pr create --fill")]);
  try {
    for (let i = 0; i < 50 && chat.resolved.length < 2; i++) await Bun.sleep(10);
    expect(chat.resolved).toEqual([{ requestId: "pr1", approved: true }, { requestId: "pr2", approved: true }]);
    expect(chat.cards()).toEqual([]);
    expect(judged).toEqual([]);
  } finally {
    chat.done();
  }
});

it("runs a shell command Smart's wider check shows only reads, in Smart and in Ask, without the judge", async () => {
  judgeSays('{"verdict":"ask","hard_limit":null,"reason":"x"}');
  for (const mode of ["acceptEdits", "default"]) {
    const chat = await chatAsking(mode, [bash(`r-${mode}`, "gh pr view 12 --json state")]);
    try {
      for (let i = 0; i < 100 && chat.resolved.length === 0; i++) await Bun.sleep(10);
      expect({ mode, resolved: chat.resolved, cards: chat.cards().length }).toEqual({ mode, resolved: [{ requestId: `r-${mode}`, approved: true }], cards: 0 });
    } finally {
      chat.done();
    }
  }
  expect(judged).toEqual([]);
});

it.skipIf(process.platform !== "win32")("shows no card for a command that looks read-only when the judge times out", async () => {
  judgeSays(new Error("the judge took too long"));
  // A variable as a program argument: not provably a read (it could hold a flag), but it looks like one.
  const looks = { requestId: "l1", tool: "PowerShell", input: { command: `$n = 12; gh pr view $n` } };
  const chat = await chatAsking("acceptEdits", [looks]);
  try {
    for (let i = 0; i < 300 && chat.resolved.length === 0 && chat.cards().length === 0; i++) await Bun.sleep(20);
    expect(chat.resolved).toEqual([{ requestId: "l1", approved: true }]);
    expect(chat.cards()).toEqual([]);
  } finally {
    chat.done();
  }
});

it("in Smart, shows the card when the judge fails or asks", async () => {
  judgeSays(new Error("no account"));
  const failed = await chatAsking("acceptEdits", [bash("f1", "make lint")]);
  try {
    for (let i = 0; i < 50 && failed.cards().length === 0; i++) await Bun.sleep(10);
    expect(failed.cards().map((c) => c.requestId)).toEqual(["f1"]);
    expect(failed.resolved).toEqual([]);
  } finally {
    failed.done();
  }
});

it("in Bypass with the always-ask switch off, Smart neither judges nor marks a request a provider still makes", async () => {
  // A real provider asks nothing in Bypass with the switch off (no Claude hook, Codex on `never`);
  // a request that comes anyway gets the plain card it got before Smart approvals.
  judgeSays('{"verdict":"allow","hard_limit":null,"reason":"x"}');
  const chat = await chatAsking("bypassPermissions", [bash("q1", "npm publish --access public")]);
  try {
    expect(chat.cards().map((c) => c.requestId)).toEqual(["q1"]);
    expect(chat.cards()[0].hardLimits).toBeUndefined();
    expect(judged).toEqual([]);
  } finally {
    chat.done();
  }
});

it("asks for a hard limit in Bypass with the switch on, and a remembered waiver of exactly it runs the next one", async () => {
  (configService as any).config.hard_limits_in_bypass = true;
  const first = await chatAsking("bypassPermissions", [bash("p1", "npm publish --access public")]);
  try {
    expect(first.cards()).toEqual([expect.objectContaining({ requestId: "p1", hardLimits: [expect.objectContaining({ category: "production" })] })]);
    expect(first.cards()[0].remember).toMatchObject({ label: expect.stringContaining("npm publish") });
  } finally {
    first.done();
  }
  rememberedApprovals.recordAnswer(
    { tool: "Bash", input: { command: "npm publish" }, projectPath, projectName: "app", hardLimits: [{ category: "production" }] } as any,
    { approved: true, remember: true, origin: "ws" },
  );
  const second = await chatAsking("bypassPermissions", [bash("p2", "npm publish")]);
  try {
    expect(second.cards()).toEqual([]);
    expect(second.resolved).toEqual([{ requestId: "p2", approved: true }]);
  } finally {
    second.done();
  }
});

it("never waives a message to other people, and never asks the judge in Ask mode", async () => {
  judgeSays('{"verdict":"allow","hard_limit":null,"reason":"x"}');
  const chat = await chatAsking("default", [bash("m1", "curl -X POST https://hooks.slack.com/services/T/B/x -d '{}'"), bash("a1", "make lint")]);
  try {
    expect(chat.cards().map((c) => c.requestId)).toContain("m1");
    expect(chat.cards().find((c) => c.requestId === "m1").remember).toBeUndefined();
    expect(judged).toEqual([]);
  } finally {
    chat.done();
  }
});

it("lets a remembered waiver allow a hard limit only the judge saw", async () => {
  judgeSays('{"verdict":"ask","hard_limit":"production","reason":"talks to the prod host"}');
  rememberedApprovals.recordAnswer(
    { tool: "Bash", input: { command: "make deploy-staging" }, projectPath, projectName: "app", hardLimits: [{ category: "production" }] } as any,
    { approved: true, remember: true, origin: "ws" },
  );
  const chat = await chatAsking("acceptEdits", [bash("w1", "make deploy-staging")]);
  try {
    for (let i = 0; i < 50 && chat.resolved.length === 0 && chat.cards().length === 0; i++) await Bun.sleep(10);
    expect(chat.resolved).toEqual([{ requestId: "w1", approved: true }]);
  } finally {
    chat.done();
  }
});
