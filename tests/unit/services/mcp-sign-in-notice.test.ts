/**
 * Signing in to an MCP server never waits on the user. A chat whose call to a server was refused
 * for want of a sign-in gets a notice: outside the waiting counts, dismissed with one press, closed
 * once the server is gone from the chats' projects or works again. Cards an older PPM filed as
 * approvals close when PPM starts. A server that is only configured, never called, gets nothing.
 */
import { beforeEach, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { getDb } from "../../../src/services/db.service.ts";
import { createAssistantCards } from "../../../src/services/assistant-cards/assistant-cards.service.ts";
import { dismissCard } from "../../../src/services/assistant-cards/assistant-card-actions.ts";
import { closeLegacyMcpSignInCards, LEGACY_SIGN_IN_CARD_NOTE } from "../../../src/services/assistant-cards/mcp-sign-in-card-sweep-schedule.ts";
import {
  MCP_NOT_CONFIGURED_NOTE, mcpWorksAgainNote, sweepMcpSignInCards, type McpSignInSweepDeps,
} from "../../../src/services/assistant-cards/mcp-sign-in-card-sweep.ts";
import { getCardRow, type CardRow } from "../../../src/services/assistant-cards/assistant-cards-db.ts";
import { confirmMcpSignInRefusal, isPpmOwnMcpServer, mcpBlockedServers, type McpCallState } from "../../../src/server/ws/chat-mcp-blocked-calls.ts";
import {
  cardDismissable, isMcpSignInCard, looksLikeMcpAuthFailure, mcpSignInBarServers, mcpServerOfTool, mcpSignInCardsForChat, mcpSignInChats, mcpToolPrefixes,
} from "../../../src/shared/mcp-sign-in-card.ts";
import type { AssistantCard, McpSignInChat } from "../../../src/shared/assistant-cards.ts";
import type { ChatControl } from "../../../src/services/chat-control/chat-control.ts";
import { handleMcpAuthorized, type McpSignInSession } from "../../../src/server/ws/chat-mcp-sign-in-sync.ts";

const cards = createAssistantCards({ now: () => 1, projects: () => [{ name: "Nxsys", path: "D:/nxsys" }], announce: () => {} });
const deps = { cards, control: () => ({}) as unknown as ChatControl, now: () => 5 };

const notice = (server = "vanta", chats: McpSignInChat[] = [{ sessionId: "c1", projectName: "Nxsys", projectPath: "D:/nxsys" }]) => cards.create({
  kind: "failed", projectName: "Nxsys", projectPath: "D:/nxsys", sessionId: chats[0]!.sessionId, title: `${server} needs a sign-in`,
  payload: { mcpServer: server, mcpChats: chats },
});
const legacy = (sessionId: string, projectPath = "D:/nxsys") => cards.create({
  kind: "approval", projectName: "Nxsys", projectPath, sessionId, title: "Sign in to vanta",
  payload: { requestId: `mcp-sign-in:${projectPath}:vanta`, answerInPpm: "mcp_sign_in", mcpServer: "vanta", chat: { title: "Setup UK server", providerId: "claude" } },
});

beforeEach(() => {
  getDb().run("DELETE FROM assistant_cards");
});

describe("the notice's rules", () => {
  it("knows a notice and a legacy approval apart from other cards, and lets both be dismissed", () => {
    const n = notice();
    const old = legacy("c2");
    const report = cards.create({ kind: "failed", projectName: "Nxsys", projectPath: "D:/nxsys", sessionId: "m", title: "Stopped" });
    expect([n, old, report].map((c) => isMcpSignInCard(c))).toEqual([true, true, false]);
    expect(cardDismissable(old)).toBe(true);
    expect(cardDismissable(n)).toBe(true);
  });

  it("is outside the waiting counts", () => {
    notice();
    expect(cards.waiting().total).toBe(0);
    expect(cards.openCards()).toEqual([]);
  });

  it("stands for its own chat when made before chats were recorded", () => {
    const old = legacy("e876");
    expect(mcpSignInChats(old)).toEqual([{ sessionId: "e876", projectName: "Nxsys", title: "Setup UK server", providerId: "claude" }]);
  });

  it("names a server's tools the way the CLI does", () => {
    expect(mcpToolPrefixes("vanta")).toEqual(["mcp__vanta__"]);
    expect(mcpToolPrefixes("claude.ai Vanta")).toEqual(["mcp__claude_ai_Vanta__"]);
    expect(mcpServerOfTool("mcp__vanta__list_tests", ["linear", "vanta"])).toBe("vanta");
    expect(mcpServerOfTool("mcp__claude_ai_Vanta__search", ["claude.ai Vanta"])).toBe("claude.ai Vanta");
    expect(mcpServerOfTool("Bash", ["vanta"])).toBeNull();
    expect(mcpServerOfTool("mcp__vantage__x", ["vanta"])).toBeNull();
  });

  it("reads an unauthorized answer as a missing sign-in, and an ordinary error as nothing", () => {
    expect(looksLikeMcpAuthFailure("Error: HTTP 401 Unauthorized")).toBe(true);
    expect(looksLikeMcpAuthFailure("invalid_token: the access token expired")).toBe(true);
    expect(looksLikeMcpAuthFailure("Slack error: invalid_auth")).toBe(true);
    expect(looksLikeMcpAuthFailure("Request had invalid authentication credentials: UNAUTHENTICATED")).toBe(true);
    expect(looksLikeMcpAuthFailure("Error at line 401: unexpected token")).toBe(false);
    expect(looksLikeMcpAuthFailure("Test 'NX-12' not found")).toBe(false);
  });

  it("gives a chat the servers its open notices name, once each", () => {
    const a = notice("vanta", [{ sessionId: "c1", projectName: "Nxsys" }, { sessionId: "c2", projectName: "Personal" }]);
    notice("linear", [{ sessionId: "c3", projectName: "Nxsys" }]);
    const open = cards.openCards().concat(cards.list({ limit: 10 }).cards) as AssistantCard[];
    expect(mcpSignInCardsForChat(open, "c2")).toEqual([{ server: "vanta", cardId: a.id }]);
    expect(mcpSignInCardsForChat(open, "zz")).toEqual([]);
  });
});

describe("telling a chat's call was refused", () => {
  const none = { refused: [], suspect: [] };
  it("says nothing for a server that is only configured, however long it needs a sign-in", () => {
    const state: McpCallState = { mcpNeedsAuth: ["vanta"], mcpConnected: ["linear"] };
    expect(mcpBlockedServers(state, { type: "tool_use", tool: "Bash", toolUseId: "t1" })).toEqual(none);
    expect(mcpBlockedServers(state, { type: "tool_use", tool: "mcp__linear__list", toolUseId: "t2" })).toEqual(none);
    expect(mcpBlockedServers(state, { type: "tool_result", toolUseId: "t2", isError: false, output: "ok" })).toEqual(none);
  });

  it("tells a call to a server that needs a sign-in, once per chat", () => {
    const state: McpCallState = { mcpNeedsAuth: ["vanta"] };
    expect(mcpBlockedServers(state, { type: "tool_use", tool: "mcp__vanta__authenticate", toolUseId: "t1" })).toEqual({ refused: ["vanta"], suspect: [] });
    expect(mcpBlockedServers(state, { type: "tool_use", tool: "mcp__vanta__list", toolUseId: "t2" })).toEqual(none);
  });

  it("only suspects a connected server's unauthorized-looking error, once, for the CLI to confirm", () => {
    const state: McpCallState = { mcpConnected: ["vanta", "linear"] };
    mcpBlockedServers(state, { type: "tool_use", tool: "mcp__linear__get", toolUseId: "a" });
    expect(mcpBlockedServers(state, { type: "tool_result", toolUseId: "a", isError: true, output: "Issue not found" })).toEqual(none);
    mcpBlockedServers(state, { type: "tool_use", tool: "mcp__vanta__list", toolUseId: "b" });
    expect(mcpBlockedServers(state, { type: "tool_result", toolUseId: "b", isError: true, output: "401 Unauthorized" })).toEqual({ refused: [], suspect: ["vanta"] });
    mcpBlockedServers(state, { type: "tool_use", tool: "mcp__vanta__list", toolUseId: "c" });
    expect(mcpBlockedServers(state, { type: "tool_result", toolUseId: "c", isError: true, output: "401 Unauthorized" })).toEqual(none);
    expect(state.mcpCallsInFlight?.size).toBe(0);
    // Confirmed by the CLI: told once.
    expect(confirmMcpSignInRefusal(state, "vanta")).toEqual(["vanta"]);
    expect(confirmMcpSignInRefusal(state, "vanta")).toEqual([]);
  });

  it("never suspects PPM's own servers, whose errors can read like a lost sign-in", () => {
    const state: McpCallState = { mcpConnected: ["ppm-db"], mcpNeedsAuth: ["ppm-tabs"] };
    mcpBlockedServers(state, { type: "tool_use", tool: "mcp__ppm-db__db_query", toolUseId: "q" });
    expect(mcpBlockedServers(state, { type: "tool_result", toolUseId: "q", isError: true, output: "password authentication failed for user \"app\"" })).toEqual(none);
    expect(mcpBlockedServers(state, { type: "tool_use", tool: "mcp__ppm-tabs__open_file", toolUseId: "o" })).toEqual(none);
    expect(isPpmOwnMcpServer("ppm-db")).toBe(true);
    expect(isPpmOwnMcpServer("vanta")).toBe(false);
  });
});

describe("dismissing a notice", () => {
  it("closes it as the user's, saying the chats go on without the server", () => {
    const r = dismissCard(notice().id, deps);
    expect(r.ok).toBe(true);
    if (r.ok) {
      expect(r.card.status).toBe("dismissed");
      expect(r.card.answer).toMatchObject({ by: "user", note: "Skipped: the chats go on without vanta" });
    }
  });

  it("closes a legacy approval the same way", () => {
    const r = dismissCard(legacy("c9").id, deps);
    expect(r).toMatchObject({ ok: true });
  });

  it("still refuses an ordinary approval", () => {
    const a = cards.create({ kind: "approval", projectName: "Nxsys", projectPath: "D:/nxsys", sessionId: "c1", title: "Bash", payload: { requestId: "r1" } });
    expect(dismissCard(a.id, deps)).toMatchObject({ ok: false, status: 400 });
  });
});

describe("when PPM starts", () => {
  it("closes every sign-in card an older PPM filed as an approval, and nothing else", () => {
    const olds = [legacy("85a9", "D:/affiliate"), legacy("e876"), legacy("d7ea", "D:/personal")];
    const other = cards.create({ kind: "approval", projectName: "Nxsys", projectPath: "D:/nxsys", sessionId: "c1", title: "Bash", payload: { requestId: "r1" } });
    const n = notice();
    expect(closeLegacyMcpSignInCards(cards, () => 9)).toBe(3);
    for (const c of olds) expect(getCardRow(c.id)).toMatchObject({ status: "resolved", answer: { by: "ppm", note: LEGACY_SIGN_IN_CARD_NOTE } });
    expect(getCardRow(other.id)!.status).toBe("open");
    expect(getCardRow(n.id)!.status).toBe("open");
    expect(closeLegacyMcpSignInCards(cards, () => 9)).toBe(0);
  });
});

describe("the configuration sweep", () => {
  type States = Record<string, Array<{ name: string; status: string }> | "error">;
  function sweepDeps(rows: CardRow[], states: States, rowsNow?: CardRow[]) {
    const closed: Array<{ id: string; note: string }> = [];
    const kept: Array<{ id: string; chats: McpSignInChat[] }> = [];
    const asked: string[] = [];
    const d: McpSignInSweepDeps = {
      openSignInCards: () => rows,
      current: (id) => (rowsNow ?? rows).find((r) => r.id === id) ?? null,
      projectPathOf: (chat) => chat.projectPath ?? null,
      serversIn: async (path) => {
        asked.push(path);
        const s = states[path];
        if (!s || s === "error") throw new Error("no answer");
        return s;
      },
      close: (id, note) => { closed.push({ id, note }); },
      keepChats: (id, chats) => { kept.push({ id, chats }); },
    };
    return { d, closed, kept, asked };
  }
  const row = (id: string, chats: McpSignInChat[]) => ({ id, kind: "failed", status: "open", sessionId: chats[0]!.sessionId, payload: { mcpServer: "vanta", mcpChats: chats } }) as unknown as CardRow;
  const nx = { sessionId: "e876", projectName: "Nxsys", projectPath: "D:/nxsys" };
  const personal = { sessionId: "d7ea", projectName: "Personal", projectPath: "D:/personal" };
  const affiliate = { sessionId: "85a9", projectName: "affiliate-video", projectPath: "D:/affiliate" };

  it("closes a notice whose chats' projects no longer configure the server", async () => {
    const h = sweepDeps([row("a", [personal]), row("b", [affiliate])], { "D:/personal": [{ name: "linear", status: "connected" }], "D:/affiliate": [] });
    expect(await sweepMcpSignInCards(h.d)).toEqual({ closed: 2, trimmed: 0 });
    expect(h.closed).toEqual([{ id: "a", note: MCP_NOT_CONFIGURED_NOTE }, { id: "b", note: MCP_NOT_CONFIGURED_NOTE }]);
  });

  it("keeps a notice whose server still needs a sign-in, and drops only the chats that no longer have it", async () => {
    const h = sweepDeps([row("a", [nx, personal])], { "D:/nxsys": [{ name: "vanta", status: "needs-auth" }], "D:/personal": [] });
    expect(await sweepMcpSignInCards(h.d)).toEqual({ closed: 0, trimmed: 1 });
    expect(h.kept).toEqual([{ id: "a", chats: [nx] }]);
  });

  it("closes a notice whose server works again, signed in elsewhere", async () => {
    const h = sweepDeps([row("a", [nx])], { "D:/nxsys": [{ name: "vanta", status: "connected" }] });
    await sweepMcpSignInCards(h.d);
    expect(h.closed).toEqual([{ id: "a", note: mcpWorksAgainNote("vanta") }]);
  });

  it("keeps a chat that joined the notice while the projects were being asked", async () => {
    const h = sweepDeps([row("a", [personal])], { "D:/personal": [] }, [row("a", [personal, nx])]);
    expect(await sweepMcpSignInCards(h.d)).toEqual({ closed: 0, trimmed: 1 });
    expect(h.closed).toEqual([]);
    expect(h.kept).toEqual([{ id: "a", chats: [nx] }]);
  });

  it("asks no project while free memory is low, and closes nothing", async () => {
    const h = sweepDeps([row("a", [personal])], { "D:/personal": [] });
    h.d.memoryLow = async () => true;
    expect(await sweepMcpSignInCards(h.d)).toEqual({ closed: 0, trimmed: 0 });
    expect(h.asked).toEqual([]);
  });

  it("leaves a notice alone when its project cannot be asked, and asks each project once", async () => {
    const h = sweepDeps([row("a", [nx]), row("b", [nx])], { "D:/nxsys": "error" });
    expect(await sweepMcpSignInCards(h.d)).toEqual({ closed: 0, trimmed: 0 });
    expect(h.asked).toEqual(["D:/nxsys"]);
  });
});

describe("the chat's sign-in bar", () => {
  it("names a server a call was refused for even when the user hid it, ahead of the rest", () => {
    expect(mcpSignInBarServers(["linear", "vanta", "figma"], [{ server: "vanta" }], ["vanta", "figma"])).toEqual(["vanta", "linear"]);
    expect(mcpSignInBarServers(["vanta"], [], ["vanta"])).toEqual([]);
    expect(mcpSignInBarServers([], [{ server: "vanta" }], [])).toEqual(["vanta"]);
  });
});

describe("a sign-in finished in PPM", () => {
  it("makes a later refusal news again in every chat", async () => {
    const s: McpSignInSession = { providerId: "claude", phase: "idle", mcpSignInNoticed: new Set(["vanta", "linear"]) };
    await handleMcpAuthorized("vanta", {
      sessions: () => [["c1", s]], broadcast: () => {}, reconnect: async () => null, canDrop: () => false, dropIdle: () => {},
    });
    expect([...s.mcpSignInNoticed!]).toEqual(["linear"]);
  });
});
