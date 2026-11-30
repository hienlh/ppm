/**
 * `/team` races: two quick commands in one chat leave only the newest deck, and a press whose link
 * lookup outlasts its deck draws nothing.
 */
import { describe, expect, it } from "bun:test";
import type { OrgChatState, OrgMemberView, OrgView } from "../../../../src/shared/org.ts";
import { AssistantTelegramTeam } from "../../../../src/services/assistant-telegram/assistant-telegram-team.ts";
import type { SendTask } from "../../../../src/services/assistant-telegram/assistant-telegram-send-queue.ts";
import type { TeamPress } from "../../../../src/services/assistant-telegram/assistant-telegram-actions.ts";

const member: OrgMemberView = {
  sessionId: "s-1", providerId: "claude", projectName: "alpha", title: "Mail", icon: "bot", superiorSessionId: null, departmentId: null,
  createdByKind: "user", createdBySession: null, createdAt: 1, updatedAt: 1, archivedAt: null,
  chatTitle: "c", state: "idle" as OrgChatState, schedules: 0, currentTask: null, reportsTo: { kind: "manager", sessionId: "mgr" },
};
const view: OrgView = {
  enabled: true, assistant: { sessionId: null },
  projects: [{ name: "alpha", path: "/p/alpha", manager: null, departments: [], members: [member], children: [], childCounts: {} }],
};

function harness(loadView: () => Promise<OrgView>, chatLink?: () => Promise<string>) {
  const tasks: SendTask[] = [];
  const minted: Array<{ group: string; press: TeamPress }> = [];
  const queue = { enqueue: (_c: string, t: SendTask) => { tasks.push(t); }, noteSent: () => {} };
  const codes = {
    mint: (_c: string, group: string, press: TeamPress) => { minted.push({ group, press }); return `code${minted.length}`; },
    dropGroup: () => {},
  };
  const team = new AssistantTelegramTeam({
    queue: queue as never, codes: codes as never, enabled: () => true, loadView, detail: () => "full",
    chatLink: chatLink ?? (async () => "https://ppm.example.com/x"),
  });
  const client = { sendMessage: async () => ({ ok: true, result: { message_id: 5 } }), editMessageText: async () => ({ ok: true }) };
  const runAll = async () => { for (const t of tasks.splice(0)) await t.run(client as never); };
  return { team, tasks, minted, runAll };
}

describe("two quick /team commands in one chat", () => {
  it("leave one deck: an older call that finishes after the newer is dropped", async () => {
    const gates: Array<(v: OrgView) => void> = [];
    const h = harness(() => new Promise((r) => { gates.push(r); }));
    h.team.show("c1", "", () => {});
    h.team.show("c1", "", () => {});
    gates[1]!(view);
    await Bun.sleep(5);
    gates[0]!(view);
    await Bun.sleep(5);
    expect(h.tasks).toHaveLength(1);
    expect(h.team.size).toBe(1);
  });
});

describe("a press whose link lookup outlasts its deck", () => {
  it("draws no edit for the replaced deck", async () => {
    let release!: (url: string) => void;
    // The list's own links come back at once; only the link the press asks for is slow.
    let slow = false;
    const h = harness(async () => view, () => (slow ? new Promise<string>((r) => { release = r; }) : Promise.resolve("https://ppm.example.com/x")));
    h.team.show("c1", "", () => {});
    await Bun.sleep(5);
    await h.runAll();
    slow = true;
    const open = h.minted.findLast((m) => m.press.op === "open")!;
    const pressing = h.team.press("c1", open.press, open.group);
    await Bun.sleep(5);
    slow = false;
    h.team.show("c1", "", () => {});
    await Bun.sleep(5);
    release("https://ppm.example.com/x");
    await pressing;
    // Only the new deck's own send is queued: no keyed edit came from the old one.
    expect(h.tasks.filter((t) => t.key !== undefined)).toEqual([]);
  });
});
