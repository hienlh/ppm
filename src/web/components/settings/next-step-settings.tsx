import { useCallback, useEffect, useState } from "react";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import { api } from "@/lib/api-client";
import { useSettingsChanged } from "@/hooks/use-settings-changed";
import { NEXT_STEP_BUDGET_LIMITS, NEXT_STEP_SETTINGS_PATH, type NextStepSettings } from "../../../shared/next-step";

interface Reply extends NextStepSettings {
  spentTodayUsd: number;
}

function parse(raw: unknown): Reply {
  const r = raw as Partial<Reply> | null;
  if (!r || typeof r !== "object" || typeof r.tool !== "boolean" || typeof r.fallback !== "boolean" || typeof r.daily_budget_usd !== "number") {
    throw new Error("The server sent no next-step settings");
  }
  return { tool: r.tool, fallback: r.fallback, daily_budget_usd: r.daily_budget_usd, spentTodayUsd: typeof r.spentTodayUsd === "number" ? r.spentTodayUsd : 0 };
}

/**
 * Settings → AI Provider: the next-step box (ppm/155, `src/shared/next-step.ts`). The tool switch is the same one
 * Settings → Tools shows (`ai.ppm_tools.next_step`); the fallback has its own switch and daily cap. Switches save at
 * once, the cap on blur.
 */
export function NextStepSettingsBlock({ compact, labelSize, fieldGap }: { compact?: boolean; labelSize: string; fieldGap: string }) {
  const [data, setData] = useState<Reply | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [revision, setRevision] = useState(0);

  const load = useCallback(() => {
    api.get<unknown>(NEXT_STEP_SETTINGS_PATH)
      .then((next) => { setData(parse(next)); setError(null); setRevision((r) => r + 1); })
      .catch((e: Error) => setError(e.message));
  }, []);
  useEffect(load, [load]);
  useSettingsChanged("ai", load);

  const save = async (patch: Partial<NextStepSettings>) => {
    setSaving(true);
    setError(null);
    try {
      setData(parse(await api.put<unknown>(NEXT_STEP_SETTINGS_PATH, patch)));
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setRevision((r) => r + 1);
      setSaving(false);
    }
  };

  const note = `${compact ? "text-[9px]" : "text-[11px]"} text-muted-foreground`;
  const labelClass = compact ? labelSize : undefined;
  const toggle = (id: string, label: string, checked: boolean, description: string, onChange: (v: boolean) => void) => (
    <div className="flex items-start justify-between gap-3">
      <div className={fieldGap}>
        <Label htmlFor={id} className={labelClass}>{label}</Label>
        <p id={`${id}-description`} className={note}>{description}</p>
      </div>
      <Switch id={id} aria-describedby={`${id}-description`} checked={checked} disabled={saving} onCheckedChange={onChange} />
    </div>
  );

  if (!data) {
    return (
      <div className="rounded-md border border-border p-3">
        <p className={`${labelSize} text-text-subtle`}>{error ? `Next-step box: ${error}` : "Loading next-step box…"}</p>
      </div>
    );
  }

  const { min, max } = NEXT_STEP_BUDGET_LIMITS;
  return (
    <div className={`rounded-md border border-border p-3 ${compact ? "space-y-2" : "space-y-3"}`} data-settings="next-step">
      {toggle("ai-next-step-tool", "Next-step box", data.tool,
        "At the end of a turn that leaves you a decision, the AI puts its question and up to three reply buttons under the answer, in PPM and on Telegram. A button sends its label as your message; Ctrl/⌘+Enter presses the first while the message box is empty.",
        (v) => void save({ tool: v }))}

      {toggle("ai-next-step-fallback", "Fill it when the AI did not", data.fallback,
        "When an answer to your message ends on a question but the AI left the box empty, a cheap model reads that answer and fills the box. It runs on the suggestion model above, within the cap below.",
        (v) => void save({ fallback: v }))}

      <div className={fieldGap}>
        <Label htmlFor="ai-next-step-cap" className={labelClass}>Fallback daily cap (USD)</Label>
        <Input
          key={`cap-${revision}`}
          id="ai-next-step-cap"
          type="number"
          min={min}
          max={max}
          step={0.05}
          defaultValue={data.daily_budget_usd}
          disabled={saving}
          aria-describedby="ai-next-step-cap-description"
          className={compact ? "h-7 text-[11px]" : undefined}
          onBlur={(e) => {
            const raw = Number(e.target.value);
            const cap = e.target.value.trim() === "" || !Number.isFinite(raw) ? null : Math.min(max, Math.max(min, raw));
            e.target.value = String(cap ?? data.daily_budget_usd);
            if (cap !== null && cap !== data.daily_budget_usd) void save({ daily_budget_usd: cap });
          }}
        />
        <p id="ai-next-step-cap-description" className={note}>
          Spent today: ${data.spentTodayUsd.toFixed(2)}. At the cap, the fallback stops until tomorrow; 0 means never.
        </p>
      </div>

      {error && <p role="alert" className="text-[11px] text-error">{error}</p>}
    </div>
  );
}
