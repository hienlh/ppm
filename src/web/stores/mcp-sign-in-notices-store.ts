/**
 * The open MCP sign-in notices, for the chats' sign-in bars: a chat whose call to a server was
 * refused for want of a sign-in shows that server in its bar even when the user hid it there, so
 * the notice and the chat always agree.
 *
 * Fetched once by the first chat that reads it, kept current by `assistant:card` (a notice that is
 * dismissed, resolved or signed in to leaves; a new one joins) and refetched after a `/ws/global`
 * reconnect. Nothing polls.
 */
import { useEffect } from "react";
import { create } from "zustand";
import { ASSISTANT_CARD_EVENT, cardFromEvent, fetchMcpSignInNotices } from "@/lib/assistant-cards-api";
import type { AssistantCard } from "../../shared/assistant-cards";
import { isMcpSignInCard, mcpSignInCardsForChat } from "../../shared/mcp-sign-in-card";

interface NoticesState {
  cards: AssistantCard[];
}

export const useMcpSignInNoticesStore = create<NoticesState>(() => ({ cards: [] }));

/** `cards` after `card` changed: kept while it is an open sign-in notice, dropped once it is not. */
export function applyMcpSignInNotice(cards: readonly AssistantCard[], card: AssistantCard): AssistantCard[] {
  const rest = cards.filter((c) => c.id !== card.id);
  return card.status === "open" && isMcpSignInCard(card) ? [...rest, card] : rest;
}

let started = false;
let changes = 0;

async function refresh(): Promise<void> {
  const asked = changes;
  try {
    const { cards } = await fetchMcpSignInNotices();
    if (asked !== changes) { void refresh(); return; }
    if (Array.isArray(cards)) useMcpSignInNoticesStore.setState({ cards: cards.filter((c) => c.status === "open" && isMcpSignInCard(c)) });
  } catch {
    // A server without the Assistant: no notices, and the bar shows what the chat reports.
  }
}

function ensureNotices(): void {
  if (started || typeof window === "undefined") return;
  started = true;
  window.addEventListener(ASSISTANT_CARD_EVENT, (event) => {
    const card = cardFromEvent((event as CustomEvent).detail);
    if (!card) return;
    changes += 1;
    useMcpSignInNoticesStore.setState((s) => ({ cards: applyMcpSignInNotice(s.cards, card) }));
  });
  void refresh();
}

/** After a `/ws/global` reconnect: a notice announced while the socket was down never arrived. */
export function resyncMcpSignInNotices(): void {
  if (started) void refresh();
}

/** A card an action brought back (a dismissal): taken in at once. */
export function applyMcpSignInNoticeResult(card: AssistantCard): void {
  useMcpSignInNoticesStore.setState((s) => ({ cards: applyMcpSignInNotice(s.cards, card) }));
}

const NONE: Array<{ server: string; cardId: string }> = [];

/** The servers this chat has an open sign-in notice for, each with the notice's id. */
export function useMcpSignInNoticesFor(sessionId: string | null | undefined): Array<{ server: string; cardId: string }> {
  useEffect(() => { if (sessionId) ensureNotices(); }, [sessionId]);
  const cards = useMcpSignInNoticesStore((s) => s.cards);
  if (!sessionId || cards.length === 0) return NONE;
  return mcpSignInCardsForChat(cards, sessionId);
}
