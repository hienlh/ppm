/**
 * The browser's door to `/api/journal`. A save that named an old revision comes back as a
 * `StaleJournalError` carrying the revision the page is at now: the editor keeps the user's text
 * and offers to load the newer page, it never retries blindly.
 */
import { api, ApiError } from "@/lib/api-client";
import type {
  JournalDayResponse, JournalDaysResponse, JournalHistoryItem, JournalPageDto, JournalRunResult, JournalSettings,
  JournalSettingsResponse,
} from "../../../shared/journal";

export class StaleJournalError extends Error {
  constructor(message: string, readonly revision: number | null) {
    super(message);
    this.name = "StaleJournalError";
  }
}

const q = (project: string) => `project=${encodeURIComponent(project)}`;

export const journalClient = {
  today: () => api.get<{ day: string }>("/api/journal/today"),

  days: (project: string, before?: string | null, limit = 120) =>
    api.get<JournalDaysResponse>(`/api/journal/days?${q(project)}&limit=${limit}${before ? `&before=${before}` : ""}`),

  day: (project: string, day: string) => api.get<JournalDayResponse>(`/api/journal/day/${day}?${q(project)}`),

  async save(project: string, day: string, body: string, revision: number): Promise<JournalPageDto> {
    try {
      return await api.put<JournalPageDto>(`/api/journal/day/${day}?${q(project)}`, { body, revision });
    } catch (e) {
      if (e instanceof ApiError && e.code === "stale") {
        const current = (e.body as { revision?: unknown } | null)?.revision;
        throw new StaleJournalError(e.message, typeof current === "number" ? current : null);
      }
      throw e;
    }
  },

  history: (project: string, day: string) =>
    api.get<{ items: JournalHistoryItem[] }>(`/api/journal/day/${day}/history?${q(project)}`).then((r) => r.items),

  undo: (id: number) => api.post<JournalPageDto>(`/api/journal/history/${id}/undo`),

  settings: () => api.get<JournalSettingsResponse>("/api/journal/settings"),

  saveSettings: (patch: Partial<JournalSettings>) => api.put<JournalSettingsResponse>("/api/journal/settings", patch),

  summarizeNow: (day?: string) => api.post<JournalRunResult>("/api/journal/summary", day ? { day } : {}),
};
