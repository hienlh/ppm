/**
 * Voice replies on Telegram: when the Assistant's answer to a voice note sent from Telegram has been
 * read aloud (`voice-reply:ready`), the bot sends it as a voice note, as a reply to the newest
 * message of that answer (named when its turn ended: `anchor`), after the answer itself — it goes
 * through the chat's send lane, behind the answer's own messages.
 *
 * Silent: the written answer already rang the phone a few seconds earlier. Marked as AI speech in
 * a small caption (the model's license asks that machine-made speech say so). Never re-sent when
 * Telegram may already have it (`maybeSent`, a 5xx): a lost voice note costs nothing, the text is there.
 */
import { readFileSync } from "node:fs";
import { basename } from "node:path";
import { telegramChatsBoundTo } from "../assistant-hub/assistant-hub-db.ts";
import { createLogger } from "../logger.ts";
import { voiceReplyCaption } from "../../shared/voice-reply-settings.ts";
import type { VoiceReplyReadyEvent } from "../../shared/voice-reply-events.ts";
import { canSendTo } from "./assistant-telegram-access.ts";
import { anchoredAnswerMessage } from "./assistant-telegram-own-answers.ts";
import { outcomeOf, type AssistantTelegramSendQueue } from "./assistant-telegram-send-queue.ts";

const log = createLogger("assistant-telegram");

export interface TelegramVoiceReplyDeps {
  queue: AssistantTelegramSendQueue;
  /** The connected chats bound to a session. */
  chatsFor?: (sessionId: string) => string[];
  readAudio?: (path: string) => Uint8Array;
}

export function deliverTelegramVoiceReply(e: VoiceReplyReadyEvent, deps: TelegramVoiceReplyDeps): number {
  if (e.source !== "telegram" || !e.telegramReady) return 0;
  const chats = (deps.chatsFor ?? ((id) => telegramChatsBoundTo(id).filter(canSendTo)))(e.sessionId);
  if (!chats.length) return 0;
  let bytes: Uint8Array;
  try {
    bytes = (deps.readAudio ?? ((p) => new Uint8Array(readFileSync(p))))(e.path);
  } catch (err) {
    log.warn(`voice reply not sent: its audio could not be read (${(err as Error).message})`);
    return 0;
  }
  for (const chatId of chats) {
    let attempts = 0;
    deps.queue.enqueue(chatId, {
      final: false,
      label: "voice reply",
      run: async (client) => {
        attempts++;
        // The answer of the turn this reply was made for, not whatever answer is newest by now.
        const replyTo = anchoredAnswerMessage(chatId, e.anchor);
        const res = await client.sendVoice(
          chatId,
          { bytes, filename: basename(e.path), durationSec: e.durationSec, caption: voiceReplyCaption(e.lang) },
          { silent: true, ...(replyTo ? { replyTo } : {}) },
        );
        if (!res.ok && "maybeSent" in res && res.maybeSent) return { kind: "failed", why: "may already have arrived; not sent again" };
        // A 5xx page may have been delivered all the same; only a refusal that sent nothing is retried.
        if (!res.ok && "errorCode" in res && res.errorCode !== null && res.errorCode >= 500) {
          return { kind: "failed", why: `${res.errorCode}; not sent again` };
        }
        return outcomeOf(res, attempts);
      },
    });
  }
  return chats.length;
}
