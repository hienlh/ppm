/** The notes the chats of one batch of work share (`/api/project/:name/work-notes`). */
import { api, projectUrl } from "@/lib/api-client";

export type WorkKind = "spec" | "task";

export interface WorkNote {
  id: number;
  kind: "announce" | "finding" | "progress" | "verdict" | "blocker";
  difficulty: "easy" | "hard" | null;
  item_ref: string | null;
  text: string;
  author_kind: "user" | "manager" | "chat" | "server";
  created_at: number;
}

const base = (projectName: string) => `${projectUrl(projectName)}/work-notes`;

export const workNotesApi = {
  list: (projectName: string, kind: WorkKind, ref: string) =>
    api.get<{ on: boolean; notes: WorkNote[] }>(`${base(projectName)}?work_kind=${kind}&work_ref=${encodeURIComponent(ref)}`),
  announce: (projectName: string, kind: WorkKind, ref: string, text: string) =>
    api.post(base(projectName), { work_kind: kind, work_ref: ref, text }),
  setOn: (projectName: string, on: boolean) => api.put(`${base(projectName)}/switch`, { on }),
};
