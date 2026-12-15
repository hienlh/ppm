/** The Learning calls (ppm/154 phase B): the lessons, a person's presses on them, and "Learn from this turn". */
import { api } from "@/lib/api-client";
import { toast } from "sonner";
import type { LearnItem, LearnItemsView, LessonRoom, LessonTarget } from "../../shared/learn-items";
import type { LedgerEntry } from "../../shared/learn-ledger";

const item = (id: string, action: string) => `/api/learn/items/${encodeURIComponent(id)}/${action}`;

export function fetchLearnItems(project: string | null, status?: string[]): Promise<LearnItemsView> {
  const q = new URLSearchParams();
  if (project) q.set("project", project);
  if (status?.length) q.set("status", status.join(","));
  return api.get<LearnItemsView>(`/api/learn/items?${q}`);
}

/** `retire`: the lesson in force to take out when the place is full (phase C's consolidation). */
export const saveLesson = (id: string, target: LessonTarget, lesson?: string, retire?: string) =>
  api.post<LearnItem>(item(id, "save"), { target, ...(lesson === undefined ? {} : { lesson }), ...(retire ? { retire } : {}) });
export const rejectLesson = (id: string) => api.post<LearnItem>(item(id, "reject"), {});
export const retireLesson = (id: string) => api.post<LearnItem>(item(id, "retire"), {});
export const restoreLesson = (id: string) => api.post<LearnItem>(item(id, "restore"), {});
export const lockLesson = (id: string, locked: boolean) => api.post<LearnItem>(item(id, "lock"), { locked });
/** A retire card's Keep: nothing changes, the card is answered. */
export const keepLesson = (id: string) => api.post<LearnItem>(item(id, "keep"), {});
export const fetchLessonRoom = (id: string, target: LessonTarget) =>
  api.get<LessonRoom>(`/api/learn/room?item=${encodeURIComponent(id)}&target=${target}`);
/** The ledger (phase D5): every change to what PPM learned, newest first, and Undo on one. */
export function fetchLedger(project: string | null): Promise<{ entries: LedgerEntry[] }> {
  const q = new URLSearchParams();
  if (project) q.set("project", project);
  return api.get<{ entries: LedgerEntry[] }>("/api/learn/ledger?" + q.toString());
}
export const undoChange = (id: number) => api.post<{ item: LearnItem }>("/api/learn/ledger/" + id + "/undo", {});
/** Lessons in force nobody used for 30 days, offered for archive (empty when the offers are off). */
export function fetchUnused(project: string | null): Promise<{ items: LearnItem[] }> {
  const q = new URLSearchParams();
  if (project) q.set("project", project);
  return api.get<{ items: LearnItem[] }>("/api/learn/unused?" + q.toString());
}
/** The "Lessons today" card's buttons (phase D3), and the line under a chat. */
export const dailySaveAll = () => api.post<{ said: string }>("/api/learn/daily/save-all", {});
export const dailyReviewEach = () => api.post<{ said: string }>("/api/learn/daily/review-each", {});
export const fetchSessionLessons = (sessionId: string) =>
  api.get<import("../../shared/learn-items").SessionLessons>("/api/learn/sessions/" + encodeURIComponent(sessionId) + "/lessons");
export const archiveLesson = (id: string) => api.post<LearnItem>(item(id, "archive"), {});
/** Measure every lesson now instead of at the daily run (SQL only, no tokens). */
export const measureEffects = () => api.post<{ measured: number; retireCards: number }>("/api/learn/effects/run", {});

export type LearnTurnVerdict = "lesson" | "no_entry" | "duplicate" | "failed" | "budget" | "assistant" | "no_turn" | "off" | "recent" | "backoff";

export const learnFromTurn = (sessionId: string) =>
  api.post<{ verdict: LearnTurnVerdict; item?: LearnItem; message?: string }>("/api/learn/turn", { sessionId });

/** What "Learn from this turn" says afterwards. */
export function learnTurnText(verdict: LearnTurnVerdict, message?: string): string {
  switch (verdict) {
    case "lesson": return "PPM proposed a lesson: see the card.";
    case "no_entry": return "Nothing worth keeping in that turn.";
    case "duplicate": return "PPM already proposed that lesson in this project.";
    case "budget": return "Today's learning budget is spent. Raise it in Learning.";
    case "assistant": return "PPM does not learn from the PPM Assistant's own chats.";
    case "no_turn": return "That turn is no longer in PPM's trace.";
    case "failed": return `The review failed${message ? `: ${message}` : "."}`;
    default: return "Not reviewed.";
  }
}

const CONFIRMED_KEY = "ppm.learn.turnConfirmedDay";

function today(): string {
  return new Date().toDateString();
}

/** Runs the review and says how it went. */
export function runLearnFromTurn(sessionId: string): Promise<void> {
  const t = toast.loading("Reviewing the turn…");
  return learnFromTurn(sessionId).then(
    (r) => {
      if (r.verdict === "lesson") toast.success(learnTurnText(r.verdict), { id: t });
      else toast.info(learnTurnText(r.verdict, r.message), { id: t });
    },
    (e: unknown) => { toast.error(e instanceof Error ? e.message : "Could not review the turn.", { id: t }); },
  );
}

/**
 * The menu's Learn from this turn: it spends one call, so the first time each day it says so and
 * waits for a press; later the same day it runs at once.
 */
export function askLearnFromTurn(sessionId: string): void {
  let confirmed = false;
  try { confirmed = localStorage.getItem(CONFIRMED_KEY) === today(); } catch { /* private mode: ask */ }
  if (confirmed) {
    void runLearnFromTurn(sessionId);
    return;
  }
  toast("This uses one Claude Haiku call on your account (about 2 cents).", {
    duration: 15_000,
    action: {
      label: "Learn",
      onClick: () => {
        try { localStorage.setItem(CONFIRMED_KEY, today()); } catch { /* fine */ }
        void runLearnFromTurn(sessionId);
      },
    },
  });
}
