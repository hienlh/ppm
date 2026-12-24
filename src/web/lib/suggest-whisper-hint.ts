/**
 * The one-line hint the mic gives a device that never chose and has no Whisper on the host: its dictation goes through
 * the browser maker's recogniser, and PPM can listen on this machine instead. Said once per page load, with a button
 * that opens Settings → Voice Input, so it never nags.
 */
import { toast } from "sonner";
import { openSettings } from "@/components/settings/open-settings";

let said = false;

/** Shows the hint the first time `wanted` is true in this page; does nothing after that. */
export function suggestWhisperOnce(wanted: boolean): void {
  if (!wanted || said) return;
  said = true;
  toast("Dictating with your browser", {
    id: "mic-suggest-whisper",
    description: "The audio goes to the browser maker. Install Whisper to have PPM write it down on this computer instead.",
    action: { label: "Voice Input", onClick: () => openSettings("voice") },
  });
}

/** For tests: forget that the hint was shown. */
export function resetSuggestWhisperHint(): void {
  said = false;
}
