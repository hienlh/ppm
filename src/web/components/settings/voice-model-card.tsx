/**
 * One speech model in Settings → Voice → PPM voice on this computer (ppm/177): its name, languages,
 * download size, what it asks of the CPU and its license, with its own Install (behind its license
 * card) or Remove and its own progress. A model this CPU cannot run (VieNeu int8 without VNNI) says
 * so and offers no Install.
 */
import { useState } from "react";
import { Button } from "@/components/ui/button";
import { Loader2 } from "@/lib/icons";
import { TEXT_BUTTON } from "@/lib/control-size";
import type { TtsModelView, TtsStatusView } from "@/lib/voice-reply-client";

export const mb = (bytes: number) => `${Math.round(bytes / 1_000_000)} MB`;

const languageNames = (() => {
  try {
    return new Intl.DisplayNames(["en"], { type: "language" });
  } catch {
    return null;
  }
})();

/** "31 languages", or the few a model reads by name ("Vietnamese, English"). */
export function langsLabel(langs: string[]): string {
  if (langs.length > 3) return `${langs.length} languages`;
  return langs.map((l) => languageNames?.of(l) ?? l).join(", ");
}

export function VoiceModelCard({ model, job, missingTool, busy, onInstall, onRemove }: {
  model: TtsModelView;
  job: TtsStatusView["job"];
  missingTool: string | null;
  busy: boolean;
  onInstall: (model: TtsModelView) => Promise<boolean>;
  onRemove: (model: TtsModelView) => void;
}) {
  const [agreeing, setAgreeing] = useState(false);
  const [agreed, setAgreed] = useState(false);
  const anyRunning = !!job && !job.done;
  const ours = job?.modelId === model.id ? job : null;
  const running = !!ours && !ours.done;
  const blocked = !model.int8Supported;
  const install = async () => {
    if (await onInstall(model)) setAgreeing(false);
  };
  return (
    <div className="space-y-2 px-4 py-3" data-testid={`voice-model-${model.id}`}>
      <div className="flex flex-wrap items-start gap-x-3 gap-y-2">
        <div className="min-w-0 flex-1">
          <p className="text-sm font-medium">
            {model.name}
            {model.installed && <span className="ml-2 text-[11px] font-normal text-success">Installed</span>}
          </p>
          <p className="text-xs text-muted-foreground">
            {langsLabel(model.langs)} · {model.voices.length} voices{!model.installed && ` · Download ${mb(model.downloadBytes)}`} · {model.license.name}
          </p>
          <p className="text-xs text-muted-foreground">{model.cpuNote}</p>
        </div>
        {model.installed ? (
          <Button variant="ghost" className={TEXT_BUTTON} disabled={busy || anyRunning} onClick={() => onRemove(model)}>Remove</Button>
        ) : running || agreeing || blocked || missingTool ? null : (
          <Button variant="outline" className={TEXT_BUTTON} disabled={busy || anyRunning} onClick={() => { setAgreed(false); setAgreeing(true); }}>
            Install…
          </Button>
        )}
      </div>
      {!model.installed && blocked && (
        <p className="text-xs text-warning">
          This computer's CPU has neither AVX-VNNI nor AVX-512 VNNI, which this model needs. Install the model without "(int8)" instead.
        </p>
      )}
      {!model.installed && !blocked && missingTool && (
        <p className="text-xs text-warning">
          Installing needs <code>{missingTool}</code> on this host first, for example: <code>sudo apt install {missingTool}</code>
        </p>
      )}
      {running && ours && (
        <p className="flex items-center gap-2 text-xs text-text-2">
          <Loader2 className="size-3.5 animate-spin" />
          {ours.phase === "verify" ? "Checking it runs…" : `Downloading the ${ours.phase}… ${ours.totalBytes ? Math.round((ours.receivedBytes / ours.totalBytes) * 100) : 0}%`}
        </p>
      )}
      {agreeing && !running && (
        <div className="space-y-2 rounded-lg border border-border-soft bg-surface p-3">
          <LicenseTerms license={model.license} />
          <label className="flex items-center gap-2 text-xs">
            <input type="checkbox" checked={agreed} onChange={(e) => setAgreed(e.target.checked)} />
            I agree to the model's license
          </label>
          <div className="flex gap-2">
            <Button className={TEXT_BUTTON} disabled={!agreed || busy || anyRunning} onClick={() => void install()}>Install</Button>
            <Button variant="ghost" className={TEXT_BUTTON} onClick={() => setAgreeing(false)}>Cancel</Button>
          </div>
        </div>
      )}
      {ours?.error && <p className="text-xs text-destructive">Install failed: {ours.error}</p>}
    </div>
  );
}

/** What is agreed to: OpenRAIL-M's use restrictions, or an Apache/MIT license with its NOTICE and caveats. */
function LicenseTerms({ license }: { license: TtsModelView["license"] }) {
  const link = <a href={license.url} target="_blank" rel="noopener noreferrer" className="underline">{license.name}</a>;
  if (license.kind === "openRail") {
    return (
      <>
        <p className="text-xs leading-relaxed">
          The voice model is licensed under the {link} license. You may use it, also commercially, as long as you do not use it to:
        </p>
        <ul className="list-disc space-y-0.5 pl-5 text-xs text-text-2">
          {license.restrictions.map((r) => <li key={r}>{r}</li>)}
        </ul>
      </>
    );
  }
  return (
    <>
      <p className="text-xs leading-relaxed">
        The voice model is licensed under the {link}. You may use, change and share it, also commercially; its copyright notice stays with it.
      </p>
      {license.notice && (
        <pre className="max-h-32 overflow-auto whitespace-pre-wrap rounded-md border border-border-soft bg-panel p-2 font-mono text-[11px] text-text-2">{license.notice}</pre>
      )}
      {license.caveats.length > 0 && (
        <ul className="list-disc space-y-0.5 pl-5 text-xs text-text-2">
          {license.caveats.map((c) => <li key={c}>{c}</li>)}
        </ul>
      )}
    </>
  );
}
