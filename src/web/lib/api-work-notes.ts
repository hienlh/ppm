/** The notes the chats of one batch of work share (`/api/project/:name/work-notes`). */
import { api, projectUrl } from "@/lib/api-client";

export type WorkKind = "spec" | "task";

export interface WorkNote {
  id: number;
  kind: "announce" | "finding" | "progress" | "verdict" | "blocker";
  difficulty: "easy" | "hard" | null;
  item_ref: string | null;
  text: string;
  author_kind: "user" | "manager" | "chat";
  created_at: number;
}

const base = (projectName: string) => `${projectUrl(projectName)}/work-notes`;

/** Fired on `window` after the switch is saved, so a block already on screen appears or goes. */
export const WORK_NOTES_SWITCHED = "work-notes:switched";

export const workNotesApi = {
  // A signal keeps this read from being shared with one already in flight, which may predate the write it follows.
  list: (projectName: string, kind: WorkKind, ref: string) =>
    api.get<{ on: boolean; notes: WorkNote[] }>(`${base(projectName)}?work_kind=${kind}&work_ref=${encodeURIComponent(ref)}`,
      { signal: new AbortController().signal }),
  announce: (projectName: string, kind: WorkKind, ref: string, text: string) =>
    api.post(base(projectName), { work_kind: kind, work_ref: ref, text }),
  setOn: async (projectName: string, on: boolean) => {
    await api.put(`${base(projectName)}/switch`, { on });
    globalThis.window?.dispatchEvent(new Event(WORK_NOTES_SWITCHED));
  },
};
