/**
 * The user's own words, from a reply to one of the PPM Assistant's cards or their OK on its draft,
 * forwarded word for word to the card's manager chat. This is the only place that builds a
 * user-words block (`src/shared/user-words-block.ts`): the block names the card by id and carries
 * what PPM checked (the channel, the time, the draft's hash for an OK), never the card's title.
 *
 * A card no chat filed — PPM raised it itself (`payload.detected`: the handed-off work checker, a
 * manager turn that stopped) — is one the manager never saw, so the id alone tells it nothing. Such
 * a card goes along as its own block after the user-words block (`src/shared/chat-card-context.ts`):
 * its kind, title, body and listed tasks, as data.
 *
 * Forwarding is the user writing: the pair counts between the manager and every other chat start
 * again, the main Assistant session hears about it on its next turn (no turn is started for it),
 * and the session trace records which device or Telegram chat sent it.
 *
 * A card that belongs to no manager chat (a digest, a rules or budget card) has nobody to forward
 * to: a Telegram reply to one goes to the Assistant as an ordinary message instead.
 */
import { MANAGER_REPLY_CARD_KINDS, type AssistantCard } from "../../shared/assistant-cards.ts";
import type { UserWordsReference } from "../../shared/user-words-block.ts";
import { cardContextFrom, type CardContextReference } from "../../shared/chat-card-context.ts";
import type { TaskReference } from "../../shared/chat-task-ref.ts";
import type { TaskFollowupContext } from "./task-words-followup.ts";
import type { SessionDelivery } from "../../shared/session-collab.ts";
import type { DeliverUserWordsInput, DeliverUserWordsResult } from "../../server/ws/chat-user-words.ts";
import type { FollowupHandle, FollowupOrigin } from "./card-reply-followup-tracker.ts";
import { writeReplyImages, type ReplyImage, type ValidReplyImage } from "./card-reply-images.ts";
import { encodeVoicePart } from "../../shared/voice-message.ts";
import { withSentFiles, type SentFile } from "../../shared/sent-file-message.ts";
import type { CardAnswerNote, NotedCardAnswer } from "./card-answer-notes.ts";
import { unlinkSync } from "node:fs";

export interface ForwardTarget {
  sessionId: string;
  providerId: string;
  projectName: string;
  projectPath: string;
}

/** Who sent the words, for the trace: a device in PPM or a Telegram chat. */
export interface CardActor {
  channel: "ppm" | "telegram";
  deviceId?: string;
  /** The PPM browser tab the user answered from (`chat-client-id.ts`): where `open_for_user` opens. */
  clientId?: string;
  fetchSite?: string;
  telegramChatId?: string;
  /** The card's message in that Telegram chat the user replied to. */
  telegramReplyTo?: number;
  /** The user's own message in that chat (the reply itself). */
  telegramMessageId?: number;
}

export interface ForwardHow {
  actor: CardActor;
  ok?: boolean;
  /** The choice the user pressed on a card that offered several (never with `ok`). */
  choice?: { id: string; label: string };
  draftSha256?: string;
  draftTo?: string;
  /** The words answer the request the manager chat waits on (a reply to an approval or question card). */
  supersede: boolean;
  /** The manager's answer to these words goes back here once its turn ends (a reply, not an OK). */
  followUp?: FollowupOrigin;
  /** Images sent with a reply, already checked (`validateReplyImages`); written to disk only here. */
  images?: readonly ValidReplyImage[];
  /** The words were a voice message, the text its transcript (a Telegram reply; see `DeliverUserWordsInput.voice`). */
  voice?: SpokenWords;
  /** Files sent with a Telegram reply, already saved by the bridge (see `DeliverUserWordsInput.files`). */
  files?: readonly SentFile[];
}

/** A voice message the server stored and had read; the words sent are its transcript. */
export interface SpokenWords { path: string; durationSec: number }

export interface ForwardEnv {
  now(): number;
  managerTarget(card: AssistantCard): ForwardTarget | null;
  deliverUserWords(input: DeliverUserWordsInput): Promise<DeliverUserWordsResult>;
  /**
   * An ordinary message from the user to the main Assistant session, typed on Telegram; `card` is
   * the card it replies to, quoted after the words.
   */
  sendToAssistant(
    text: string, card?: AssistantCard, images?: ReadonlyArray<{ data: string; mediaType: string }>, files?: readonly SentFile[],
  ): Promise<{ ok: true } | { ok: false; error: string }>;
  /** The user wrote to this chat: its pair counts start again. */
  userWrote(sessionId: string): void;
  /**
   * Where the user wrote from (a PPM tab, a Telegram chat), so a manager's `open_for_user` opens on
   * that device. Absent where devices are not recorded.
   */
  noteDevice?(sessionId: string, actor: CardActor): void;
  mainSession(): string | null;
  /** What the user just answered, for the main Assistant session's next turn (`card-answer-notes.ts`). */
  note(assistantSessionId: string, note: CardAnswerNote): void;
  trace(sessionId: string, providerId: string, payload: Record<string, unknown>): void;
  /** Starts following the turn that will answer words sent under `clientMessageId`. */
  expectFollowup?(input: { cardId: string; clientMessageId: string; origin: FollowupOrigin; sessionId: string; reply?: string }): FollowupHandle;
  /** Likewise for words about a task, whose answer goes back under the user's own message. */
  expectTaskFollowup?(input: { clientMessageId: string; sessionId: string; context: TaskFollowupContext }): FollowupHandle;
  /** Writes a reply's images where the manager chat can read them; PPM's uploads folder by default. */
  writeImages?(images: readonly ValidReplyImage[]): ReplyImage[];
  /** Removes images written for words that never went out; nothing refers to them. */
  discardImages?(paths: readonly string[]): void;
}

function discardWritten(env: ForwardEnv, written: readonly ReplyImage[]): void {
  if (!written.length) return;
  const paths = written.map((w) => w.path);
  if (env.discardImages) return env.discardImages(paths);
  for (const p of paths) {
    try { unlinkSync(p); } catch { /* already gone */ }
  }
}

export type ForwardResult =
  /**
   * `delivered` is how the words went in (`queued`: behind the running turn, and only in that
   * process's memory until the next turn opens with them, under `clientMessageId`).
   */
  | { ok: true; to: "manager"; projectName: string; sessionId: string; delivered?: SessionDelivery; clientMessageId?: string }
  | { ok: true; to: "assistant" }
  | { ok: false; error: string };

const KIND_NAMES: Record<AssistantCard["kind"], string> = {
  needs_decision: "needs-decision", urgent: "urgent", approval: "approval", question: "question", done: "done",
  failed: "failed", digest: "morning digest", rules_note: "rules", rules_change: "rules change", budget: "messaging pause",
};

export const kindName = (card: Pick<AssistantCard, "kind">): string => KIND_NAMES[card.kind];

/**
 * The card's own block for words forwarded on it, or null: only a card PPM raised itself, which no
 * chat filed and the manager has never seen. A card a manager filed, or a chat's waiting request
 * mirrored onto a card, is already known to the chat the words go to.
 */
export function forwardedCardContext(card: Pick<AssistantCard, "id" | "kind" | "title" | "body" | "payload">): CardContextReference | null {
  if (!card.payload?.detected || card.payload.chat) return null;
  return cardContextFrom({ id: card.id, kind: card.kind, title: card.title, body: card.body, tasks: card.payload.tasks });
}

/** Whether a reply to this card goes to a manager chat rather than to the Assistant. */
export function repliesToManager(card: Pick<AssistantCard, "kind" | "sessionId">): boolean {
  return MANAGER_REPLY_CARD_KINDS.includes(card.kind) && !!card.sessionId;
}

export async function forwardUserWords(card: AssistantCard, text: string, how: ForwardHow, env: ForwardEnv): Promise<ForwardResult> {
  const { actor } = how;
  if (!repliesToManager(card)) {
    if (actor.channel !== "telegram") return { ok: false, error: "This card has no manager chat: write to the Assistant instead." };
    const project = card.projectName ? ` for ${card.projectName}` : "";
    const images = how.images?.map(({ data, mediaType }) => ({ data, mediaType }));
    // Spoken, the transcript goes as the voice part a voice message to the Assistant always carries.
    const said = how.voice ? encodeVoicePart({ path: how.voice.path, durationSec: how.voice.durationSec, transcript: text }) : text;
    // Files lead the message, so the chat draws them as attachments.
    const sent = await env.sendToAssistant(
      withSentFiles(`(My reply to the ${kindName(card)} card${project}.)\n\n${said}`, how.files ?? []), card, images?.length ? images : undefined, how.files,
    );
    return sent.ok ? { ok: true, to: "assistant" } : sent;
  }
  const target = env.managerTarget(card);
  if (!target) return { ok: false, error: "The manager chat this card came from cannot be found any more." };
  const userWords: UserWordsReference = {
    cardId: card.id, channel: actor.channel, at: new Date(env.now()).toISOString(),
    ...(how.ok ? { ok: true as const } : {}),
    ...(how.ok && how.draftSha256 ? { draftSha256: how.draftSha256, ...(how.draftTo ? { draftTo: how.draftTo } : {}) } : {}),
    ...(!how.ok && how.choice ? { choice: how.choice } : {}),
  };
  const cardContext = forwardedCardContext(card);
  // Written only now, with every check passed and the chat found: a reply that goes nowhere leaves
  // no file behind, and one whose send fails below has its files removed again.
  let written: ReplyImage[] = [];
  if (how.images?.length) {
    try {
      written = (env.writeImages ?? writeReplyImages)(how.images);
    } catch (e) {
      return { ok: false, error: `the images could not be saved (${(e as Error).message || "write failed"})` };
    }
  }
  // The id is chosen here, before the send, so the turn it opens can be followed even when the
  // provider names that turn before the send returns.
  const clientMessageId = `card-${crypto.randomUUID()}`;
  const following = how.followUp
    // The words go along so the answer can be shown beside the start of what it answers.
    ? env.expectFollowup?.({ cardId: card.id, clientMessageId, origin: how.followUp, sessionId: target.sessionId, reply: text }) ?? null
    : null;
  let delivered: DeliverUserWordsResult;
  try {
    delivered = await env.deliverUserWords({
      targetSessionId: target.sessionId, providerId: target.providerId, projectName: target.projectName,
      projectPath: target.projectPath, text, userWords, supersede: how.supersede, clientMessageId,
      ...(cardContext ? { cardContext } : {}),
      ...(written.length ? { images: written } : {}),
      ...(how.files?.length ? { files: how.files } : {}),
      ...(how.voice ? { voice: how.voice } : {}),
    });
  } catch (e) {
    // A send that threw delivered nothing: a reply left followed would wait 12 hours for a turn.
    following?.abandon();
    discardWritten(env, written);
    throw e;
  }
  if (!delivered.ok) {
    following?.abandon();
    discardWritten(env, written);
    return delivered;
  }
  following?.attach(delivered.delivered);
  env.userWrote(delivered.sessionId);
  env.noteDevice?.(delivered.sessionId, actor);
  env.trace(delivered.sessionId, target.providerId, {
    cardId: card.id, channel: actor.channel, ok: how.ok === true,
    ...(how.choice ? { choice: how.choice.id } : {}),
    ...(written.length ? { imageCount: written.length } : {}),
    ...(how.files?.length ? { fileCount: how.files.length } : {}),
    ...(how.voice ? { voice: true } : {}),
    ...(actor.deviceId ? { deviceId: actor.deviceId } : {}),
    ...(actor.fetchSite ? { fetchSite: actor.fetchSite } : {}),
    ...(actor.telegramChatId ? { telegramChatId: actor.telegramChatId } : {}),
  });
  const main = env.mainSession();
  if (main) {
    const answer: NotedCardAnswer = how.ok
      ? { type: "ok", ...(how.draftSha256 ? { draftTo: how.draftTo ?? card.payload.draft?.to ?? "" } : {}) }
      : how.choice
        ? { type: "choice", id: how.choice.id, label: how.choice.label }
        : { type: "reply", text, ...(how.voice ? { voice: true } : {}), ...(written.length ? { images: written.length } : {}) };
    env.note(main, {
      kind: "card", cardId: card.id, at: env.now(), channel: actor.channel, answer,
      projectName: target.projectName, to: card.payload.chat ? "chat" : "manager",
    });
  }
  return {
    ok: true, to: "manager", projectName: target.projectName, sessionId: delivered.sessionId,
    delivered: delivered.delivered, clientMessageId: delivered.clientMessageId,
  };
}

/** The user's words about one task, sent to the chat working on it (Telegram's "Message about this task"). */
export interface TaskWordsInput {
  text: string;
  /** The chat working on the task: its handed-off chat, else the project's manager chat. */
  target: ForwardTarget;
  /** The task, as the store has it now (`resolveTaskRef`). */
  taskRef: TaskReference;
  /**
   * Which chat `target` is. Only the manager chat gets the task's block: it works on many tasks, so
   * the words must say which one. A chat the task was handed off to works on that task alone.
   */
  chatKind: "manager" | "child";
  actor: CardActor;
  /** Where the chat's answer goes back once the turn that reads the words ends (Telegram). */
  followUp?: TaskFollowupContext;
  /** The words were a voice message, `text` its transcript. */
  voice?: SpokenWords;
  /** Files sent with the words from Telegram, already saved by the bridge. */
  files?: readonly SentFile[];
}

export type TaskWordsResult =
  | { ok: true; sessionId: string; delivered?: SessionDelivery }
  | { ok: false; error: string };

/**
 * Forwards what the user typed about a task, word for word, to the chat working on it. Like a card
 * reply it carries a user-words block (no card is named, the channel and time are), and for the
 * manager chat the task's block after it, so the manager knows which of its tasks the words are
 * about (a handed-off chat gets none, see {@link TaskWordsInput.chatKind}). The words wait behind
 * any request the chat has open rather than answering it: the user wrote about the task, not to
 * that request.
 */
export async function forwardUserWordsAboutTask(input: TaskWordsInput, env: ForwardEnv): Promise<TaskWordsResult> {
  const { actor, target, taskRef } = input;
  const userWords: UserWordsReference = { channel: actor.channel, at: new Date(env.now()).toISOString() };
  // Chosen before the send, so the turn the words open can be followed even when the provider
  // names it before the send returns.
  const clientMessageId = `card-${crypto.randomUUID()}`;
  const following = input.followUp
    ? env.expectTaskFollowup?.({ clientMessageId, sessionId: target.sessionId, context: input.followUp }) ?? null
    : null;
  let delivered: DeliverUserWordsResult;
  try {
    delivered = await env.deliverUserWords({
      targetSessionId: target.sessionId, providerId: target.providerId, projectName: target.projectName,
      projectPath: target.projectPath, text: input.text, userWords, supersede: false, clientMessageId,
      ...(input.chatKind === "manager" ? { taskRefs: [taskRef] } : {}),
      ...(input.files?.length ? { files: input.files } : {}),
      ...(input.voice ? { voice: input.voice } : {}),
    });
  } catch (e) {
    following?.abandon();
    throw e;
  }
  if (!delivered.ok) {
    following?.abandon();
    return delivered;
  }
  following?.attach(delivered.delivered);
  env.userWrote(delivered.sessionId);
  env.noteDevice?.(delivered.sessionId, actor);
  env.trace(delivered.sessionId, target.providerId, {
    taskId: taskRef.taskId, channel: actor.channel,
    ...(input.files?.length ? { fileCount: input.files.length } : {}),
    ...(input.voice ? { voice: true } : {}),
    ...(actor.telegramChatId ? { telegramChatId: actor.telegramChatId } : {}),
    ...(actor.deviceId ? { deviceId: actor.deviceId } : {}),
  });
  const main = env.mainSession();
  if (main) {
    env.note(main, {
      kind: "task", at: env.now(), channel: actor.channel, taskRef: taskRef.ref, taskId: taskRef.taskId,
      projectName: target.projectName, voice: !!input.voice, to: input.chatKind === "manager" ? "manager" : "child",
    });
  }
  return { ok: true, sessionId: delivered.sessionId, delivered: delivered.delivered };
}
