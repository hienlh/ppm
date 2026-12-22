/**
 * `settings:changed {section}` on `/ws/global`: a settings section changed on the server — from a
 * screen, the `ppm` CLI or another device — so every open PPM reads that section again (and the
 * theme is re-applied) instead of showing the change only after a reload.
 *
 * Only the sections listed here are ever announced. UI preferences (`PUT /ui-prefs`, written on
 * every sidebar drag) and provider probes are not settings changes and announce nothing — except
 * the few a second device or the PPM Assistant must see live (`escapeStopsTurn`), which announce
 * `ui-prefs`.
 */
export const SETTINGS_CHANGED_EVENT = "settings:changed";

export const SETTINGS_EVENT_SECTIONS = [
  "theme", "themes", "ai", "keybindings", "proxy", "query-audit", "session-trace", "files",
  // Notifications (what and when, ntfy, push devices), the notification bot and its chats,
  // the Assistant's Telegram bot (`clawbot`), MCP servers, and the Claude and Codex accounts.
  "notifications", "telegram", "clawbot", "mcp", "accounts",
  // Voice messages, the PPM Assistant's own settings and the design chats' instructions: written
  // from their panes, and by the Assistant's settings tools.
  "voice", "assistant", "design",
  // The interface preferences that are announced when written (see above).
  "ui-prefs",
] as const;

export type SettingsSection = typeof SETTINGS_EVENT_SECTIONS[number];

export interface SettingsChangedEvent {
  type: typeof SETTINGS_CHANGED_EVENT;
  section: SettingsSection;
  /**
   * The page that made the change, when it said (`SETTINGS_CLIENT_HEADER`): that page already
   * shows it, and reading it back while its next change is in flight would undo that one.
   */
  clientId?: string;
}

/** The header a page sends with a settings write, naming itself so it can skip its own echo. */
export const SETTINGS_CLIENT_HEADER = "x-ppm-settings-client";

/** A page id as sent in that header, or undefined when it is missing or malformed. A hint, never a credential. */
export function settingsClientIdFrom(value: unknown): string | undefined {
  return typeof value === "string" && /^[A-Za-z0-9-]{8,64}$/.test(value) ? value : undefined;
}

export function isSettingsSection(value: unknown): value is SettingsSection {
  return typeof value === "string" && (SETTINGS_EVENT_SECTIONS as readonly string[]).includes(value);
}
