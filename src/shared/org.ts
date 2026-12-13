/**
 * The agent org chart: which chats hold a lasting role in a project's team (agents), who each one
 * reports to, and the departments a project groups them into. Shared by the server (`services/org/`,
 * `GET /api/org`) and the browser, so both read the same shapes and the same limits.
 *
 * The PPM Assistant is the implicit root and has no row. A project's manager chat is a node of its
 * own (from `manager_chats`) and may also hold a member row for a title and icon. A chat an org
 * chat created (`spawned_by`) is shown under it as a child chat, never as a member.
 */

/** Announced on `/ws/global` after any change to members or departments; views re-read `/api/org`. */
export const ORG_CHANGED_EVENT = "org:changed";

export interface OrgChangedEvent {
  type: typeof ORG_CHANGED_EVENT;
  /** Names of the projects whose part of the chart changed. */
  projects: string[];
}

/** Active agents per project. Archived ones do not count. */
export const ORG_MAX_MEMBERS_PER_PROJECT = 20;
/** Departments per project. */
export const ORG_MAX_DEPARTMENTS_PER_PROJECT = 20;
export const ORG_TITLE_MAX = 60;
export const ORG_DEPARTMENT_NAME_MAX = 40;
/** Child chats listed under one org chat; the rest are only counted. */
export const ORG_CHILDREN_LISTED = 20;

/**
 * Icons an agent may carry. Kebab-case names of the app's product icons (`@/lib/icons`), so the
 * browser maps each to a component it already ships; anything else is refused on write.
 */
export const ORG_ICONS = [
  "bot", "users", "user-round", "brain", "sparkles", "zap",
  "git-pull-request", "git-branch", "git-merge", "arrow-up-circle", "cloud-upload",
  "bug", "flask-conical", "code", "terminal", "database", "wrench",
  "send", "message-circle", "hash", "bell", "calendar-clock", "list-todo",
  "clipboard-list", "file-text", "search", "shield-check", "globe", "palette",
  "monitor-smartphone", "ticket", "lightbulb", "gauge",
] as const;
export type OrgIcon = (typeof ORG_ICONS)[number];
export const ORG_DEFAULT_ICON: OrgIcon = "bot";

export const isOrgIcon = (value: unknown): value is OrgIcon =>
  typeof value === "string" && (ORG_ICONS as readonly string[]).includes(value);

export type OrgCreatedByKind = "user" | "assistant" | "session";

/**
 * Rule scopes, in the order rules are merged (outermost first). `global` has the single id `*`;
 * `project` is keyed by project key, `dept` by department id, `reports` and `self` by session id.
 * The table exists from the start; reading and writing rules is a later part of the feature.
 */
export const ORG_RULE_SCOPES = ["global", "project", "dept", "reports", "self"] as const;
export type OrgRuleScopeKind = (typeof ORG_RULE_SCOPES)[number];
export const ORG_GLOBAL_SCOPE_ID = "*";

/** What a row of `org_rules_history` records. */
export const ORG_RULE_CHANGES = ["user_edit", "ai_added", "ai_proposed", "approved", "declined", "reverted", "imported"] as const;
export type OrgRuleChange = (typeof ORG_RULE_CHANGES)[number];

export interface OrgDepartment {
  id: string;
  projectName: string;
  name: string;
  headSessionId: string | null;
  createdAt: number;
}

export interface OrgMember {
  sessionId: string;
  providerId: string;
  projectName: string;
  title: string;
  icon: OrgIcon;
  /**
   * The superior chosen for this agent; null reports to the project's manager, else the Assistant.
   * Ignored for the project's manager chat, which always reports to the Assistant (a chat can be
   * made manager after it joined under someone): read `reportsTo`, never walk this field raw.
   */
  superiorSessionId: string | null;
  departmentId: string | null;
  createdByKind: OrgCreatedByKind;
  createdBySession: string | null;
  createdAt: number;
  updatedAt: number;
  archivedAt: number | null;
}

/** `working` while a turn runs, `needs` while a card waits on the user, else `idle`. */
export type OrgChatState = "working" | "needs" | "idle";

/** What a node shows of the chat behind it, read live on every `GET /api/org`. */
export interface OrgChatInfo {
  sessionId: string;
  providerId: string;
  /** PPM's title for the chat; null when it has none yet. */
  chatTitle: string | null;
  state: OrgChatState;
  /** Session schedules aimed at the chat. */
  schedules: number;
  /** The open PPM task this chat is working on (most recently updated), if any. */
  currentTask: { id: string; ref: string; title: string } | null;
}

/** Who an agent reports to once its own choice and the project's manager are taken into account. */
export interface OrgReportsTo {
  kind: "member" | "manager" | "assistant";
  /** Null only for the Assistant when no main Assistant session is set. */
  sessionId: string | null;
}

export interface OrgMemberView extends OrgMember, Omit<OrgChatInfo, "sessionId" | "providerId"> {
  reportsTo: OrgReportsTo;
}

export interface OrgChildChat extends OrgChatInfo {
  /** The org chat (manager or member) that created it. */
  parentSessionId: string;
  /** When it last did anything (its newest session-trace event, else its creation), ms; absent from older servers. */
  lastActiveAt?: number | null;
  /** Running, waiting on the user, scheduled, or active in the last 7 days; absent from older servers. */
  inUse?: boolean;
}

export interface OrgProjectView {
  name: string;
  path: string;
  manager: OrgChatInfo | null;
  departments: OrgDepartment[];
  /** Active members first in creation order, then archived ones. */
  members: OrgMemberView[];
  /** Up to {@link ORG_CHILDREN_LISTED} child chats per org chat: the ones in use first, then the newest. */
  children: OrgChildChat[];
  /** How many child chats each org chat has in all, keyed by its session id. */
  childCounts: Record<string, number>;
  /** Of those, how many are in use (see {@link OrgChildChat.inUse}); absent from older servers. */
  activeChildCounts?: Record<string, number>;
}

export interface OrgView {
  enabled: boolean;
  assistant: { sessionId: string | null };
  /** Projects with a manager, a member or a department, in PPM's project order. */
  projects: OrgProjectView[];
}

/** A title or department name as stored: trimmed, one line, within `max`. Null when unusable. */
export function cleanOrgLabel(value: unknown, max: number): string | null {
  if (typeof value !== "string") return null;
  // Control characters (newlines included) would let a title pose as a second line of a rules block.
  // eslint-disable-next-line no-control-regex
  const text = value.replace(/[\u0000-\u001f\u007f]+/g, " ").replace(/\s+/g, " ").trim();
  if (!text || [...text].length > max) return null;
  return text;
}
