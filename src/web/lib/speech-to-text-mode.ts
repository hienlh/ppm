/**
 * What the chat box's mic does on the web: "chosen by the machine" unless the device chose.
 *
 *   - A device that saved a choice in Settings → Speech to text (Browser, or PPM on this computer) keeps it.
 *   - A device that never chose uses Whisper on the PPM host when Whisper is installed there, and the browser's own
 *     recogniser when it is not (the audio then goes to the browser maker; Settings and the mic say how to install
 *     Whisper instead).
 *   - An engine the device cannot use falls back to the other one: a browser with no recogniser (Firefox) records for
 *     Whisper, and a saved "PPM on this computer" with Whisper since removed dictates with the browser.
 *
 * The PPM Android app and Telegram voice messages never read this device setting: the server transcribes them with
 * Whisper. Everything here is a pure decision so it can be tested without a browser.
 */
import type { VoiceEngine } from "../stores/settings-store";

/** The device's saved choice, or null when it never chose (a stored value of any other shape counts as no choice). */
export function savedVoiceEngine(saved: unknown): VoiceEngine | null {
  return saved === "whisper" || saved === "browser" ? saved : null;
}

export interface MicFacts {
  /** This device's saved choice, null when it never chose. */
  saved: VoiceEngine | null;
  /** Whether Whisper is ready on the PPM host; undefined until the host has answered. */
  whisperReady: boolean | undefined;
  /** Whether this browser has a speech recogniser of its own. */
  browserRecognizer: boolean;
}

/** The engine the mic uses now: the device's choice, else what the machine has, else the one that can work. */
export function effectiveVoiceEngine(f: MicFacts): VoiceEngine {
  const wanted: VoiceEngine = f.saved ?? (f.whisperReady === true ? "whisper" : "browser");
  if (wanted === "whisper") return f.whisperReady === false && f.browserRecognizer ? "browser" : "whisper";
  return f.browserRecognizer ? "browser" : "whisper";
}

/** Whether the mic records a voice message for Whisper (true) or dictates into the box (false). */
export function micRecordsVoiceMessage(o: { voiceMessagesOn: boolean; engine: VoiceEngine }): boolean {
  return o.voiceMessagesOn && o.engine === "whisper";
}

/**
 * Whether to suggest installing Whisper: the device never chose, the host answered that Whisper is not there, and the
 * mic is dictating with the browser (so the audio goes to the browser maker).
 */
export function shouldSuggestWhisper(f: MicFacts): boolean {
  return f.saved === null && f.whisperReady === false && effectiveVoiceEngine(f) === "browser";
}
