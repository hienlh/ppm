/**
 * The MCP sign-in notice's rules, shared by the server and the browser: which card it is, which
 * chats it stands for, and which tool call says a chat was blocked for want of a sign-in.
 *
 * Signing in to an MCP server never waits on the user: they sign in when they need the server, from
 * Settings or the chat's sign-in bar. So the notice is no approval. It is a `failed` card (a tool
 * call failed), outside the waiting counts, never sent to the phone, dismissed with one press, and
 * made only when a chat actually called one of the server's tools and was refused for want of a
 * sign-in. One per server, however many chats ran into it.
 *
 * Cards made before this (an `approval` with `answerInPpm: "mcp_sign_in"`) are still recognised, so
 * they can be closed.
 */
import { DISMISSABLE_CARD_KINDS, type AssistantCard, type AssistantCardKind, type AssistantCardPayload, type McpSignInChat } from "./assistant-cards.ts";

type KindAndPayload = { kind: AssistantCardKind; payload: AssistantCardPayload };
type CardLike = KindAndPayload & { sessionId: string | null; projectName?: string | null };

/** The kind a sign-in notice is filed under: a call failed, and nothing waits on the user. */
export const MCP_SIGN_IN_NOTICE_KIND: AssistantCardKind = "failed";

/** A sign-in card made before notices: an approval counted as waiting, closed when PPM starts. */
export function isLegacyMcpSignInCard(card: KindAndPayload): boolean {
  return card.kind === "approval" && card.payload.answerInPpm === "mcp_sign_in";
}

/** Whether the card is about an MCP server that needs a sign-in (a notice, or a legacy card). */
export function isMcpSignInCard(card: KindAndPayload): boolean {
  if (isLegacyMcpSignInCard(card)) return true;
  return card.kind === MCP_SIGN_IN_NOTICE_KIND && typeof card.payload.mcpServer === "string" && card.payload.mcpServer.length > 0;
}

/** Whether the user may dismiss the card: a report, or an MCP sign-in card. */
export function cardDismissable(card: KindAndPayload): boolean {
  return DISMISSABLE_CARD_KINDS.includes(card.kind) || isMcpSignInCard(card);
}

/**
 * The chats a sign-in card stands for. A card made before `mcpChats` existed stands for its own
 * chat only, with the project it was filed under.
 */
export function mcpSignInChats(card: CardLike): McpSignInChat[] {
  if (card.payload.mcpChats?.length) return card.payload.mcpChats;
  if (!card.sessionId) return [];
  const chat = card.payload.chat;
  return [{
    sessionId: card.sessionId,
    // A stored row keeps the project's name in its payload; a card shown to a screen, beside it.
    projectName: card.projectName ?? (card.payload as { projectName?: string }).projectName ?? null,
    ...(chat ? { title: chat.title, providerId: chat.providerId } : {}),
  }];
}

/**
 * The prefixes the CLI gives a server's tools (`mcp__<server>__<tool>`). The name is normalised
 * the way the CLI does it: anything but letters, digits, `_` and `-` becomes `_`; a claude.ai
 * connector's name also has its runs of `_` collapsed and its ends trimmed, so both are tried.
 */
export function mcpToolPrefixes(server: string): string[] {
  const plain = server.replace(/[^a-zA-Z0-9_-]/g, "_");
  const collapsed = plain.replace(/_+/g, "_").replace(/^_|_$/g, "");
  return [...new Set([plain, collapsed])].filter(Boolean).map((n) => `mcp__${n}__`);
}

/** Which of `servers` the tool belongs to; null for a tool of none of them (or not an MCP tool). */
export function mcpServerOfTool(tool: unknown, servers: Iterable<string> | undefined): string | null {
  if (typeof tool !== "string" || !tool.startsWith("mcp__") || !servers) return null;
  for (const server of servers) {
    if (mcpToolPrefixes(server).some((p) => tool.startsWith(p))) return server;
  }
  return null;
}

/**
 * Whether an MCP tool's error reads like a lost sign-in: an expired or revoked token answers a call
 * with a 401 while the server still counts as connected. Words only — a database's "password
 * authentication failed" matches too — so a match is only a reason to ask the CLI
 * (`chat-mcp-blocked-calls.ts`), never a notice by itself.
 */
export function looksLikeMcpAuthFailure(text: unknown): boolean {
  if (typeof text !== "string") return false;
  return /\b401\b[^\n]{0,40}\b(?:unauthori|auth)|unauthori[sz]ed|unauthenticated|needs[- ]auth|not (?:signed in|authenticated)|not_authed|invalid_auth|authentication (?:required|failed)|invalid[_ ]token|bad credentials|token (?:has )?expired|re-?authenticate/i.test(text.slice(0, 4000));
}

/**
 * The servers a chat's sign-in bar names: first those a call of the chat was refused for (shown
 * even when the user hid them from the bar), then the rest reported as needing a sign-in and not hidden.
 */
export function mcpSignInBarServers(needsAuth: readonly string[], notices: ReadonlyArray<{ server: string }>, hidden: readonly string[]): string[] {
  const names: string[] = [];
  for (const n of notices) if (!names.includes(n.server)) names.push(n.server);
  for (const name of needsAuth) if (!hidden.includes(name) && !names.includes(name)) names.push(name);
  return names;
}

/** The servers whose open sign-in card stands for `sessionId`, each with that card's id. */
export function mcpSignInCardsForChat(cards: readonly AssistantCard[], sessionId: string | null | undefined): Array<{ server: string; cardId: string }> {
  if (!sessionId) return [];
  const found: Array<{ server: string; cardId: string }> = [];
  for (const card of cards) {
    if (card.status !== "open" || !isMcpSignInCard(card) || !card.payload.mcpServer) continue;
    if (!mcpSignInChats(card).some((c) => c.sessionId === sessionId)) continue;
    if (!found.some((f) => f.server === card.payload.mcpServer)) found.push({ server: card.payload.mcpServer, cardId: card.id });
  }
  return found;
}
