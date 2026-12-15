/**
 * Opening the Learning window (ppm/154): a floating window on a desktop, the `learning` tab on a
 * phone, one of either. A caller may name a project (a chat's "Runs" link); it is kept here, because the
 * window may not be mounted yet, and may be mounted more than once (a window layer re-mounts its body).
 */
import { isMobileDevice } from "@/hooks/use-is-mobile";
import { useWindowStore } from "@/components/floating-window/window-store";
import { cascadeSpawnRect } from "@/components/floating-window/window-geometry";
import { useTabStore } from "@/stores/tab-store";

export const LEARNING_PROJECT_EVENT = "ppm:learning-project";

const LEARNING_WINDOW_SIZE = { w: 860, h: 620 } as const;

let requestedProject: string | null = null;

/** The project the last caller asked for (null = every project); a window shows it when it mounts. */
export function learningProject(): string | null {
  return requestedProject;
}

export function openLearning(opts: { project?: string | null } = {}): void {
  if (opts.project !== undefined) requestedProject = opts.project;
  if (isMobileDevice()) {
    useTabStore.getState().openTab({ type: "learning", title: "Learning", projectId: null, closable: true });
  } else {
    const store = useWindowStore.getState();
    const existing = Object.values(store.windows).find((w) => w.kind === "learning");
    if (existing) store.focus(existing.id);
    else {
      const rect = cascadeSpawnRect(Object.values(store.windows).map((w) => w.rect), store.bounds, LEARNING_WINDOW_SIZE);
      store.open("learning", undefined, rect);
    }
  }
  if (opts.project !== undefined) window.dispatchEvent(new CustomEvent(LEARNING_PROJECT_EVENT));
}
