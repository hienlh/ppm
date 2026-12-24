/**
 * Voice Input settings: which engine the chat mic uses (this device's choice), and the install
 * button for the one that runs on the host.
 *
 * "PPM on this computer" (Whisper) only becomes selectable once it is actually installed —
 * offering an engine that answers 409 would be a setting that silently does nothing. Until then
 * this pane is the install screen for it. The choice is always shown: while voice messages were
 * on it used to be hidden and the mic always recorded one, so the browser's recogniser was out of
 * reach (ppm/156).
 */

import { useCallback, useEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { Mic, Loader2, Download, Trash2, Check } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { Separator } from "@/components/ui/separator";
import { api } from "@/lib/api-client";
import { cn } from "@/lib/utils";
import { useSettingsStore, type VoiceEngine } from "@/stores/settings-store";
import { browserRecognizerSupported } from "@/hooks/use-voice-input";
import { TEXT_BUTTON } from "@/lib/control-size";
import { effectiveVoiceEngine, shouldSuggestWhisper, type MicFacts } from "@/lib/speech-to-text-mode";
import { RunInTerminalButton } from "./run-in-terminal-button";
import { VoiceMessageSettings } from "./voice-message-settings";
import { VoiceReplySettings } from "./voice-reply-settings";
import { WhisperBuildChoice, WhisperGpuPanel } from "./whisper-gpu-settings";
import { WhisperTestPanel } from "./whisper-test-panel";
import type { InstallJob, SpeechStatus, WhisperBuild } from "./whisper-status-types";

const PHASE_LABEL: Record<InstallJob["phase"], string> = {
  binary: "Downloading whisper.cpp",
  model: "Downloading the model",
  vad: "Downloading the voice detector",
  verify: "Checking it runs here",
  gpu: "Checking the GPU",
};

/** The build the install button would put in place: the one shown as chosen, else the installed one. */
function chosenBuild(status: SpeechStatus, picked: WhisperBuild | null): WhisperBuild | null {
  const gpu = status.gpu;
  if (!gpu || gpu.installedBuild === "system") return null;
  if (picked) return picked;
  if (gpu.installedBuild) return gpu.installedBuild;
  return gpu.cudaBuild ? "cuda" : "cpu";
}

const mb = (bytes: number) => `${Math.round(bytes / 1e6)} MB`;

export function VoiceSettingsSection() {
  const voiceEngine = useSettingsStore((s) => s.voiceEngine);
  const setVoiceEngine = useSettingsStore((s) => s.setVoiceEngine);

  const [status, setStatus] = useState<SpeechStatus | null>(null);
  // With voice messages on, the mic records messages and the dictation engine choice does nothing.
  const [voiceMessagesOn, setVoiceMessagesOn] = useState(false);
  const [selectedModel, setSelectedModel] = useState<string | null>(null);
  const [pickedBuild, setPickedBuild] = useState<WhisperBuild | null>(null);
  const [busy, setBusy] = useState(false);
  const pollRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const load = useCallback(async () => {
    try {
      const next = await api.get<SpeechStatus>("/api/speech/status");
      setStatus(next);
      setSelectedModel((current) => current ?? next.model?.id ?? next.models.at(-1)?.id ?? null);
    } catch {
      // A status that cannot be read leaves the pane on "not installed", which
      // is what the user can act on anyway.
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  // Poll only while an install or a GPU check is running — 600 MB takes a while and the phase
  // and byte count are the only sign that anything is happening.
  const installing = !!status?.install && !status.install.done;
  const probing = !!status?.gpu?.probing;
  useEffect(() => {
    if (!installing && !probing) return;
    pollRef.current = setTimeout(() => void load(), 700);
    return () => {
      if (pollRef.current) clearTimeout(pollRef.current);
    };
  }, [installing, probing, status, load]);

  // Homebrew runs in a terminal the pane cannot watch, so once its command has been handed over
  // the status is re-read until whisper-cli turns up — for ten minutes at most.
  const [awaitingTool, setAwaitingTool] = useState(false);
  const toolArrived = !!status?.installable;
  useEffect(() => {
    if (!awaitingTool || toolArrived) return;
    const timer = setInterval(() => { if (document.visibilityState === "visible") void load(); }, 4000);
    const stop = setTimeout(() => setAwaitingTool(false), 10 * 60_000);
    return () => { clearInterval(timer); clearTimeout(stop); };
  }, [awaitingTool, toolArrived, load]);

  const build = status ? chosenBuild(status, pickedBuild) : null;
  const install = async () => {
    if (!selectedModel) return;
    setBusy(true);
    try {
      await api.post("/api/speech/install", { model: selectedModel, ...(build ? { build } : {}) });
      setPickedBuild(null);
      await load();
    } catch (e) {
      toast.error("Could not start the install", { description: e instanceof Error ? e.message : String(e) });
    } finally {
      setBusy(false);
    }
  };

  const uninstall = async () => {
    setBusy(true);
    try {
      await api.post("/api/speech/uninstall");
      await load();
    } catch (e) {
      toast.error("Could not remove Whisper", { description: e instanceof Error ? e.message : String(e) });
    } finally {
      setBusy(false);
    }
  };

  const job = status?.install ?? null;
  const percent = job && job.totalBytes > 0 ? Math.round((job.receivedBytes / job.totalBytes) * 100) : null;
  const installedBuild = status?.gpu?.installedBuild ?? null;
  // Only a bundled build can be swapped; a host's own whisper-cli stays what it is.
  const buildChanges = !!build && (installedBuild === "cpu" || installedBuild === "cuda") && build !== installedBuild;
  const modelChanges = !!status?.model && status.model.id !== selectedModel;
  const buildName = build === "cuda" ? "GPU build" : "CPU build";
  // Off `ready`, not `model`: a model on disk with no binary beside it still needs the button.
  const installLabel = !status?.ready
    ? "Install"
    : modelChanges
      ? `Switch to ${status.models.find((m) => m.id === selectedModel)?.label}${buildChanges ? ` (${buildName})` : ""}`
      : buildChanges
        ? `Switch to the ${buildName}`
        : "Installed";
  const insecure = typeof window !== "undefined" && !window.isSecureContext;
  const recognizer = browserRecognizerSupported();
  // What the mic does on this device now: its choice, else what the machine has, else the engine that can work
  // (`speech-to-text-mode.ts`, the same decision `message-input.tsx` makes).
  const micFacts: MicFacts = { saved: voiceEngine, whisperReady: status ? status.ready : undefined, browserRecognizer: recognizer };
  const effective: VoiceEngine = effectiveVoiceEngine(micFacts);

  return (
    <div className="space-y-6">
      <VoiceMessageSettings onEnabledChange={setVoiceMessagesOn} />
      {/* Listen works on every answer, voice messages or not (the browser's voice needs nothing). */}
      <VoiceReplySettings />

      <section className="space-y-3">
        <div>
          <h3 className="text-sm font-medium">Speech to text</h3>
          <p className="text-xs text-muted-foreground">
            What the mic button in the chat box uses. This device only.
            {voiceEngine === null
              ? " Nothing is chosen here, so it uses PPM on this computer once Whisper is installed, and the browser until then."
              : ""}
          </p>
        </div>
        <div className="flex flex-col sm:flex-row gap-2">
          <EngineOption
            label="Browser"
            note={recognizer
              ? "Text appears as you speak, straight into the box. The audio goes to the browser maker's servers (Google, Apple, Microsoft)."
              : "This browser has no speech recogniser of its own (Firefox has none). Use Chrome, Edge or Safari, or PPM on this computer."}
            value="browser"
            current={effective}
            disabled={!recognizer}
            onChange={setVoiceEngine}
          />
          <EngineOption
            label="PPM on this computer"
            note={!status?.ready
              ? "Whisper on the PPM host: any browser, nothing leaves your machine. Install it below first."
              : voiceMessagesOn
                ? "The mic records a voice message: Whisper on the PPM host writes it down and it is tidied before sending. Works in any browser."
                : "Whisper on the PPM host writes down what you said when you stop talking. Any browser; the audio never leaves your machine."}
            value="whisper"
            current={effective}
            disabled={!status?.ready}
            onChange={setVoiceEngine}
          />
        </div>
        {voiceEngine !== null && (
          <Button variant="outline" className={TEXT_BUTTON} onClick={() => setVoiceEngine(null)}>
            Choose automatically
          </Button>
        )}
        {shouldSuggestWhisper(micFacts) && (
          <p className="text-xs text-muted-foreground">
            Dictation goes through the browser maker's servers now. Install Whisper below to have PPM write it down on this computer instead.
          </p>
        )}
        {voiceMessagesOn && effective === "browser" && (
          <p className="text-xs text-muted-foreground">
            Voice messages are on, but with Browser the mic dictates into the box. Choose PPM on this computer to record voice messages on this device.
          </p>
        )}
        {insecure && (
          <p className="text-xs text-warning">
            This page is on plain HTTP, where browsers block the microphone entirely. Open PPM over HTTPS or on
            localhost to use either engine.
          </p>
        )}
      </section>

      <Separator />

      <section className="space-y-3">
        <div>
          <h3 className="text-sm font-medium">Whisper on this host</h3>
          <p className="text-xs text-muted-foreground">
            {status?.ready
              ? `Installed — whisper.cpp ${status.version}, model ${status.model?.label}.`
              : "Runs speech to text on the machine PPM is installed on. Nothing is sent to a cloud service."}
          </p>
        </div>

        {status && <WhisperGpuPanel status={status} onStatus={setStatus} />}
        {status && !installing && <WhisperTestPanel status={status} />}

        {status && !status.installable && (status.installHint ? (
          <div className="space-y-2">
            <p className="text-xs text-muted-foreground">
              There is no prebuilt whisper.cpp for this platform, so it comes from Homebrew:{" "}
              <code className="rounded bg-muted px-1 py-0.5">{status.installHint}</code>. PPM types it into a
              terminal; press Enter there, and the models appear here once it is installed.
            </p>
            <RunInTerminalButton
              command={status.installHint}
              label="Install with Homebrew"
              onRun={() => setAwaitingTool(true)}
            />
          </div>
        ) : (
          <p className="text-xs text-muted-foreground">
            There is no prebuilt whisper.cpp for this platform. Install it yourself and PPM will find it:{" "}
            <code className="rounded bg-muted px-1 py-0.5">whisper-cli on PATH</code>
          </p>
        ))}

        {job && !job.done && (
          <div className="space-y-2">
            <div className="flex items-center gap-2 text-xs text-muted-foreground">
              <Loader2 className="size-3.5 animate-spin" />
              <span>
                {PHASE_LABEL[job.phase]}
                {job.phase === "binary" && job.build === "cuda" ? " (GPU build)" : ""}
                {percent === null || job.phase === "gpu" ? "…" : ` — ${percent}%`}
              </span>
            </div>
            <div className="h-1.5 w-full overflow-hidden rounded-full bg-muted">
              <div className="h-full bg-primary transition-[width]" style={{ width: `${percent ?? 0}%` }} />
            </div>
          </div>
        )}

        {job?.error && <p className="text-xs text-error">{job.error}</p>}

        {status?.installable && (
          <>
            <div className="space-y-2">
              {status.models.map((model) => {
                const active = selectedModel === model.id;
                const installed = status.model?.id === model.id;
                return (
                  <button
                    key={model.id}
                    type="button"
                    onClick={() => setSelectedModel(model.id)}
                    className={cn(
                      "w-full rounded-lg border px-4 py-3 text-left transition-colors",
                      active ? "border-primary ring-2 ring-primary" : "border-border hover:bg-muted/50",
                    )}
                  >
                    <div className="flex items-center justify-between gap-3">
                      <span className="text-sm font-medium">{model.label}</span>
                      <span className="flex items-center gap-2 text-xs text-muted-foreground">
                        {installed && <Check className="size-3.5 text-success" />}
                        {mb(model.bytes)}
                      </span>
                    </div>
                    <p className="text-xs text-muted-foreground">{model.note}</p>
                  </button>
                );
              })}
            </div>

            {status.gpu && build && (
              <WhisperBuildChoice
                gpu={status.gpu}
                cpuBytes={status.cpuBuildBytes ?? null}
                value={build}
                onChange={setPickedBuild}
              />
            )}

            <div className="flex flex-col sm:flex-row gap-2">
              <Button
                onClick={install}
                disabled={busy || installing || !selectedModel || (status.ready && !modelChanges && !buildChanges)}
                className="flex-1 gap-2 cursor-pointer"
              >
                <Download className="size-4" />
                {installLabel}
              </Button>
              {(status.model || status.binary?.source === "bundled") && (
                <Button
                  variant="outline"
                  onClick={uninstall}
                  disabled={busy || installing}
                  className="gap-2 cursor-pointer text-error"
                >
                  <Trash2 className="size-4" />
                  Remove
                </Button>
              )}
            </div>
          </>
        )}
      </section>
    </div>
  );
}

function EngineOption({
  label, note, value, current, disabled, onChange,
}: {
  label: string;
  note: string;
  value: VoiceEngine;
  current: VoiceEngine;
  disabled?: boolean;
  onChange: (engine: VoiceEngine) => void;
}) {
  const active = current === value;
  return (
    <button
      type="button"
      role="radio"
      aria-checked={active}
      disabled={disabled}
      onClick={() => onChange(value)}
      className={cn(
        "flex-1 rounded-lg border px-4 py-3 text-left transition-colors disabled:cursor-not-allowed disabled:opacity-60",
        active ? "border-primary ring-2 ring-primary" : "border-border hover:bg-muted/50",
      )}
    >
      <span className="flex items-center gap-2 text-sm font-medium">
        <Mic className="size-4" />
        {label}
      </span>
      <p className="mt-1 text-xs text-muted-foreground">{note}</p>
    </button>
  );
}
