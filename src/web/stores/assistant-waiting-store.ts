/**
 * How many PPM Assistant cards wait on the user, in all and per project: the red count on the rail
 * button, the dock chip, the drawer tile and each manager chip. Fetched once (`GET /waiting`) by
 * the first reader, then kept current by `assistant:waiting_changed` (re-dispatched as a window
 * event by `useGlobalEvents`) and refetched after a `/ws/global` reconnect. Nothing polls.
 */
import { useEffect } from "react";
import { create } from "zustand";
import { ASSISTANT_WAITING_EVENT, fetchAssistantWaiting } from "@/lib/assistant-cards-api";
import type { AssistantWaiting } from "../../shared/assistant-cards";

interface WaitingState extends AssistantWaiting {
  loaded: boolean;
}

export const useAssistantWaitingStore = create<WaitingState>(() => ({ total: 0, byProject: {}, loaded: false }));

/** Counts from an event's detail or an answer, or null when they are not counts. */
export function parseWaiting(raw: unknown): AssistantWaiting | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as { total?: unknown; byProject?: unknown };
  if (typeof r.total !== "number" || !Number.isFinite(r.total)) return null;
  const byProject: Record<string, number> = {};
  if (r.byProject && typeof r.byProject === "object") {
    for (const [k, v] of Object.entries(r.byProject as Record<string, unknown>)) if (typeof v === "number") byProject[k] = v;
  }
  const split = raw as { decisions?: unknown; reports?: unknown; replies?: unknown };
  const out: AssistantWaiting = { total: Math.max(0, r.total), byProject };
  const projects = (raw as AssistantWaiting).byProjectSplit;
  if (projects && typeof projects === "object") {
    out.byProjectSplit = {};
    for (const [name, counts] of Object.entries(projects)) {
      if (counts && Number.isFinite(counts.decisions) && Number.isFinite(counts.reports)) {
        out.byProjectSplit[name] = { decisions: Math.max(0, counts.decisions), reports: Math.max(0, counts.reports), ...(typeof counts.replies === "number" ? { replies: Math.max(0, counts.replies) } : {}) };
      }
    }
  }
  if (typeof split.decisions === "number" && typeof split.reports === "number") {
    out.decisions = Math.max(0, split.decisions);
    out.reports = Math.max(0, split.reports);
  }
  if (typeof split.replies === "number") out.replies = Math.max(0, split.replies);
  return out;
}

let started = false;
/** Counts every event, so a fetch that started before one cannot overwrite it. */
let changes = 0;

async function refresh(): Promise<void> {
  const asked = changes;
  try {
    const counts = parseWaiting(await fetchAssistantWaiting());
    if (counts && asked === changes) useAssistantWaitingStore.setState({ ...counts, replies: counts.replies ?? 0, loaded: true });
  } catch {
    // A server without the Assistant, or a transient failure: the counts stay as they were.
  }
}

/** Starts following the counts; a no-op after the first call. */
export function ensureAssistantWaiting(): void {
  if (started || typeof window === "undefined") return;
  started = true;
  window.addEventListener(ASSISTANT_WAITING_EVENT, (event) => {
    const counts = parseWaiting((event as CustomEvent).detail);
    if (!counts) return;
    changes += 1;
    useAssistantWaitingStore.setState({ ...counts, replies: counts.replies ?? 0, loaded: true });
  });
  void refresh();
}

/** After a `/ws/global` reconnect: a change announced while the socket was down never arrived. */
export function resyncAssistantWaiting(): void {
  if (started) void refresh();
}

/** The total waiting count, following it from the first mount where `enabled`. */
export function useAssistantWaitingTotal(enabled = true): number {
  useEffect(() => { if (enabled) ensureAssistantWaiting(); }, [enabled]);
  return useAssistantWaitingStore((s) => s.total);
}

/**
 * How the waiting cards split, in words: "3 to decide · 28 reports". Reports a manager filed wait
 * too until the user dismisses them, but they ask nothing, so they are never added into one number
 * with the decisions. `null` when there is no report (one count then says it all).
 */
export function waitingSplitText(decisions: number, reports: number, separator = " · "): string | null {
  if (reports <= 0) return null;
  const reportWords = `${reports} report${reports === 1 ? "" : "s"}`;
  return decisions > 0 ? `${decisions} to decide${separator}${reportWords}` : reportWords;
}

/** The waiting counts in words for a label: the split, or "N waiting" from a server that sends none. */
export function useAssistantWaitingWords(): string | null {
  useEffect(() => ensureAssistantWaiting(), []);
  const { total, decisions, reports, replies = 0 } = useAssistantWaitingStore();
  if (!total) return null;
  const base = (decisions !== undefined && reports !== undefined ? waitingSplitText(decisions, reports) : null) ?? (decisions ? `${decisions} to decide` : null);
  return replies ? [base, `${replies} waiting for result`].filter(Boolean).join(" \u00b7 ") : (decisions !== undefined && reports !== undefined ? waitingSplitText(decisions, reports) : null) ?? `${total} waiting`;
}

/** Waiting cards per project name. */
export function useAssistantWaitingByProject(): Record<string, number> {
  useEffect(() => ensureAssistantWaiting(), []);
  return useAssistantWaitingStore((s) => s.byProject);
}

/** All count surfaces read the same server snapshot; cards are used only for navigation. */
export function waitingParts(counts: AssistantWaiting, project?: string | null) {
  if (project != null) return counts.byProjectSplit?.[project] ?? { decisions: counts.byProject[project] ?? 0, reports: 0 };
  return { decisions: counts.decisions ?? counts.total, reports: counts.reports ?? 0, ...(counts.replies ? { replies: counts.replies } : {}) };
}

export function useAssistantWaitingParts(project?: string | null) {
  useEffect(() => ensureAssistantWaiting(), []);
  return waitingParts(useAssistantWaitingStore(), project);
}
