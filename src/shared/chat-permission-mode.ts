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

/** Whether moving a chat from `from` to `to` gives it more rights. An unknown `from` counts as the most permissive. */
export const isModeRaise = (from: string | null | undefined, to: string): boolean =>
  permissionRank(to) > permissionRank(from);

/** The less permissive of two modes. */
export function stricterMode(a: ChatPermissionMode, b: ChatPermissionMode): ChatPermissionMode {
  return permissionRank(a) <= permissionRank(b) ? a : b;
}

/**
 * The mode a chat created by another chat (`create_session`) starts in:
 * - the project has no default: its creator's mode, as before projects had one;
 * - the project's default is Bypass: Bypass — the user chose it for every chat of the project;
 * - any other default: the stricter of the creator's mode and the project's.
 *
 * Only the Bypass case can give the new chat more rights than its creator; the create card is then
 * always shown (`collab-create.ts`).
 */
export function childPermissionMode(parent: ChatPermissionMode, projectDefault: ChatPermissionMode | null): ChatPermissionMode {
  if (!projectDefault) return parent;
  if (projectDefault === "bypassPermissions") return projectDefault;
  return stricterMode(parent, projectDefault);
}
