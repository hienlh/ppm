/**
 * `open_for_user` (ppm-sessions): a project's manager chat opens a chat of its own project, or a
 * file inside its own project, for the user — on the device the user last answered or wrote to it
 * from (`user-device-registry.ts`), never on every device. Answered from Telegram, the user gets a
 * link in that Telegram chat instead; with no recent device the call answers `no-device` and
 * nothing opens.
 *
 * Deliberately narrow: no URL, no terminal, no folder, nothing of another project, and nothing is
 * read back from the screen. A file goes through the editor's own read rules (`tab-target.ts`, the
 * PPM folder and `~/.cloudflared` refused) and must resolve, symlinks followed, inside the project.
 * Only the current manager chat of a project has the tool; ordinary chats and the PPM Assistant
 * (which has `ui_open_tab`) do not.
 */
import { textResult, type Json } from "../mcp-http-endpoint.ts";
import { projectKey as keyOf } from "../project-name-for-path.ts";
import type { TabTargetOutcome, TabToolsBinding } from "../tab-tools-mcp/tab-target.ts";
import { OPEN_FOR_USER_PER_MINUTE, OPEN_FOR_USER_TOOL, type UserOpenRequest } from "../../shared/open-for-user.ts";
import type { UserDevice } from "./user-device-registry.ts";
import type { UserOpenOutcome } from "./open-for-user-broker.ts";

export const OPEN_FOR_USER_NOT_A_MANAGER = "Only a project's manager chat can open a tab for the user.";

/** The caller as the endpoint resolved it from its token. */
export interface OpenForUserCaller {
  sessionId: string;
  projectName: string;
  projectPath: string;
}

export interface OpenForUserEnv {
  now(): number;
  /** Whether the chat is a project's manager chat now. */
  isManager(sessionId: string): boolean;
  /** Where the user last answered or wrote to this chat from, while recent. */
  device(sessionId: string, now: number): UserDevice | null;
  /** A chat as PPM knows it, under the id it goes by now; null when PPM has no record of it. */
  session(id: string): { sessionId: string; projectPath: string; providerId: string; title: string } | null;
  /** The editor's rules for a file path (`resolveTabTarget`). */
  resolveFile(path: string, binding: TabToolsBinding): Promise<TabTargetOutcome>;
  /** Asks the browser tab to open it and waits for its answer. */
  openInBrowser(clientId: string, request: Omit<UserOpenRequest, "requestId">): Promise<UserOpenOutcome>;
  /** PPM's link for a chat or a file, from the address a phone can reach (`notificationLink`). */
  link(target: { projectName: string; sessionId?: string; providerId?: string; filePath?: string }): Promise<string>;
  /** Sends the link to the Telegram chat; false when the bot is not running there. */
  sendTelegramLink(chatId: string, label: string, url: string): Promise<boolean>;
}

export function openForUserToolDefinition() {
  return {
    name: OPEN_FOR_USER_TOOL,
    description: "Only for a project's manager chat. Opens one thing for the user, on the screen they last answered you "
      + "or wrote to you from: a chat of this project (`chat`, its session id) or a file inside this project (`file`, a "
      + "path relative to the project or absolute inside it). Use it when the user asks you to open, show or bring up a "
      + "chat or a file (\"mở chat đang làm cái này\", \"open that file\"). If they answered from Telegram, they get a "
      + "link there instead. It cannot open URLs, terminals, folders or anything of another project, and it does not "
      + "read the screen. Answers `opened`, `link_sent`, or `no-device` when the user has not answered you from any "
      + `device in the last 15 minutes (then tell them where it is instead). At most ${OPEN_FOR_USER_PER_MINUTE} a minute.`,
    inputSchema: {
      type: "object",
      properties: {
        chat: { type: "string", maxLength: 256, description: "The session id of a chat of this project. Not with `file`." },
        file: { type: "string", maxLength: 4096, description: "A file inside this project. Not with `chat`." },
      },
      additionalProperties: false,
    },
  };
}

/** A per-chat limit on calls, over the last minute. */
export function createOpenForUserLimiter(perMinute = OPEN_FOR_USER_PER_MINUTE) {
  const calls = new Map<string, number[]>();
  return {
    take(sessionId: string, now: number): boolean {
      const recent = (calls.get(sessionId) ?? []).filter((at) => now - at < 60_000);
      if (recent.length >= perMinute) {
        calls.set(sessionId, recent);
        return false;
      }
      recent.push(now);
      calls.set(sessionId, recent);
      return true;
    },
  };
}

export type OpenForUserLimiter = ReturnType<typeof createOpenForUserLimiter>;

const answer = (body: Record<string, unknown>, isError = false): Json => textResult(JSON.stringify(body), isError);
const refuse = (message: string): Json => answer({ status: "refused", message }, true);

type Target =
  | { kind: "chat"; projectName: string; sessionId: string; providerId: string; title: string }
  | { kind: "file"; projectName: string; filePath: string };

async function resolveTarget(env: OpenForUserEnv, caller: OpenForUserCaller, args: Record<string, unknown>): Promise<Target | string> {
  const chat = typeof args.chat === "string" ? args.chat.trim() : "";
  const file = typeof args.file === "string" ? args.file.trim() : "";
  for (const key of Object.keys(args)) {
    if (key !== "chat" && key !== "file") return `Unknown field \`${key.slice(0, 40)}\`: give \`chat\` or \`file\`.`;
  }
  if (!!chat === !!file) return "Give exactly one of `chat` (a session id of this project) or `file` (a file inside this project).";
  if (chat) {
    if (chat.length > 256) return "`chat` is a chat's session id.";
    const found = env.session(chat);
    if (!found || keyOf(found.projectPath) !== keyOf(caller.projectPath)) {
      return `${chat.slice(0, 60)} is not a chat of ${caller.projectName}: you can open only this project's chats.`;
    }
    return { kind: "chat", projectName: caller.projectName, sessionId: found.sessionId, providerId: found.providerId, title: found.title };
  }
  const resolved = await env.resolveFile(file, { sessionId: caller.sessionId, projectPath: caller.projectPath, projectName: caller.projectName });
  if (!resolved.ok) return resolved.error;
  // Inside the project, the link followed too: `tab-target` names any other file absolutely.
  if (resolved.target.folder || resolved.target.projectName !== caller.projectName) {
    return `${resolved.target.displayPath} is not a file inside ${caller.projectName}: you can open only this project's files.`;
  }
  return { kind: "file", projectName: caller.projectName, filePath: resolved.target.filePath };
}

const describe = (t: Target): string => (t.kind === "chat" ? `chat "${t.title}"` : t.filePath);

export async function openForUserCall(
  env: OpenForUserEnv, limiter: OpenForUserLimiter, caller: OpenForUserCaller, rawArgs: unknown,
): Promise<Json> {
  if (!env.isManager(caller.sessionId)) return textResult(OPEN_FOR_USER_NOT_A_MANAGER, true);
  const args = rawArgs && typeof rawArgs === "object" && !Array.isArray(rawArgs) ? rawArgs as Record<string, unknown> : {};
  const now = env.now();
  if (!limiter.take(caller.sessionId, now)) {
    return refuse(`At most ${OPEN_FOR_USER_PER_MINUTE} tabs a minute are opened for the user. Wait, or tell them where it is.`);
  }
  const target = await resolveTarget(env, caller, args);
  if (typeof target === "string") return refuse(target);
  const base = { kind: target.kind, ...(target.kind === "chat" ? { chat: target.sessionId, title: target.title } : { file: target.filePath }) };
  const device = env.device(caller.sessionId, now);
  if (!device) {
    return answer({
      ...base, status: "no-device",
      message: "The user has not answered or written to you from any device in the last 15 minutes, so nothing was opened. Tell them where it is instead.",
    });
  }
  if (device.kind === "telegram") {
    const url = await env.link(target.kind === "chat"
      ? { projectName: target.projectName, sessionId: target.sessionId, providerId: target.providerId }
      : { projectName: target.projectName, filePath: target.filePath });
    const label = target.kind === "chat" ? `Open chat · ${target.title}` : `Open ${target.filePath.split("/").pop() ?? target.filePath}`;
    if (!(await env.sendTelegramLink(device.chatId, label, url))) {
      return answer({ ...base, status: "no-device", message: "The user answered from Telegram, and PPM's Telegram bot is not running now, so nothing was sent." });
    }
    return answer({ ...base, status: "link_sent", message: `The user answered from Telegram: a link to the ${describe(target)} was sent there.` });
  }
  const request: Omit<UserOpenRequest, "requestId"> = target.kind === "chat"
    ? { type: "user_open", kind: "chat", projectName: target.projectName, sessionId: target.sessionId, providerId: target.providerId, title: target.title }
    : { type: "user_open", kind: "file", projectName: target.projectName, filePath: target.filePath };
  const outcome = await env.openInBrowser(device.clientId, request);
  switch (outcome.status) {
    case "opened": return answer({ ...base, status: "opened", message: `The ${describe(target)} is open on the user's screen.` });
    case "failed": return answer({ ...base, status: "failed", message: outcome.error }, true);
    case "timeout": return answer({ ...base, status: "timeout", message: "The user's screen did not answer in time; it may or may not have opened." }, true);
    case "no-device": return answer({
      ...base, status: "no-device",
      message: "The PPM tab the user answered from is closed or offline, so nothing was opened. Tell them where it is instead.",
    });
  }
}
