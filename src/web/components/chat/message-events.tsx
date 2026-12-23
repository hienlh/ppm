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
import { groupEvents } from "@/lib/chat-run";
import { LateResultsContext } from "./late-results-context";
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
export function InterleavedEvents({ events, isStreaming, turnRunning = isStreaming, projectName, bashPartialOutput, voiceAnswer }: {
  /** This answer replies to a voice message sent as heard: its opening "Hiểu là" line is drawn as one. */
  voiceAnswer?: boolean;
  events: ChatEvent[];
  isStreaming: boolean;
  /** The turn these calls belong to is still running, even if this part of it is written. */
  turnRunning?: boolean;
  projectName?: string;
  bashPartialOutput?: React.RefObject<Map<string, BashPartialEntry>>;
}) {
  const aiApprovedMarks = useContext(AiApprovedMarksContext);
  const groups = groupEvents(events, useContext(LateResultsContext));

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
            : <SessionRecoveredNotice key={`notice-${i}`} event={group.event as SessionRecoveredEvent} />;
        }
        if (group.tool.type === "tool_use" && group.tool.tool === ASYNC_QUESTION_TOOL && !group.tool.parentToolUseId) {
          const input = group.tool.input as { questions: ChatQuestion[] };
          return <AsyncQuestionCard key={group.tool.toolUseId} itemId={group.tool.toolUseId!} questions={input.questions} />;
        }
        const card = <ToolCard key={`tool-${i}`} tool={group.tool} result={group.result} completed={group.impliedDone || !turnRunning} projectName={projectName} bashPartialOutput={bashPartialOutput} />;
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
