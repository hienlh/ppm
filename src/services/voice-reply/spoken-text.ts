/**
 * What a voice reply says, from the answer's text: one of three ways.
 * - Short and plain (`readableAsIs`): read as it is, in the language the user spoke.
 * - Otherwise: Claude Haiku writes a spoken version and names its language (`askSpokenVersion`).
 * - Haiku unavailable or wrong: the opening sentences, by rule, in the language the user spoke.
 *
 * Vault values never reach Haiku or the voice: the answer is scrubbed before either sees it
 * (CLAUDE.md, vault values), and the spoken text is scrubbed again.
 */
import { createLogger } from "../logger.ts";
import { turnSecretScrubber } from "../vault/turn-secret-scrubber.ts";
import type { VoiceAsk } from "../voice-message/voice-haiku.ts";
import { isSpokenLanguage } from "../../shared/voice-reply-settings.ts";
import { askSpokenVersion } from "./spoken-text-haiku.ts";
import { leadingSentences, looksVietnamese, readableAsIs, stripForSpeech } from "./spoken-text-strip.ts";

const log = createLogger("voice-reply");

export interface SpokenText {
  lang: string;
  text: string;
  /** How it was made, for the log and the tests. */
  via: "direct" | "haiku" | "fallback";
}

export interface BuildSpokenInput {
  answer: string;
  sessionId?: string;
  /** The language the user spoke (Whisper's), when known. */
  hintLang?: string;
  ask?: VoiceAsk;
}

/** The language to read in when only the text is known: the user's, else a guess from the letters. */
function languageFor(text: string, hint: string | undefined): string | null {
  if (isSpokenLanguage(hint)) return hint;
  if (looksVietnamese(text)) return "vi";
  return hint === undefined ? "en" : null;
}

/** Null when there is nothing to say, or only in a language the voice cannot read. */
export async function buildSpokenText(input: BuildSpokenInput): Promise<SpokenText | null> {
  const scrub = (t: string) => turnSecretScrubber.scrub(t, input.sessionId);
  const stripped = stripForSpeech(scrub(input.answer));
  if (!stripped) return null;

  if (readableAsIs(stripped)) {
    const lang = languageFor(stripped, input.hintLang);
    return lang && isSpokenLanguage(lang) ? { lang, text: stripped.replace(/\s*\n+\s*/g, " "), via: "direct" } : null;
  }

  const res = await askSpokenVersion(stripped, input.hintLang, input.ask);
  if ("skip" in res) return null;
  if ("lang" in res) {
    if (!isSpokenLanguage(res.lang)) {
      log.info(`voice reply skipped: the answer is in ${res.lang}, which the voice cannot read`);
      return null;
    }
    return { lang: res.lang, text: scrub(res.spoken), via: "haiku" };
  }
  log.warn(`spoken version not written (${res.error}); reading the opening sentences instead`);
  const lead = leadingSentences(stripped);
  const lang = languageFor(lead, input.hintLang);
  return lead && lang && isSpokenLanguage(lang) ? { lang, text: lead, via: "fallback" } : null;
}
