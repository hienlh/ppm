/**
 * The header line of the two tools a manager chat uses to message another AI: `message_assistant`
 * (to the PPM Assistant) and `message_manager` (to another project's manager chat). Read from the
 * call's arguments and the JSON they answer (`ppm-server/src/ai_messages`, `collab/message_manager.rs`):
 * `{ state: "queued" | "started" | "duplicate" | "refused", id, reason?, target? }`. A refusal can also
 * come as plain error text. The Assistant's own `ai_messages_read` needs only the readable name.
 *
 * Everything here comes from an AI or a tool's output, so each field is checked: a missing or odd
 * one falls back to the input's text, never "undefined".
 */
import { isObj, joinParts, jsonAnswer, oneLine, str, type Args, type PpmToolContext, type PpmToolSummary } from "./ppm-tool-summary-types";

/** The first non-blank line of the message, short. */
function firstLine(text: unknown): string | undefined {
  const s = typeof text === "string" ? text.split("\n").find((l) => l.trim()) : undefined;
  return s ? oneLine(s, 60) : undefined;
}

/** What `about` points at: a chat and/or a task the message is about. */
function aboutOf(args: Args): { chat?: string; task?: string } {
  const about = isObj(args.about) ? args.about : {};
  return { chat: str(about.chat), task: str(about.task) };
}

/**
 * What came of the call, in a few words: the state the answer names, else the error's first line.
 * `delivered` is what `started`/`queued` mean for a message to a manager chat.
 */
function outcomeOf(ctx: PpmToolContext, queuedWord: string): string | undefined {
  const answer = jsonAnswer(ctx.text);
  const reason = (a: Args | null): string | undefined => {
    const r = str(a?.reason);
    return r ? `refused: ${oneLine(r, 70)}` : "refused";
  };
  switch (str(answer?.state)) {
    case "queued":
    case "started": return queuedWord;
    case "duplicate": return "already sent";
    // A routed or passed-on message that could not reach that manager (ppm/475): PPM gave it to the Assistant.
    case "handed_to_assistant": return "not delivered: the Assistant was told";
    case "refused": return reason(answer);
    default: break;
  }
  if (ctx.isError) {
    const line = ctx.text.split("\n").find((l) => l.trim());
    return line ? `refused: ${oneLine(line, 70)}` : "refused";
  }
  return undefined;
}

function messageAssistant(ctx: PpmToolContext): PpmToolSummary {
  const about = aboutOf(ctx.args);
  return {
    label: "Message to the Assistant",
    detail: joinParts(firstLine(ctx.args.text), outcomeOf(ctx, "queued"), ctx.args.urgent === true ? "urgent" : undefined),
    ...(about.task ? { task: about.task } : {}),
    ...(about.chat ? { session: { sessionId: about.chat } } : {}),
  };
}

function messageManager(ctx: PpmToolContext): PpmToolSummary {
  const answer = jsonAnswer(ctx.text);
  const target = isObj(answer?.target) ? answer.target : undefined;
  const project = str(ctx.args.project) ?? str(target?.project);
  const about = aboutOf(ctx.args);
  const targetSession = str(target?.sessionId);
  // The manager chat belongs to the project it names; `about.chat` is a chat of the sender's own project.
  const targetProject = str(target?.project) ?? project;
  const session = targetSession
    ? { sessionId: targetSession, ...(targetProject ? { project: targetProject } : {}) }
    : about.chat ? { sessionId: about.chat } : undefined;
  // `forward`: "not my project's work, pass it on" (ppm/475).
  const forward = isObj(ctx.args.forward);
  const to = project ? `${oneLine(project, 40)}'s manager` : "a manager";
  return {
    label: forward ? `Passed on to ${to}` : project ? `Message to ${to}` : "Message to a manager",
    detail: joinParts(firstLine(ctx.args.text), outcomeOf(ctx, "delivered")),
    ...(about.task ? { task: about.task } : {}),
    ...(session ? { session } : {}),
  };
}

export function aiMessageToolSummary(ctx: PpmToolContext): PpmToolSummary | null {
  switch (ctx.tool) {
    case "message_assistant": return messageAssistant(ctx);
    case "message_manager": return messageManager(ctx);
    default: return null;
  }
}
