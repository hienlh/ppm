/**
 * One message of the transcript: a user bubble, a system notice, or an assistant reply with its
 * events and, on the last message of a turn, the action bar. Memoised: a streamed flush replaces
 * only the newest message, so only its bubble may draw again.
 */
import { memo } from "react";
import type { ReplyReference } from "../../../shared/chat-reply";
import type { ChatMessage } from "../../../types/chat";
import type { VersionGroup } from "../../../types/api";
import type { BashPartialEntry } from "../../hooks/use-chat";
import type { TurnFileChange } from "@/lib/aggregate-turn-file-changes";
import type { SessionTurn } from "@/lib/session-turns";
import { AlertCircle, XCircle } from "@/lib/icons";
import { createReplyReference } from "./message-reply-reference";
import { isRealPromptMessage } from "../../../shared/user-prompt-kind";
import { TurnChangeRollup } from "./turn-change-rollup";
import { TurnCostWarning } from "./turn-cost-warning";
import { MarkdownContent } from "./message-markdown";
import { splitAnswerOpening, VoiceUnderstoodLine } from "./voice-understood-line";
import { CHAT_MESSAGE_TEXT } from "@/lib/chat-message-text";
import { UserBubble } from "./message-user-bubble";
import { InterleavedEvents } from "./message-events";

/** Visible assistant text of a single message — text events only (skips tool cards),
 *  falling back to raw content when there are no events. */
export function assistantMessageText(msg: ChatMessage): string {
  return msg.events?.length
    ? msg.events.filter((e) => e.type === "text").map((e) => e.content).join("")
    : msg.content;
}

/** Turn identity for bookmarking from an assistant message: prefer the opening prompt (which
 *  carries `clientId` on live turns), falling back to the assistant message's own fields. */
function turnBookmarkMessage(
  owner: ChatMessage | undefined,
  assistant: ChatMessage,
): Pick<ChatMessage, "turnId" | "turnN" | "clientId" | "sdkUuid"> {
  if (!owner) return assistant;
  return {
    turnId: owner.turnId ?? assistant.turnId,
    turnN: owner.turnN ?? assistant.turnN,
    clientId: owner.clientId,
    sdkUuid: owner.sdkUuid ?? assistant.sdkUuid,
  };
}

export const MessageBubble = memo(function MessageBubble({ message, isStreaming, turnRunning, voiceAnswer, isLastAssistantInTurn, turnCopyText, turnChanges, turn, showTurnBookmark, turnBookmarkOwner, turnBookmarkText, onJumpToEdit, projectName, onFork, onEdit, actionsLocked, isEditing, onDismiss, prevMsgId, sessionId, providerId, versionGroup, onNavigateVersion, versionNavDisabled, bashPartialOutput, onReply, replyTarget, onJumpToReply, replyAvailable, listenVoicePath }: {
  onReply?: (message: ChatMessage) => void;
  /** Assistant only: the recording of the voice message this answer replies to, for Listen. */
  listenVoicePath?: string;
  /** Assistant only: the message of this turn that Reply quotes, which may be an earlier one. */
  replyTarget?: ChatMessage;
  onJumpToReply?: (reply: ReplyReference) => void;
  /** Whether the message this one quotes is in the list; undefined when it quotes none. */
  replyAvailable?: boolean;
  message: ChatMessage; isStreaming: boolean;
  /** Assistant only: the turn these calls belong to is still running. */
  turnRunning?: boolean;
  isLastAssistantInTurn?: boolean; turnCopyText?: string; projectName?: string;
  /** Assistant only: this message opens the answer to a voice message sent as heard, so its "Hiểu là" line is drawn. */
  voiceAnswer?: boolean;
  /** Files this turn changed — drives the action-bar change pill. */
  turnChanges?: TurnFileChange[];
  /** The turn this message closes: what the change tray's "Revert turn" puts back. */
  turn?: SessionTurn;
  /** Assistant only: true on the last assistant message of a turn that can be bookmarked. */
  showTurnBookmark?: boolean;
  /** Assistant only: the user prompt that opened this turn, when loaded in the list. */
  turnBookmarkOwner?: ChatMessage;
  /** Opening prompt text for the turn's bookmark label (assistant button, and steered user messages). */
  turnBookmarkText?: string;
  onJumpToEdit?: (editRef: string) => void;
  onFork?: (content: string, messageId: string | undefined) => void;
  onEdit?: (content: string, messageId: string | undefined, ownMsgId?: string) => void;
  /** A turn is running: a user message's Edit and Fork are dimmed. (Not `isStreaming`, which is about this message.) */
  actionsLocked?: boolean;
  isEditing?: boolean;
  onDismiss?: (messageId: string) => void;
  prevMsgId?: string;
  sessionId?: string;
  providerId?: string;
  versionGroup?: VersionGroup;
  onNavigateVersion?: (sessionId: string) => void;
  versionNavDisabled?: boolean;
  bashPartialOutput?: React.RefObject<Map<string, BashPartialEntry>>;
}) {
  if (message.role === "user") {
    // Only a prompt the person sent carries turn chips, a turn link, Edit and Fork: a compaction
    // summary or a notification the CLI wrote may quote a references block, but it references nothing.
    const prompt = isRealPromptMessage(message);
    const handleFork = onFork && prompt ? () => onFork(message.content, prevMsgId) : undefined;
    const handleEdit = onEdit && prompt ? () => onEdit(message.content, prevMsgId, message.id) : undefined;
    return (
      <UserBubble
        content={message.content}
        peer={message.peer}
        messageId={message.id}
        prompt={prompt}
        turn={prompt ? message : undefined}
        bookmarkText={turnBookmarkText}
        timestamp={message.timestamp}
        projectName={projectName}
        onReply={onReply && createReplyReference(message, sessionId ?? "", providerId ?? "") ? () => onReply(message) : undefined}
        onJumpToReply={onJumpToReply}
        replyAvailable={replyAvailable}
        onFork={handleFork}
        onEdit={handleEdit}
        actionsLocked={actionsLocked}
        isEditing={isEditing}
        sessionId={sessionId}
        providerId={providerId}
        versionGroup={versionGroup}
        onNavigateVersion={onNavigateVersion}
        versionNavDisabled={versionNavDisabled}
      />
    );
  }

  // Where a turn read straight from the transcript was compacted: a marker, not an error.
  if (message.role === "system" && message.synthetic) {
    return (
      <div className="flex items-center gap-2 text-xs text-text-subtle" role="separator">
        <span className="h-px flex-1 bg-border" />
        Context compacted here
        <span className="h-px flex-1 bg-border" />
      </div>
    );
  }

  if (message.role === "system") {
    return (
      <div className="group flex items-center gap-2 rounded-lg bg-error/10 border border-error/20 px-3 py-2 text-sm text-error">
        <AlertCircle className="size-4 shrink-0" />
        <p className="flex-1">{message.content}</p>
        {onDismiss && (
          <button
            type="button"
            onClick={() => onDismiss(message.id)}
            aria-label="Dismiss"
            title="Dismiss"
            className="shrink-0 rounded p-1 text-error/70 hover:text-error hover:bg-error/15 md:opacity-0 md:group-hover:opacity-100"
          >
            <XCircle className="size-4" />
          </button>
        )}
      </div>
    );
  }

  // Assistant message — render events in order (text interleaved with tool calls)
  return (
    <div className="msg-events flex flex-col gap-2">
      {message.events && message.events.length > 0
        ? <InterleavedEvents events={message.events} isStreaming={isStreaming} turnRunning={turnRunning} projectName={projectName} bashPartialOutput={bashPartialOutput} voiceAnswer={voiceAnswer} />
        : message.content && (
            <AnswerText content={message.content} projectName={projectName} voiceAnswer={voiceAnswer} />
          )}
      {/* Cost notice sits above the action bar so it reads as part of the finished turn */}
      {!isStreaming && isLastAssistantInTurn && message.usage && (
        <TurnCostWarning usage={message.usage} />
      )}
      {/* Action bar: only on the last assistant message of the turn, after streaming ends */}
      {!isStreaming && isLastAssistantInTurn && (
        <TurnChangeRollup
          onReply={onReply && replyTarget ? () => onReply(replyTarget) : undefined}
          timestamp={message.timestamp}
          content={turnCopyText ?? assistantMessageText(message)}
          changes={turnChanges}
          turn={turn}
          onJumpToEdit={onJumpToEdit}
          listen={sessionId ? {
            sessionId, projectName, text: turnCopyText ?? assistantMessageText(message),
            ...(message.turnId ? { turnId: message.turnId } : {}), ...(listenVoicePath ? { voicePath: listenVoicePath } : {}),
          } : undefined}
          bookmark={showTurnBookmark && turnBookmarkText && projectName && sessionId && (providerId === "claude" || providerId === "codex") ? {
            message: turnBookmarkMessage(turnBookmarkOwner, message),
            text: turnBookmarkText,
            projectName,
            sessionId,
            providerId,
          } : undefined}
        />
      )}
    </div>
  );
});

/** An answer given as one text: its "Hiểu là" opening (if any) as a line of its own, then the rest. */
function AnswerText({ content, projectName, voiceAnswer }: { content: string; projectName?: string; voiceAnswer?: boolean }) {
  const opening = voiceAnswer ? splitAnswerOpening(content) : { pairs: null, rest: content };
  return (
    <div className={`${CHAT_MESSAGE_TEXT} text-text-primary select-text`}>
      {opening.pairs && <VoiceUnderstoodLine pairs={opening.pairs} />}
      {opening.rest && <MarkdownContent content={opening.rest} projectName={projectName} />}
    </div>
  );
}
