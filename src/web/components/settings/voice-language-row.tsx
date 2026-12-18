/**
 * Settings → Voice: which language Whisper listens for. "Detect" lets Whisper say what it heard,
 * which is also the language a voice reply is read in.
 */
import { ChevronDown } from "@/lib/icons";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";

/** The languages offered by name; any other two-letter code still works through the Assistant or the CLI. */
export const VOICE_LANGUAGE_OPTIONS: ReadonlyArray<{ code: string; label: string }> = [
  { code: "", label: "Browser's language" },
  { code: "auto", label: "Detect automatically" },
  { code: "vi", label: "Tiếng Việt" },
  { code: "en", label: "English" },
  { code: "ja", label: "日本語" },
  { code: "ko", label: "한국어" },
  { code: "zh", label: "中文" },
  { code: "fr", label: "Français" },
  { code: "de", label: "Deutsch" },
  { code: "es", label: "Español" },
  { code: "pt", label: "Português" },
  { code: "ru", label: "Русский" },
  { code: "id", label: "Bahasa Indonesia" },
];

export function VoiceLanguageRow({ value, disabled, onChange }: { value: string; disabled?: boolean; onChange: (code: string) => void }) {
  const options = VOICE_LANGUAGE_OPTIONS.some((o) => o.code === value) ? VOICE_LANGUAGE_OPTIONS : [...VOICE_LANGUAGE_OPTIONS, { code: value, label: value }];
  return (
    <div className="flex min-h-11 items-center gap-3 px-4 py-2.5">
      <div className="min-w-0 flex-1">
        <p className="text-sm">Language you speak</p>
        <p className="text-xs leading-relaxed text-muted-foreground">
          Browser's language: the mic listens in this browser's language. Detect: Whisper works out the language of each message, and a voice reply is read in it.
        </p>
      </div>
      <label className="relative inline-flex shrink-0 items-center">
        <select
          value={value}
          disabled={disabled}
          onChange={(e) => onChange(e.target.value)}
          aria-label="Language you speak"
          className={`${TEXT_CONTROL_HEIGHT} appearance-none rounded-full border border-border bg-panel py-0 pl-2.5 pr-7 text-[11.5px] font-medium text-text`}
        >
          {options.map((o) => <option key={o.code} value={o.code}>{o.label}</option>)}
        </select>
        <ChevronDown className="pointer-events-none absolute right-2 size-3 text-text-3" />
      </label>
    </div>
  );
}
