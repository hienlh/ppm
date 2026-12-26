/**
 * Settings → PPM Assistant: the Assistant's own provider, model, effort, instructions and MCP
 * servers, kept apart from everything ordinary chats use. Shared by the server, which stores and
 * enforces them, and the settings pane, which edits them.
 *
 * An MCP server's `env` and `headers` values are secrets: the server never sends them to a
 * browser. The pane receives every value blanked (see {@link AssistantSettingsView}) and sends a
 * blank back for "keep what is saved".
 */

import { RULES_FILE_MAX_BYTES } from "./assistant-limits.ts";
import { DEFAULT_QUIET_HOURS, readQuietHours, readTimeZone, type QuietHours } from "./assistant-quiet-hours.ts";
import { DEFAULT_DIGEST, readDigestSettings, type DigestSettings } from "./assistant-digest.ts";
import { DEFAULT_ASSISTANT_PERSONA, readAssistantPersona, type AssistantPersona } from "./assistant-persona.ts";

export const ASSISTANT_INSTRUCTIONS_MAX_CHARS = 8000;
export const ASSISTANT_MCP_MAX_SERVERS = 20;
const MAX_NAME = 48;
const MAX_COMMAND = 1024;
const MAX_ARGS = 64;
const MAX_ARG = 4096;
const MAX_PAIRS = 32;
const MAX_VALUE = 8192;
const MAX_MODEL = 200;

/** The effort levels both providers take (`xhigh` is what the UI calls "Extra"). */
export const ASSISTANT_EFFORTS = ["low", "medium", "high", "xhigh", "max"] as const;
export type AssistantEffort = (typeof ASSISTANT_EFFORTS)[number];

/** The Assistant's own tool server, as each provider names it. No user server may take either. */
const RESERVED_NAMES = ["ppm-assistant", "ppm_assistant"];
/** PPM's session tools, which an Assistant session loads beside its own server. */
const SESSION_TOOL_NAMES = ["ppm-sessions", "ppm_sessions"];

export interface AssistantProviderDefaults {
  /** Empty or absent: the provider's own chat default. */
  model?: string;
  effort?: AssistantEffort;
}

interface McpServerBase {
  /** Stable across renames, so a saved secret follows its server. */
  id: string;
  name: string;
  enabled: boolean;
}

export interface AssistantMcpStdioServer extends McpServerBase {
  transport: "stdio";
  command: string;
  args: string[];
  env: Record<string, string>;
}

export interface AssistantMcpHttpServer extends McpServerBase {
  transport: "http";
  url: string;
  headers: Record<string, string>;
}

export type AssistantMcpServer = AssistantMcpStdioServer | AssistantMcpHttpServer;

/** The permission modes a manager chat PPM creates may start in. */
export const MANAGER_MODES = ["plan", "default", "acceptEdits", "bypassPermissions"] as const;
export type ManagerMode = (typeof MANAGER_MODES)[number];

/** The main Assistant session: the one Telegram follows. Claude only for now. */
export interface AssistantMainSession {
  provider_id: "claude";
  session_id: string;
}

export interface AssistantSettings {
  /** The provider a new Assistant session starts on; null follows the chat default. */
  default_provider: string | null;
  /** Model and effort per provider id, for new Assistant sessions. */
  providers: Record<string, AssistantProviderDefaults>;
  /** The user's own instructions, added after PPM's. */
  instructions: string;
  /** Its name, how it addresses the user and its character: tone only, never permissions. */
  persona: AssistantPersona;
  mcp_servers: AssistantMcpServer[];
  /**
   * The main Assistant session; null once it was cleared, absent while none was ever set (which
   * is what lets PPM pick one at the first start after an upgrade). Written only by
   * `PUT /api/assistant/main-session` and PPM's own picks; a settings save keeps the stored value.
   */
  main_session?: AssistantMainSession | null;
  /** The mode a manager chat PPM creates starts in. */
  manager_default_mode: ManagerMode;
  /** What a project's `.ppm/manager.md` starts as; empty means PPM's own template. */
  manager_template: string;
  /** The daily window in which nothing PPM started on its own reaches a manager chat. */
  quiet_hours: QuietHours;
  /** The morning digest: whether it runs, and when on the user's clock. */
  digest: DigestSettings;
  /** The user's IANA time zone, saved with the quiet hours and the digest time; absent means the server's own. */
  timezone?: string;
  /** A second IANA zone the Assistant's clock line shows beside the first (the Rust server); absent means none. */
  timezone_secondary?: string;
  /** Tailscale machines the Assistant's live state shows online or offline (the Rust server); absent means none. */
  watched_machines?: string[];
  /** After every server restart, wake the Assistant with why it restarted and which chats it cut off. */
  restart_news: boolean;
  /**
   * Once a day, outside quiet hours, remind each project's manager about tasks marked as waiting
   * on the user that have no card or decision in front of them (Rust server).
   */
  waiting_task_reminders: boolean;
  /**
   * One Claude Haiku look at a manager's decision card before it is filed (a label that can be read
   * two ways, two buttons that do opposite things, a glossary word in another sense: refused back to
   * the manager), and at a Telegram reply in words, to offer the card's button it picks. On by default.
   */
  card_button_ai?: boolean;
  /** Before a manager's decision card reaches you, PPM checks a few plain rules: the title says what you are to do and fits in 90 characters, the card explains any "step 2" or "option B" it mentions, and a numbered card (3/8) can be read on its own. On by default. */
  card_lint?: boolean;
  /** Every Monday PPM counts last week's decision cards: how many you had to ask back about, how many you decided within 15 minutes, matters that took 3 cards or more, cards nobody answered. One Claude Haiku call reads your typed replies; the figures go in the morning digest. Uses your Claude account. Off by default. */
  card_weekly_stats?: boolean;
  /** When a manager sends several decision cards about one task, or a numbered run (1/8, 2/8…), you see one at a time: the next appears as soon as you answer, or the one before is withdrawn, replaced or expires. Your answer reaches the manager at once. When several matters free up together, the card of the most pressing task comes first. Urgent cards are never held, and a card waits 6 hours at most. Off by default. */
  card_queue?: boolean;
  /**
   * Days before a done or failed report the user never dismissed leaves the waiting counts, the
   * chips and the default "Waiting on you" list (it stays in the history). 0 = never; default 3.
   */
  report_expiry_days?: number;
  /**
   * Which AI chats may message others (ppm/373): `off`, `assistant` (managers → the Assistant; the default) or
   * `managers` (managers also message each other). Saved through the Assistant's settings tool or a one-key save.
   */
  ai_messaging_level?: "off" | "assistant" | "managers";
  /** AI messages each manager may send in an hour (1–30, default 8). */
  ai_messaging_per_hour?: number;
  /** Answers back and forth two manager chats may trade before PPM pauses them (4–40, default 8; ppm/504). */
  ai_pair_cap?: number;
  /** The same for a manager chat and the Assistant (4–40, default 16). */
  ai_pair_cap_assistant?: number;
  /** Minutes until a paused pair goes on by itself (0 = only the user; 0–1440, default 60). */
  ai_pair_reopen_minutes?: number;
  /**
   * Full mode asking less (Rust server, ppm/343), each off until the user turns it on and each change
   * shown on a card when the Assistant makes it: no limit on actions without a card (normally 10 a turn,
   * 30 an hour); a message to a chat with more permissions without a card; a script schedule allowed from
   * Telegram, not only in PPM.
   */
  full_mode_uncapped?: boolean;
  full_mode_escalation?: boolean;
  telegram_script_approval?: boolean;
  /**
   * Every change an AI makes to rules waits for the user on a card before it is in force: a
   * manager's own `.ppm/manager.md`, `org_rules_propose` on any layer, a new agent's first rules.
   * Off, PPM judges each change itself (agent org chart on: in force at once, a note after, only a
   * new duty in a layer other chats read waits; off: only a cautious addition goes in alone).
   */
  rule_changes_need_approval: boolean;
  /**
   * Shell commands PPM can show only read inside a registered project or PPM's install folder
   * (and nowhere private) run without a card. Any other command still asks.
   */
  auto_readonly_commands: boolean;
  /**
   * "Let the Assistant act on its own": in turns the user started, the provider's own tools
   * (file edits, commands, web) run without a card, except a read, search, edit or command that
   * reaches a private folder. PPM's own cards (database writes, git, schedules, messages) still
   * ask, and turns PPM started (watch news, wake-ups, schedules) behave as if it were off.
   */
  act_on_own: boolean;
  /**
   * How much the Assistant does without a card in a turn the user started (in PPM or on Telegram).
   * `full` is like a chat in bypass mode: everything runs, except the hard limits in
   * `assistant-full-mode.ts` (turns PPM started, the vault, anything sent out of the machine or
   * to other people, database writes on connections not listed below, a per-turn and per-hour
   * cap). `ask` is the card-per-change behaviour, with `act_on_own` as its middle ground. Absent
   * means the user has not chosen yet, which behaves as `ask` until the "PPM has new features"
   * question or a Settings switch decides.
   */
  permission_mode?: AssistantPermissionMode;
  /** Ids of saved database connections the Assistant may write to without a card in Full mode. */
  db_write_connections: number[];
  /**
   * "Let the Assistant change settings": the `settings_*` tools are offered. Absent means the user
   * has not chosen yet, which is off until the "PPM has new features" question or Settings →
   * PPM Assistant → Changes decides.
   */
  settings_tools?: boolean;
  /**
   * Folders, besides a manager's own project folder, it may attach files from on a report card
   * (`report_to_assistant { files }`): absolute paths. Private folders inside them stay refused.
   */
  report_file_dirs: string[];
}

/** At most this many folders may be listed for report files; each path at most this long. */
export const REPORT_FILE_DIRS_MAX = 20;
export const REPORT_FILE_DIR_MAX_CHARS = 1024;

/** See {@link AssistantSettings.permission_mode}. */
export const ASSISTANT_PERMISSION_MODES = ["full", "ask"] as const;
export type AssistantPermissionMode = (typeof ASSISTANT_PERMISSION_MODES)[number];

/** `/ws/global` event after a save that names the mode, so every device's Full/Ask chip follows it. */
export const ASSISTANT_PERMISSION_MODE_EVENT = "assistant:permission-mode";
export interface AssistantPermissionModeEvent {
  type: typeof ASSISTANT_PERMISSION_MODE_EVENT;
  mode: AssistantPermissionMode | null;
}

/** At most this many connections may be listed as writable without a card. */
export const ASSISTANT_DB_WRITE_CONNECTIONS_MAX = 50;

/**
 * What a browser is sent: every env and header value blanked. The keys stay, so the pane can
 * show which ones are saved.
 */
export type AssistantSettingsView = AssistantSettings;

export const DEFAULT_ASSISTANT_SETTINGS: AssistantSettings = {
  default_provider: null,
  providers: {},
  instructions: "",
  persona: structuredClone(DEFAULT_ASSISTANT_PERSONA),
  mcp_servers: [],
  manager_default_mode: "default",
  manager_template: "",
  quiet_hours: { ...DEFAULT_QUIET_HOURS },
  digest: { ...DEFAULT_DIGEST },
  restart_news: true,
  waiting_task_reminders: true,
  card_button_ai: true,
  card_lint: true,
  card_weekly_stats: false,
  card_queue: false,
  report_expiry_days: 3,
  rule_changes_need_approval: true,
  auto_readonly_commands: true,
  act_on_own: false,
  db_write_connections: [],
  report_file_dirs: [],
};

const NAME_RE = /^[A-Za-z0-9][A-Za-z0-9_-]*$/;
const ENV_KEY_RE = /^[A-Za-z_][A-Za-z0-9_]*$/;
const HEADER_KEY_RE = /^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/;
const PROVIDER_ID_RE = /^[a-z0-9_-]{1,40}$/i;
const ID_RE = /^[A-Za-z0-9_-]{1,64}$/;

/** Case and `-`/`_` folded, the way two names are compared for clashes. */
export function foldMcpName(name: string): string {
  return name.toLowerCase().replaceAll("_", "-");
}

/**
 * Why a server name cannot be used, or null. Only letters, digits, `-` and `_`, which both
 * providers accept as a server key; never two underscores in a row, because Claude names a tool
 * `mcp__<server>__<tool>` and a name carrying `__` could pass for another server's tool; never
 * the Assistant's own server — nor that name with `_` or `-` added at the end, since
 * `ppm-assistant_` makes tool names that begin `mcp__ppm-assistant__`, which read as the
 * Assistant's own.
 */
export function assistantMcpNameError(name: string): string | null {
  if (!name) return "Name is required";
  if (name.length > MAX_NAME) return `Name must be at most ${MAX_NAME} characters`;
  if (!NAME_RE.test(name)) return "Name must start with a letter or digit and use only letters, digits, - and _";
  if (name.includes("__")) return "Name cannot contain two underscores in a row";
  const bare = foldMcpName(name).replace(/[-_]+$/, "");
  if (RESERVED_NAMES.some((r) => foldMcpName(r) === bare)) return `"${name}" is the Assistant's own tool server`;
  if (SESSION_TOOL_NAMES.some((r) => foldMcpName(r) === bare)) return `"${name}" is PPM's session tool server`;
  return null;
}

const isRecord = (v: unknown): v is Record<string, unknown> => !!v && typeof v === "object" && !Array.isArray(v);

function readPairs(raw: unknown, keyRe: RegExp, what: string, where: string, errors: string[]): Record<string, string> {
  if (raw === undefined || raw === null) return {};
  if (!isRecord(raw)) { errors.push(`${where}: ${what} must be an object`); return {}; }
  const out: Record<string, string> = {};
  const entries = Object.entries(raw);
  if (entries.length > MAX_PAIRS) errors.push(`${where}: at most ${MAX_PAIRS} ${what}`);
  for (const [key, value] of entries.slice(0, MAX_PAIRS)) {
    if (!keyRe.test(key)) { errors.push(`${where}: "${key}" is not a valid ${what === "headers" ? "header name" : "variable name"}`); continue; }
    if (typeof value !== "string") { errors.push(`${where}: ${key} must be text`); continue; }
    if (value.length > MAX_VALUE) { errors.push(`${where}: ${key} is too long`); continue; }
    if (what === "headers" && /[\r\n]/.test(value)) { errors.push(`${where}: ${key} cannot contain a line break`); continue; }
    out[key] = value;
  }
  return out;
}

function readServer(raw: unknown, index: number, errors: string[]): AssistantMcpServer | null {
  const where = `MCP server ${index + 1}`;
  if (!isRecord(raw)) { errors.push(`${where} is not an object`); return null; }
  const name = typeof raw.name === "string" ? raw.name.trim() : "";
  const nameError = assistantMcpNameError(name);
  if (nameError) { errors.push(`${where}: ${nameError}`); return null; }
  const at = `MCP server "${name}"`;
  const id = typeof raw.id === "string" && ID_RE.test(raw.id) ? raw.id : "";
  const enabled = raw.enabled !== false;
  if (raw.transport === "stdio") {
    const command = typeof raw.command === "string" ? raw.command.trim() : "";
    if (!command) { errors.push(`${at}: command is required`); return null; }
    if (command.length > MAX_COMMAND) { errors.push(`${at}: command is too long`); return null; }
    const args = raw.args ?? [];
    if (!Array.isArray(args) || args.length > MAX_ARGS || args.some((a) => typeof a !== "string" || a.length > MAX_ARG)) {
      errors.push(`${at}: arguments must be at most ${MAX_ARGS} pieces of text`);
      return null;
    }
    return { id, name, enabled, transport: "stdio", command, args: args as string[], env: readPairs(raw.env, ENV_KEY_RE, "variables", at, errors) };
  }
  if (raw.transport === "http") {
    const url = typeof raw.url === "string" ? raw.url.trim() : "";
    let parsed: URL | null = null;
    try { parsed = new URL(url); } catch { /* reported below */ }
    if (!parsed || (parsed.protocol !== "http:" && parsed.protocol !== "https:")) {
      errors.push(`${at}: URL must be an http:// or https:// address`);
      return null;
    }
    return { id, name, enabled, transport: "http", url, headers: readPairs(raw.headers, HEADER_KEY_RE, "headers", at, errors) };
  }
  errors.push(`${at}: transport must be stdio or http`);
  return null;
}

function readProviders(raw: unknown, errors: string[]): Record<string, AssistantProviderDefaults> {
  if (raw === undefined || raw === null) return {};
  if (!isRecord(raw)) { errors.push("providers must be an object"); return {}; }
  const out: Record<string, AssistantProviderDefaults> = {};
  for (const [id, value] of Object.entries(raw)) {
    if (!PROVIDER_ID_RE.test(id)) { errors.push(`"${id}" is not a provider id`); continue; }
    if (!isRecord(value)) { errors.push(`providers.${id} must be an object`); continue; }
    const entry: AssistantProviderDefaults = {};
    if (value.model !== undefined && value.model !== null && value.model !== "") {
      if (typeof value.model !== "string" || value.model.trim().length > MAX_MODEL) errors.push(`providers.${id}.model is not a model name`);
      else if (value.model.trim()) entry.model = value.model.trim();
    }
    if (value.effort !== undefined && value.effort !== null && value.effort !== "") {
      if (!ASSISTANT_EFFORTS.includes(value.effort as AssistantEffort)) errors.push(`providers.${id}.effort must be one of ${ASSISTANT_EFFORTS.join(", ")}`);
      else entry.effort = value.effort as AssistantEffort;
    }
    if (entry.model || entry.effort) out[id] = entry;
  }
  return out;
}

/**
 * Checks and normalises settings from outside (a request body, a stored row). Never throws:
 * every problem found is listed, and `value` holds what was valid. Server ids are kept only when
 * well-formed; the caller assigns fresh ones to the rest.
 */
export function readAssistantSettings(raw: unknown): { value: AssistantSettings; errors: string[] } {
  const errors: string[] = [];
  if (!isRecord(raw)) return { value: structuredClone(DEFAULT_ASSISTANT_SETTINGS), errors: ["settings must be an object"] };

  let defaultProvider: string | null = null;
  if (raw.default_provider !== undefined && raw.default_provider !== null && raw.default_provider !== "") {
    if (typeof raw.default_provider === "string" && PROVIDER_ID_RE.test(raw.default_provider)) defaultProvider = raw.default_provider;
    else errors.push("default_provider is not a provider id");
  }

  let instructions = "";
  if (raw.instructions !== undefined && raw.instructions !== null) {
    if (typeof raw.instructions !== "string") errors.push("instructions must be text");
    else {
      instructions = raw.instructions.trim();
      if (instructions.length > ASSISTANT_INSTRUCTIONS_MAX_CHARS) {
        errors.push(`instructions must be at most ${ASSISTANT_INSTRUCTIONS_MAX_CHARS} characters`);
        instructions = instructions.slice(0, ASSISTANT_INSTRUCTIONS_MAX_CHARS);
      }
    }
  }

  const servers: AssistantMcpServer[] = [];
  const rawServers = raw.mcp_servers ?? [];
  if (!Array.isArray(rawServers)) errors.push("mcp_servers must be a list");
  else {
    if (rawServers.length > ASSISTANT_MCP_MAX_SERVERS) errors.push(`at most ${ASSISTANT_MCP_MAX_SERVERS} MCP servers`);
    const seen = new Set<string>();
    rawServers.slice(0, ASSISTANT_MCP_MAX_SERVERS).forEach((item, i) => {
      const server = readServer(item, i, errors);
      if (!server) return;
      const folded = foldMcpName(server.name);
      if (seen.has(folded)) { errors.push(`Two MCP servers are named "${server.name}"`); return; }
      seen.add(folded);
      servers.push(server);
    });
  }

  let managerMode: ManagerMode = DEFAULT_ASSISTANT_SETTINGS.manager_default_mode;
  if (raw.manager_default_mode !== undefined && raw.manager_default_mode !== null) {
    if (MANAGER_MODES.includes(raw.manager_default_mode as ManagerMode)) managerMode = raw.manager_default_mode as ManagerMode;
    else errors.push(`manager_default_mode must be one of ${MANAGER_MODES.join(", ")}`);
  }

  let managerTemplate = "";
  if (raw.manager_template !== undefined && raw.manager_template !== null) {
    if (typeof raw.manager_template !== "string") errors.push("manager_template must be text");
    else if (new TextEncoder().encode(raw.manager_template).length > RULES_FILE_MAX_BYTES) {
      errors.push(`manager_template must be at most ${RULES_FILE_MAX_BYTES / 1024} KB`);
    } else managerTemplate = raw.manager_template;
  }

  const restartNews = readSwitch(raw, "restart_news", errors);
  const waitingTaskReminders = readSwitch(raw, "waiting_task_reminders", errors);
  const cardButtonAi = readSwitch(raw, "card_button_ai", errors);
  const cardLint = readSwitch(raw, "card_lint", errors);
  const cardWeeklyStats = readSwitch(raw, "card_weekly_stats", errors);
  const cardQueue = readSwitch(raw, "card_queue", errors);
  const reportExpiryDays = readReportExpiryDays(raw.report_expiry_days, errors);
  const ruleChangesNeedApproval = readSwitch(raw, "rule_changes_need_approval", errors);
  const autoReadonlyCommands = readSwitch(raw, "auto_readonly_commands", errors);
  const actOnOwn = readSwitch(raw, "act_on_own", errors);

  const timezone = readTimeZone(raw.timezone, errors);
  const timezoneSecondary = readTimeZone(raw.timezone_secondary, errors, "timezone_secondary");
  const permissionMode = readPermissionMode(raw.permission_mode, errors);
  const dbWriteConnections = readConnectionIds(raw.db_write_connections, errors);
  let settingsTools: boolean | undefined;
  if (raw.settings_tools !== undefined && raw.settings_tools !== null) {
    if (typeof raw.settings_tools === "boolean") settingsTools = raw.settings_tools;
    else errors.push("settings_tools must be true or false");
  }
  return {
    value: {
      default_provider: defaultProvider, providers: readProviders(raw.providers, errors), instructions,
      persona: readAssistantPersona(raw.persona, errors),
      mcp_servers: servers,
      ...(raw.main_session !== undefined ? { main_session: readMainSession(raw.main_session) } : {}),
      manager_default_mode: managerMode,
      manager_template: managerTemplate,
      quiet_hours: readQuietHours(raw.quiet_hours, errors),
      digest: readDigestSettings(raw.digest, errors),
      ...(timezone ? { timezone } : {}),
      ...(timezoneSecondary ? { timezone_secondary: timezoneSecondary } : {}),
      restart_news: restartNews,
      waiting_task_reminders: waitingTaskReminders,
      card_button_ai: cardButtonAi,
      card_lint: cardLint,
      card_weekly_stats: cardWeeklyStats,
      card_queue: cardQueue,
      report_expiry_days: reportExpiryDays,
      rule_changes_need_approval: ruleChangesNeedApproval,
      auto_readonly_commands: autoReadonlyCommands,
      act_on_own: actOnOwn,
      ...(permissionMode ? { permission_mode: permissionMode } : {}),
      db_write_connections: dbWriteConnections,
      ...(settingsTools !== undefined ? { settings_tools: settingsTools } : {}),
      report_file_dirs: readReportFileDirs(raw.report_file_dirs, errors),
    },
    errors,
  };
}

/** The longest report expiry, in days. */
export const REPORT_EXPIRY_DAYS_MAX = 365;
export const DEFAULT_REPORT_EXPIRY_DAYS = 3;

/** Days before an undismissed report expires: a whole number 0–365 (0 = never), 3 when absent. */
function readReportExpiryDays(raw: unknown, errors: string[]): number {
  if (raw === undefined || raw === null) return DEFAULT_REPORT_EXPIRY_DAYS;
  if (typeof raw === "number" && Number.isInteger(raw) && raw >= 0 && raw <= REPORT_EXPIRY_DAYS_MAX) return raw;
  errors.push(`report_expiry_days must be a whole number of days from 0 to ${REPORT_EXPIRY_DAYS_MAX}`);
  return DEFAULT_REPORT_EXPIRY_DAYS;
}

/** Whether a folder is written as an absolute path, on Windows (`C:\…`) or anywhere else (`/…`, `~/…`). */
const ABSOLUTE_DIR_RE = /^(?:[A-Za-z]:[\\/]|\/|~(?:[\\/]|$))/;

/** Absolute folder paths, each once, at most {@link REPORT_FILE_DIRS_MAX}; blank lines dropped. */
function readReportFileDirs(value: unknown, errors: string[]): string[] {
  if (value === undefined || value === null) return [];
  if (!Array.isArray(value)) { errors.push("report_file_dirs must be a list"); return []; }
  const out: string[] = [];
  for (const item of value) {
    if (typeof item !== "string") { errors.push("report_file_dirs must hold folder paths"); continue; }
    const dir = item.trim();
    if (!dir) continue;
    if (dir.length > REPORT_FILE_DIR_MAX_CHARS) { errors.push("a folder in report_file_dirs is too long"); continue; }
    // A UNC path would reach out over the network each time a file under it is checked.
    if (!ABSOLUTE_DIR_RE.test(dir) || /^[\\/]{2}/.test(dir)) { errors.push(`"${dir.slice(0, 80)}" is not an absolute folder path`); continue; }
    if (!out.includes(dir)) out.push(dir);
  }
  if (out.length > REPORT_FILE_DIRS_MAX) errors.push(`at most ${REPORT_FILE_DIRS_MAX} folders for report files`);
  return out.slice(0, REPORT_FILE_DIRS_MAX);
}

/** `full` or `ask`; absent or null means not chosen yet. */
function readPermissionMode(value: unknown, errors: string[]): AssistantPermissionMode | undefined {
  if (value === undefined || value === null) return undefined;
  if (ASSISTANT_PERMISSION_MODES.includes(value as AssistantPermissionMode)) return value as AssistantPermissionMode;
  errors.push(`permission_mode must be one of ${ASSISTANT_PERMISSION_MODES.join(", ")}`);
  return undefined;
}

/** Positive whole connection ids, each once, at most {@link ASSISTANT_DB_WRITE_CONNECTIONS_MAX}. */
function readConnectionIds(value: unknown, errors: string[]): number[] {
  if (value === undefined || value === null) return [];
  if (!Array.isArray(value)) { errors.push("db_write_connections must be a list"); return []; }
  const ids = value.filter((id): id is number => Number.isSafeInteger(id) && (id as number) > 0);
  if (ids.length !== value.length) errors.push("db_write_connections must hold connection ids");
  const unique = [...new Set(ids)];
  if (unique.length > ASSISTANT_DB_WRITE_CONNECTIONS_MAX) errors.push(`at most ${ASSISTANT_DB_WRITE_CONNECTIONS_MAX} writable connections`);
  return unique.slice(0, ASSISTANT_DB_WRITE_CONNECTIONS_MAX);
}

type SwitchKey =
  | "restart_news"
  | "waiting_task_reminders"
  | "card_button_ai"
  | "card_lint"
  | "card_weekly_stats"
  | "card_queue"
  | "rule_changes_need_approval"
  | "auto_readonly_commands"
  | "act_on_own";

/** A true/false setting; absent or null keeps its default, anything else is reported. */
function readSwitch(raw: Record<string, unknown>, key: SwitchKey, errors: string[]): boolean {
  const value = raw[key];
  const fallback = DEFAULT_ASSISTANT_SETTINGS[key] ?? true;
  if (value === undefined || value === null) return fallback;
  if (typeof value === "boolean") return value;
  errors.push(`${key} must be true or false`);
  return fallback;
}

/** A stored main session, or null for anything else: it is never typed by a person. */
function readMainSession(raw: unknown): AssistantMainSession | null {
  if (!isRecord(raw) || raw.provider_id !== "claude") return null;
  const id = raw.session_id;
  return typeof id === "string" && ID_RE.test(id) ? { provider_id: "claude", session_id: id } : null;
}

/** The settings with every env and header value blanked, for a browser. */
export function maskAssistantSettings(settings: AssistantSettings): AssistantSettingsView {
  const blank = (pairs: Record<string, string>) => Object.fromEntries(Object.keys(pairs).map((k) => [k, ""]));
  return {
    ...settings,
    providers: structuredClone(settings.providers),
    persona: structuredClone(settings.persona),
    quiet_hours: { ...settings.quiet_hours },
    digest: { ...settings.digest },
    db_write_connections: [...settings.db_write_connections],
    report_file_dirs: [...settings.report_file_dirs],
    mcp_servers: settings.mcp_servers.map((s) => s.transport === "stdio"
      ? { ...s, args: [...s.args], env: blank(s.env) }
      : { ...s, headers: blank(s.headers) }),
  };
}
