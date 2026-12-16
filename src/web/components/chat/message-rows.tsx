/**
 * The rows of a transcript: one per rendered message, each a bubble with its action bar.
 *
 * Shared by the live list and the history window (a block of older turns shown on their own
 * after a jump), so both draw a message the same way. Everything a row needs that depends on its
 * neighbours — whether it closes an assistant turn, what Copy gathers, whether the message a
 * reply quotes is loaded — is worked out here from the list it is given.
 */
import { Fragment, useMemo, type ReactNode } from "react";
import { lateResults, liveMessageIds } from "@/lib/chat-run";
import { LateResultsContext, OutcomeUnknownContext } from "./late-results-context";
import type { ReplyReference } from "../../../shared/chat-reply";
import { decodeMessageBlocks } from "../../../shared/chat-message-blocks";
import { isRealPromptMessage, promptTextOf } from "../../../shared/user-prompt-kind";
import type { ChatMessage } from "../../../types/chat";
import type { VersionGroup } from "../../../types/api";
import type { BashPartialEntry } from "../../hooks/use-chat";
import type { TurnFileChange } from "@/lib/aggregate-turn-file-changes";
import { knownTurnId } from "@/lib/resolve-turn-id";
import type { SessionTurn } from "@/lib/session-turns";
import { RenderErrorBoundary } from "@/components/shared/markdown-error-boundary";
import { resolveReplyMessage } from "./message-reply-reference";
import { MessageBubble, assistantMessageText } from "./message-bubble";
import { CompactionDivider } from "./compaction-divider";
import { userAnchorKey } from "./scroll-row-anchor";
import { voicePathBefore } from "./message-listen-button";

/** The recording behind the answer ending at `idx`, decoded once per user message object. */
const voicePaths = new WeakMap<ChatMessage, string | null>();
function listenVoicePathOf(rows: ChatMessage[], idx: number): string | undefined {
  let j = idx;
  while (j >= 0 && rows[j]!.role === "assistant") j--;
  const user = rows[j];
  if (!user) return undefined;
  let path = voicePaths.get(user);
  if (path === undefined) { path = voicePathBefore(rows, idx) ?? null; voicePaths.set(user, path); }
  return path ?? undefined;
}

/** A user message's anchor key, once per message object (rows keep their objects across flushes). */
const anchorKeys = new WeakMap<ChatMessage, string>();
function anchorKeyOf(msg: ChatMessage): string | undefined {
  if (msg.role !== "user") return undefined;
  let key = anchorKeys.get(msg);
  if (!key) { key = userAnchorKey(decodeMessageBlocks(msg.content).content.trim()); anchorKeys.set(msg, key); }
  return key;
}

export interface MessageRowsProps {
  /** The messages to draw, already filtered to the ones that render. */
  rows: ChatMessage[];
  /** 1-based user-message ordinal per row (0 for other roles); see `userMessageOrdinals`. */
  userOrdinals: number[];
  userOrdinalOffset: number;
  versionMap?: Record<number, VersionGroup>;
  editingMsgId?: string;
  /** File changes per turn, keyed by the row index of the turn's last assistant message. */
  turnChanges?: Map<number, TurnFileChange[]>;
  /** The turn each change pill closes, keyed the same way. */
  rollupTurns?: Map<number, SessionTurn>;
  isStreaming: boolean;
  /** Turns a stored page read as running: whether the chat is still on them, or has moved on. */
  pageTurns?: ReadonlyMap<string, "running" | "unknown">;
  projectName?: string;
  sessionId?: string;
  providerId?: string;
  historyPredecessorId: string | null;
  /** Reply is offered only where this is given. */
  onReply?: (message: ChatMessage) => void;
  onJumpToReply?: (reply: ReplyReference) => void;
  onJumpToEdit?: (editRef: string) => void;
  onFork?: (content: string, messageId: string | undefined) => void;
  onEdit?: (content: string, messageId: string | undefined, ownMsgId?: string) => void;
  onDismiss?: (messageId: string) => void;
  onNavigateVersion?: (sessionId: string) => void;
  bashPartialOutput?: React.RefObject<Map<string, BashPartialEntry>>;
  /** Rows not drawn (a host's filter); they keep their index, so neighbours read the same. */
  hidden?: ReadonlySet<string>;
  /** A host's items drawn right before the row at that index (see `chat-timeline-extension.ts`). */
  before?: ReadonlyMap<number, ReactNode[]>;
}

/**
 * Which rows open a turn: the first row of each turn id. A message in no turn (a compaction
 * marker inside a turn) does not end the turn around it, so the row after it is not a second start.
 */
function turnStarts(rows: ChatMessage[]): (string | undefined)[] {
  let current: string | undefined;
  return rows.map((msg) => {
    if (!msg.turnId || msg.turnId === current) return undefined;
    current = msg.turnId;
    return msg.turnId;
  });
}

/**
 * Whether the assistant message at `idx` opens the answer to a voice message sent as heard: the
 * message before its run is the user's, carries a hints block (which asked for the "Hiểu là"
 * line), and no earlier message of the run has text. Only such an answer gets "AI hiểu".
 */
export function opensVoiceAnswer(rows: readonly ChatMessage[], idx: number): boolean {
  if (rows[idx]?.role !== "assistant") return false;
  let j = idx - 1;
  for (; j >= 0 && rows[j]!.role === "assistant"; j--) if (assistantMessageText(rows[j]!)) return false;
  const user = rows[j];
  return !!user && user.role === "user" && !!decodeMessageBlocks(user.content).voiceHints;
}

/** What the user prompted (null when not a real prompt), cached per message object. */
const turnPrompts = new WeakMap<ChatMessage, string | null>();
export function turnPromptOf(msg: ChatMessage): string | null {
  if (msg.role !== "user") return null;
  if (turnPrompts.has(msg)) return turnPrompts.get(msg)!;
  const prompt = isRealPromptMessage(msg) ? promptTextOf(msg.content) : null;
  turnPrompts.set(msg, prompt);
  return prompt;
}

/**
 * Maps the row index of each turn's last assistant message to the user prompt that opened the
 * turn (or `null` when that prompt is absent from `rows`, e.g. a history slice opening mid-turn
 * on an assistant message that still carries a `turnId`).
 *
 * One entry per turn, so a turn with several assistant blocks — even across a compaction divider,
 * system notice, non-prompt user record, or steered Codex message of the same turn — shows one
 * Bookmark button on its last assistant message.
 */
export function turnBookmarkOwners(rows: readonly ChatMessage[]): Map<number, ChatMessage | null> {
  interface Slot {
    owner: ChatMessage | null;
    turnId: string | undefined;
    lastAssistantIdx: number;
  }
  const slots: Slot[] = [];
  let current: Slot | null = null;
  for (let i = 0; i < rows.length; i++) {
    const msg = rows[i]!;
    const msgTurnId = knownTurnId(msg);
    if (turnPromptOf(msg) !== null) {
      // A steered Codex message reads as a prompt but carries the same turnId as the
      // opening prompt it joined — keep it in that turn so there is still one button.
      if (current && msgTurnId && current.turnId && msgTurnId === current.turnId) {
        continue;
      }
      current = { owner: msg, turnId: msgTurnId, lastAssistantIdx: -1 };
      slots.push(current);
      continue;
    }
    if (msg.role === "assistant" && !msg.synthetic) {
      // An assistant message whose stamped turnId disagrees with the open slot (e.g. a
      // history slice missing its prompt, or a different turn after an unanswered prompt)
      // starts a promptless slot of its own so it never borrows another turn's prompt.
      if (msgTurnId && (!current || (current.turnId && msgTurnId !== current.turnId))) {
        current = { owner: null, turnId: msgTurnId, lastAssistantIdx: i };
        slots.push(current);
        continue;
      }
      if (current) {
        if (!current.turnId && msgTurnId) current.turnId = msgTurnId;
        current.lastAssistantIdx = i;
      }
    }
  }
  const out = new Map<number, ChatMessage | null>();
  for (const slot of slots) {
    if (slot.lastAssistantIdx >= 0) out.set(slot.lastAssistantIdx, slot.owner);
  }
  return out;
}

/** Fallback bookmark label text when a turn's user prompt is absent from `rows`: visible text
 *  from this turn's assistant run (matching `msg.turnId` so another turn's text is never mixed in). */
function fallbackAnswerBookmarkText(rows: readonly ChatMessage[], idx: number): string {
  const turnId = rows[idx]!.turnId;
  const parts: string[] = [];
  for (let j = idx; j >= 0 && rows[j]!.role === "assistant"; j--) {
    const cur = rows[j]!;
    if (turnId && cur.turnId && cur.turnId !== turnId) break;
    const t = assistantMessageText(cur);
    if (t) parts.unshift(t);
  }
  return parts.join("\n\n");
}

export function MessageRows({
  rows, userOrdinals, userOrdinalOffset, versionMap, editingMsgId, turnChanges, rollupTurns, isStreaming,
  projectName, sessionId, providerId, historyPredecessorId, onReply, onJumpToReply, onJumpToEdit,
  onFork, onEdit, onDismiss, onNavigateVersion, bashPartialOutput, hidden, before, pageTurns,
}: MessageRowsProps) {
  const starts = turnStarts(rows);
  // One map until a new late result arrives, so a streamed flush redraws no other message.
  const found = lateResults(rows);
  const lateKey = [...found.keys()].join();
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const late = useMemo(() => found, [lateKey]);
  const live = liveMessageIds(rows, isStreaming);
  const bookmarkOwners = turnBookmarkOwners(rows);
  return (
    <LateResultsContext.Provider value={late}>
      {rows.map((msg, globalIdx) => {
        const extras = before?.get(globalIdx);
        const extrasNode = extras?.length ? extras : null;
        if (hidden?.has(msg.id)) return extrasNode ? <Fragment key={msg.id}>{extrasNode}</Fragment> : null;
        const prevMsg = globalIdx > 0 ? rows[globalIdx - 1] : undefined;
        // User-message ordinal (1-based) — stable version-group anchor across forks.
        const localOrdinal = userOrdinals[globalIdx] ?? 0;
        const versionOrdinal = localOrdinal ? localOrdinal + userOrdinalOffset : 0;
        // Resolved here rather than deeper down so the ordinal→group lookup
        // happens once per message instead of being threaded through bubbles.
        const versionGroup = versionOrdinal ? versionMap?.[versionOrdinal] : undefined;
        // Highlight the user message armed for edit (matched by its own id).
        const isEditing = msg.role === "user" && editingMsgId != null && msg.id === editingMsgId;
        // An assistant turn spans multiple consecutive assistant messages (text +
        // tool segments). Show the action bar only on the last one of the run.
        const nextMsg = rows[globalIdx + 1];
        const isLastAssistantInTurn = msg.role === "assistant" && nextMsg?.role !== "assistant";
        // Copy gathers the whole turn: walk back over consecutive assistant
        // messages and join their visible text (tool-only segments contribute nothing).
        let turnCopyText: string | undefined;
        let turnReplyMessage: ChatMessage | undefined;
        if (isLastAssistantInTurn) {
          const parts: string[] = [];
          for (let j = globalIdx; j >= 0 && rows[j]!.role === "assistant"; j--) {
            const t = assistantMessageText(rows[j]!);
            if (t) {
              parts.unshift(t);
              turnReplyMessage ??= rows[j]!;
            }
          }
          turnCopyText = parts.join("\n\n");
        }
        // A boolean rather than a lookup the bubble calls while rendering: it has to change
        // when older history brings the quoted message in, and not on every streamed flush.
        const replyTo = msg.role === "user" ? decodeMessageBlocks(msg.content).replyTo : null;
        const replyAvailable = replyTo ? !!resolveReplyMessage(rows, replyTo, sessionId, providerId) : undefined;
        // A part that only brought results back draws nothing: an empty row would leave a second gap between the calls around it.
        const silent = msg.role === "assistant" && !isLastAssistantInTurn && !msg.compaction && !starts[globalIdx]
          && !!msg.events?.length && msg.events.every((e) => e.type === "tool_result");
        if (silent) return extrasNode ? <Fragment key={msg.id}>{extrasNode}</Fragment> : null;
        const pageTurn = msg.turnId ? pageTurns?.get(msg.turnId) : undefined;
        const showTurnBookmark = isLastAssistantInTurn && bookmarkOwners.has(globalIdx);
        const turnBookmarkOwner = showTurnBookmark ? bookmarkOwners.get(globalIdx) ?? undefined : undefined;
        const turnBookmarkText = showTurnBookmark
          ? (turnBookmarkOwner ? turnPromptOf(turnBookmarkOwner) : null) || fallbackAnswerBookmarkText(rows, globalIdx)
          : undefined;
        const row = (
          <div
            key={msg.id}
            data-msg-index={globalIdx}
            data-msg-id={msg.id}
            data-turn-start={starts[globalIdx]}
            data-anchor-key={anchorKeyOf(msg)}
            className="px-4 pt-4 select-none"
          >
            {/* Above the summary rather than beside it: the rule is what marks
                where the conversation was cut, and the summary is the first
                message on the new side of it. */}
            {msg.compaction && <CompactionDivider compaction={msg.compaction} />}
            <OutcomeUnknownContext.Provider value={pageTurn === "unknown"}>
            <RenderErrorBoundary fallbackContent={msg.content}>
              <MessageBubble
                message={msg}
                onReply={onReply && sessionId && providerId && (msg.role !== "assistant" || turnReplyMessage)
                  ? onReply
                  : undefined}
                replyTarget={turnReplyMessage}
                onJumpToReply={onJumpToReply}
                replyAvailable={replyAvailable}
                isStreaming={isStreaming && msg.id.startsWith("streaming-")}
                turnRunning={live.has(msg.id) || pageTurn === "running"}
                voiceAnswer={opensVoiceAnswer(rows, globalIdx)}
                isLastAssistantInTurn={isLastAssistantInTurn}
                turnCopyText={turnCopyText}
                turnChanges={isLastAssistantInTurn ? turnChanges?.get(globalIdx) : undefined}
                turn={isLastAssistantInTurn ? rollupTurns?.get(globalIdx) : undefined}
                showTurnBookmark={showTurnBookmark}
                turnBookmarkOwner={turnBookmarkOwner}
                turnBookmarkText={turnBookmarkText}
                onJumpToEdit={onJumpToEdit}
                projectName={projectName}
                onFork={msg.role === "user" ? onFork : undefined}
                onEdit={msg.role === "user" ? onEdit : undefined}
                isEditing={isEditing}
                onDismiss={msg.role === "system" ? onDismiss : undefined}
                prevMsgId={prevMsg ? prevMsg.sdkUuid ?? prevMsg.id : historyPredecessorId ?? undefined}
                sessionId={sessionId}
                providerId={providerId}
                versionGroup={versionGroup}
                onNavigateVersion={onNavigateVersion}
                versionNavDisabled={isStreaming}
                bashPartialOutput={bashPartialOutput}
                listenVoicePath={isLastAssistantInTurn ? listenVoicePathOf(rows, globalIdx) : undefined}
              />
            </RenderErrorBoundary>
            </OutcomeUnknownContext.Provider>
          </div>
        );
        // Always the same keyed fragment, so an item arriving above a row never remounts the row.
        return <Fragment key={msg.id}>{extrasNode}{row}</Fragment>;
      })}
    </LateResultsContext.Provider>
  );
}
