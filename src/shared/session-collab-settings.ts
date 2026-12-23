/**
 * Settings for sessions that open and message each other (`ai.session_collab`). Shared so the
 * Settings pane edits the same shape, defaults and ranges the server enforces.
 */

export interface SessionCollabSettings {
  /** Ask the user before an AI creates a session. */
  askBeforeCreate: boolean;
  /**
   * Ask also when the AI is a project's manager chat. Off: a manager chat creates sessions without
   * asking, unless the new one would get more rights than it has. Read only while `askBeforeCreate` is on.
   */
  askBeforeManagerCreate: boolean;
  /** How deep a chain of AI-created sessions may go (a session the user started is depth 0). */
  maxDepth: number;
  /** Messages two sessions may send each other automatically before the user is asked. */
  maxAutoMessagesPerPair: number;
  /** AI-created sessions of one project that may be running at once. */
  maxRunningSpawned: number;
  /** Longest a `send_to_session` call with `wait: true` waits for a reply, in minutes. */
  waitTimeoutMinutes: number;
  /**
   * The window `maxAutoMessagesPerPair` is counted in, in minutes: it starts at the pair's first
   * message and the count starts again after it.
   */
  pairLimitWindowMinutes: number;
  /** A project's own pair limit (0 = no limit), by project name; a write's `null` drops one. */
  projectPairLimits?: Record<string, number | null>;
  /** One pair's own limit (0 = no limit), by pair key; a write's `null` drops one. */
  pairLimits?: Record<string, number | null>;
}

/** The per-project and per-pair limits, which are maps rather than one number. */
export type SessionCollabLimitMap = "projectPairLimits" | "pairLimits";
export const SESSION_COLLAB_LIMIT_MAPS: readonly SessionCollabLimitMap[] = ["projectPairLimits", "pairLimits"];

/** The on/off settings. */
export type SessionCollabSwitch = "askBeforeCreate" | "askBeforeManagerCreate";
const SWITCH_KEYS: readonly SessionCollabSwitch[] = ["askBeforeCreate", "askBeforeManagerCreate"];

export type SessionCollabNumericSetting = Exclude<keyof SessionCollabSettings, SessionCollabSwitch | SessionCollabLimitMap>;

export const SESSION_COLLAB_DEFAULTS: Readonly<SessionCollabSettings> = Object.freeze({
  askBeforeCreate: true,
  askBeforeManagerCreate: true,
  maxDepth: 3,
  maxAutoMessagesPerPair: 20,
  maxRunningSpawned: 5,
  waitTimeoutMinutes: 10,
  pairLimitWindowMinutes: 60,
});

/** The inclusive range each number is clamped to. */
export const SESSION_COLLAB_LIMITS: Readonly<Record<SessionCollabNumericSetting, { min: number; max: number }>> = Object.freeze({
  maxDepth: { min: 1, max: 5 },
  maxAutoMessagesPerPair: { min: 1, max: 200 },
  maxRunningSpawned: { min: 1, max: 20 },
  waitTimeoutMinutes: { min: 1, max: 60 },
  pairLimitWindowMinutes: { min: 5, max: 1440 },
});

/** The range of a project's or a pair's own limit; 0 means no limit. */
export const PAIR_LIMIT_OVERRIDE = Object.freeze({ min: 0, max: 200 });

/** A project's or a pair's own limit: a whole number from 0 (no limit) to 200. */
export function clampPairLimitOverride(value: number): number {
  return Math.min(PAIR_LIMIT_OVERRIDE.max, Math.max(PAIR_LIMIT_OVERRIDE.min, Math.round(value)));
}

/**
 * What a project's or a pair's limit field saves: `null` (back to the limit above it) when it is
 * empty, a clamped number when it holds one, `undefined` when it holds something else.
 */
export function parseLimitOverrideDraft(draft: string): number | null | undefined {
  const text = draft.trim();
  if (text === "") return null;
  const n = Number(text);
  return Number.isFinite(n) ? clampPairLimitOverride(n) : undefined;
}

const NUMERIC_KEYS = Object.keys(SESSION_COLLAB_LIMITS) as SessionCollabNumericSetting[];

/** A whole number inside the setting's range: rounded, then clamped. */
export function clampSessionCollabNumber(key: SessionCollabNumericSetting, value: number): number {
  const { min, max } = SESSION_COLLAB_LIMITS[key];
  return Math.min(max, Math.max(min, Math.round(value)));
}

/**
 * The settings in force: every field the stored value lacks or holds in the wrong type takes its
 * default, and every number is clamped. Never throws, whatever was stored.
 */
export function resolveSessionCollabSettings(stored: unknown): SessionCollabSettings {
  const raw = stored && typeof stored === "object" && !Array.isArray(stored) ? stored as Record<string, unknown> : {};
  const out: SessionCollabSettings = { ...SESSION_COLLAB_DEFAULTS };
  for (const key of SWITCH_KEYS) {
    const v = raw[key];
    if (typeof v === "boolean") out[key] = v;
  }
  for (const key of NUMERIC_KEYS) {
    const v = raw[key];
    if (typeof v === "number" && Number.isFinite(v)) out[key] = clampSessionCollabNumber(key, v);
  }
  return out;
}

/**
 * A partial update as the Settings route receives it: an object naming only known fields, each of
 * the right type. Numbers are clamped rather than refused, so a slider pushed past its end saves
 * the end. Returns the error to answer with instead when the body is not one.
 */
export function parseSessionCollabPatch(
  body: unknown,
): { ok: true; patch: Partial<SessionCollabSettings> } | { ok: false; error: string } {
  if (!body || typeof body !== "object" || Array.isArray(body)) return { ok: false, error: "session_collab must be an object" };
  const patch: Partial<SessionCollabSettings> = {};
  for (const [key, value] of Object.entries(body as Record<string, unknown>)) {
    if ((SWITCH_KEYS as readonly string[]).includes(key)) {
      if (typeof value !== "boolean") return { ok: false, error: `session_collab.${key} must be a boolean` };
      patch[key as SessionCollabSwitch] = value;
    } else if ((SESSION_COLLAB_LIMIT_MAPS as string[]).includes(key)) {
      if (!value || typeof value !== "object" || Array.isArray(value)) return { ok: false, error: `session_collab.${key} must be an object` };
      const map: Record<string, number | null> = {};
      for (const [name, limit] of Object.entries(value as Record<string, unknown>)) {
        if (limit !== null && (typeof limit !== "number" || !Number.isFinite(limit))) return { ok: false, error: `session_collab.${key}.${name} must be a number or null` };
        map[name] = limit === null ? null : clampPairLimitOverride(limit);
      }
      patch[key as SessionCollabLimitMap] = map;
    } else if ((NUMERIC_KEYS as string[]).includes(key)) {
      const k = key as SessionCollabNumericSetting;
      if (typeof value !== "number" || !Number.isFinite(value)) return { ok: false, error: `session_collab.${k} must be a number` };
      patch[k] = clampSessionCollabNumber(k, value);
    } else {
      return { ok: false, error: `session_collab has no setting named "${key}"` };
    }
  }
  return { ok: true, patch };
}

/** `GET /api/sessions-collab/pair-limits`: the limits in force and every per-project and per-pair one. */
export interface SessionCollabPairLimits {
  windowMinutes: number;
  /** `maxAutoMessagesPerPair`, the limit where no project or pair sets its own. */
  global: number;
  /** Whether automatic messages between chats are limited at all. */
  pairLimitOn: boolean;
  /** Every project; `limit` null when it uses the global one. */
  projects: Array<{ name: string; limit: number | null }>;
  /** Pairs that sent each other messages or have a limit of their own; `used` counts this window. */
  pairs: Array<{ key: string; project: string; titles: [string, string]; limit: number | null; used: number }>;
}
