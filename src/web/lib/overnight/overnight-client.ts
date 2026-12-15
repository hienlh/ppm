/**
 * Overnight mode (ppm/162): a project's settings, its nights and what waited for the morning.
 * Server: `ppm-server/src/overnight/mod.rs` (`/api/overnight/*`).
 */
import { api } from "@/lib/api-client";

export type OvernightAutonomy = "off" | "manager_decides" | "no_limits";

export interface ManagerEntry { value: string; reason: string }

export interface OvernightDangerous {
  off: string[];
  extraCommands: string[];
  extraPaths: string[];
  managerCommands: ManagerEntry[];
  managerPaths: ManagerEntry[];
}

export interface OvernightSettings {
  enabled: boolean;
  autonomy: OvernightAutonomy;
  planAt: string;
  cardAt: string;
  answerBy: string;
  startAt: string;
  wakeAt: string;
  maxItems: number;
  maxChildren: number;
  providers: string[];
  weeklyCap: number;
  morningReserve: number;
  fiveHourStop: number;
  dangerous: OvernightDangerous;
  /** Who last changed the level and when; written by the server. `by`: `user` (pressed Allow on the change's card),
   *  `request` (a request with no AI header: Settings, or a chat's own curl), `ai`. `via`: `ppm` or `telegram`. */
  levelSet?: { by: string; at: number; via?: string } | null;
}

export interface OvernightSettingsResponse {
  project: string;
  settings: OvernightSettings;
  badge: string;
  latestWake: string;
  categories: Array<{ key: string; label: string; on: boolean }>;
  /** An open card asking the user to allow No limits or a category switched off for this project. */
  pendingCard?: string | null;
  /** On a save that raised such a card instead of saving: the card. */
  pending?: { cardId: string };
}

/** Who set the level, as Settings says it: only a press on a card is "you". */
export function levelSetBy(set: { by: string; via?: string }): string {
  if (set.by === "user") return set.via === "telegram" ? "you (on Telegram)" : "you (on a card)";
  if (set.by === "ai") return "an AI chat";
  return "a request to Settings or the API";
}

export interface OvernightEvent { id: number; itemId: string | null; at: number; kind: string; detail: Record<string, unknown> }

export interface OvernightItem {
  id: string; slug: string; title: string; why: string; state: string; branch: string | null;
  sessionId: string | null; runs: number; result: Record<string, unknown> | null;
}

export interface OvernightNight {
  id: string; project: string; night: string; state: string; autonomy: OvernightAutonomy; badge: string;
  startsAt: number; wakeAt: number; endReason: string | null; items: OvernightItem[];
  waiting: OvernightEvent[]; outbound: OvernightEvent[];
}

const q = (project: string) => encodeURIComponent(project);

export const overnightClient = {
  settings: (project: string) => api.get<OvernightSettingsResponse>(`/api/overnight/projects/${q(project)}/settings`),
  /** `confirm`: the project's name as typed in the confirm dialog; the server needs it for No limits and for switching a
   *  dangerous category off, and then raises a card the user must press Allow on rather than saving (`pending`). */
  save: (project: string, settings: OvernightSettings, confirm?: string) =>
    api.put<OvernightSettingsResponse>(`/api/overnight/projects/${q(project)}/settings`, confirm ? { ...settings, confirm } : settings),
  nights: (project: string) => api.get<OvernightNight[]>(`/api/overnight/nights?project=${q(project)}`),
  stop: (id: string) => api.post<{ stopped: boolean }>(`/api/overnight/nights/${encodeURIComponent(id)}/stop`, {}),
  dismiss: (eventId: number) => api.post<{ dismissed: boolean }>(`/api/overnight/waiting/${eventId}/dismiss`, {}),
};

/** The level's badge colours: Off grey, Manager decides amber, No limits red (design §5.4). */
export const AUTONOMY_TONE: Record<OvernightAutonomy, string> = {
  off: "border-border bg-muted text-muted-foreground",
  manager_decides: "border-amber-500/50 bg-amber-500/10 text-amber-700 dark:text-amber-300",
  no_limits: "border-red-500/60 bg-red-500/10 text-red-700 dark:text-red-300",
};

export const AUTONOMY_LABEL: Record<OvernightAutonomy, string> = {
  off: "Off",
  manager_decides: "Manager decides",
  no_limits: "No limits",
};

/** What each dangerous category covers, in the Settings list (the default list: every one on). */
export const CATEGORY_HINT: Record<string, string> = {
  push: "git push, gh pr merge, and anything that sends commits to a remote",
  merge_shared: "Commits, merges, resets or rebases on any branch the night did not make (main, develop…)",
  deploy: "Deploy scripts, kubectl, helm, terraform apply, docker push, npm/cargo publish",
  migration: "Migration commands (prisma migrate, diesel, alembic, rails db:migrate, sqlx migrate…)",
  prod_data: "Database clients pointed at anything but localhost, and production URLs",
  data_delete: "rm and similar outside the night's worktree, dropping tables",
  secrets: ".env files, keys and credential stores, printenv",
  outbound: "Slack, email, Telegram, new issues or PRs, comments — anything another person reads",
  remote_shell: "ssh, scp, rsync to other machines",
  spend: "Paid APIs and purchases",
  custom: "The commands and paths you add below",
};
