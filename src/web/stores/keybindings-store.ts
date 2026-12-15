import { create } from "zustand";
import { api } from "@/lib/api-client";

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

export type KeyCategory = "general" | "tabs" | "projects";

export interface KeyAction {
  id: string;
  label: string;
  category: KeyCategory;
  defaultKey: string;
  locked?: boolean;
  note?: string;
}

// ---------------------------------------------------------------------------
// Action catalog
// ---------------------------------------------------------------------------

const isMac = typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.userAgent);

export const KEY_ACTIONS: KeyAction[] = [
  // General
  { id: "command-palette", label: "Command Palette", category: "general", defaultKey: "F1", note: "Shift+Shift also opens (not customizable)" },
  { id: "toggle-sidebar", label: "Toggle Sidebar", category: "general", defaultKey: "Mod+B" },
  { id: "toggle-dock", label: "Toggle Terminal Panel", category: "general", defaultKey: "Mod+'", note: "Opens/closes the terminal panel; auto-opens a terminal when empty. Fires even when a terminal is focused. Ctrl+` also toggles it on desktop (fixed)." },
  { id: "save-prevent", label: "Prevent Save Dialog", category: "general", defaultKey: "Mod+S", locked: true, note: "Always active — prevents browser save" },
  // Tabs
  { id: "next-tab", label: "Next Tab", category: "tabs", defaultKey: "Alt+]" },
  { id: "prev-tab", label: "Previous Tab", category: "tabs", defaultKey: "Alt+[" },
  { id: "new-file", label: "New File", category: "tabs", defaultKey: "Mod+N" },
  { id: "open-chat", label: "Open Chat", category: "tabs", defaultKey: "Mod+L" },
  { id: "open-terminal", label: "Open Terminal Tab", category: "tabs", defaultKey: "", note: "No default shortcut — Mod+' now toggles the terminal panel; still available via the command palette" },
  { id: "open-settings", label: "Open Settings", category: "tabs", defaultKey: "Mod+," },
  { id: "open-waiting", label: "Waiting on you", category: "tabs", defaultKey: "Mod+Shift+Y" },
  { id: "open-assistant", label: "Show/Hide PPM Assistant", category: "tabs", defaultKey: "Mod+J", note: "Shows or hides the Assistant's side panel and puts the cursor in its message box. Fires even when a terminal or an editor is focused." },
  { id: "toggle-pin-tab", label: "Pin / Unpin Tab", category: "tabs", defaultKey: "", note: "No default shortcut — VS Code's is the two-step Ctrl+K Shift+Enter, which PPM cannot bind; also in the command palette and the tab's menu" },
  { id: "close-saved-tabs", label: "Close Saved Tabs", category: "tabs", defaultKey: "", note: "No default shortcut (VS Code: Ctrl+K U). Keeps pinned tabs and tabs with unsaved work" },
  { id: "close-all-tabs", label: "Close All Tabs", category: "tabs", defaultKey: "", note: "No default shortcut (VS Code: Ctrl+K W). Keeps pinned tabs; asks before closing unsaved work" },
  { id: "open-git-status", label: "Git Status (sidebar)", category: "tabs", defaultKey: "Mod+Shift+E" },
  { id: "open-search", label: "Search Files (sidebar)", category: "tabs", defaultKey: "Mod+Shift+F", note: "Seeds the query with the editor's selection when it is on one line" },
  { id: "search-next-match", label: "Next Search Result", category: "general", defaultKey: "F4", note: "Opens the next match of the project's search, wrapping at the end" },
  { id: "search-prev-match", label: "Previous Search Result", category: "general", defaultKey: "Shift+F4", note: "Opens the previous match of the project's search, wrapping at the start" },
  { id: "open-problems", label: "Problems", category: "tabs", defaultKey: "Mod+Shift+M", note: "Errors and warnings across the open files, in the panel — VS Code's shortcut" },
  { id: "voice-input", label: "Voice Input", category: "general", defaultKey: "Mod+Shift+V", note: "Toggle speech-to-text in chat" },
  { id: "chat-nav-prev", label: "Previous Chat Message", category: "general", defaultKey: "Alt+ArrowUp", note: "Jump to your previous message in the visible chat transcript" },
  { id: "chat-nav-next", label: "Next Chat Message", category: "general", defaultKey: "Alt+ArrowDown", note: "Jump to your next message in the visible chat transcript" },
  { id: "chat-find", label: "Find in Chat", category: "general", defaultKey: "Mod+F", note: "Finds text in the focused chat's loaded messages. Only from the chat or the page: the editor and the terminal keep their own Find" },
  { id: "chat-view-mode", label: "Chat View Mode", category: "general", defaultKey: "Ctrl+O", note: "Cycles Normal → Thinking (thinking stays open) → Verbose (every tool card open too); Claude Code's shortcut. Fires in the composer too" },
  { id: "chat-toggle-thinking", label: "Toggle Thinking", category: "general", defaultKey: "Alt+T", note: "Extended thinking on or off for the focused chat's next message; Claude Code's Option+T" },
  { id: "chat-model-picker", label: "Choose Model", category: "general", defaultKey: "Alt+P", note: "Opens the focused chat's model and effort picker; Claude Code's Option+P" },
  { id: "reopen-closed-chat", label: "Reopen Closed Chat", category: "tabs", defaultKey: "Alt+Shift+T", note: "Brings back the chat tab closed last (browsers keep Ctrl+Shift+T for themselves)" },
  { id: "compare-files", label: "Compare Files...", category: "general", defaultKey: "Mod+Alt+D", note: "Open file-compare picker (seeds active file as A)" },
  // Projects — Mod+1..9
  ...Array.from({ length: 9 }, (_, i) => ({
    id: `switch-project-${i + 1}`,
    label: `Switch to Project ${i + 1}`,
    category: "projects" as KeyCategory,
    defaultKey: `Mod+${i + 1}`,
  })),
];

/** Map action ID → default key for fast lookup */
const DEFAULT_MAP = new Map(KEY_ACTIONS.map((a) => [a.id, a.defaultKey]));

// ---------------------------------------------------------------------------
// Key combo parsing & matching
// ---------------------------------------------------------------------------

interface ParsedCombo {
  ctrl: boolean;
  meta: boolean;
  alt: boolean;
  shift: boolean;
  key: string; // lowercase
}

export function parseCombo(combo: string): ParsedCombo {
  const parts = combo.split("+");
  const result: ParsedCombo = { ctrl: false, meta: false, alt: false, shift: false, key: "" };
  for (const part of parts) {
    const p = part.trim();
    switch (p) {
      case "Mod":
        if (isMac) result.meta = true;
        else result.ctrl = true;
        break;
      case "Ctrl": result.ctrl = true; break;
      case "Meta": case "Cmd": result.meta = true; break;
      case "Alt": result.alt = true; break;
      case "Shift": result.shift = true; break;
      default: result.key = p.toLowerCase(); break;
    }
  }
  return result;
}

export function eventMatchesCombo(e: KeyboardEvent, combo: ParsedCombo): boolean {
  if (e.ctrlKey !== combo.ctrl) return false;
  if (e.metaKey !== combo.meta) return false;
  if (e.altKey !== combo.alt) return false;
  if (e.shiftKey !== combo.shift) return false;
  if (e.key.toLowerCase() === combo.key) return true;
  // On a Mac, Option turns a letter into another character (Option+T is "†"), so an Alt
  // combo on a letter is matched by the physical key as well.
  return combo.alt && /^[a-z]$/.test(combo.key) && e.code === `Key${combo.key.toUpperCase()}`;
}

/**
 * VS Code's Ctrl+` — a second, fixed way to toggle the terminal panel, alongside
 * the customizable `toggle-dock` binding. Desktop only: below `md` the dock is a
 * bottom sheet the mobile nav owns, and there is no keyboard to press this.
 *
 * `isMobile` is passed in rather than read here so the matcher stays pure.
 */
const DOCK_BACKTICK_COMBO = parseCombo("Ctrl+`");

export function matchesDockBacktick(e: KeyboardEvent, isMobile: boolean): boolean {
  return !isMobile && eventMatchesCombo(e, DOCK_BACKTICK_COMBO);
}

// ---------------------------------------------------------------------------
// Format combo for display
// ---------------------------------------------------------------------------

export function formatCombo(combo: string): string {
  return combo
    .replace(/Mod/g, isMac ? "\u2318" : "Ctrl")
    .replace(/Shift/g, isMac ? "\u21E7" : "Shift")
    .replace(/Alt/g, isMac ? "\u2325" : "Alt")
    .replace(/Meta|Cmd/g, "\u2318")
    .replace(/Ctrl/g, isMac ? "\u2303" : "Ctrl");
}

/** Build combo string from a KeyboardEvent (for recording) */
export function comboFromEvent(e: KeyboardEvent): string | null {
  // Ignore bare modifier keys
  if (["Control", "Meta", "Alt", "Shift"].includes(e.key)) return null;

  const parts: string[] = [];
  if (e.ctrlKey && !e.metaKey) parts.push(isMac ? "Ctrl" : "Mod");
  if (e.metaKey) parts.push(isMac ? "Mod" : "Meta");
  if (e.altKey) parts.push("Alt");
  if (e.shiftKey) parts.push("Shift");

  // Normalize key
  let key = e.key;
  if (key === " ") key = "Space";
  else if (key.length === 1) key = key.toUpperCase();
  parts.push(key);

  return parts.join("+");
}

// ---------------------------------------------------------------------------
// Pre-parsed combo cache — avoids 21+ parseCombo() calls per keydown
// ---------------------------------------------------------------------------

/** Rebuild parsed combo cache from current overrides */
function buildParsedCache(overrides: Record<string, string>): Map<string, ParsedCombo> {
  const cache = new Map<string, ParsedCombo>();
  for (const action of KEY_ACTIONS) {
    const combo = overrides[action.id] ?? action.defaultKey;
    if (combo) cache.set(action.id, parseCombo(combo));
  }
  return cache;
}

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

interface KeybindingsState {
  /** User overrides from server (action ID → combo string) */
  overrides: Record<string, string>;
  /** Pre-parsed combos — rebuilt when overrides change */
  parsedCache: Map<string, ParsedCombo>;
  loaded: boolean;

  /** Get the effective binding for an action */
  getBinding: (actionId: string) => string;
  /** Check if a keyboard event matches an action (uses pre-parsed cache) */
  matchesEvent: (e: KeyboardEvent, actionId: string) => boolean;
  /** Set a custom binding (persists to server) */
  setBinding: (actionId: string, combo: string) => void;
  /** Reset a single binding to default (persists to server) */
  resetBinding: (actionId: string) => void;
  /** Reset all bindings to defaults (persists to server) */
  resetAll: () => void;
  /** Load overrides from server */
  loadFromServer: () => Promise<void>;
}

const INITIAL_CACHE = buildParsedCache({});

export const useKeybindingsStore = create<KeybindingsState>((set, get) => ({
  overrides: {},
  parsedCache: INITIAL_CACHE,
  loaded: false,

  getBinding: (actionId) => {
    return get().overrides[actionId] ?? DEFAULT_MAP.get(actionId) ?? "";
  },

  matchesEvent: (e, actionId) => {
    const parsed = get().parsedCache.get(actionId);
    if (!parsed) return false;
    return eventMatchesCombo(e, parsed);
  },

  setBinding: (actionId, combo) => {
    const newOverrides = { ...get().overrides, [actionId]: combo };
    set({ overrides: newOverrides, parsedCache: buildParsedCache(newOverrides) });
    api.put("/api/settings/keybindings", { [actionId]: combo }).catch(() => {});
  },

  resetBinding: (actionId) => {
    const newOverrides = { ...get().overrides };
    delete newOverrides[actionId];
    set({ overrides: newOverrides, parsedCache: buildParsedCache(newOverrides) });
    api.put("/api/settings/keybindings", { [actionId]: null }).catch(() => {});
  },

  resetAll: () => {
    const nulled: Record<string, null> = {};
    for (const key of Object.keys(get().overrides)) nulled[key] = null;
    set({ overrides: {}, parsedCache: buildParsedCache({}) });
    if (Object.keys(nulled).length > 0) {
      api.put("/api/settings/keybindings", nulled).catch(() => {});
    }
  },

  loadFromServer: async () => {
    try {
      const overrides = await api.get<Record<string, string>>("/api/settings/keybindings");
      set({ overrides, parsedCache: buildParsedCache(overrides), loaded: true });
    } catch {
      set({ loaded: true });
    }
  },
}));
