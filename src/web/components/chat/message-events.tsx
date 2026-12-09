/**
 * The assistant's half: text, thinking and tool cards, in the order they arrived.
 *
 * Consecutive text events are merged into one bubble and the tool cards render
 * between those sections, so a turn reads as one answer with its work shown
 * inline rather than as a list of events.
 */
import { useState, useEffect, useRef, useContext } from "react";
import { ChevronRight, Loader2 } from "@/lib/icons";
import type { ChatMessage, ChatEvent } from "../../../types/chat";
import type { SessionPhase } from "../../../types/api";
import type { BashPartialEntry } from "../../hooks/use-chat";
import { ToolCard } from "./tool-cards";
import { MarkdownContent } from "./message-markdown";
import { splitAnswerOpening, VoiceUnderstoodLine } from "./voice-understood-line";
import { CHAT_MESSAGE_TEXT } from "@/lib/chat-message-text";
import { approvalDrawsAsCard } from "@/lib/approval-request";
import { AsyncQuestionCard } from "./async-question-card";
import { useChatViewMode } from "@/stores/chat-view-mode-store";
import { ASYNC_QUESTION_TOOL, type ChatQuestion } from "../../../shared/chat-questions";
import { SessionRecoveredNotice, type SessionRecoveredEvent } from "./session-recovered-notice";
import { AutoApprovedNotice } from "./auto-approved-notice";
import { AiApprovedMark } from "./ai-approved-mark";
import { AiApprovedMarksContext } from "./ai-approved-marks-context";
import type { AutoApprovedEvent } from "../../../shared/remembered-approvals";

/**
 * Renders events in order — consecutive text events merged into one bubble,
 * tool_use/tool_result render as cards between text sections.
 * Last text group shows streaming cursor when actively streaming.
 */
type EventGroup =
  | { kind: "text"; content: string }
  | { kind: "thinking"; content: string }
  | { kind: "tool"; tool: ChatEvent; result?: ChatEvent; completed?: boolean; aiApproved?: AutoApprovedEvent }
  | { kind: "notice"; event: SessionRecoveredEvent | AutoApprovedEvent };

export function InterleavedEvents({ events, isStreaming, projectName, bashPartialOutput, voiceAnswer }: {
  /** This answer replies to a voice message sent as heard: its opening "Hiểu là" line is drawn as one. */
  voiceAnswer?: boolean;
  events: ChatEvent[];
  isStreaming: boolean;
  projectName?: string;
  bashPartialOutput?: React.RefObject<Map<string, BashPartialEntry>>;
}) {
  const aiApprovedMarks = useContext(AiApprovedMarksContext);
  // Group: consecutive text → merged text block; tool_use + tool_result paired by toolUseId
  const groups: EventGroup[] = [];
  let textBuffer = "";

  // First pass: create groups for text, thinking, and tool_use events
  let thinkingBuffer = "";
  for (let i = 0; i < events.length; i++) {
    const event = events[i]!;
    if (event.type === "thinking") {
      // Flush text buffer first if any
      if (textBuffer) { groups.push({ kind: "text", content: textBuffer }); textBuffer = ""; }
      thinkingBuffer += event.content;
      continue;
    }
    // Flush thinking buffer when non-thinking event arrives
    if (thinkingBuffer) {
      groups.push({ kind: "thinking", content: thinkingBuffer });
      thinkingBuffer = "";
    }
    if (event.type === "account_retry") {
      if (textBuffer) { groups.push({ kind: "text", content: textBuffer }); textBuffer = ""; }
      const label = (event as any).accountLabel ?? "another account";
      const reason = (event as any).reason ?? "Auth failed";
      groups.push({ kind: "text", content: `\n\n> ↻ ${reason} — retrying with **${label}**...\n\n` });
      continue;
    }
    // Smart's judge let a call run: a mark on that call's card rather than a line of its own.
    if (event.type === "auto_approved" && (event as AutoApprovedEvent).source === "judge") {
      const approved = event as AutoApprovedEvent;
      const card = [...groups].reverse().find((g): g is EventGroup & { kind: "tool" } =>
        g.kind === "tool" && g.tool.type === "tool_use" && (g.tool as any).tool === approved.tool && !g.aiApproved);
      if (card) {
        card.aiApproved = approved;
        continue;
      }
    }
    if (event.type === "session_recovered" || event.type === "auto_approved") {
      if (textBuffer) { groups.push({ kind: "text", content: textBuffer }); textBuffer = ""; }
      groups.push({ kind: "notice", event });
      continue;
    }
    if (event.type === "text") {
      textBuffer += event.content;
    } else if (event.type === "tool_use") {
      // A call may be announced before it has anything to show and re-announced
      // once it does — image generation starts with no file and no prompt, and
      // only learns both when it finishes. The later event describes the same
      // call, so it replaces the card rather than adding a second one.
      const useId = (event as any).toolUseId;
      const existing = useId
        ? groups.find(
            (g) => g.kind === "tool" && g.tool.type === "tool_use" && (g.tool as any).toolUseId === useId,
          ) as (EventGroup & { kind: "tool" }) | undefined
        : undefined;
      if (existing) {
        existing.tool = event;
        continue;
      }
      if (textBuffer) {
        groups.push({ kind: "text", content: textBuffer });
        textBuffer = "";
      }
      groups.push({ kind: "tool", tool: event });
    } else if (event.type === "tool_result") {
      // Skip tool_results in first pass — matched below
    } else if (event.type === "approval_request" && !approvalDrawsAsCard(event)) {
      // Its tool call's own card already stands for it (see approvalDrawsAsCard). Checked here
      // too, not only where the chat stores events, so no list of events draws what history would not.
      continue;
    } else {
      if (textBuffer) {
        groups.push({ kind: "text", content: textBuffer });
        textBuffer = "";
      }
      groups.push({ kind: "tool", tool: event });
    }
  }
  if (thinkingBuffer) {
    groups.push({ kind: "thinking", content: thinkingBuffer });
  }
  if (textBuffer) {
    groups.push({ kind: "text", content: textBuffer });
  }

  // Second pass: match tool_result events to their tool_use by toolUseId
  const toolResults = events.filter((e) => e.type === "tool_result");
  for (const tr of toolResults) {
    const trId = (tr as any).toolUseId;
    // Match by ID if available
    if (trId) {
      const match = groups.find(
        (g) => g.kind === "tool" && g.tool.type === "tool_use" && (g.tool as any).toolUseId === trId,
      ) as (EventGroup & { kind: "tool" }) | undefined;
      if (match) {
        match.result = tr;
        continue;
      }
    }
    // Fallback: attach to first tool group without a result
    const unmatched = groups.find(
      (g) => g.kind === "tool" && !g.result,
    ) as (EventGroup & { kind: "tool" }) | undefined;
    if (unmatched) {
      unmatched.result = tr;
    }
  }

  // Third pass: fallback to embedded result from buffer enrichment (reconnect).
  // When BE buffers tool_result, it also attaches result onto the matching tool_use event.
  for (const g of groups) {
    if (g.kind === "tool" && !g.result && g.tool.type === "tool_use") {
      const embedded = (g.tool as any).result;
      if (embedded) {
        g.result = { type: "tool_result", output: embedded.output, isError: embedded.isError, exitCode: embedded.exitCode } as ChatEvent;
      }
    }
  }

  // Mark tool groups without explicit tool_result as completed when:
  // 1. It's a Read and a later Edit on the same file has a result (Edit implies Read finished)
  // 2. Streaming is fully finished
  for (let gi = 0; gi < groups.length; gi++) {
    const g = groups[gi]!;
    if (g.kind === "tool" && !g.result) {
      let impliedDone = false;
      if (g.tool.type === "tool_use" && g.tool.tool === "Read") {
        const readPath = (g.tool.input as any)?.file_path;
        if (readPath) {
          impliedDone = groups.slice(gi + 1).some(
            (later) => later.kind === "tool" && later.result
              && later.tool.type === "tool_use" && later.tool.tool === "Edit"
              && (later.tool.input as any)?.file_path === readPath,
          );
        }
      }
      g.completed = impliedDone || !isStreaming;
    }
  }

  // An answer to a voice message may open with "Hiểu là: …" (how it read it): drawn as a line of its own.
  const firstText = voiceAnswer ? groups.findIndex((g) => g.kind === "text") : -1;

  return (
    <>
      {groups.map((group, i) => {
        if (group.kind === "thinking") {
          return <ThinkingBlock key={`think-${i}`} content={group.content} projectName={projectName} isStreaming={isStreaming && i === groups.length - 1} />;
        }
        if (group.kind === "text") {
          const isLast = isStreaming && i === groups.length - 1;
          const opening = i === firstText ? splitAnswerOpening(group.content, !isLast) : { pairs: null, rest: group.content };
          return (
            <div key={`text-${i}`} className={`${CHAT_MESSAGE_TEXT} text-text-primary select-text`}>
              {opening.pairs && <VoiceUnderstoodLine pairs={opening.pairs} />}
              {(opening.rest || isLast) && <StreamingText content={opening.rest} animate={isLast} projectName={projectName} />}
            </div>
          );
        }
        if (group.kind === "notice") {
          return group.event.type === "auto_approved"
            ? <AutoApprovedNotice key={`notice-${i}`} event={group.event} />
            : <SessionRecoveredNotice key={`notice-${i}`} event={group.event} />;
        }
        if (group.tool.type === "tool_use" && group.tool.tool === ASYNC_QUESTION_TOOL && !group.tool.parentToolUseId) {
          const input = group.tool.input as { questions: ChatQuestion[] };
          return <AsyncQuestionCard key={group.tool.toolUseId} itemId={group.tool.toolUseId!} questions={input.questions} />;
        }
        const card = <ToolCard key={`tool-${i}`} tool={group.tool} result={group.result} completed={group.completed} projectName={projectName} bashPartialOutput={bashPartialOutput} />;
        // By the call's own id first (kept across reloads and devices), else the live event's guess.
        const toolUseId = group.tool.type === "tool_use" ? group.tool.toolUseId : undefined;
        const mark = (toolUseId ? aiApprovedMarks.get(toolUseId) : undefined) ?? group.aiApproved;
        return mark
          ? <div key={`tool-${i}`}>{card}<AiApprovedMark event={mark} /></div>
          : card;
      })}
    </>
  );
}

/** Collapsible thinking block — shows the provider's safe reasoning summary, collapsed by default when done */
function ThinkingBlock({ content, projectName, isStreaming }: { content: string; projectName?: string; isStreaming: boolean }) {
  // Thinking and Verbose view modes keep every block open; Normal folds a block once it is done.
  const keepOpen = useChatViewMode((s) => s.mode !== "normal");
  const [expanded, setExpanded] = useState(isStreaming || keepOpen);
  const scrollRef = useRef<HTMLDivElement>(null);

  // Auto-collapse when streaming finishes
  useEffect(() => {
    if (!isStreaming && content.length > 0 && !keepOpen) setExpanded(false);
  }, [isStreaming, content.length, keepOpen]);
  // A change of view mode opens or folds every block, whatever was clicked before.
  const firstMode = useRef(true);
  useEffect(() => {
    if (firstMode.current) { firstMode.current = false; return; }
    setExpanded(keepOpen || isStreaming);
  }, [keepOpen, isStreaming]);

  // Auto-scroll to bottom during streaming
  useEffect(() => {
    if (isStreaming && expanded && scrollRef.current) {
      scrollRef.current.scrollTop = scrollRef.current.scrollHeight;
    }
  }, [content, isStreaming, expanded]);

  return (
    <div className="rounded border border-border/50 bg-surface/30 text-xs" data-thinking-block="" data-expanded={expanded ? "" : undefined}>
      <button
        onClick={() => setExpanded(!expanded)}
        className="flex items-center gap-2 px-2 py-1.5 w-full text-left hover:bg-surface transition-colors text-text-subtle"
      >
        {isStreaming ? <Loader2 className="size-3 animate-spin" /> : <ChevronRight className={`size-3 transition-transform ${expanded ? "rotate-90" : ""}`} />}
        <span>Thinking{isStreaming ? "..." : ""}</span>
        {!isStreaming && <span className="text-text-subtle/50 ml-auto">{content.length > 100 ? `${Math.round(content.length / 4)} tokens` : ""}</span>}
      </button>
      {expanded && (
        <div ref={scrollRef} className="max-h-60 overflow-y-auto">
          <div className="px-2 pb-2 text-text-subtle/80 text-[11px] leading-relaxed">
            <MarkdownContent content={content} projectName={projectName} isStreaming={isStreaming} />
          </div>
        </div>
      )}
    </div>
  );
}

/**
 * Text component that renders streamed content directly.
 * WebSocket already delivers tokens incrementally — no fake animation needed.
 * When `isStreaming=true`, shows a blinking cursor at the end.
 */
function StreamingText({ content, animate: isStreaming, projectName }: { content: string; animate: boolean; projectName?: string }) {
  return (
    <>
      <MarkdownContent content={content} projectName={projectName} isStreaming={isStreaming} />
      {isStreaming && (
        <span className="text-text-subtle text-sm animate-pulse">Responding...</span>
      )}
    </>
  );
}

/**
 * Shows streaming status with elapsed time and warnings:
 * - No assistant message: "Connecting to Claude..." with elapsed timer
 * - After tool: "Processing..."
 * - Text streaming: hidden
 */
export function ThinkingIndicator({ lastMessage, phase, elapsed, statusMessage }: { lastMessage?: ChatMessage; phase?: SessionPhase; elapsed?: number; statusMessage?: string | null }) {
  // Show indicator when:
  // 1. No assistant message yet (waiting for first response)
  // 2. Last event is tool_result (Claude thinking after tool execution)
  // 3. statusMessage is active (account routing/refreshing)
  // Hide when text is actively streaming (text itself is the indicator)

  const isWaiting = !lastMessage || lastMessage.role !== "assistant";
  const isAfterTool = (() => {
    if (!lastMessage?.events?.length) return false;
    const last = lastMessage.events[lastMessage.events.length - 1]!;
    return last.type === "tool_result";
  })();

  if (!statusMessage && !isWaiting && !isAfterTool) return null;

  const label = statusMessage
    ? statusMessage
    : phase === "initializing" ? "Initializing"
    : phase === "connecting" ? "Connecting"
    : phase === "thinking" ? "Thinking"
    : "Processing";

  const isLong = phase === "connecting" && (elapsed ?? 0) >= 30;

  return (
    <div className="flex flex-col gap-1 text-sm">
      <div className="flex items-center gap-2 text-text-subtle">
        <Loader2 className="size-3 animate-spin" />
        <span>
          {label}
          {isWaiting && (elapsed ?? 0) > 0 && <span className="text-text-subtle/60">... ({elapsed}s)</span>}
        </span>
      </div>
      {isLong && (
        <p className="text-xs text-warning/80 ml-5">
          Taking longer than usual — may be rate-limited or API slow. Try sending a new message to retry.
        </p>
      )}
    </div>
  );
}
