/**
 * The header line of the session tools that stand in for the `ppm` commands a chat's shell can no
 * longer run (`ppm-server/src/collab/cli_tools.rs`): `ext_list`, `ext_run`, `ext_install`,
 * `git_worktree`, `design_create`, `session_stop` and `session_delete`. Read from the call's
 * arguments and from the JSON each answers; a refusal is plain text, so the line falls back to what
 * was asked.
 */
import { isObj, joinParts, jsonAnswer, labelFor, oneLine, plural, str, type Args, type PpmToolContext, type PpmToolSummary } from "./ppm-tool-summary-types";

/** Every tool this file reads, as the server names them. */
export const CLI_TOOL_NAMES = ["ext_list", "ext_run", "ext_install", "git_worktree", "design_create", "session_stop", "session_delete"] as const;

/** The answer as JSON, only when the call answered without an error. */
const okAnswer = (ctx: PpmToolContext): Args | null => (ctx.ok ? jsonAnswer(ctx.text) : null);

function extList(ctx: PpmToolContext): PpmToolSummary {
  const answer = okAnswer(ctx);
  const rows = Array.isArray(answer?.extensions) ? answer.extensions.filter(isObj) : null;
  const enabled = rows ? rows.filter((e) => e.enabled === true).length : 0;
  return {
    label: labelFor(ctx, "List extensions", "Listed extensions"),
    detail: rows && rows.length ? `${enabled} enabled` : undefined,
    ...(rows ? { badge: plural(rows.length, "extension") } : {}),
  };
}

/** A command's run time, as the answer gives it. */
const duration = (ms: unknown): string | undefined =>
  typeof ms === "number" && Number.isFinite(ms) && ms >= 0 ? (ms < 1000 ? `${Math.round(ms)} ms` : `${Math.round(ms / 100) / 10} s`) : undefined;

function extRun(ctx: PpmToolContext): PpmToolSummary {
  const answer = okAnswer(ctx);
  const command = str(answer?.command) ?? str(ctx.args.command);
  const owner = str(answer?.extensionId);
  return {
    label: labelFor(ctx, "Run extension command", "Ran extension command"),
    detail: joinParts(command && oneLine(command, 60), owner && oneLine(owner, 40)),
    badge: duration(answer?.durationMs),
  };
}

function extInstall(ctx: PpmToolContext): PpmToolSummary {
  const answer = okAnswer(ctx);
  const installed = isObj(answer?.installed) ? answer.installed : undefined;
  const name = str(installed?.displayName) ?? str(installed?.id) ?? str(answer?.package) ?? str(ctx.args.name);
  const version = str(installed?.version);
  return {
    label: labelFor(ctx, "Install extension", "Installed extension"),
    detail: joinParts(name && oneLine(name, 60), version && `v${oneLine(version, 20)}`),
  };
}

/** The line of each `git_worktree` action: [while it runs or when refused, once it answered]. */
const WORKTREE_LABELS: Record<string, [string, string]> = {
  list: ["List worktrees", "Listed worktrees"],
  add: ["Add worktree", "Added worktree"],
  remove: ["Remove worktree", "Removed worktree"],
  prune: ["Prune worktrees", "Pruned worktrees"],
  continue: ["Continue stopped git operation", "Continued git operation"],
  abort: ["Abandon stopped git operation", "Abandoned git operation"],
  tag: ["Tag commit", "Tagged commit"],
};

/** The last part of a path, which says which worktree it is. */
const lastPart = (path: string): string => oneLine(path.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || path, 50);

function gitWorktree(ctx: PpmToolContext): PpmToolSummary {
  const answer = okAnswer(ctx);
  const action = str(ctx.args.action);
  const [present, past]: [string, string] = (action ? WORKTREE_LABELS[action] : undefined) ?? ["Git worktree", "Git worktree"];
  const path = str(answer?.path) ?? str(ctx.args.path);
  const project = str(ctx.args.project);
  const result = isObj(answer?.result) ? answer.result : undefined;
  const operation = str(result?.kind);
  const branch = str(ctx.args.new_branch) ?? str(ctx.args.branch);
  const tag = str(answer?.name) ?? str(ctx.args.name);
  const what = action === "add" || action === "remove"
    ? joinParts(path && lastPart(path), action === "add" && branch ? oneLine(branch, 40) : undefined)
    : action === "tag" ? joinParts(tag && oneLine(tag, 40), str(ctx.args.at) && oneLine(str(ctx.args.at)!, 12))
      : (action === "continue" || action === "abort") && operation ? oneLine(operation, 20) : undefined;
  const rows = Array.isArray(answer?.worktrees) ? answer.worktrees.length : null;
  return {
    label: labelFor(ctx, present, past),
    detail: joinParts(what, project && `in ${oneLine(project, 30)}`),
    ...(action === "list" && rows !== null ? { badge: plural(rows, "worktree") } : {}),
  };
}

function designCreate(ctx: PpmToolContext): PpmToolSummary {
  const answer = okAnswer(ctx);
  const design = isObj(answer?.design) ? answer.design : undefined;
  const title = str(design?.title) ?? str(ctx.args.title);
  const slug = str(design?.slug);
  const kind = str(ctx.args.kind) === "slides" ? "slides" : undefined;
  return {
    label: labelFor(ctx, "Create design", "Created design"),
    detail: joinParts(title && `“${oneLine(title, 50)}”`, slug && `designs/${oneLine(slug, 40)}`, kind),
  };
}

/** The chat a stop or delete named, from the answer when there is one, else from what was asked. */
function chatOf(ctx: PpmToolContext, answer: Args | null): { id?: string; title?: string } {
  const chat = isObj(answer?.chat) ? answer.chat : undefined;
  return { id: str(chat?.sessionId) ?? str(ctx.args.session_id), title: str(chat?.title) };
}

const chatText = (c: { id?: string; title?: string }): string | undefined =>
  c.title ? `“${oneLine(c.title, 50)}”` : c.id ? oneLine(c.id, 12) : undefined;

function sessionStop(ctx: PpmToolContext): PpmToolSummary {
  const answer = okAnswer(ctx);
  const chat = chatOf(ctx, answer);
  const session = chat.id ? { session: { sessionId: chat.id } } : {};
  switch (str(answer?.outcome)) {
    case "stopped": return { label: "Stopped chat", detail: chatText(chat), ...session };
    case "not_running": return { label: "Chat was not running", detail: chatText(chat), ...session };
    case "stop_sent": return { label: "Sent stop to chat", detail: chatText(chat), badge: "still running", ...session };
    default: return { label: labelFor(ctx, "Stop chat", "Stopped chat"), detail: chatText(chat), ...session };
  }
}

function sessionDelete(ctx: PpmToolContext): PpmToolSummary {
  const answer = okAnswer(ctx);
  const chat = chatOf(ctx, answer);
  if (str(answer?.outcome) === "deleted") return { label: "Deleted chat", detail: chatText(chat) };
  // Not deleted (yet): the chat is still there to open.
  return { label: labelFor(ctx, "Delete chat", "Deleted chat"), detail: chatText(chat), ...(chat.id && !ctx.ok ? { session: { sessionId: chat.id } } : {}) };
}

export function cliToolSummary(ctx: PpmToolContext): PpmToolSummary | null {
  switch (ctx.tool) {
    case "ext_list": return extList(ctx);
    case "ext_run": return extRun(ctx);
    case "ext_install": return extInstall(ctx);
    case "git_worktree": return gitWorktree(ctx);
    case "design_create": return designCreate(ctx);
    case "session_stop": return sessionStop(ctx);
    case "session_delete": return sessionDelete(ctx);
    default: return null;
  }
}
