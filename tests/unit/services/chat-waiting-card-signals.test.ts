/**
 * The cards a chat waits on, as the Assistant mirrors them: one queued behind another card has
 * nothing to press until it reaches the front (then the same card becomes answerable, no second
 * is made), one left unanswered too long says since when, a Design chat's is a link to its design,
 * and a call refused for want of an MCP sign-in gets one notice per server, waiting on nobody.
 */
import { describe, expect, it } from "bun:test";
import {
  markOverdueCard, MCP_SIGN_IN_NOTICE_BODY, mirrorCardInput, mirrorQueuedCard, promoteQueuedCard, raiseMcpSignInCards,
  type CardOwner, type WaitingCardDeps,
} from "../../../src/services/assistant-cards/chat-waiting-card-signals.ts";
import type { CardRow } from "../../../src/services/assistant-cards/assistant-cards-db.ts";
import type { NewCard } from "../../../src/services/assistant-cards/assistant-cards.service.ts";
import type { AssistantCardPayload } from "../../../src/shared/assistant-cards.ts";
import { SESSION_COLLAB_APPROVAL } from "../../../src/shared/session-collab.ts";

function harness() {
  const rows = new Map<string, CardRow>();
  const created: NewCard[] = [];
  const patched: Array<{ id: string; patch: Partial<AssistantCardPayload>; change: string }> = [];
  const deps: WaitingCardDeps = {
    cards: {
      create: (input) => {
        created.push(input);
        const id = `card-${created.length}`;
        const row = { id, kind: input.kind, sessionId: input.sessionId, payload: input.payload ?? {}, status: "open" } as unknown as CardRow;
        rows.set(input.payload?.mcpServer ? `mcp:${input.payload.mcpServer}` : String(input.payload?.requestId), row);
        return { id } as never;
      },
      patchPayload: (id, patch, change) => {
        patched.push({ id, patch, change });
        for (const row of rows.values()) if (row.id === id) row.payload = { ...row.payload, ...patch };
        return null;
      },
    },
    openRequestCard: (requestId) => rows.get(requestId) ?? null,
    openMcpSignInCard: (server) => rows.get(`mcp:${server}`) ?? null,
  };
  return { deps, created, patched };
}

const owner: CardOwner = {
  projectName: "Nxsys", projectPath: "D:/Projects/nxsys", sessionId: "pic", chat: { title: "PIC", providerId: "claude" },
};
const createCard = {
  requestId: "req-1", tool: SESSION_COLLAB_APPROVAL, isQuestion: false,
  input: { kind: "create", title: "Debug NX-1", providerId: "claude", task: "Look into it", depth: 1 },
};
const place = { sessionId: "pic", projectName: "Nxsys", providerId: "claude" };

describe("a card queued behind another of its chat", () => {
  it("is mirrored with nothing to press, then made answerable in place when it reaches the front", () => {
    const h = harness();
    mirrorQueuedCard(owner, { ...place, card: createCard }, h.deps);
    expect(h.created).toHaveLength(1);
    expect(h.created[0]!.payload).toMatchObject({ requestId: "req-1", queued: true, chat: { title: "PIC" } });
    expect(promoteQueuedCard({ ...place, card: createCard }, h.deps)).toBe(true);
    expect(h.patched).toEqual([{ id: "card-1", patch: { queued: undefined }, change: "shown" }]);
    expect(h.created).toHaveLength(1);
  });

  it("is mirrored once, however often it is told", () => {
    const h = harness();
    mirrorQueuedCard(owner, { ...place, card: createCard }, h.deps);
    mirrorQueuedCard(owner, { ...place, card: createCard }, h.deps);
    expect(h.created).toHaveLength(1);
  });

  it("leaves a card that never was queued for the caller to create", () => {
    const h = harness();
    expect(promoteQueuedCard({ ...place, card: createCard }, h.deps)).toBe(false);
  });
});

describe("a card left unanswered too long", () => {
  it("says since when, once per reminder, and names a schedule's turn", () => {
    const h = harness();
    h.deps.cards.create(mirrorCardInput(owner, createCard, "pic", h.deps));
    markOverdueCard({ ...place, requestId: "req-1", shownAt: 1000, scheduled: true }, h.deps);
    markOverdueCard({ ...place, requestId: "req-1", shownAt: 1000, scheduled: true }, h.deps);
    expect(h.patched).toEqual([{ id: "card-1", patch: { waitingSince: 1000, overdueRound: 0, scheduledTurn: true }, change: "overdue" }]);
    // A later reminder (20 minutes, an hour) rings again; the same one twice does not.
    markOverdueCard({ ...place, requestId: "req-1", shownAt: 1000, scheduled: true, round: 1 }, h.deps);
    markOverdueCard({ ...place, requestId: "req-1", shownAt: 1000, scheduled: true, round: 1 }, h.deps);
    expect(h.patched).toHaveLength(2);
    expect(h.patched[1]).toEqual({ id: "card-1", patch: { waitingSince: 1000, overdueRound: 1, scheduledTurn: true }, change: "overdue" });
  });
});

describe("a Design chat's card", () => {
  it("is a link to its design, with nothing to answer off it", () => {
    const input = mirrorCardInput({ ...owner, design: { slug: "landing" } }, createCard, "pic", {});
    expect(input.payload).toMatchObject({ answerInPpm: "design", design: { slug: "landing" } });
  });
});

describe("a call refused for want of an MCP sign-in", () => {
  it("gets one notice per server, which waits on nobody and asks nothing", () => {
    const h = harness();
    raiseMcpSignInCards(owner, { ...place, servers: ["vanta", "linear"] }, h.deps);
    raiseMcpSignInCards(owner, { ...place, servers: ["vanta"] }, h.deps);
    expect(h.created.map((c) => c.payload?.mcpServer)).toEqual(["vanta", "linear"]);
    const vanta = h.created[0]!;
    // A failed call, not an approval: outside the waiting counts, with no request to answer.
    expect(vanta.kind).toBe("failed");
    expect(vanta.title).toBe("vanta needs a sign-in");
    expect(vanta.body).toBe(MCP_SIGN_IN_NOTICE_BODY);
    expect(vanta.payload).toMatchObject({
      mcpServer: "vanta", chat: { title: "PIC" }, detected: true,
      mcpChats: [{ sessionId: "pic", projectName: "Nxsys", projectPath: "D:/Projects/nxsys", title: "PIC", providerId: "claude" }],
    });
    expect(vanta.payload?.requestId).toBeUndefined();
    expect(vanta.payload?.answerInPpm).toBeUndefined();
    expect(vanta.wake).toBeFalsy();
    expect(h.patched).toEqual([]);
  });

  it("adds a chat of another project to the server's open notice instead of making a second", () => {
    const h = harness();
    raiseMcpSignInCards(owner, { ...place, servers: ["vanta"] }, h.deps);
    const personal: CardOwner = { projectName: "Personal", projectPath: "D:/Projects/personal", sessionId: "d7ea", chat: { title: "Notes", providerId: "claude" } };
    raiseMcpSignInCards(personal, { sessionId: "d7ea", projectName: "Personal", providerId: "claude", servers: ["vanta"] }, h.deps);
    raiseMcpSignInCards(personal, { sessionId: "d7ea", projectName: "Personal", providerId: "claude", servers: ["vanta"] }, h.deps);
    expect(h.created).toHaveLength(1);
    expect(h.patched).toHaveLength(1);
    expect(h.patched[0]!.change).toBe("changed");
    expect(h.patched[0]!.patch.mcpChats?.map((c) => [c.sessionId, c.projectPath])).toEqual([
      ["pic", "D:/Projects/nxsys"], ["d7ea", "D:/Projects/personal"],
    ]);
  });

  it("gets none for a chat whose cards nobody mirrors", () => {
    const h = harness();
    raiseMcpSignInCards(null, { ...place, servers: ["vanta"] }, h.deps);
    expect(h.created).toEqual([]);
  });
});
