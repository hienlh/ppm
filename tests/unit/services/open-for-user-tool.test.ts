/**
 * `open_for_user`: a manager chat opens a chat or a file of its own project on the device the user
 * last answered it from, sends a link when that was Telegram, and otherwise answers `no-device`.
 * Everything else is refused: a chat or a file of another project, a file PPM keeps private, a
 * caller that is not a manager, and more than the per-minute limit.
 */
import "../../test-setup.ts";
import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { resolveTabTarget } from "../../../src/services/tab-tools-mcp/tab-target.ts";
import { getPpmDir } from "../../../src/services/ppm-dir.ts";
import {
  createOpenForUserLimiter, OPEN_FOR_USER_NOT_A_MANAGER, openForUserCall, type OpenForUserEnv,
} from "../../../src/services/open-for-user/open-for-user-tool.ts";
import { createUserDeviceRegistry, deviceOfActor } from "../../../src/services/open-for-user/user-device-registry.ts";
import { createUserOpenBroker } from "../../../src/services/open-for-user/open-for-user-broker.ts";
import { fileOpenPath } from "../../../src/services/open-for-user/open-for-user-live.ts";
import { OPEN_FOR_USER_PER_MINUTE, parseUserOpenRequest, USER_DEVICE_FRESH_MS, type UserOpenAsk } from "../../../src/shared/open-for-user.ts";

let root: string, project: string, other: string;
let devices: ReturnType<typeof createUserDeviceRegistry>;
let browser: Array<{ clientId: string; request: UserOpenAsk }>;
let telegram: Array<{ chatId: string; label: string; url: string }>;
let now = 1_000_000;

const caller = () => ({ sessionId: "mgr", projectName: "demo", projectPath: project });

function env(over: Partial<OpenForUserEnv> = {}): OpenForUserEnv {
  return {
    now: () => now,
    isManager: (id) => id === "mgr",
    device: (id, at) => devices.current(id, at),
    session: (id) => ({
      mgr: { sessionId: "mgr", projectPath: project, providerId: "claude", title: "demo · manager" },
      worker: { sessionId: "worker", projectPath: project, providerId: "codex", title: "Fix the login" },
      foreign: { sessionId: "foreign", projectPath: other, providerId: "claude", title: "Other project's chat" },
    } as Record<string, { sessionId: string; projectPath: string; providerId: string; title: string }>)[id] ?? null,
    resolveFile: (path, binding) => resolveTabTarget(path, binding),
    openInBrowser: async (clientId, request) => { browser.push({ clientId, request }); return { status: "opened" }; },
    link: async (t) => `https://ppm.example.com${t.filePath ? fileOpenPath(t.projectName, t.filePath) : `/project/${t.projectName}?openChat=${t.providerId}/${t.sessionId}`}`,
    sendTelegramLink: async (chatId, label, url) => { telegram.push({ chatId, label, url }); return true; },
    ...over,
  };
}

async function call(args: unknown, e = env(), limiter = createOpenForUserLimiter(), who = caller()) {
  const result = await openForUserCall(e, limiter, who, args) as { content: Array<{ text: string }>; isError?: boolean };
  const text = result.content[0]!.text;
  let body: Record<string, unknown> | null = null;
  try { body = JSON.parse(text); } catch { /* a plain-text refusal */ }
  return { body, text, isError: result.isError === true };
}

beforeEach(() => {
  root = mkdtempSync(join(tmpdir(), "ppm-open-for-user-"));
  project = join(root, "demo");
  other = join(root, "other");
  mkdirSync(join(project, "src"), { recursive: true });
  mkdirSync(other);
  writeFileSync(join(project, "src", "app.ts"), "export {}\n");
  writeFileSync(join(other, "secret.ts"), "export {}\n");
  devices = createUserDeviceRegistry();
  browser = [];
  telegram = [];
  now = 1_000_000;
  devices.note("mgr", { kind: "browser", clientId: "tab-abcdef12", at: now });
});
afterEach(() => rmSync(root, { recursive: true, force: true }));

describe("open_for_user", () => {
  it("opens a chat of its own project on the tab the user answered from", async () => {
    const { body, isError } = await call({ chat: "worker" });
    expect(isError).toBe(false);
    expect(body).toMatchObject({ status: "opened", kind: "chat", chat: "worker", title: "Fix the login" });
    expect(browser).toEqual([{
      clientId: "tab-abcdef12",
      request: { type: "user_open", kind: "chat", projectName: "demo", sessionId: "worker", providerId: "codex", title: "Fix the login" },
    }]);
  });

  it("refuses a chat of another project, and an unknown one", async () => {
    for (const chat of ["foreign", "nope"]) {
      const { body, isError } = await call({ chat });
      expect(isError).toBe(true);
      expect(body).toMatchObject({ status: "refused" });
      expect(String(body?.message)).toContain("not a chat of demo");
    }
    expect(browser).toEqual([]);
  });

  it("opens a file inside the project, named relative to it", async () => {
    const { body } = await call({ file: "src/app.ts" });
    expect(body).toMatchObject({ status: "opened", kind: "file", file: "src/app.ts" });
    expect(browser[0]!.request).toEqual({ type: "user_open", kind: "file", projectName: "demo", filePath: "src/app.ts" });
  });

  it("refuses a file outside the project, and one reached through a link out of it", async () => {
    const outside = await call({ file: join(other, "secret.ts") });
    expect(outside.isError).toBe(true);
    expect(String(outside.body?.message)).toContain("not a file inside demo");
    symlinkSync(other, join(project, "linked"), process.platform === "win32" ? "junction" : "dir");
    const linked = await call({ file: "linked/secret.ts" });
    expect(linked.isError).toBe(true);
    expect(String(linked.body?.message)).toContain("not a file inside demo");
    expect(browser).toEqual([]);
  });

  it("refuses PPM's own credential files, named directly or through a link in the project", async () => {
    const ppmDir = getPpmDir();
    mkdirSync(ppmDir, { recursive: true });
    writeFileSync(join(ppmDir, "ppm-open-for-user-probe.db"), "x");
    const direct = await call({ file: join(ppmDir, "ppm-open-for-user-probe.db") });
    expect(direct.isError).toBe(true);
    expect(String(direct.body?.message)).toContain("keeps private");
    symlinkSync(ppmDir, join(project, "ppm-link"), process.platform === "win32" ? "junction" : "dir");
    const linked = await call({ file: "ppm-link/ppm-open-for-user-probe.db" });
    expect(linked.isError).toBe(true);
    expect(browser).toEqual([]);
    rmSync(join(ppmDir, "ppm-open-for-user-probe.db"), { force: true });
  });

  it("refuses a folder, both targets at once, none, and fields it does not know", async () => {
    for (const args of [{ file: "src" }, { chat: "worker", file: "src/app.ts" }, {}, { url: "https://example.com" }]) {
      const { isError } = await call(args);
      expect(isError).toBe(true);
    }
    expect(browser).toEqual([]);
  });

  it("answers no-device when the user has not answered from any device, or not recently", async () => {
    devices.forget("mgr");
    expect((await call({ chat: "worker" })).body).toMatchObject({ status: "no-device" });
    devices.note("mgr", { kind: "browser", clientId: "tab-abcdef12", at: now - USER_DEVICE_FRESH_MS - 1 });
    expect((await call({ chat: "worker" })).body).toMatchObject({ status: "no-device" });
    expect(browser).toEqual([]);
  });

  it("answers no-device when the tab the user answered from is gone, never opening anywhere else", async () => {
    const { body } = await call({ chat: "worker" }, env({ openInBrowser: async () => ({ status: "no-device" }) }));
    expect(body).toMatchObject({ status: "no-device" });
  });

  it("sends a link to the Telegram chat the user answered from, instead of opening a tab", async () => {
    devices.note("mgr", { kind: "telegram", chatId: "42", at: now });
    const { body } = await call({ chat: "worker" });
    expect(body).toMatchObject({ status: "link_sent", kind: "chat" });
    expect(telegram).toEqual([{ chatId: "42", label: "Open chat · Fix the login", url: "https://ppm.example.com/project/demo?openChat=codex/worker" }]);
    expect(browser).toEqual([]);
    const file = await call({ file: "src/app.ts" });
    expect(file.body).toMatchObject({ status: "link_sent", kind: "file" });
    expect(telegram[1]).toEqual({ chatId: "42", label: "Open app.ts", url: "https://ppm.example.com/project/demo/editor/src/app.ts" });
  });

  it("answers no-device from Telegram when the bot is not running", async () => {
    devices.note("mgr", { kind: "telegram", chatId: "42", at: now });
    const { body } = await call({ chat: "worker" }, env({ sendTelegramLink: async () => false }));
    expect(body).toMatchObject({ status: "no-device" });
  });

  it("refuses a chat that is not a manager", async () => {
    const { text, isError } = await call({ chat: "worker" }, env(), createOpenForUserLimiter(), { ...caller(), sessionId: "worker" });
    expect(isError).toBe(true);
    expect(text).toBe(OPEN_FOR_USER_NOT_A_MANAGER);
    expect(browser).toEqual([]);
  });

  it(`opens at most ${OPEN_FOR_USER_PER_MINUTE} a minute`, async () => {
    const limiter = createOpenForUserLimiter();
    for (let i = 0; i < OPEN_FOR_USER_PER_MINUTE; i++) expect((await call({ chat: "worker" }, env(), limiter)).body).toMatchObject({ status: "opened" });
    expect((await call({ chat: "worker" }, env(), limiter)).body).toMatchObject({ status: "refused" });
    now += 60_000;
    expect((await call({ chat: "worker" }, env(), limiter)).body).toMatchObject({ status: "opened" });
  });
});

describe("the device the user answered from", () => {
  it("is a person's chat socket, never a program's loopback socket", () => {
    const reg = createUserDeviceRegistry();
    reg.note("s", { kind: "browser", clientId: "tab-user-123456", at: 1 });
    // A script schedule's `ai.chat` (origin) and the CLI's stop (non-viewer) change nothing.
    reg.fromChatSocket("s", { origin: "scheduler" }, 2);
    reg.fromChatSocket("s", { nonViewer: true, clientId: "cli-1234567890" }, 3);
    expect(reg.current("s", 4)).toEqual({ kind: "browser", clientId: "tab-user-123456", at: 1 });
    reg.fromChatSocket("s", { clientId: "tab-other-12345" }, 5);
    expect(reg.current("s", 6)).toEqual({ kind: "browser", clientId: "tab-other-12345", at: 5 });
    // A person's tab with no id: no device rather than the earlier one.
    reg.fromChatSocket("s", {}, 7);
    expect(reg.current("s", 8)).toBeNull();
  });


  it("is the PPM tab or the Telegram chat of a card answer, and nothing for a tab with no id", () => {
    expect(deviceOfActor({ channel: "ppm", clientId: "tab-1234abcd" }, 5)).toEqual({ kind: "browser", clientId: "tab-1234abcd", at: 5 });
    expect(deviceOfActor({ channel: "telegram", telegramChatId: "42" }, 5)).toEqual({ kind: "telegram", chatId: "42", at: 5 });
    expect(deviceOfActor({ channel: "ppm" }, 5)).toBeNull();
  });
});

describe("the request on its way to the tab", () => {
  it("is settled only by the tab it was sent to, and gives up when no tab is connected", async () => {
    const broker = createUserOpenBroker(1000);
    const sent: Array<{ clientId: string; payload: { requestId: string } }> = [];
    broker.setSender((clientId, payload) => { sent.push({ clientId, payload: payload as { requestId: string } }); return 1; });
    const pending = broker.open("tab-a1b2c3d4", { type: "user_open", kind: "file", projectName: "demo", filePath: "a.ts" });
    const requestId = sent[0]!.payload.requestId;
    expect(parseUserOpenRequest(sent[0]!.payload)).not.toBeNull();
    expect(broker.settle("tab-other123", { type: "user_open_result", requestId, ok: true })).toBe(false);
    expect(broker.settle("tab-a1b2c3d4", { type: "user_open_result", requestId, ok: true })).toBe(true);
    expect(await pending).toEqual({ status: "opened" });
    broker.setSender(() => 0);
    expect(await broker.open("tab-a1b2c3d4", { type: "user_open", kind: "file", projectName: "demo", filePath: "a.ts" })).toEqual({ status: "no-device" });
    expect(broker.pendingCount).toBe(0);
  });
});
