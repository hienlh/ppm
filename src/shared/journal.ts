/**
 * PPM Journal: one Markdown page per project per day, plus one All-projects page per day, kept in
 * `ppm.db` (`src/services/journal/`). Chats append lines through `journal_append`, a daily job
 * writes each page's summary, and the user reads and edits every page in the Journal tab.
 *
 * Shared so the server, the tool cards and the tab agree on names, sections and shapes.
 */

/** The reserved key of the All-projects page (never a project key: those are folder paths). */
export const JOURNAL_ALL_KEY = "__all__";
/** What `?project=` names the All-projects view by. */
export const JOURNAL_ALL_PROJECTS = "all";

export const JOURNAL_APPEND_TOOL = "journal_append";
export const JOURNAL_READ_TOOL = "journal_read";
/** Writes one named section of a day's page (a manager chat's suggestions, a weekly review). */
export const JOURNAL_WRITE_SECTION_TOOL = "journal_write_section";
/** Facts about a project's chats and tasks over a day or a range, from what PPM already stores. */
export const WORK_STATS_TOOL = "work_stats";
export const JOURNAL_TOOLS = [JOURNAL_APPEND_TOOL, JOURNAL_READ_TOOL, JOURNAL_WRITE_SECTION_TOOL, WORK_STATS_TOOL] as const;
export type JournalTool = (typeof JOURNAL_TOOLS)[number];
export const isJournalTool = (name: string): name is JournalTool => (JOURNAL_TOOLS as readonly string[]).includes(name);

/** The section the daily job writes and replaces. */
export const JOURNAL_SUMMARY_HEADING = "## Summary";
/** The section chats append to, one timestamped bullet per line. */
export const JOURNAL_LOG_HEADING = "## Log";

/** The section a manager chat's work suggestions go under (the morning digest points at it). */
export const JOURNAL_SUGGESTIONS_SECTION = "Suggestions";
/** Section names `journal_write_section` may not take: PPM's own two. */
export const JOURNAL_RESERVED_SECTIONS = ["Summary", "Log"] as const;
/** A section name: letters (any script), digits, spaces and `-`/`_`/`&`/`/`, at most 60 characters. */
export const JOURNAL_SECTION_NAME_RE = /^[\p{L}\p{N}][\p{L}\p{N} _&/-]{0,59}$/u;
/** Longest section a chat may write. */
export const JOURNAL_MAX_SECTION_CHARS = 20_000;
/** Days one `work_stats` may span. */
export const WORK_STATS_MAX_DAYS = 31;

/** A day as the machine's calendar names it. */
export const JOURNAL_DAY_RE = /^\d{4}-\d{2}-\d{2}$/;
export const isJournalDay = (v: unknown): v is string => typeof v === "string" && JOURNAL_DAY_RE.test(v)
  && !Number.isNaN(Date.parse(`${v}T00:00:00Z`)) && new Date(`${v}T00:00:00Z`).toISOString().slice(0, 10) === v;

/** Largest page the store keeps (characters). */
export const JOURNAL_MAX_BODY_CHARS = 200_000;
/** Longest line a chat may append. */
export const JOURNAL_MAX_APPEND_CHARS = 500;
/** Days one `journal_read` may span. */
export const JOURNAL_MAX_READ_DAYS = 14;

export const JOURNAL_ENTRY_KINDS = ["done", "decision", "blocker", "note"] as const;
export type JournalEntryKind = (typeof JOURNAL_ENTRY_KINDS)[number];
/** How an entry's kind reads on the page (the page's content is Vietnamese). */
export const JOURNAL_ENTRY_KIND_LABEL: Record<JournalEntryKind, string> = {
  done: "Xong", decision: "Quyết định", blocker: "Vướng", note: "Ghi chú",
};

export type JournalActorKind = "user" | "chat" | "daily_job";
export type JournalChangeKind = "edit" | "append" | "summary" | "section" | "undo";

export interface JournalPageDto {
  /** The project's PPM name, or `all` for the All-projects page. */
  project: string;
  day: string;
  body: string;
  /** 0 for a page that does not exist yet: a first save names 0. */
  revision: number;
  updatedAt: number | null;
  updatedBy: { kind: JournalActorKind; label: string; sessionId?: string } | null;
}

export interface JournalDayEntry {
  day: string;
  /** Projects with a page that day (All-projects view only). */
  projects?: string[];
  /** Whether the All-projects summary page exists that day (All-projects view only). */
  summary?: boolean;
}

export interface JournalDaysResponse {
  days: JournalDayEntry[];
  /** The day to ask for next (`before=`), when there are older days. */
  nextBefore: string | null;
}

export interface JournalDayResponse {
  day: string;
  /** One project: its page (revision 0 and an empty body when there is none). */
  page?: JournalPageDto;
  /** All projects: the cross-project summary page, then every project's page that day. */
  summary?: JournalPageDto;
  pages?: JournalPageDto[];
}

export interface JournalHistoryItem {
  id: number;
  at: number;
  kind: JournalChangeKind;
  actor: { kind: JournalActorKind; label: string; sessionId?: string };
  /** The page before this change ("" when the change created it). */
  previousBody: string;
  /** The page right after this change. */
  revision: number;
  undoOf: number | null;
  undoneBy: number | null;
}

export interface JournalSettings {
  /** Write each active project's summary once a day. */
  dailySummary: boolean;
  /** When, "HH:MM" on the machine's clock. */
  summaryTime: string;
}

export const DEFAULT_JOURNAL_SETTINGS: JournalSettings = { dailySummary: true, summaryTime: "23:00" };
export const JOURNAL_TIME_RE = /^([01]\d|2[0-3]):[0-5]\d$/;

export interface JournalRunInfo {
  day: string;
  at: number;
  projects: number;
  error: string | null;
}

/** What "write the summary now" did. */
export interface JournalRunResult {
  day: string;
  /** Projects whose summary was written. */
  written: string[];
  failed: Array<{ project: string; error: string }>;
  allProjects: boolean;
}

export interface JournalSettingsResponse extends JournalSettings {
  lastRun: JournalRunInfo | null;
}

/** Pushed on `/ws/global` after any write; each view re-reads what it shows. */
export type JournalGlobalEvent =
  | { type: "journal:changed"; project: string; day: string }
  | { type: "journal:settings_changed"; settings: JournalSettings };
