/**
 * The "PPM has new features" screen for this app open. What has been asked and answered is the
 * server's (install-wide, `/api/feature-intros`); this store only remembers what this page load
 * already did, so one open puts the screen off at most once, and a refetch after this device's own
 * answer or "Later" does not bring it back. Nothing here is persisted: a reload is a new app open.
 *
 * Every feature still open is on one screen, answered together (Save) or put off together (Later).
 * A new install never sees it: the server gives it every feature's recommended answer instead.
 */
import { create } from "zustand";
import { featureIntroById, type FeatureIntro, type FeatureIntroAnswers, type FeatureIntrosView, type FeatureUiPref } from "../../shared/feature-intros";
import { api } from "@/lib/api-client";
import { applySavedFeatureUiPref } from "@/stores/settings-store";
import { fetchFeatureIntros, postFeatureIntroAnswers, postFeatureIntroSkips } from "@/lib/onboarding/feature-intros-client";

interface FeatureIntrosState {
  view: FeatureIntrosView | null;
  /** The first load finished, with an answer or without one (the server was unreachable). */
  settled: boolean;
  /** Answered or put off on this device, or put off on another one, during this app open. */
  handled: string[];
  /** The screen was closed for the rest of this app open. */
  closed: boolean;
  /**
   * The switches the user moved on the screen and has not saved yet. Kept here rather than in the
   * screen, which unmounts whenever something else takes the panel for a moment (the command
   * palette, the tunnel question), and would come back with every switch at its recommendation.
   */
  draft: FeatureIntroAnswers;
  busy: boolean;
  error: string | null;
}

interface FeatureIntrosActions {
  load: () => Promise<void>;
  /** Moves one switch on the screen, before anything is saved. */
  setDraft: (id: string, answer: FeatureIntroAnswers[string]) => void;
  /** Saves the screen's switches. The screen closes once the server has them. */
  save: (answers: FeatureIntroAnswers) => Promise<void>;
  /** "Later", the X, Escape or swiping the sheet away: one skip for every feature still on the screen. */
  later: () => Promise<void>;
  /** Hides the screen for this app open without counting a skip: the user went to decide in Settings. */
  hide: () => void;
  /**
   * Another tab or device put these features off: treat them as handled here too, without a skip
   * of this device's own, so a sitting with several screens open counts as one "later".
   */
  skippedElsewhere: (ids: readonly string[]) => void;
  reset: () => void;
}

const initial: FeatureIntrosState = { view: null, settled: false, handled: [], closed: false, draft: {}, busy: false, error: null };
const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/**
 * A feature that is an editor setting (`uiPref`) shows its decided answer at once, as the server
 * saved it: the settings store read `ui_prefs` when the page loaded, before the answer existed.
 */
export function showDecidedUiPref(id: string, answer: unknown): void {
  const pref = featureIntroById(id)?.uiPref;
  if (pref && (answer === "on" || answer === "off")) applySavedFeatureUiPref(pref, answer === "on");
}

/**
 * Another device saved its new-features screen: that event names the features but not their
 * answers, so a feature that is an editor setting (`uiPref`) reads its saved value back.
 */
export async function reloadDecidedUiPrefs(ids: readonly unknown[]): Promise<void> {
  const prefs = ids
    .map((id) => (typeof id === "string" ? featureIntroById(id)?.uiPref : undefined))
    .filter((pref): pref is FeatureUiPref => !!pref);
  if (prefs.length === 0) return;
  try {
    const saved = await api.get<Record<string, unknown>>("/api/settings/ui-prefs");
    for (const pref of prefs) {
      const value = saved?.[pref];
      if (typeof value === "boolean") applySavedFeatureUiPref(pref, value);
    }
  } catch (e) {
    console.warn(`Could not read the decided editor settings: ${errorText(e)}`);
  }
}

/** Bumped by every load; only the newest one's answer is kept, whichever order they finish in. */
let loadSeq = 0;

/** The features the screen shows: still open on the server and not yet handled here. */
export function remainingFeatureIntros(state: Pick<FeatureIntrosState, "view" | "handled">): FeatureIntro[] {
  return (state.view?.pending ?? []).filter((intro) => !state.handled.includes(intro.id));
}

export const useFeatureIntrosStore = create<FeatureIntrosState & FeatureIntrosActions>((set, get) => {
  const markHandled = (ids: readonly string[]) =>
    set((s) => ({ handled: [...s.handled, ...ids.filter((id) => !s.handled.includes(id))] }));

  return {
    ...initial,
    load: async () => {
      const seq = ++loadSeq;
      try {
        const view = await fetchFeatureIntros();
        // A slower, older request must not bring back a feature a newer one says is answered.
        if (seq !== loadSeq) return;
        set(view ? { view, settled: true } : { settled: true });
      } catch (e) {
        // Asking about new features is never worth an error in the user's way; the next open asks.
        if (seq === loadSeq) set({ settled: true });
        console.warn(`Could not load the new-feature introductions: ${errorText(e)}`);
      }
    },
    setDraft: (id, answer) => set((s) => ({ draft: { ...s.draft, [id]: answer } })),
    save: async (answers) => {
      set({ busy: true, error: null });
      try {
        const result = await postFeatureIntroAnswers(answers);
        // The states answered are the decisions that stand, which a late answer does not change.
        const states = (result as { states?: Record<string, { answer?: unknown } | undefined> } | null)?.states;
        for (const id of Object.keys(answers)) showDecidedUiPref(id, states?.[id]?.answer);
        markHandled(Object.keys(answers));
        set({ busy: false, closed: true, draft: {} });
      } catch (e) {
        set({ busy: false, error: `Could not save your choices: ${errorText(e)}` });
      }
    },
    later: async () => {
      const open = remainingFeatureIntros(get()).map((intro) => intro.id);
      set({ closed: true, error: null, draft: {} });
      markHandled(open);
      if (open.length === 0) return;
      try { await postFeatureIntroSkips(open); }
      catch (e) { console.warn(`Could not record "Later" for the new features: ${errorText(e)}`); }
    },
    hide: () => set({ closed: true, error: null }),
    skippedElsewhere: (ids) => markHandled(ids),
    reset: () => { loadSeq++; set(initial); },
  };
});
