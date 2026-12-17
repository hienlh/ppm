/**
 * What the one Assistant entry (the status-bar pill on a desktop, the pill at the right end of the
 * bottom nav on a phone) says: one total, one dot, and the breakdown behind them. Pure, so the
 * rules are tested without a browser. The numbers are the ones the other waiting surfaces read
 * (`waitingParts` in `stores/assistant-waiting-store.ts`); nothing here counts anything new.
 *
 * The dot is the most urgent thing inside:
 *  - red: an open urgent card waits;
 *  - amber: a decision or question waits on the user;
 *  - none: only reports and replies, which ask nothing.
 */
import type { AssistantCard, AssistantWaiting } from "../../shared/assistant-cards";
import { waitingParts } from "@/stores/assistant-waiting-store";

export type AssistantDotLevel = "red" | "amber" | "none";

export interface AssistantEntrySummary {
  /** Everything "Waiting on you" lists: decisions, replies and unread reports. */
  total: number;
  /** "Needs decision". */
  decisions: number;
  /** "Waiting for result". */
  replies: number;
  /** "Unread reports". */
  reports: number;
  /** How many of the decisions are urgent. */
  urgent: number;
  level: AssistantDotLevel;
  /** A card arrived since the Waiting window was last opened; only ever true while something waits. */
  unseen: boolean;
}

/** The total as the pill draws it: never wider than "99+"; the popover shows the exact figure. */
export function assistantTotalText(total: number): string {
  return total > 99 ? "99+" : String(Math.max(0, Math.trunc(total)));
}

/** red = an urgent card, amber = a decision waits, none = only reports and replies. */
export function assistantDotLevel(urgent: number, decisions: number): AssistantDotLevel {
  if (urgent > 0) return "red";
  return decisions > 0 ? "amber" : "none";
}

/** Open urgent cards: the same test the status pill and the hidden-panel strip used. */
export function countUrgentCards(cards: readonly AssistantCard[] | null | undefined): number {
  return cards?.filter((card) => card.kind === "urgent" && card.status === "open").length ?? 0;
}

export function summarizeAssistantEntry(
  waiting: AssistantWaiting,
  cards: readonly AssistantCard[] | null | undefined,
  unseen: boolean,
): AssistantEntrySummary {
  const parts = waitingParts(waiting);
  const decisions = Math.max(0, parts.decisions);
  const reports = Math.max(0, parts.reports);
  const replies = Math.max(0, parts.replies ?? 0);
  const total = Math.max(0, waiting.total);
  // A card list that has not caught up with the counts (or the other way round) must not paint a
  // dot on an empty pill, nor claim more urgent decisions than there are decisions.
  const urgent = total === 0 ? 0 : Math.min(countUrgentCards(cards), decisions);
  return {
    total, decisions, replies, reports, urgent,
    level: total === 0 ? "none" : assistantDotLevel(urgent, decisions),
    unseen: unseen && total > 0,
  };
}

/** "3 to decide · 4 reports · 2 waiting for result": the counts in words, for a label. */
export function assistantEntryWords(summary: AssistantEntrySummary): string {
  const parts: string[] = [];
  if (summary.decisions > 0) parts.push(`${summary.decisions} to decide`);
  if (summary.replies > 0) parts.push(`${summary.replies} waiting for result`);
  if (summary.reports > 0) parts.push(`${summary.reports} report${summary.reports === 1 ? "" : "s"}`);
  return parts.join(" · ");
}

/** The pill's accessible name and tooltip: "PPM Assistant · 3 to decide · 4 reports (Ctrl+J)". */
export function assistantEntryLabel(summary: AssistantEntrySummary, shortcut?: string | null): string {
  const words = assistantEntryWords(summary);
  const urgent = summary.urgent > 0 ? ` · ${summary.urgent} urgent` : "";
  return `PPM Assistant${words ? ` · ${words}${urgent}` : ""}${shortcut ? ` (${shortcut})` : ""}`;
}
