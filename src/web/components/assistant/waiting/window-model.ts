import type { AssistantCard } from "../../../../shared/assistant-cards";
import { isReportCard, isWaitingCard, orderWaitingCards } from "@/stores/assistant-open-cards-store";

export const WAITING_FILTERS = {
  decisions: "Needs decision", reports: "Unread reports", approvals: "Tool approvals",
  rules: "Rules changes", tasks: "Tasks waiting on you",
} as const;
export type WaitingKind = keyof typeof WAITING_FILTERS;
export interface WaitingTarget { project?: string | null; kind?: WaitingKind | null; card?: string | null }
export function waitingKind(value: unknown): WaitingKind | null {
  return typeof value === "string" && Object.hasOwn(WAITING_FILTERS, value) ? value as WaitingKind : null;
}
/** Decisions uses the same non-report set as ppm/305; the other kinds narrow that set. */
export function matchesWaitingKind(card: AssistantCard, kind: WaitingKind | null): boolean {
  switch (kind) {
    case "decisions": return !isReportCard(card);
    case "reports": return isReportCard(card);
    case "approvals": return card.kind === "approval" || card.kind === "question";
    case "rules": return card.kind === "rules_change";
    case "tasks": return !isReportCard(card) && Boolean(card.payload.aboutTask || card.payload.tasks?.length);
    default: return true;
  }
}
export function waitingView(cards: readonly AssistantCard[], project: string | null, kind: WaitingKind | null) {
  return orderWaitingCards(cards.filter(c => isWaitingCard(c) && (project === null || c.projectName === project) && matchesWaitingKind(c, kind)));
}
export function waitingLink(path: string, search: string): WaitingTarget | null {
  if (!/^\/waiting\/?$/.test(path)) return null;
  const params = new URLSearchParams(search);
  return { project: params.get("project") || null, kind: waitingKind(params.get("kind")), card: params.get("card") || null };
}
