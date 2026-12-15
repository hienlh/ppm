/**
 * Settings → Voice → Read aloud, with the browser's own voice: which of this device's voices reads
 * Vietnamese and which English ("Best available" unless one is picked; kept on this device, since
 * every device has its own voices), a Test that reads one sentence, and a plain note when the
 * device has no voice for a language at all.
 */
import { useEffect, useState, type ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { ChevronDown, Square, Volume2 } from "@/lib/icons";
import { TEXT_BUTTON, TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import {
  loadVoices, pickVoice, pickedVoiceURI, setPickedVoiceURI, speakSentences, voicesFor, type SpeechHandle, type SpeechLang,
} from "@/lib/browser-voice";
import { stopVoiceReply } from "@/lib/voice-reply-store";

const LANGS: ReadonlyArray<{ lang: SpeechLang; label: string; sample: string }> = [
  { lang: "vi", label: "Vietnamese voice", sample: "Dạ, em đã xem xong rồi ạ. Anh cần em làm gì thêm thì cứ nói em nhé." },
  { lang: "en", label: "English voice", sample: "Hi, I've finished checking everything. Just tell me if you need anything else." },
];

/** Where each OS keeps more voices, for a device that has none for a language. */
function addVoiceHint(): string {
  const ua = typeof navigator === "undefined" ? "" : navigator.userAgent;
  if (/Android/i.test(ua)) return "Add one in Android's Settings → Text-to-speech output (Speech Services by Google).";
  if (/iPhone|iPad|Macintosh/i.test(ua)) return "Add one in Settings → Accessibility → Spoken Content → Voices.";
  if (/Windows/i.test(ua)) return "Add one in Windows Settings → Time & language → Speech, or use Edge, which has online voices.";
  return "Add a voice to the system's text-to-speech, or use Chrome or Edge, which bring voices of their own.";
}

export function BrowserVoiceRows({ speed }: { speed: number }) {
  const [voices, setVoices] = useState<SpeechSynthesisVoice[] | null>(null);
  const [picked, setPicked] = useState<Record<SpeechLang, string | null>>(() => ({ vi: pickedVoiceURI("vi"), en: pickedVoiceURI("en") }));
  const [testing, setTesting] = useState<{ lang: SpeechLang; handle: SpeechHandle } | null>(null);

  useEffect(() => {
    let live = true;
    void loadVoices(3000).then((v) => { if (live) setVoices(v); });
    const synth = window.speechSynthesis;
    // The list can grow after the first answer (Chrome's online voices arrive late).
    const again = () => setVoices(synth.getVoices());
    synth.addEventListener?.("voiceschanged", again);
    return () => { live = false; synth.removeEventListener?.("voiceschanged", again); };
  }, []);
  useEffect(() => () => testing?.handle.stop(), [testing]);

  if (!voices) return null;

  const choose = (lang: SpeechLang, uri: string) => {
    const next = uri || null;
    setPickedVoiceURI(lang, next);
    setPicked((p) => ({ ...p, [lang]: next }));
  };

  const test = (lang: SpeechLang, sample: string) => {
    if (testing) { testing.handle.stop(); setTesting(null); if (testing.lang === lang) return; }
    stopVoiceReply();
    const voice = pickVoice(voices, lang, navigator.language, picked[lang]);
    const handle = speakSentences([sample], { voice, lang, rate: speed, onDone: () => setTesting((t) => (t?.handle === handle ? null : t)) });
    setTesting({ lang, handle });
  };

  return (
    <>
      {LANGS.map(({ lang, label, sample }) => {
        const options = voicesFor(voices, lang, navigator.language);
        const best = pickVoice(voices, lang, navigator.language);
        const current = options.some((v) => v.voiceURI === picked[lang]) ? picked[lang]! : "";
        return (
          <Row key={lang} label={label} note={options.length ? undefined : `This device has no ${lang === "vi" ? "Vietnamese" : "English"} voice. ${addVoiceHint()}`}>
            {options.length > 0 && (
              <div className="flex items-center gap-2">
                <label className="relative inline-flex min-w-0 shrink items-center">
                  <select
                    value={current}
                    aria-label={label}
                    onChange={(e) => choose(lang, e.target.value)}
                    className={`${TEXT_CONTROL_HEIGHT} max-w-[10rem] sm:max-w-[14rem] appearance-none truncate rounded-full border border-border bg-panel py-0 pl-2.5 pr-7 text-[11.5px] font-medium text-text`}
                  >
                    <option value="">{`Best available${best ? ` (${best.name})` : ""}`}</option>
                    {options.map((v) => <option key={v.voiceURI} value={v.voiceURI}>{v.name}</option>)}
                  </select>
                  <ChevronDown className="pointer-events-none absolute right-2 size-3 text-text-3" />
                </label>
                <Button variant="outline" className={TEXT_BUTTON} onClick={() => test(lang, sample)} aria-label={`Test the ${label.toLowerCase()}`}>
                  {testing?.lang === lang ? <Square className="size-3.5" /> : <Volume2 className="size-3.5" />}
                  {testing?.lang === lang ? "Stop" : "Test"}
                </Button>
              </div>
            )}
          </Row>
        );
      })}
    </>
  );
}

function Row({ label, note, children }: { label: string; note?: string; children?: ReactNode }) {
  return (
    <div className="flex min-h-11 items-center gap-3 px-4 py-2.5">
      <div className="min-w-0 flex-1">
        <p className="text-sm">{label}</p>
        {note && <p className="text-xs leading-relaxed text-warning">{note}</p>}
      </div>
      {children}
    </div>
  );
}
