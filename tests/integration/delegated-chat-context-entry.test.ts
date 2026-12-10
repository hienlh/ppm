/**
 * A chat another chat handed work to ended its turns with "Tell me when to continue" (08/12/2026,
 * chat trading 2a0c9d21) and left a background `wait` running past the CLI's 2-hour limit
 * (09/12/2026, chat 97762c36): nobody read the question, and the kill opened nothing that answered.
 * Such a chat is told, in PPM's own context entry, how to stop without leaving anyone waiting.
 */
import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import "../test-setup.ts";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { chatService } from "../../src/services/chat.service.ts";
import { configService } from "../../src/services/config.service.ts";
import { getDb, setSessionMetadata } from "../../src/services/db.service.ts";
import { recordSpawn } from "../../src/services/session-collab/session-links.service.ts";
import {
  BACKGROUND_WAIT_MAX_MIN, CLI_BACKGROUND_LIMIT_MIN, DELEGATED_CHAT_HEADING, delegatedChatEntry,
} from "../../src/services/session-collab/delegated-chat-context-entry.ts";

let dir: string;
let projectsBefore: ReturnType<typeof configService.get<"projects">>;

beforeAll(() => {
  dir = mkdtempSync(join(tmpdir(), "ppm-delegated-"));
  projectsBefore = configService.get("projects");
  configService.set("projects", [...projectsBefore, { name: "delegated-demo", path: dir }] as never);
  for (const id of ["parent-chat-01", "child-chat-01", "plain-chat-01", "manager-chat-01"]) setSessionMetadata(id, "delegated-demo", dir);
  recordSpawn("child-chat-01", "parent-chat-01");
  recordSpawn("manager-chat-01", "parent-chat-01");
  getDb().query(
    "INSERT INTO manager_chats (project_key, project_path, session_id, provider_id, assigned_by, assigned_at) VALUES (?, ?, 'manager-chat-01', 'claude', 'user', 1)",
  ).run(process.platform === "win32" ? dir.toLowerCase() : dir, dir);
});
afterAll(() => {
  configService.set("projects", projectsBefore as never);
  rmSync(dir, { recursive: true, force: true });
});

const context = async (sessionId: string, message = "go on") =>
  (await chatService.prepareSendOptions("mock", sessionId, message)).sharedContext ?? "";

describe("the delegated chat entry", () => {
  it("says how to stop without leaving anyone waiting, naming only the tools the chat has", () => {
    const all = delegatedChatEntry({ sendToSession: true, memoryWait: true, schedule: true, claudeCli: true });
    expect(all).toContain("it does not read your replies");
    expect(all).not.toContain("nobody watches");
    expect(all.startsWith(DELEGATED_CHAT_HEADING)).toBe(true);
    expect(all).toContain("Never end a turn waiting to be told to go on");
    expect(all).toContain("`send_to_session`");
    expect(all).toContain("`memory_wait`");
    expect(all).toContain("session schedule");
    expect(all).toContain(`after ${CLI_BACKGROUND_LIMIT_MIN / 60} hours`);
    expect(all).toContain(`at most ${BACKGROUND_WAIT_MAX_MIN} minutes`);
    // The 2-hour kill is the Claude CLI's: a Codex chat is not told about it.
    expect(delegatedChatEntry({ sendToSession: true, memoryWait: true, schedule: true, claudeCli: false })).not.toContain("hours");
    const none = delegatedChatEntry({ sendToSession: false, memoryWait: false, schedule: false, claudeCli: true });
    expect(none).not.toContain("`send_to_session`");
    expect(none).not.toContain("`memory_wait`");
    expect(none).not.toContain("session schedule");
    expect(none).toContain("a question card");
  });

  it("goes to a chat another chat opened, and never to a chat nobody delegated to, a manager, or a slash command", async () => {
    expect(await context("child-chat-01")).toContain(DELEGATED_CHAT_HEADING);
    expect(await context("plain-chat-01")).not.toContain(DELEGATED_CHAT_HEADING);
    expect(await context("manager-chat-01")).not.toContain(DELEGATED_CHAT_HEADING);
    expect(await context("child-chat-01", "/compact")).not.toContain(DELEGATED_CHAT_HEADING);
  });
});
