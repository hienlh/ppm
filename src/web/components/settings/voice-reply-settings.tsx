/**
 * Settings → Voice, voice replies: installing the engine (the model's license is shown and has to
 * be agreed to before anything downloads), which brings Listen to every answer; Auto-listen, which
 * reads the answer to a voice message aloud by itself; the voice, speed and quality; "Listen" to
 * hear a voice; and Remove.
 */
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { ChevronDown, Loader2 } from "@/lib/icons";
import { TEXT_BUTTON, TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { SwitchRow } from "./settings-rows";
import { ConfirmDialog } from "./assistant/assistant-settings-dialog";
import {
  fetchTtsStatus, installTts, previewVoice, putVoiceReplySettings, uninstallTts, voiceEngineChanged, type TtsStatusView,
} from "@/lib/voice-reply-client";
import type { VoiceReplyPatch } from "../../../shared/voice-reply-settings";

const SPEEDS = [0.8, 0.9, 1, 1.1, 1.2, 1.3];
const mb = (bytes: number) => `${Math.round(bytes / 1_000_000)} MB`;

export function VoiceReplySettings() {
  const [status, setStatus] = useState<TtsStatusView | null>(null);
  const [busy, setBusy] = useState(false);
  const [agreeing, setAgreeing] = useState(false);
  const [agreed, setAgreed] = useState(false);
  const [listening, setListening] = useState(false);
  const [confirmingRemove, setConfirmingRemove] = useState(false);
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
  // An install that finished brings Listen to every answer already on screen.
  const installed = status?.installed === true;
  const wasInstalled = useRef(installed);
  useEffect(() => {
    if (installed !== wasInstalled.current) voiceEngineChanged();
    wasInstalled.current = installed;
  }, [installed]);

  if (!status) return null;

  const save = async (patch: VoiceReplyPatch) => {
    setBusy(true);
    try {
      const settings = await putVoiceReplySettings(patch);
      setStatus((s) => (s ? { ...s, settings } : s));
      // Auto-listen switched: the composer reads again whether a Send should unlock audio.
      if (patch.enabled !== undefined) voiceEngineChanged();
    } catch (e) {
      toast.error("Could not save the voice reply settings", { description: e instanceof Error ? e.message : String(e) });
    } finally {
      setBusy(false);
    }
  };

  const install = async () => {
    setBusy(true);
    try {
      setStatus(await installTts(true));
      setAgreeing(false);
    } catch (e) {
      toast.error("Could not start the install", { description: e instanceof Error ? e.message : String(e) });
    } finally {
      setBusy(false);
    }
  };

  const remove = async () => {
    setConfirmingRemove(false);
    setBusy(true);
    try {
      setStatus(await uninstallTts());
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
      const url = await previewVoice({ ...status.settings, lang: navigator.language?.toLowerCase().startsWith("vi") ? "vi" : "en" });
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
  return (
    <section>
      <div className="mb-2 text-[11px] font-semibold uppercase tracking-wider text-text-3">Voice replies</div>
      <div className="divide-y divide-border-soft overflow-hidden rounded-xl border border-border bg-panel">
        <SwitchRow
          label="Auto-listen"
          note="Once the voice engine is installed, every answer has a Listen button beside Reply that reads it aloud on this host. With Auto-listen on, the answer to a voice message is read aloud and starts playing by itself. The written answer stays as it is."
          checked={s.enabled === true}
          disabled={busy}
          onChange={(enabled) => void save({ enabled })}
        />
        {!status.supported && <Row label="Not available">This host's platform has no build of the speech engine.</Row>}

        {status.supported && !status.installed && (
          <div className="space-y-2 px-4 py-3">
            <p className="text-sm">Voice engine</p>
            <p className="text-xs leading-relaxed text-muted-foreground">
              sherpa-onnx with the Supertonic 3 voice model: 31 languages, runs on the CPU. Download {mb(status.downloadBytes)}.
            </p>
            {running && job ? (
              <p className="flex items-center gap-2 text-xs text-text-2">
                <Loader2 className="size-3.5 animate-spin" />
                {job.phase === "verify" ? "Checking it runs…" : `Downloading the ${job.phase}… ${job.totalBytes ? Math.round((job.receivedBytes / job.totalBytes) * 100) : 0}%`}
              </p>
            ) : agreeing ? (
              <div className="space-y-2 rounded-lg border border-border-soft bg-surface p-3">
                <p className="text-xs leading-relaxed">
                  The voice model is licensed under the{" "}
                  <a href={status.license.url} target="_blank" rel="noopener noreferrer" className="underline">{status.license.name}</a>{" "}
                  license. You may use it, also commercially, as long as you do not use it to:
                </p>
                <ul className="list-disc space-y-0.5 pl-5 text-xs text-text-2">
                  {status.restrictions.map((r) => <li key={r}>{r}</li>)}
                </ul>
                <label className="flex items-center gap-2 text-xs">
                  <input type="checkbox" checked={agreed} onChange={(e) => setAgreed(e.target.checked)} />
                  I agree to the model's license
                </label>
                <div className="flex gap-2">
                  <Button className={TEXT_BUTTON} disabled={!agreed || busy} onClick={() => void install()}>Install</Button>
                  <Button variant="ghost" className={TEXT_BUTTON} onClick={() => setAgreeing(false)}>Cancel</Button>
                </div>
              </div>
            ) : status.missingTool ? (
              <p className="text-xs text-warning">
                Installing needs <code>{status.missingTool}</code> on this host first, for example: <code>sudo apt install {status.missingTool}</code>
              </p>
            ) : (
              <Button variant="outline" className={TEXT_BUTTON} onClick={() => { setAgreed(false); setAgreeing(true); }}>Install…</Button>
            )}
            {job?.error && <p className="text-xs text-destructive">Install failed: {job.error}</p>}
          </div>
        )}

        {status.installed && (
          <>
            {s.enabled === true && (
              <Row label="Auto-listen after">
                <Select
                  value={s.when}
                  label="Which answers Auto-listen reads aloud"
                  disabled={busy}
                  options={[["voice", "After a voice message"], ["always", "After every message"]]}
                  onChange={(when) => void save({ when: when as "voice" | "always" })}
                />
              </Row>
            )}
            <Row label="Voice">
              <div className="flex items-center gap-2">
                <Select
                  value={String(s.sid)}
                  label="Voice"
                  disabled={busy}
                  options={status.voices.map((v) => [String(v.sid), `${v.name} · ${v.gender === "female" ? "female" : "male"}`])}
                  onChange={(sid) => void save({ sid: Number(sid) })}
                />
                <Button variant="outline" className={TEXT_BUTTON} disabled={listening} onClick={() => void listen()}>
                  {listening ? <Loader2 className="size-3.5 animate-spin" /> : null}
                  Listen
                </Button>
              </div>
            </Row>
            <Row label="Speed">
              <Select
                value={String(s.speed)}
                label="Speed"
                disabled={busy}
                options={SPEEDS.map((v) => [String(v), `${v}×`])}
                onChange={(speed) => void save({ speed: Number(speed) })}
              />
            </Row>
            <Row label="Quality" note="Fast is ready in about half the time, but its speech is noticeably rougher and some words come out wrong.">
              <Select
                value={s.quality}
                label="Quality"
                disabled={busy}
                options={[["high", "High"], ["fast", "Fast"]]}
                onChange={(quality) => void save({ quality: quality as "high" | "fast" })}
              />
            </Row>
            {!status.ffmpeg && <Row label="Telegram">Install ffmpeg on this host to also get voice replies on Telegram.</Row>}
            <Row label="Engine" note={`Supertonic 3 · ${status.license.name}`}>
              <Button variant="ghost" className={TEXT_BUTTON} disabled={busy} onClick={() => setConfirmingRemove(true)}>Remove</Button>
            </Row>
          </>
        )}
      </div>
      <ConfirmDialog
        open={confirmingRemove}
        title="Remove the voice engine?"
        confirmLabel="Remove"
        destructive
        buttonClassName={TEXT_BUTTON}
        onConfirm={() => void remove()}
        onClose={() => setConfirmingRemove(false)}
      >
        The speech engine and its voice model are deleted from this host. Voice replies already made stay playable.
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
