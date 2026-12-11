import { createLogger } from "../logger.ts";
import type { ChatLifecycleEvents } from "../chat-control/chat-lifecycle.ts";
import type { LiveApprovalCard } from "../chat-control/chat-control.ts";
import { decidingInput } from "../chat-control/approval-deciding-input.ts";
import { normalizeClaudeQuestions } from "../../shared/approval-questions.ts";
import type { AssistantCardPayload, McpSignInChat } from "../../shared/assistant-cards.ts";
import { MCP_SIGN_IN_NOTICE_KIND, mcpSignInChats } from "../../shared/mcp-sign-in-card.ts";
import { cleanCardTitle } from "./card-text-cleaning.ts";
import type { AssistantCards, NewCard } from "./assistant-cards.service.ts";
import type { CardRow } from "./assistant-cards-db.ts";

/**
 * The cards a chat waits on, as the PPM Assistant mirrors them (`manager-signals.ts` listens and
 * calls these): one built the same way whether the card is in front of the chat or queued behind
 * another, a queued one moved to the front, one left unanswered too long — and, waiting on nobody,
 * the notice that a chat's call to an MCP server was refused for want of a sign-in.
 *
 * A Design chat's card is a link only: answered in its design's tab, never off it.
 */

/** Where a chat's waiting card goes: its manager's card, or the chat's own (see `ownerOf`). */
export interface CardOwner {
  projectName: string;
  projectPath: string;
  sessionId: string;
  chat?: { title: string; providerId: string };
  design?: { slug: string };
}

export interface WaitingCardDeps {
  cards: Pick<AssistantCards, "create" | "patchPayload">;
  openRequestCard(requestId: string): CardRow | null;
  /** The open sign-in notice of an MCP server; none when left out. */
  openMcpSignInCard?(server: string): CardRow | null;
  /** Takes vault values out of what the card stores; unchanged when left out. */
  scrub?<T>(value: T, sessionId: string): T;
}

const log = createLogger("assistant-cards");

export const DESIGN_REASON = "Answer it in the design in PPM: a Design chat is answered where its canvas is.";
/** What a sign-in notice says under its title. */
export const MCP_SIGN_IN_NOTICE_BODY = "A chat called one of its tools and was refused: the server is not signed in. Sign in from Settings or the chat's sign-in bar when you need it; until then the chat goes on without it.";

/** The card mirroring `card` of the chat, ready to be stored. */
export function mirrorCardInput(
  owner: CardOwner, card: LiveApprovalCard, sourceSessionId: string, deps: Pick<WaitingCardDeps, "scrub">,
  extra: Partial<AssistantCardPayload> = {},
): NewCard {
  const scrub = <T>(v: T): T => (deps.scrub ? deps.scrub(v, sourceSessionId) : v);
  const deciding = scrub(decidingInput(card));
  const question = card.isQuestion;
  const questions = scrub(question ? (card.questions ?? normalizeClaudeQuestions(card.input)) : []);
  const first = questions[0]?.question;
  return {
    kind: question ? "question" : "approval",
    projectName: owner.projectName, projectPath: owner.projectPath, sessionId: owner.sessionId,
    title: question ? cleanCardTitle(first, "Question") : cleanCardTitle(deciding.title, "Approval"),
    payload: {
      requestId: card.requestId,
      ...(question ? { questions } : { deciding }),
      ...(owner.chat ? { chat: owner.chat } : {}),
      ...(owner.design ? { answerInPpm: "design" as const, design: owner.design } : {}),
      ...(card.expiresAt ? { expiresAt: card.expiresAt } : {}),
      ...(!question && card.remember ? { remember: card.remember } : {}),
      ...extra,
    },
  };
}

/** A card waits behind another of its chat: mirrored now, with nothing to press until it is in front. */
export function mirrorQueuedCard(owner: CardOwner | null, p: ChatLifecycleEvents["approval_queued"], deps: WaitingCardDeps): void {
  if (!owner || deps.openRequestCard(p.card.requestId)) return;
  deps.cards.create(mirrorCardInput(owner, p.card, p.sessionId, deps, { queued: true }));
}

/**
 * A card reached the front of its chat. One mirrored while it was queued is now answerable (its
 * buttons appear and Telegram sends it); true when such a card was found, so no second is made.
 */
export function promoteQueuedCard(p: ChatLifecycleEvents["approval_shown"], deps: WaitingCardDeps): boolean {
  const row = deps.openRequestCard(p.card.requestId);
  if (!row) return false;
  if (row.payload.queued) deps.cards.patchPayload(row.id, { queued: undefined }, "shown");
  return true;
}

/**
 * A card unanswered past `APPROVAL_OVERDUE_MS`, and again at each later reminder: its mirror says
 * since when, and rings once more each time. A round already told is not told twice.
 */
export function markOverdueCard(p: ChatLifecycleEvents["approval_overdue"], deps: WaitingCardDeps): void {
  const row = deps.openRequestCard(p.requestId);
  const round = p.round ?? 0;
  if (!row || (row.payload.waitingSince && round <= (row.payload.overdueRound ?? 0))) return;
  deps.cards.patchPayload(row.id, { waitingSince: p.shownAt, overdueRound: round, ...(p.scheduled ? { scheduledTurn: true } : {}) }, "overdue");
}

/**
 * A chat called a tool of an MCP server and was refused for want of a sign-in (`chat.ts` says so
 * only then): a notice, one per server whichever project. A chat running into a server that already
 * has an open notice is added to that notice's chats. The notice waits on nobody: the user signs in
 * when they need the server, or dismisses it.
 */
export function raiseMcpSignInCards(owner: CardOwner | null, p: ChatLifecycleEvents["mcp_sign_in_needed"], deps: WaitingCardDeps): void {
  if (!owner) return;
  const chat: McpSignInChat = {
    sessionId: owner.sessionId, projectName: owner.projectName, projectPath: owner.projectPath,
    ...(owner.chat ? { title: owner.chat.title, providerId: owner.chat.providerId } : {}),
  };
  for (const server of p.servers) {
    const open = deps.openMcpSignInCard?.(server) ?? null;
    if (open) {
      const chats = mcpSignInChats(open);
      if (!chats.some((c) => c.sessionId === chat.sessionId)) {
        deps.cards.patchPayload(open.id, { mcpChats: [...chats, chat] }, "changed");
        log.info(`session=${p.sessionId} a call to MCP server ${server} was refused for want of a sign-in; added to card ${open.id}`);
      }
      continue;
    }
    deps.cards.create({
      kind: MCP_SIGN_IN_NOTICE_KIND,
      projectName: owner.projectName, projectPath: owner.projectPath, sessionId: owner.sessionId,
      title: cleanCardTitle(`${server} needs a sign-in`, "MCP sign-in"),
      body: MCP_SIGN_IN_NOTICE_BODY,
      payload: {
        mcpServer: server,
        mcpChats: [chat],
        // PPM saw it itself: no manager wrote it, so the card carries no manager's provenance line.
        detected: true,
        ...(owner.chat ? { chat: owner.chat } : {}),
      },
    });
    log.info(`session=${p.sessionId} a call to MCP server ${server} was refused for want of a sign-in`);
  }
}
