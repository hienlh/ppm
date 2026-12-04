/**
 * A deferred cards file that cannot be read whole is set aside, never overwritten, and the chat
 * whose card it held is told at start that the card is gone — it was promised a message about it.
 */
import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
// The chat socket layer registers the process-wide chat control when it loads: loaded first, the
// control this file swaps out and puts back is the real one, whatever order the files run in.
import "../../../src/server/ws/chat.ts";
import { existsSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileDeferredApprovalsStore } from "../../../src/services/deferred-approvals/deferred-approvals-store.ts";
import { deferredApprovals, LOST_CARD_NOTICE, startDeferredApprovals } from "../../../src/services/deferred-approvals/deferred-approvals-live.ts";
import { assistantCards } from "../../../src/services/assistant-cards/assistant-cards.service.ts";
import { chatControl, setChatControl, type ChatControl } from "../../../src/services/chat-control/chat-control.ts";

const dirs: string[] = [];
afterEach(() => { for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true }); });
const tempDir = () => { const d = mkdtempSync(join(tmpdir(), "ppm-deferred-lost-")); dirs.push(d); return d; };

describe("an unreadable deferred cards file", () => {
  it("is set aside whole and read as empty, never overwritten", () => {
    const dir = tempDir();
    const file = join(dir, "deferred-approvals.json");
    writeFileSync(file, "{ not json");
    expect(fileDeferredApprovalsStore(file).load()).toEqual([]);
    expect(existsSync(file)).toBe(false);
    expect(readdirSync(dir).some((n) => n.startsWith("deferred-approvals.json.corrupt-"))).toBe(true);
  });

  it("keeps the readable cards and a copy of the whole file when some cards cannot be read", () => {
    const dir = tempDir();
    const file = join(dir, "deferred-approvals.json");
    const good = { id: "deferred-1", sessionId: "s", kind: "create_script", status: "waiting", createdAt: 1, expiresAt: 2, input: { kind: "schedule" } };
    writeFileSync(file, JSON.stringify({ version: 1, records: [good, { id: 7 }] }));
    expect(fileDeferredApprovalsStore(file).load().map((r) => r.id)).toEqual(["deferred-1"]);
    expect(existsSync(file)).toBe(true);
    expect(readdirSync(dir).some((n) => n.startsWith("deferred-approvals.json.corrupt-"))).toBe(true);
  });

  it("writes through a flushed temp file: a save leaves the whole new file and no temp file", () => {
    const dir = tempDir();
    const file = join(dir, "deferred-approvals.json");
    fileDeferredApprovalsStore(file).save([]);
    expect(readdirSync(dir)).toEqual(["deferred-approvals.json"]);
  });
});

describe("a card whose record is gone at start", () => {
  let before: ChatControl | null = null;
  beforeEach(() => { before = chatControl(); });
  afterEach(() => {
    setChatControl(before);
    // startDeferredApprovals armed the live store's timers: none may outlive this file.
    deferredApprovals.stop();
  });

  it("closes the Assistant's mirror and tells the chat that proposed it", async () => {
    const sent: Array<{ sessionId: string; text: string; origin: string }> = [];
    setChatControl({
      sendUserMessage: async (sessionId: string, text: string, opts: { origin: string }) => {
        sent.push({ sessionId, text, origin: opts.origin });
        return { ok: true, sessionId };
      },
      liveState: () => null,
    } as unknown as ChatControl);
    const lostId = `deferred-${crypto.randomUUID()}`;
    const mirror = assistantCards.create({
      kind: "approval", projectName: "web", projectPath: null, sessionId: "chat-lost-1", title: "Create the script schedule \"Watch\"",
      payload: { requestId: lostId, answerInPpm: "review_in_ppm", chat: { title: "Manager", providerId: "claude" } },
    });
    await startDeferredApprovals();
    expect(assistantCards.get(mirror.id)?.status).toBe("resolved");
    expect(sent).toEqual([{ sessionId: "chat-lost-1", origin: "ppm_ui", text: expect.stringContaining(LOST_CARD_NOTICE) }]);
  });
});
