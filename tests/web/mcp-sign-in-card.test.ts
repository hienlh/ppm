/**
 * The MCP sign-in notice's shared rules (`src/shared/mcp-sign-in-card.ts`, ppm/259), as the browser uses them: which card
 * is a sign-in card, which chats it stands for, how a tool names its server, and what the chat's sign-in bar lists. The
 * server's half of TS `mcp-sign-in-notice.test.ts` is ported in Rust (`assistant/mcp_sign_in_card.rs`,
 * `chat/mcp_blocked_calls.rs`, `assistant/mcp_sign_in_sweep.rs`).
 */
import { describe, expect, it } from "bun:test";
import {
  cardDismissable, isMcpSignInCard, looksLikeMcpAuthFailure, mcpServerOfTool, mcpSignInBarServers, mcpSignInCardsForChat, mcpSignInChats, mcpToolPrefixes,
} from "../../src/shared/mcp-sign-in-card.ts";
import type { AssistantCard, AssistantCardPayload } from "../../src/shared/assistant-cards.ts";

const card = (id: string, kind: AssistantCard["kind"], payload: AssistantCardPayload, sessionId = "c1"): AssistantCard => ({
  id, kind, projectName: "Nxsys", sessionId, title: "t", body: "", payload, status: "open", answer: null, createdAt: 1,
} as unknown as AssistantCard);

describe("the notice's rules", () => {
  it("knows a notice and a legacy approval apart from other cards, and lets both be dismissed", () => {
    const n = card("n", "failed", { mcpServer: "vanta", mcpChats: [{ sessionId: "c1", projectName: "Nxsys" }] });
    const old = card("o", "approval", { requestId: "mcp-sign-in:D:/nxsys:vanta", answerInPpm: "mcp_sign_in", mcpServer: "vanta" });
    const report = card("r", "failed", {});
    const approval = card("a", "approval", { requestId: "r1" });
    expect([n, old, report, approval].map((c) => isMcpSignInCard(c))).toEqual([true, true, false, false]);
    expect([n, old, report, approval].map((c) => cardDismissable(c))).toEqual([true, true, true, false]);
  });

  it("stands for its own chat when made before chats were recorded", () => {
    const old = card("o", "approval", { answerInPpm: "mcp_sign_in", mcpServer: "vanta", chat: { title: "Setup UK server", providerId: "claude" } }, "e876");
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
    const a = card("a", "failed", { mcpServer: "vanta", mcpChats: [{ sessionId: "c1", projectName: "Nxsys" }, { sessionId: "c2", projectName: "Personal" }] });
    const b = card("b", "failed", { mcpServer: "linear", mcpChats: [{ sessionId: "c3", projectName: "Nxsys" }] }, "c3");
    const twice = card("t", "failed", { mcpServer: "vanta", mcpChats: [{ sessionId: "c2", projectName: "Personal" }] }, "c2");
    expect(mcpSignInCardsForChat([a, b, twice], "c2")).toEqual([{ server: "vanta", cardId: a.id }]);
    expect(mcpSignInCardsForChat([a, b], "zz")).toEqual([]);
    expect(mcpSignInCardsForChat([{ ...a, status: "dismissed" } as AssistantCard], "c1")).toEqual([]);
  });
});

describe("the chat's sign-in bar", () => {
  it("names a server a call was refused for even when the user hid it, ahead of the rest", () => {
    expect(mcpSignInBarServers(["linear", "vanta", "figma"], [{ server: "vanta" }], ["vanta", "figma"])).toEqual(["vanta", "linear"]);
    expect(mcpSignInBarServers(["vanta"], [], ["vanta"])).toEqual([]);
    expect(mcpSignInBarServers([], [{ server: "vanta" }], [])).toEqual(["vanta"]);
  });
});
