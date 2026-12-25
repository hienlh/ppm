/**
 * A turn's events as the items the chat draws, the one place a call is paired with its result
 * (ppm/289). A message that joins a turn in the middle splits it in two, so a result can sit in a
 * later message than its call.
 */
import type { ChatEvent, ChatMessage } from "../../types/chat";
import type { AutoApprovedEvent } from "../../shared/remembered-approvals";
import { approvalDrawsAsCard } from "./approval-request";

export type ToolItem = {
  kind: "tool";
  tool: ChatEvent;
  result?: ChatEvent;
  /** No result, but a later call could only have run once this one finished. */
  impliedDone: boolean;
  aiApproved?: AutoApprovedEvent;
};

export type ChatItem =
  | { kind: "text"; content: string }
  /** `ms`: how long it took, when known (only with `narration` on). `ended`: the server said it is over. */
  | { kind: "thinking"; content: string; ms?: number; ended?: boolean }
  /** A sentence Claude wrote for the user, which reaches PPM as a thinking block. Only with `narration` on. */
  | { kind: "narration"; content: string }
  | ToolItem
  | { kind: "notice"; event: ChatEvent };

const resultId = (e: ChatEvent): string | undefined => (e.type === "tool_result" ? e.toolUseId : undefined);
const callId = (e: ChatEvent): string | undefined => (e.type === "tool_use" ? e.toolUseId : undefined);

/** Kept per events array: a transcript is read again on every streamed flush. */
const orphans = new WeakMap<readonly ChatEvent[], ChatEvent[]>();

function orphansOf(events: readonly ChatEvent[]): ChatEvent[] {
  let found = orphans.get(events);
  if (!found) {
    const own = new Set(events.map(callId));
    found = events.filter((e) => !!resultId(e) && !own.has(resultId(e)));
    orphans.set(events, found);
  }
  return found;
}

/** Results whose call is not in their own message, by the call's id. */
export function lateResults(messages: readonly ChatMessage[]): Map<string, ChatEvent> {
  const late = new Map<string, ChatEvent>();
  for (const message of messages) {
    if (message.events) for (const event of orphansOf(message.events)) late.set(resultId(event)!, event);
  }
  return late;
}

/**
 * The assistant messages of the turn still running: the last one, and the parts before it that a
 * message split off. A part is known by the browser's own mark, or after a reload by the turn id.
 */
export function liveMessageIds(messages: readonly ChatMessage[], busy: boolean): Set<string> {
  const live = new Set<string>();
  if (!busy) return live;
  const turns = new Set<string>();
  let joined = false;
  for (let i = messages.length - 1; i >= 0; i--) {
    const message = messages[i]!;
    if (message.role !== "assistant") { joined = true; continue; }
    if (joined && !message.splitMidTurn && !(message.turnId && turns.has(message.turnId))) break;
    live.add(message.id);
    if (message.turnId) turns.add(message.turnId);
  }
  return live;
}

/**
 * `narration`: take each thinking block that has ended for itself, and a sentence for the user out of the thinking
 * (the "Claude Code" look). Without it a run of thinking is one item whatever its blocks were.
 */
export function groupEvents(events: readonly ChatEvent[], late?: ReadonlyMap<string, ChatEvent>, { narration = false } = {}): ChatItem[] {
  const items: ChatItem[] = [];
  const calls = new Map<string, ToolItem>();
  let text = "";
  let thinking = "";
  // The last block of the run being read has ended. Without it a turn that stops to wait (a question card, an
  // approval) kept its thinking line spinning: that line was still the last item of a turn still running.
  let thinkingEnded = false;
  const flushText = () => { if (text) { items.push({ kind: "text", content: text }); text = ""; } };
  const flushThinking = () => {
    if (thinking) items.push(thinkingEnded ? { kind: "thinking", content: thinking, ended: true } : { kind: "thinking", content: thinking });
    thinking = "";
    thinkingEnded = false;
  };
  const endThinking = (end: { narration?: boolean; ms?: number }) => {
    if (!thinking) return;
    items.push(end.narration ? { kind: "narration", content: thinking } : { kind: "thinking", content: thinking, ms: end.ms, ended: true });
    thinking = "";
  };
  const addTool = (tool: ChatEvent) => {
    const item: ToolItem = { kind: "tool", tool, impliedDone: false };
    items.push(item);
    return item;
  };

  for (const event of events) {
    if (event.type === "thinking") {
      // An empty one marked `end` draws nothing: it only closes what was streamed just before it.
      if (!event.content && event.end) {
        if (narration) endThinking(event);
        else if (thinking) thinkingEnded = true;
        continue;
      }
      flushText();
      // A whole block of its own, as history has them: whatever was open before it was not part of it.
      if (narration && event.end) {
        flushThinking();
        thinking = event.content;
        endThinking(event);
      } else {
        thinking += event.content;
        thinkingEnded = !!event.end;
      }
      continue;
    }
    flushThinking();
    if (event.type === "account_retry") {
      flushText();
      const label = (event as any).accountLabel ?? "another account";
      const reason = (event as any).reason ?? "Auth failed";
      items.push({ kind: "text", content: "\n\n> ↻ " + reason + " — retrying with **" + label + "**...\n\n" });
      continue;
    }
    // Smart's judge let a call run: a mark on that call's card rather than a line of its own.
    if (event.type === "auto_approved" && (event as AutoApprovedEvent).source === "judge") {
      const approved = event as AutoApprovedEvent;
      const card = [...items].reverse().find((g): g is ToolItem =>
        g.kind === "tool" && g.tool.type === "tool_use" && g.tool.tool === approved.tool && !g.aiApproved);
      if (card) {
        card.aiApproved = approved;
        continue;
      }
    }
    if (event.type === "session_recovered" || event.type === "auto_approved") {
      flushText();
      items.push({ kind: "notice", event });
    } else if (event.type === "text") {
      text += event.content;
    } else if (event.type === "tool_use") {
      // A call may be announced before it has anything to show and re-announced once it does
      // (image generation learns its file at the end): the later event replaces the card.
      const existing = event.toolUseId ? calls.get(event.toolUseId) : undefined;
      if (existing) {
        existing.tool = event;
        continue;
      }
      flushText();
      const item = addTool(event);
      if (event.toolUseId) calls.set(event.toolUseId, item);
    } else if (event.type === "tool_result") {
      continue; // paired below, once every call is known
    } else if (event.type === "approval_request" && !approvalDrawsAsCard(event)) {
      continue; // its tool call's own card already stands for it
    } else {
      flushText();
      addTool(event);
    }
  }
  flushThinking();
  flushText();

  const tools = items.filter((g): g is ToolItem => g.kind === "tool");
  for (const event of events) {
    if (event.type !== "tool_result") continue;
    // A result that names a call is that call's alone: one that is not here is in another
    // message. Only a result with no id goes to the first call still waiting.
    const target = event.toolUseId ? calls.get(event.toolUseId) : tools.find((g) => !g.result);
    if (target) target.result = event;
  }
  for (const item of tools) {
    if (item.result || item.tool.type !== "tool_use") continue;
    // The server also attaches a result to its call when it replays a buffered turn.
    const embedded = (item.tool as any).result;
    item.result = embedded
      ? ({ type: "tool_result", output: embedded.output, isError: embedded.isError, exitCode: embedded.exitCode } as ChatEvent)
      : item.tool.toolUseId ? late?.get(item.tool.toolUseId) : undefined;
  }

  // An Edit of a file the call read can only have run once the Read finished.
  tools.forEach((item, i) => {
    if (item.result || item.tool.type !== "tool_use" || item.tool.tool !== "Read") return;
    const path = (item.tool.input as any)?.file_path;
    item.impliedDone = !!path && tools.slice(i + 1).some((later) =>
      !!later.result && later.tool.type === "tool_use" && later.tool.tool === "Edit"
      && (later.tool.input as any)?.file_path === path);
  });
  return items;
}
