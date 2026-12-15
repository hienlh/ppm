/**
 * The settings tree: which categories exist, and how the rail groups them.
 *
 * Data only, no component imports — the window's payload validator and the routing resolver
 * both need to know the legal category ids without pulling every settings section into their
 * bundle. `settings-section-content.tsx` owns the id → component mapping.
 */

import {
  Settings2,
  Palette,
  Bot,
  KeyRound,
  BellRing,
  Bug,
  Puzzle,
  Globe,
  CalendarClock,
  Keyboard,
  FolderSearch,
  Database,
  HardDrive,
  LayoutGrid,
  Mic,
  Zap,
  Monitor,
  MonitorSmartphone,
  Sparkles,
  Wrench,
  Lock,
  ShieldCheck,
  Brain,
  BookOpen,
  Moon,
} from "@/lib/icons";

/**
 * There is one `accounts` entry, not one per provider: the pane itself carries a sub-tab per
 * configured provider. Claude and Codex share no endpoints or login flow, but "which
 * accounts does PPM have" is a single question, and a rail listing every provider separately
 * would grow a row for each one added.
 */
export type SettingsCategoryId =
  | "general"
  | "appearance"
  | "language-servers"
  | "remote-desktop"
  | "web-browser"
  | "database-drivers"
  | "ai-provider"
  | "tools"
  | "memory"
  | "journal"
  | "overnight"
  | "accounts"
  | "assistant"
  | "vault"
  | "approvals"
  | "design"
  | "voice"
  | "notifications"
  | "jira"
  | "extensions"
  | "proxy"
  | "remote-access"
  | "schedules"
  | "shortcuts"
  | "files"
  | "storage";

/**
 * `core` carries no heading: its rows sit at the top of the rail as plain ones, the way a
 * desktop settings app opens on its most-used pane. A heading over them would name the app.
 */
export type SettingsGroupId = "core" | "ai" | "integrations" | "advanced";

export interface SettingsGroupDef {
  id: SettingsGroupId;
  /** Null renders the group's rows without a heading. */
  label: string | null;
}

export interface SettingsCategoryDef {
  id: SettingsCategoryId;
  group: SettingsGroupId;
  label: string;
  /** One line under the label — the rail shows it, the stacked list needs it to be scannable. */
  subtitle: string;
  icon: React.ElementType;
}

export const SETTINGS_GROUPS: SettingsGroupDef[] = [
  { id: "core", label: null },
  { id: "ai", label: "AI & Accounts" },
  { id: "integrations", label: "Integrations" },
  { id: "advanced", label: "Advanced" },
];

export const SETTINGS_CATEGORIES: SettingsCategoryDef[] = [
  { id: "general", group: "core", label: "General", subtitle: "Device name, password, updates", icon: Settings2 },
  { id: "appearance", group: "core", label: "Appearance", subtitle: "Theme, tabs, explorer skin", icon: Palette },
  { id: "language-servers", group: "core", label: "Language Servers", subtitle: "Completions and go to definition, per language", icon: Zap },
  { id: "remote-desktop", group: "core", label: "Remote Desktop", subtitle: "Sign-in screen service, WebRTC relay", icon: Monitor },
  { id: "web-browser", group: "core", label: "Web Browser", subtitle: "A Chrome on this host, in a PPM window", icon: Globe },
  { id: "database-drivers", group: "core", label: "Database Drivers", subtitle: "MySQL and MariaDB support, installed on request", icon: Database },

  { id: "ai-provider", group: "ai", label: "AI Provider", subtitle: "Model, execution mode, limits", icon: Bot },
  { id: "tools", group: "ai", label: "Tools", subtitle: "PPM tools the AI can use", icon: Wrench },
  { id: "memory", group: "ai", label: "Memory", subtitle: "One memory store for every provider, synced", icon: Brain },
  { id: "journal", group: "ai", label: "Journal", subtitle: "Each project's daily page and its evening summary", icon: BookOpen },
  { id: "overnight", group: "ai", label: "Overnight", subtitle: "Agents work on a project while you sleep", icon: Moon },
  { id: "accounts", group: "ai", label: "Accounts", subtitle: "Claude, Codex and Antigravity sign-ins, rotation", icon: KeyRound },
  { id: "assistant", group: "ai", label: "PPM Assistant", subtitle: "Its own model, instructions, MCP servers, Telegram", icon: Sparkles },
  { id: "vault", group: "ai", label: "Vault", subtitle: "Personal details the AI may read, behind passwords", icon: Lock },
  { id: "approvals", group: "ai", label: "Approvals", subtitle: "Kinds of request approved without a card", icon: ShieldCheck },
  { id: "design", group: "ai", label: "Design", subtitle: "Design instructions and skills", icon: LayoutGrid },
  { id: "voice", group: "ai", label: "Voice Input", subtitle: "Speech to text for the chat box", icon: Mic },

  { id: "notifications", group: "integrations", label: "Notifications", subtitle: "Push, Telegram & ntfy alerts", icon: BellRing },
  { id: "jira", group: "integrations", label: "Jira Watcher", subtitle: "Auto-debug Jira tickets", icon: Bug },
  { id: "extensions", group: "integrations", label: "Extensions", subtitle: "Install and manage extensions", icon: Puzzle },
  { id: "proxy", group: "integrations", label: "API Proxy", subtitle: "Expose accounts as Anthropic API", icon: Globe },
  { id: "remote-access", group: "integrations", label: "Remote Access", subtitle: "Tailscale, public link", icon: MonitorSmartphone },

  { id: "schedules", group: "advanced", label: "Scheduled Agents", subtitle: "Prompts and scripts, on a cron or always on", icon: CalendarClock },
  { id: "shortcuts", group: "advanced", label: "Keyboard Shortcuts", subtitle: "Customize key bindings", icon: Keyboard },
  { id: "files", group: "advanced", label: "File Filters", subtitle: "Exclude patterns, ignore files", icon: FolderSearch },
  { id: "storage", group: "advanced", label: "Storage", subtitle: "Databases, backups and logs on disk", icon: HardDrive },
];

/**
 * Dispatched on `window` with a category id as `detail` when something asks for a pane while
 * Settings is already open. The host's payload or tab metadata only seeds the first render, so
 * without this a link into an open Settings would raise it on whatever pane it was showing.
 */
export const SETTINGS_NAVIGATE_EVENT = "ppm:settings-navigate";

/** The pane a window with no remembered category opens on. */
export const DEFAULT_SETTINGS_CATEGORY: SettingsCategoryId = "general";

/**
 * Narrows an unknown value (a persisted window payload, a URL fragment) to a real category.
 * Anything unrecognised falls back rather than rendering an empty pane. A retired id (the old
 * `ppmbot`) is not one: `resolveSettingsLink` in `assistant-settings-tab-store.ts` follows those.
 */
export function isSettingsCategoryId(value: unknown): value is SettingsCategoryId {
  return typeof value === "string" && SETTINGS_CATEGORIES.some((c) => c.id === value);
}

export function settingsCategory(id: SettingsCategoryId): SettingsCategoryDef {
  // Non-null: the id type is closed over SETTINGS_CATEGORIES, so every member has an entry.
  return SETTINGS_CATEGORIES.find((c) => c.id === id)!;
}

/** Settings for services that remain available when PPM starts with --minimal. */
const MINIMAL_SETTINGS_CATEGORIES = new Set<SettingsCategoryId>([
  "general", "appearance", "ai-provider", "accounts", "voice", "notifications",
  "remote-access", "shortcuts", "files",
]);

export function settingsCategoryAvailable(id: SettingsCategoryId, minimalMode: boolean): boolean {
  return !minimalMode || MINIMAL_SETTINGS_CATEGORIES.has(id);
}

/** Resolve before rendering so a restored disabled pane never mounts or fetches. */
export function resolveSettingsCategory(id: SettingsCategoryId, minimalMode: boolean): SettingsCategoryId {
  return settingsCategoryAvailable(id, minimalMode) ? id : DEFAULT_SETTINGS_CATEGORY;
}

/** Categories of one group, in declaration order. */
export function settingsCategoriesInGroup(group: SettingsGroupId, minimalMode = false): SettingsCategoryDef[] {
  return SETTINGS_CATEGORIES.filter((c) => c.group === group && settingsCategoryAvailable(c.id, minimalMode));
}
