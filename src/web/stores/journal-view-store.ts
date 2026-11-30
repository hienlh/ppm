/**
 * The Journal's view state on this device: which scope the sidebar shows (this project or every
 * project) and the day a caller asked a journal tab to show. A tab that is already open keeps its
 * metadata when it is opened again, so "open this day" goes through here: the tab takes the request
 * and clears it.
 */
import { create } from "zustand";
import { persist } from "zustand/middleware";

export type JournalScope = "project" | "all";

interface JournalViewState {
  scope: JournalScope;
  setScope(scope: JournalScope): void;
  /** Day asked for, by the tab's journal project (a project name or `all`). */
  requested: Record<string, string>;
  request(project: string, day: string): void;
  take(project: string): string | null;
}

export const useJournalViewStore = create<JournalViewState>()(persist((set, get) => ({
  scope: "project",
  setScope: (scope) => set({ scope }),
  requested: {},
  request: (project, day) => set((s) => ({ requested: { ...s.requested, [project]: day } })),
  take: (project) => {
    const day = get().requested[project] ?? null;
    if (day) set((s) => { const { [project]: _gone, ...rest } = s.requested; return { requested: rest }; });
    return day;
  },
}), { name: "ppm-journal-view", partialize: (s) => ({ scope: s.scope }) }));
