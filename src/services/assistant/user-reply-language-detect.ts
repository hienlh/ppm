/**
 * Which language the user writes to the chats that work for them (a manager chat, the PPM
 * Assistant), read from one message of their own words. The rule those chats follow named no
 * language ("the language of the user's own words"), and once an auto-compaction summarised away
 * a chat's own answers in Vietnamese, turns that another chat or PPM started were answered in
 * English: the user's words left in view were often a bare "OK" or a draft they corrected for
 * someone outside, written in that person's language. So the language is read only from words
 * that say something, never from a press of OK or a choice, and English only from words typed
 * straight into the chat that quote nothing (a reply to a card may be the corrected draft itself).
 *
 * Pure: no store, no clock, so every case is unit-tested. Unknown is null, and the caller keeps
 * what it knew before.
 */
import { decodeMessageBlocks } from "../../shared/chat-message-blocks.ts";
import { splitVoiceMessage } from "../../shared/voice-message.ts";

export type ReplyLanguage = "Vietnamese" | "English";

/**
 * Letters only Vietnamese uses among the languages a user is likely to write: `â`, `ê`, `ô`, `à`,
 * `é`… are left out because French, Portuguese and Spanish write them too.
 */
const VIETNAMESE_ONLY = /[ăđơưạảằắẳẵặầấẩẫậẹẻẽềếểễệỉịĩọỏồốổỗộờớởỡợụủũừứửữựỳỵỷỹ]/giu;
/** Every accented letter Vietnamese writes, the shared ones included. */
const VIETNAMESE_ACCENTED = /[ăâđêôơưàáảãạằắẳẵặầấẩẫậèéẻẽẹềếểễệìíỉĩịòóỏõọồốổỗộờớởỡợùúủũụừứửữựỳýỷỹỵ]/giu;
/**
 * Common Vietnamese words: a text whose accents French or Spanish could also have written ("này
 * giúp anh" has only `à` and `ú`) counts as Vietnamese when it holds one of them.
 */
const VIETNAMESE_WORDS = new Set([
  "anh", "em", "này", "không", "được", "nhé", "nha", "đi", "cho", "là", "của", "với", "thì", "mà", "rồi", "chưa",
  "có", "giúp", "làm", "gì", "sao", "vậy", "ạ", "nhỉ", "thế", "và", "các", "những", "đã", "sẽ", "cần", "xem",
]);

/** Words that make a run of ASCII text English rather than a name, a command or unaccented Vietnamese. */
const ENGLISH_WORDS = new Set([
  "the", "and", "to", "is", "are", "was", "you", "it", "of", "for", "please", "that", "this", "with", "can",
  "what", "why", "how", "not", "do", "does", "i", "we", "my", "your", "should", "would", "could", "have", "has",
  "in", "on", "be", "if", "but", "or", "there", "them", "they", "will", "just", "about",
]);

const MIN_VIETNAMESE_LETTERS = 2;
/** Vietnamese-only letters per word: measured 0.25–0.58 on real Vietnamese, ≤ 0.05 on English quoting a name. */
const MIN_VIETNAMESE_RATIO = 0.15;
const MIN_WORDS = 2;
const MIN_ENGLISH_WORDS = 8;
const MIN_ENGLISH_FUNCTION_WORDS = 3;
/** Quotes, code and quoted lines: text that carries one is likely words meant for someone else. */
const QUOTING = /["“”`]|^\s*>/mu;

const words = (text: string): string[] => text.split(/\s+/u).filter((w) => /\p{L}/u.test(w));

/** The language of one piece of the user's text, or null when it does not say. */
export function detectReplyLanguage(text: string, opts: { englishAllowed: boolean }): ReplyLanguage | null {
  const body = text.normalize("NFC").trim();
  const all = words(body);
  if (all.length < MIN_WORDS) return null;
  const accented = (body.match(VIETNAMESE_ACCENTED) ?? []).length;
  if (accented >= MIN_VIETNAMESE_LETTERS && accented / all.length >= MIN_VIETNAMESE_RATIO) {
    const own = (body.match(VIETNAMESE_ONLY) ?? []).length > 0;
    if (own || all.some((w) => VIETNAMESE_WORDS.has(w.toLowerCase().replace(/[^\p{L}]/gu, "")))) return "Vietnamese";
  }
  if (!opts.englishAllowed || accented > 0 || QUOTING.test(body)) return null;
  if (all.length < MIN_ENGLISH_WORDS) return null;
  const plain = all.map((w) => w.toLowerCase().replace(/[^a-z']/g, ""));
  if (plain.filter((w) => /^[a-z']+$/.test(w)).length / all.length < 0.8) return null;
  return plain.filter((w) => ENGLISH_WORDS.has(w)).length >= MIN_ENGLISH_FUNCTION_WORDS ? "English" : null;
}

/** Where a message came from, as `ChatService` names it (`TraceOrigin`). */
type Origin = string | undefined;

/** Origins of what the user types themself: in a PPM chat, or on Telegram to the Assistant. */
const TYPED = new Set(["ws", "telegram"]);

/** A whole line PPM writes around the user's words: a `[…]` marker, or a `(…)` note for the model. */
const PPM_LINE = /^[^\S\r\n]*(?:\[[^\]\r\n]*\]|\([^\r\n]*\))[^\S\r\n]*$/gm;
/** The several-files marker, which spans lines (`sent-file-message.ts`). */
const FILES_MARKER = /^\[Attached files:\n[\s\S]*?\n\]$/gm;

/**
 * The user's own text in a message body: a voice message's transcript without its marker and the
 * English note PPM writes for the model, and none of PPM's file markers, file notes or the "(My
 * reply to the … card.)" line a forwarded reply opens with. Those are English whatever the user
 * speaks, and a short Vietnamese reply under them read as English.
 */
export function userTextOf(body: string): string {
  const { before, voice } = splitVoiceMessage(body);
  return [before, voice?.transcript ?? ""].join("\n").replace(FILES_MARKER, "").replace(PPM_LINE, "").trim();
}

/**
 * The language of a message the user sent to a chat that works for them, or null when the message
 * is not the user's own words (another chat's, the Assistant's, PPM's) or its words do not say.
 * A press (OK, a choice) says nothing: its words are the card's, written by an AI.
 */
export function userWordsLanguage(origin: Origin, message: string): ReplyLanguage | null {
  const blocks = decodeMessageBlocks(message);
  if (blocks.fromSession || blocks.scheduleRun) return null;
  if (blocks.userWords) {
    if (blocks.userWords.ok || blocks.userWords.choice) return null;
    return detectReplyLanguage(userTextOf(blocks.content), { englishAllowed: false });
  }
  if (!TYPED.has(origin ?? "")) return null;
  // A reply to a message (a card on Telegram, a line in the chat) may be the corrected draft itself.
  return detectReplyLanguage(userTextOf(blocks.content), { englishAllowed: !blocks.replyTo });
}

/**
 * Origins of turns nobody watching the chat started: a schedule, a script schedule, PPM itself, and
 * the provider carrying on by itself after background work finished.
 */
const UNATTENDED = new Set(["schedule", "scheduler", "ppm_ui", "provider"]);

/**
 * Whether a message into a manager chat gets the language reminder: one another chat, a schedule or
 * PPM sent. Never the user's own words (typed, or forwarded from a card) and never the PPM
 * Assistant's: the user's turn needs no reminder, and the Assistant passes the answer on itself.
 */
export function needsLanguageReminder(origin: Origin, message: string): boolean {
  if (UNATTENDED.has(origin ?? "")) return true;
  if (origin !== "session") return false;
  const blocks = decodeMessageBlocks(message);
  return !blocks.userWords && blocks.fromSession?.kind !== "assistant";
}

/**
 * The line a manager chat reads in such a turn, in the PPM block of that very message: the rule in
 * its rules entry is sent once per compaction and ends up hundreds of thousands of tokens behind
 * the turn, behind English Slack threads and tool output, where it lost to them.
 */
export function languageReminderEntry(language: ReplyLanguage): string {
  return `Reply to the user in ${language}. The user reads what you write at the end of this turn, although another `
    + "chat or PPM sent this message; drafts for other people keep their own language.";
}
