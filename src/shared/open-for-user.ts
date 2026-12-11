/**
 * `open_for_user`: a project's manager chat opens one thing on the screen of the device the user
 * last answered it from — a chat of its own project, or a file inside its own project. Nothing else:
 * no URL, no terminal, nothing of another project, and no reading of the screen. Shared by the
 * server (the tool, the device it goes to) and the browser (`/ws/global`, which opens it).
 *
 * The request travels over the browser tab's `/ws/global` socket rather than a chat socket, because
 * the user usually answers a manager's card from the PPM Assistant, where no socket of the manager
 * chat is open; the tab is named by the same per-tab id chat sockets carry (`chat-client-id.ts`).
 */

export const OPEN_FOR_USER_TOOL = "open_for_user";

/** Its Settings → Tools switch (one, for the whole feature), asked once as a new feature. */
export const OPEN_FOR_USER_TOOLS = [OPEN_FOR_USER_TOOL] as const;

/** How long the device has to say it opened the tab. */
export const OPEN_FOR_USER_TIMEOUT_MS = 10_000;

/** Calls a manager chat may make in a minute. */
export const OPEN_FOR_USER_PER_MINUTE = 6;

/**
 * How long after the user last answered or wrote to the manager the device they did it from still
 * counts as "the device the user is using". Past it the tool answers `no-device` rather than open a
 * tab on a screen the user may have walked away from.
 */
export const USER_DEVICE_FRESH_MS = 15 * 60_000;

export const USER_OPEN_EVENT = "user_open";
export const USER_OPEN_RESULT_EVENT = "user_open_result";

/** What the server asks a browser tab to open. */
export type UserOpenRequest =
  | { type: typeof USER_OPEN_EVENT; requestId: string; kind: "chat"; projectName: string; sessionId: string; providerId: string; title: string }
  | { type: typeof USER_OPEN_EVENT; requestId: string; kind: "file"; projectName: string; filePath: string };

/** A request before the broker names it: each shape keeps its own fields (an `Omit` over the union would not). */
export type UserOpenAsk = UserOpenRequest extends infer R ? R extends UserOpenRequest ? Omit<R, "requestId"> : never : never;

/** The tab's answer. */
export interface UserOpenResult {
  type: typeof USER_OPEN_RESULT_EVENT;
  requestId: string;
  ok: boolean;
  error?: string;
}

const REQUEST_ID_RE = /^[A-Za-z0-9-]{8,64}$/;

/** A well-formed answer from a tab, or null. */
export function parseUserOpenResult(raw: unknown): UserOpenResult | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as Record<string, unknown>;
  if (r.type !== USER_OPEN_RESULT_EVENT || typeof r.requestId !== "string" || !REQUEST_ID_RE.test(r.requestId) || typeof r.ok !== "boolean") return null;
  return {
    type: USER_OPEN_RESULT_EVENT, requestId: r.requestId, ok: r.ok,
    ...(typeof r.error === "string" && r.error ? { error: r.error.slice(0, 300) } : {}),
  };
}

/** A well-formed request from the server, or null (the browser's check of what it is asked). */
export function parseUserOpenRequest(raw: unknown): UserOpenRequest | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as Record<string, unknown>;
  if (r.type !== USER_OPEN_EVENT || typeof r.requestId !== "string" || !REQUEST_ID_RE.test(r.requestId)) return null;
  if (typeof r.projectName !== "string" || !r.projectName) return null;
  if (r.kind === "chat" && typeof r.sessionId === "string" && r.sessionId && typeof r.providerId === "string" && typeof r.title === "string") {
    return { type: USER_OPEN_EVENT, requestId: r.requestId, kind: "chat", projectName: r.projectName, sessionId: r.sessionId, providerId: r.providerId, title: r.title };
  }
  if (r.kind === "file" && typeof r.filePath === "string" && r.filePath) {
    return { type: USER_OPEN_EVENT, requestId: r.requestId, kind: "file", projectName: r.projectName, filePath: r.filePath };
  }
  return null;
}
