/**
 * Settings → Voice, reading answers aloud: Auto-listen (the answer to a voice message read aloud by
 * itself) and after which messages; who reads — the browser's own voice (the default: nothing to
 * install, a voice per language this device picks) or the PPM voice on this computer; the speed,
 * shared by both. Then the PPM voice itself: which installed model reads and in which voice
 * ("Reads with"), its quality (Supertonic only), "Listen" to hear it, and one card per model to
 * install it (its license is shown and has to be agreed to before anything downloads) or remove
 * it (`voice-model-card.tsx`). Telegram voice notes always come from the PPM voice, so the pane
 * says when they cannot.
 */
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { ChevronDown, Loader2 } from "@/lib/icons";
import { TEXT_BUTTON, TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { SwitchRow } from "./settings-rows";
import { ConfirmDialog } from "./assistant/assistant-settings-dialog";
import {
  fetchTtsStatus, installTts, noteVoiceReplySettings, previewVoice, putVoiceReplySettings, uninstallTts, voiceEngineChanged,
  type TtsModelView, type TtsStatusView,
} from "@/lib/voice-reply-client";
import { VoiceModelCard } from "./voice-model-card";
import type { VoiceReplyEngine, VoiceReplyPatch } from "../../../shared/voice-reply-settings";
import { BrowserVoiceRows } from "./browser-voice-settings";
import { browserSpeechSupported } from "@/lib/browser-voice";

const SPEEDS = [0.8, 0.9, 1, 1.1, 1.2, 1.3];
const SUPERTONIC = "supertonic-3";
/** fp32 and int8 VieNeu share their voices, so moving between them keeps the voice. */
const sameVoices = (a: TtsModelView, b: TtsModelView) =>
  a.voices.length === b.voices.length && a.voices.every((v, i) => v.name === b.voices[i]?.name);

export function VoiceReplySettings() {
  const [status, setStatus] = useState<TtsStatusView | null>(null);
  const [busy, setBusy] = useState(false);
  const [listening, setListening] = useState(false);
  const [removing, setRemoving] = useState<TtsModelView | null>(null);
  const audio = useRef<HTMLAudioElement | null>(null);
  const sampleUrl = useRef<string | null>(null);

  // The sample's blob is let go when the next Listen replaces it, or when the pane closes, whether
  // or not it played to the end.
  const stopSample = useCallback(() => {
    audio.current?.pause();
    audio.current = null;
    if (sampleUrl.current) URL.revokeObjectURL(sampleUrl.current);
    sampleUrl.current = null;
  }, []);
  useEffect(() => stopSample, [stopSample]);

  const reload = useCallback(() => fetchTtsStatus().then(setStatus).catch(() => setStatus(null)), []);
  useEffect(() => { void reload(); }, [reload]);

  // Poll while an install runs: it reports its progress through the status.
  const running = !!status?.job && !status.job.done;
  useEffect(() => {
    if (!running) return;
    const t = setInterval(() => { void reload(); }, 1000);
    return () => clearInterval(t);
  }, [running, reload]);
  // An install that finished brings Listen to every answer already on screen (and a model added or
  // gone can change which one reads).
  const installedKey = `${status?.installed === true}:${(status?.models ?? []).filter((m) => m.installed).map((m) => m.id).join(",")}`;
  const wasInstalled = useRef(installedKey);
  useEffect(() => {
    if (installedKey !== wasInstalled.current) voiceEngineChanged();
    wasInstalled.current = installedKey;
  }, [installedKey]);

  if (!status) return null;

  const save = async (patch: VoiceReplyPatch) => {
    setBusy(true);
    try {
      const settings = await putVoiceReplySettings(patch);
      setStatus((s) => (s ? { ...s, settings } : s));
      noteVoiceReplySettings(settings);
      // Auto-listen or the engine changed: Listen and the composer read again how to read aloud.
      if (patch.enabled !== undefined || patch.engine !== undefined) voiceEngineChanged();
      // Which model and voice read ("Reads with") is the server's answer: ask it again.
      if (patch.model !== undefined || patch.sid !== undefined) await reload();
    } catch (e) {
      toast.error("Could not save the voice reply settings", { description: e instanceof Error ? e.message : String(e) });
    } finally {
      setBusy(false);
    }
  };

  const install = async (model: TtsModelView): Promise<boolean> => {
    setBusy(true);
    try {
      setStatus(await installTts(model.id, true));
      return true;
    } catch (e) {
      toast.error("Could not start the install", { description: e instanceof Error ? e.message : String(e) });
      return false;
    } finally {
      setBusy(false);
    }
  };

  const remove = async () => {
    const model = removing;
    setRemoving(null);
    if (!model) return;
    setBusy(true);
    try {
      setStatus(await uninstallTts(model.id));
      voiceEngineChanged();
    } catch (e) {
      toast.error("Could not remove it", { description: e instanceof Error ? e.message : String(e) });
    } finally {
      setBusy(false);
    }
  };

  const listen = async () => {
    setListening(true);
    try {
      const url = await previewVoice({ ...status.settings, ...(status.reads ? { model: status.reads.model, sid: status.reads.sid } : {}), lang: navigator.language?.toLowerCase().startsWith("vi") ? "vi" : "en" });
      stopSample();
      const a = new Audio(url);
      audio.current = a;
      sampleUrl.current = url;
      await a.play();
    } catch (e) {
      toast.error("Could not read the sample", { description: e instanceof Error ? e.message : String(e) });
    } finally {
      setListening(false);
    }
  };

  const s = status.settings;
  const job = status.job;
  const browser = browserSpeechSupported();
  const engine: VoiceReplyEngine = s.engine === "host" ? "host" : "browser";
  // What actually reads in a chat (`listenMode`): the PPM voice only once it is installed.
  const hostReads = engine === "host" && status.installed;
  const models = status.models ?? [];
  const chosenId = s.model ?? SUPERTONIC;
  const chosen = models.find((m) => m.id === chosenId);
  // The models that can read here: installed, and runnable on this CPU.
  const usable = models.filter((m) => m.installed && m.int8Supported);
  const reads = status.reads ? models.find((m) => m.id === status.reads?.model) : undefined;
  const readsVoice = reads?.voices.find((v) => v.sid === status.reads?.sid);
  // The model the voice and quality rows are about: the chosen one where it can read, else the one reading.
  const shown = usable.find((m) => m.id === chosenId) ?? reads;
  const installedCount = models.filter((m) => m.installed).length;
  // Speed and quality apply to the models the Supertonic engine reads; VieNeu reads at its own pace.
  const tunable = shown?.engine === "supertonic";
  const paced = [...models.filter((m) => m.engine === "supertonic").map((m) => m.name), "the browser voice"];
  const pacedList = `${paced.slice(0, -1).join(", ")} and ${paced[paced.length - 1]}`;
  const pick = (id: string) => {
    const next = usable.find((m) => m.id === id);
    if (!next || next.id === shown?.id) return;
    void save({ model: next.id, sid: shown && sameVoices(shown, next) ? s.sid : next.defaultVoice });
  };
  // Why the chosen model is not the one reading, if it is not.
  const whyNot = chosen && chosen.id !== reads?.id ? `${chosen.name} ${chosen.installed ? "cannot run on this computer" : "is not installed"}` : "";
  const notReading = reads && whyNot ? ` (${whyNot})` : "";
  // Models are installed but none reads (the chosen one is missing and Supertonic 3, the fallback, is not here):
  // nothing is picked for the user, the picker asks.
  const mustChoose = !status.reads && usable.length > 0;
  return (
    <section>
      <div className="mb-2 text-[11px] font-semibold uppercase tracking-wider text-text-3">Read aloud</div>
      <div className="divide-y divide-border-soft overflow-hidden rounded-xl border border-border bg-panel">
        <SwitchRow
          label="Auto-listen"
          note="Every answer has a Listen button beside Reply that reads the whole answer aloud, with Pause and Stop. With Auto-listen on, the answer to a voice message is also read aloud by itself, in the tab you sent it from. The written answer stays as it is."
          checked={s.enabled === true}
          disabled={busy}
          onChange={(enabled) => void save({ enabled })}
        />
        {s.enabled === true && (
          <Row label="Auto-listen after" note="A message dictated with the mic counts as a voice message.">
            <Select
              value={s.when}
              label="Which answers Auto-listen reads aloud"
              disabled={busy}
              options={[["voice", "After a voice message"], ["always", "After every message"]]}
              onChange={(when) => void save({ when: when as "voice" | "always" })}
            />
          </Row>
        )}
        <div className="space-y-2 px-4 py-3" role="radiogroup" aria-label="Who reads answers aloud">
          <p className="text-sm">Voice</p>
          <div className="flex flex-col gap-2 sm:flex-row">
            <EngineChoice
              label="Browser"
              note={browser
                ? "Your browser's or phone's own voice. Nothing to install; starts at once."
                : "This browser has no voice of its own to read with."}
              active={engine === "browser"}
              disabled={busy}
              onSelect={() => void save({ engine: "browser" })}
            />
            <EngineChoice
              label="PPM voice on this computer"
              note={status.installed
                ? `${reads?.name ?? "Supertonic 3"}, read on the PPM host. The same voice on every device.`
                : status.supported ? "Read on the PPM host. Install a voice model below first." : "Not available for this host's platform."}
              active={engine === "host"}
              disabled={busy || !status.supported}
              onSelect={() => void save({ engine: "host" })}
            />
          </div>
          {engine === "host" && !status.installed && (
            <p className="text-xs text-warning">
              {mustChoose ? "Until you choose which installed model reads (below)" : "Until the PPM voice is installed"}, answers are read with {browser ? "the browser's voice" : "nothing: this browser has no voice"}.
            </p>
          )}
          {engine === "browser" && !browser && (
            <p className="text-xs text-warning">
              This browser cannot read aloud{status.installed ? ", so answers are read with the PPM voice" : ". Install the PPM voice below, or use Chrome, Edge, Safari or Firefox"}.
            </p>
          )}
        </div>
        {!hostReads && browser && <BrowserVoiceRows speed={s.speed} />}
        <Row
          label="Speed"
          note={hostReads && shown && !tunable ? `${shown.name} reads at its own pace: speed applies to ${pacedList}.` : undefined}
        >
          <Select
            value={String(s.speed)}
            label="Speed"
            disabled={busy}
            options={SPEEDS.map((v) => [String(v), `${v}×`])}
            onChange={(speed) => void save({ speed: Number(speed) })}
          />
        </Row>
        <Row label="Telegram">
          {!status.installed
            ? "Voice notes on Telegram need the PPM voice on this computer (a browser voice makes no audio file). Without it, the answer arrives as text only."
            : !status.ffmpeg
              ? "Install ffmpeg on this host to also get voice replies on Telegram."
              : "Answers to voice messages sent on Telegram come back as voice notes in the PPM voice."}
        </Row>
      </div>

      <div className="mb-2 mt-5 text-[11px] font-semibold uppercase tracking-wider text-text-3">PPM voice on this computer</div>
      <div className="divide-y divide-border-soft overflow-hidden rounded-xl border border-border bg-panel">
        {!status.supported && <Row label="Not available">This host's platform has no build of the speech engine.</Row>}

        {status.supported && mustChoose && (
          <Row label="Reads with" note={`Choose the model replies read with.${whyNot ? ` ${whyNot}.` : ""}`}>
            <Select
              value=""
              label="Model"
              disabled={busy}
              options={[["", "Choose a model…"], ...usable.map((m): [string, string] => [m.id, m.name])]}
              onChange={pick}
            />
          </Row>
        )}
        {status.supported && status.installed && shown && (
          <>
            <Row label="Reads with" note={`${reads?.name ?? shown.name} · ${readsVoice?.name ?? ""}${notReading}`}>
              <Select
                value={shown.id}
                label="Model"
                disabled={busy || usable.length < 2}
                options={usable.map((m) => [m.id, m.name])}
                onChange={pick}
              />
            </Row>
            <Row label="Voice">
              <div className="flex items-center gap-2">
                <Select
                  value={String(shown.id === chosenId ? s.sid : status.reads?.sid ?? shown.defaultVoice)}
                  label="Voice"
                  disabled={busy}
                  options={shown.voices.map((v) => [String(v.sid), `${v.name} · ${v.gender === "female" ? "female" : "male"}`])}
                  onChange={(sid) => void save(shown.id === chosenId ? { sid: Number(sid) } : { model: shown.id, sid: Number(sid) })}
                />
                <Button variant="outline" className={TEXT_BUTTON} disabled={listening} onClick={() => void listen()}>
                  {listening ? <Loader2 className="size-3.5 animate-spin" /> : null}
                  Listen
                </Button>
              </div>
            </Row>
            {tunable && (
              <Row label="Quality" note="Fast is ready in about half the time, but its speech is noticeably rougher and some words come out wrong.">
                <Select
                  value={s.quality}
                  label="Quality"
                  disabled={busy}
                  options={[["high", "High"], ["fast", "Fast"]]}
                  onChange={(quality) => void save({ quality: quality as "high" | "fast" })}
                />
              </Row>
            )}
          </>
        )}
        {status.supported && models.map((m) => (
          <VoiceModelCard
            key={m.id}
            model={m}
            job={job}
            missingTool={status.missingTool}
            busy={busy}
            onInstall={install}
            onRemove={setRemoving}
          />
        ))}
      </div>
      <ConfirmDialog
        open={!!removing}
        title={`Remove ${removing?.name ?? "the voice model"}?`}
        confirmLabel="Remove"
        destructive
        buttonClassName={TEXT_BUTTON}
        onConfirm={() => void remove()}
        onClose={() => setRemoving(null)}
      >
        {installedCount > 1
          ? "The model and the files only it uses are deleted from this host. Voice replies already made stay playable."
          : "The speech engine and its voice model are deleted from this host. Voice replies already made stay playable."}
      </ConfirmDialog>
    </section>
  );
}

function Row({ label, note, children }: { label: string; note?: string; children?: ReactNode }) {
  return (
    <div className="flex min-h-11 items-center gap-3 px-4 py-2.5">
      <div className="min-w-0 flex-1">
        <p className="text-sm">{label}</p>
        {note && <p className="text-xs leading-relaxed text-muted-foreground">{note}</p>}
        {typeof children === "string" && <p className="text-xs leading-relaxed text-muted-foreground">{children}</p>}
      </div>
      {typeof children !== "string" && children}
    </div>
  );
}

function Select({ value, label, options, disabled, onChange }: {
  value: string; label: string; options: Array<[string, string]>; disabled?: boolean; onChange: (v: string) => void;
}) {
  return (
    <label className="relative inline-flex shrink-0 items-center">
      <select
        value={value}
        disabled={disabled}
        aria-label={label}
        onChange={(e) => onChange(e.target.value)}
        className={`${TEXT_CONTROL_HEIGHT} appearance-none rounded-full border border-border bg-panel py-0 pl-2.5 pr-7 text-[11.5px] font-medium text-text`}
      >
        {options.map(([v, l]) => <option key={v} value={v}>{l}</option>)}
      </select>
      <ChevronDown className="pointer-events-none absolute right-2 size-3 text-text-3" />
    </label>
  );
}

function EngineChoice({ label, note, active, disabled, onSelect }: {
  label: string; note: string; active: boolean; disabled?: boolean; onSelect: () => void;
}) {
  return (
    <button
      type="button"
      role="radio"
      aria-checked={active}
      disabled={disabled}
      onClick={onSelect}
      className={`flex-1 rounded-lg border px-3 py-2 text-left transition-colors disabled:opacity-50 ${active ? "border-primary ring-2 ring-primary" : "border-border hover:bg-surface"}`}
    >
      <span className="block text-sm font-medium">{label}</span>
      <span className="block text-xs text-muted-foreground">{note}</span>
    </button>
  );
}
