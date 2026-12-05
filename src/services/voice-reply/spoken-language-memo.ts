/**
 * The language each session's latest voice message was spoken in, as Whisper heard it, kept for a
 * short while so the voice reply to it can be read in the same language. The message text carries
 * only the transcript (the marker's format is fixed), and this is a hint, not a record: memory only.
 */

const TTL_MS = 30 * 60 * 1000;
const MAX_ENTRIES = 500;

const memo = new Map<string, { lang: string; at: number }>();

export function rememberSpokenLanguage(sessionId: string, lang: string, now = Date.now()): void {
  if (!sessionId || !/^[a-z]{2}$/.test(lang)) return;
  memo.delete(sessionId);
  memo.set(sessionId, { lang, at: now });
  // Oldest first in insertion order: drop from the front.
  while (memo.size > MAX_ENTRIES) memo.delete(memo.keys().next().value!);
}

export function spokenLanguageOf(sessionId: string, now = Date.now()): string | undefined {
  const e = memo.get(sessionId);
  if (!e) return undefined;
  if (now - e.at > TTL_MS) {
    memo.delete(sessionId);
    return undefined;
  }
  return e.lang;
}

/** A session moved to a new id (a new Codex chat during its first turn): its hint moves with it. */
export function renameSpokenLanguage(from: string, to: string): void {
  const e = memo.get(from);
  if (!e) return;
  memo.delete(from);
  memo.set(to, e);
}

/** Test seam. */
export function _clearSpokenLanguages(): void {
  memo.clear();
}
