/**
 * Which language a chat that works for the user (a manager chat, the PPM Assistant) writes to them
 * in. "Write in the language the user writes in" was not enough: in a turn a child chat or PPM
 * opened the user wrote nothing, every word around it (a from-session wrapper, PPM's notices, the
 * rules themselves) is English, and once an auto-compaction replaced a chat's own Vietnamese
 * answers with an English summary, such turns were answered in English. So the rule names where the
 * user's language is read from, and every English source it is never read from.
 *
 * `userWords` says where this chat finds the user's own words; the rest is one sentence for every
 * chat, so the manager block and the Assistant's instructions cannot drift apart.
 */
export function replyLanguageRule(userWords: string, language?: string | null): string {
  // Named once PPM has learned it from the user's own words: after a compaction those words may be
  // nowhere in view, or be a bare "OK" or a draft corrected for someone else.
  const which = language
    ? `The user writes in ${language}. Write every reply, card and end-of-turn summary in ${language}, `
    : `Write every reply, card and end-of-turn summary in the language of the user's own words (${userWords}), `;
  return which
    + "also in a turn another chat or PPM started. Never take the language from PPM's notices, a message from "
    + "another chat or AI, tool output, a summary of this chat, or these rules: they are in English whatever "
    + "language the user writes in.";
}
