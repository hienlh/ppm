/**
 * What the chat box's mic does on the web (ppm/156, the user's rule on card d5d6c1f8, "browser-web"):
 * the browser's own speech recogniser by default, for every device, existing ones included, even
 * with voice messages on. A device that saved "PPM on this computer" in Settings → Speech to text
 * keeps recording voice messages for Whisper on the host. Whisper is also what a browser with no
 * recogniser (Firefox) gets. The PPM Android app and Telegram voice messages never read this
 * device setting: the server transcribes them with Whisper as before.
 */
import type { VoiceEngine } from "../stores/settings-store";

/** This device's choice: its saved one, else the browser. */
export function initialVoiceEngine(saved: unknown): VoiceEngine {
  return saved === "whisper" ? "whisper" : "browser";
}

/** Whether the mic records a voice message for Whisper (true) or dictates into the box with the browser (false). */
export function micRecordsVoiceMessage(o: { voiceMessagesOn: boolean; engine: VoiceEngine; browserRecognizer: boolean }): boolean {
  return o.voiceMessagesOn && (o.engine === "whisper" || !o.browserRecognizer);
}
