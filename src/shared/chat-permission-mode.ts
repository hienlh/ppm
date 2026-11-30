/**
 * A chat's permission mode: which modes exist, which is more permissive, the mode a project starts
 * its new chats in, and the mode a chat created by another chat gets. Shared so the server, the CLI
 * and the browser decide alike.
 *
 * Rank, least to most permissive: plan < default ("Ask before edits") < acceptEdits < bypassPermissions
 * (`permissionRank`). Raising a chat's mode means moving it up that list; only the user may agree
 * to that, on a card. Lowering is always allowed.
 */
import { permissionRank } from "./session-collab.ts";

/** The four modes, least permissive first. Names match `VALID_PERMISSION_MODES` (`src/types/config.ts`). */
export const CHAT_PERMISSION_MODES = ["plan", "default", "acceptEdits", "bypassPermissions"] as const;
export type ChatPermissionMode = (typeof CHAT_PERMISSION_MODES)[number];

/** The project settings key (`projects.settings` JSON) holding the mode new chats start in. */
export const PROJECT_DEFAULT_MODE_KEY = "defaultPermissionMode";

/**
 * The project settings key recording that the user allowed Bypass for the project's chats once, on a
 * mode card (`{ at: ISO time }`): later raises to Bypass in that project ask nothing. Written only by
 * the server after that card; the settings route accepts nothing but `null` for it (a revoke).
 */
export const PROJECT_BYPASS_APPROVAL_KEY = "bypassApproval";

/** How each mode is named on screen, as the composer's picker names it. */
export const CHAT_MODE_LABELS: Record<ChatPermissionMode, string> = {
  plan: "Plan mode",
  default: "Ask before edits",
  acceptEdits: "Edit automatically",
  bypassPermissions: "Bypass permissions",
};

export const isChatPermissionMode = (value: unknown): value is ChatPermissionMode =>
  typeof value === "string" && (CHAT_PERMISSION_MODES as readonly string[]).includes(value);

/** What `ppm chat mode` and the tool accept besides the exact names. */
const MODE_ALIASES: Record<string, ChatPermissionMode> = {
  plan: "plan",
  default: "default",
  ask: "default",
  acceptedits: "acceptEdits",
  "accept-edits": "acceptEdits",
  edits: "acceptEdits",
  auto: "acceptEdits",
  "auto-edit": "acceptEdits",
  bypasspermissions: "bypassPermissions",
  bypass: "bypassPermissions",
};

/** A mode from what a person or an AI typed (`bypass`, `ask`, `acceptEdits`…); null when it names none. */
export function parseChatPermissionMode(raw: unknown): ChatPermissionMode | null {
  if (typeof raw !== "string") return null;
  return MODE_ALIASES[raw.trim().toLowerCase()] ?? null;
}

/** The mode a project starts its new chats in, read from its settings JSON; null when none is set. */
export function projectDefaultModeOf(settings: unknown): ChatPermissionMode | null {
  if (!settings || typeof settings !== "object") return null;
  const value = (settings as Record<string, unknown>)[PROJECT_DEFAULT_MODE_KEY];
  return isChatPermissionMode(value) ? value : null;
}

/** When the user allowed Bypass for the project's chats, or null; read from its settings JSON. */
export function projectBypassApprovalOf(settings: unknown): string | null {
  if (!settings || typeof settings !== "object") return null;
  const value = (settings as Record<string, unknown>)[PROJECT_BYPASS_APPROVAL_KEY];
  const at = value && typeof value === "object" ? (value as { at?: unknown }).at : undefined;
  return typeof at === "string" && at ? at : null;
}

/** Whether moving a chat from `from` to `to` gives it more rights. An unknown `from` counts as the most permissive. */
export const isModeRaise = (from: string | null | undefined, to: string): boolean =>
  permissionRank(to) > permissionRank(from);

/** The less permissive of two modes. */
export function stricterMode(a: ChatPermissionMode, b: ChatPermissionMode): ChatPermissionMode {
  return permissionRank(a) <= permissionRank(b) ? a : b;
}

/** The more permissive of two modes. */
export function looserMode(a: ChatPermissionMode, b: ChatPermissionMode): ChatPermissionMode {
  return permissionRank(a) >= permissionRank(b) ? a : b;
}

/**
 * The mode a chat created by another chat (`create_session`) starts in: its creator's mode when the
 * project sets none (as before projects had one), else the higher of its creator's mode and the
 * project's — a project the user set to a mode gets at least that mode in every chat, however it was
 * opened. The project's mode is the user's own choice, so a child above its creator asks no card of its
 * own; a create card shown anyway says so (`moreRightsThanCreator`).
 */
export function childPermissionMode(parent: ChatPermissionMode, projectDefault: ChatPermissionMode | null): ChatPermissionMode {
  return projectDefault ? looserMode(parent, projectDefault) : parent;
}
