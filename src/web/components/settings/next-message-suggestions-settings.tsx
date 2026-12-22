import { useCallback, useEffect, useState } from "react";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { api } from "@/lib/api-client";
import { useSettingsChanged } from "@/hooks/use-settings-changed";
import { NEXT_MESSAGE_SUGGESTIONS_PATH } from "@/lib/next-message-suggestion";
import {
  SUGGESTION_LIMITS, resolveSuggestionSettings, type NextMessageSuggestionSettings,
} from "../../../shared/next-message-suggestions";
import type { ModelOption } from "../../../types/chat";

interface SuggestionSettingsResponse {
  settings: NextMessageSuggestionSettings;
  spentTodayUsd: number;
}

async function fetchProviderModels(provider: string): Promise<ModelOption[]> {
  const list = await api.get<ModelOption[]>(`/api/settings/ai/providers/${encodeURIComponent(provider)}/models`);
  return Array.isArray(list) ? list : [];
}

/** The route's answer, checked: anything without a settings object is an error, not defaults. */
function parseResponse(raw: unknown): SuggestionSettingsResponse {
  const r = raw as { settings?: unknown; spentTodayUsd?: unknown } | null;
  if (!r || typeof r !== "object" || !r.settings || typeof r.settings !== "object") {
    throw new Error("The server sent no suggestion settings");
  }
  const spent = typeof r.spentTodayUsd === "number" && Number.isFinite(r.spentTodayUsd) ? r.spentTodayUsd : 0;
  return { settings: resolveSuggestionSettings(r.settings), spentTodayUsd: spent };
}

/**
 * Settings → AI Provider: next-message suggestions (`src/shared/next-message-suggestions.ts`).
 * Switches and selects save at once; the daily cap saves on blur, like the fields above it.
 * A refused save shows the server's message under the section and puts the saved values back.
 */
export function NextMessageSuggestionsSettings({ providers, compact, labelSize, fieldGap }: {
  /** The providers chat can run on, as the AI Provider pane lists them. */
  providers: Array<{ id: string; name: string }>;
  compact?: boolean;
  labelSize: string;
  fieldGap: string;
}) {
  const [data, setData] = useState<SuggestionSettingsResponse | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [loadedModels, setLoadedModels] = useState<{ key: string; list: ModelOption[] } | null>(null);
  const [switchingProvider, setSwitchingProvider] = useState(false);
  // Bumped on every load and save, so the uncontrolled inputs show what the server now holds.
  const [revision, setRevision] = useState(0);

  const load = useCallback(() => {
    api.get<unknown>(NEXT_MESSAGE_SUGGESTIONS_PATH)
      .then((next) => { setData(parseResponse(next)); setError(null); setRevision((r) => r + 1); })
      .catch((e: Error) => setError(e.message));
  }, []);
  useEffect(load, [load]);
  useSettingsChanged("ai", load);

  const currentProvider = data?.settings.provider;
  const providerRegistered = !!currentProvider && providers.some((p) => p.id === currentProvider);
  const modelsKey = currentProvider ? `${currentProvider}:${providerRegistered ? "1" : "0"}` : null;

  const loadedKey = loadedModels?.key ?? null;
  useEffect(() => {
    if (!currentProvider || !modelsKey || loadedKey === modelsKey) return;
    let active = true;
    fetchProviderModels(currentProvider)
      .then((list) => {
        if (active) setLoadedModels({ key: modelsKey, list });
      })
      .catch(() => {
        if (active) setLoadedModels({ key: modelsKey, list: [] });
      });
    return () => { active = false; };
  }, [currentProvider, modelsKey, loadedKey]);

  const save = async (patch: Partial<NextMessageSuggestionSettings>) => {
    setSaving(true);
    setError(null);
    try {
      setData(parseResponse(await api.put<unknown>(NEXT_MESSAGE_SUGGESTIONS_PATH, patch)));
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setRevision((r) => r + 1);
      setSaving(false);
    }
  };

  const handleProviderChange = async (nextProvider: string) => {
    if (!data || nextProvider === data.settings.provider) return;
    setSaving(true);
    setSwitchingProvider(true);
    setError(null);
    try {
      let nextModels: ModelOption[] = [];
      try {
        nextModels = await fetchProviderModels(nextProvider);
      } catch {
        nextModels = [];
      }
      const keepCurrent = nextModels.some((m) => m.value === data.settings.model);
      const pickedModel = keepCurrent
        ? undefined
        : (
          nextModels.find((m) => m.isDefault)
          // Claude's list marks no default and starts with Fable, the dearest: take its first Opus.
          ?? (nextProvider === "claude" ? nextModels.find((m) => m.value.startsWith("claude-opus")) : undefined)
          ?? nextModels[0]
        )?.value;
      const patch: Partial<NextMessageSuggestionSettings> = pickedModel
        ? { provider: nextProvider, model: pickedModel }
        : { provider: nextProvider };
      const saved = parseResponse(await api.put<unknown>(NEXT_MESSAGE_SUGGESTIONS_PATH, patch));
      const nextRegistered = providers.some((p) => p.id === nextProvider);
      setLoadedModels(
        saved.settings.provider === nextProvider
          ? { key: `${nextProvider}:${nextRegistered ? "1" : "0"}`, list: nextModels }
          : null,
      );
      setData(saved);
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setRevision((r) => r + 1);
      setSwitchingProvider(false);
      setSaving(false);
    }
  };

  const note = `${compact ? "text-[9px]" : "text-[11px]"} text-muted-foreground`;
  const inputClass = compact ? "h-7 text-[11px]" : undefined;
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
        <p className={`${labelSize} text-text-subtle`}>{error ? `Next-message suggestions: ${error}` : "Loading suggestions…"}</p>
      </div>
    );
  }

  const s = data.settings;
  // The saved provider stays choosable even when chat cannot reach it right now.
  const providerOptions = providers.some((p) => p.id === s.provider) ? providers : [...providers, { id: s.provider, name: s.provider }];
  const isLoadingModels = switchingProvider || loadedKey !== modelsKey;
  const models = loadedKey === modelsKey ? (loadedModels?.list ?? []) : [];
  // A saved model missing from the provider's list (custom, retired, or load failed) stays selected.
  const modelOptions = isLoadingModels
    ? []
    : s.model && !models.some((m) => m.value === s.model)
      ? [...models, { value: s.model, label: s.model }]
      : models;
  const { min: capMin, max: capMax } = SUGGESTION_LIMITS.daily_budget_usd;

  return (
    <div className={`rounded-md border border-border p-3 ${compact ? "space-y-2" : "space-y-3"}`} data-settings="next-message-suggestions">
      {toggle("ai-suggestions-enabled", "Suggest my next message", s.enabled,
        "After a turn you typed, offer the message you are likely to send next: ghost text in the box on a desktop (Tab to use it), a chip above the box on a phone. Nothing is sent until you send it.",
        (v) => void save({ enabled: v }))}

      <div className="grid gap-2 sm:grid-cols-2">
        <div className={`min-w-0 ${fieldGap}`}>
          <Label htmlFor="ai-suggestions-provider" className={labelClass}>Suggestion model provider</Label>
          <Select value={s.provider} disabled={saving} onValueChange={(provider) => void handleProviderChange(provider)}>
            <SelectTrigger id="ai-suggestions-provider" className={`w-full ${compact ? "h-7 text-[11px]" : ""}`}><SelectValue /></SelectTrigger>
            <SelectContent>
              {providerOptions.map((p) => <SelectItem key={p.id} value={p.id}>{p.name}</SelectItem>)}
            </SelectContent>
          </Select>
        </div>
        <div className={`min-w-0 ${fieldGap}`}>
          <Label htmlFor="ai-suggestions-model" className={labelClass}>Suggestion model</Label>
          <Select
            value={isLoadingModels ? "" : s.model}
            disabled={saving || isLoadingModels}
            onValueChange={(model) => {
              if (model && model !== s.model) void save({ model });
            }}
          >
            <SelectTrigger id="ai-suggestions-model" className={`w-full ${compact ? "h-7 text-[11px]" : ""}`}>
              <SelectValue placeholder={isLoadingModels ? "Loading models..." : "Select model"} />
            </SelectTrigger>
            <SelectContent className="max-h-[300px]">
              {modelOptions.map((opt) => <SelectItem key={opt.value} value={opt.value}>{opt.label}</SelectItem>)}
            </SelectContent>
          </Select>
        </div>
      </div>

      <div className={fieldGap}>
        <Label htmlFor="ai-suggestions-cap" className={labelClass}>Daily cap (USD)</Label>
        <Input
          key={`cap-${revision}`}
          id="ai-suggestions-cap"
          type="number"
          min={capMin}
          max={capMax}
          step={0.05}
          defaultValue={s.daily_budget_usd}
          disabled={saving}
          aria-describedby="ai-suggestions-cap-description"
          className={inputClass}
          onBlur={(e) => {
            const raw = Number(e.target.value);
            const cap = e.target.value.trim() === "" || !Number.isFinite(raw) ? null : Math.min(capMax, Math.max(capMin, raw));
            e.target.value = String(cap ?? s.daily_budget_usd);
            if (cap !== null && cap !== s.daily_budget_usd) void save({ daily_budget_usd: cap });
          }}
        />
        <p id="ai-suggestions-cap-description" className={note}>
          Spent today: ${data.spentTodayUsd.toFixed(2)}. At the cap, no more suggestions until tomorrow; 0 means none.
        </p>
      </div>

      {toggle("ai-suggestions-telegram", "Telegram button", s.telegram,
        "Offer the suggestion as a button under the PPM Assistant's answer on Telegram.",
        (v) => void save({ telegram: v }))}

      {toggle("ai-suggestions-claude-native", "Use Claude's own suggestions in Claude chats", s.claude_native,
        "Higher quality, but paid on every turn, automated turns included, and not limited by the daily cap. Applies to Claude chats started after the change; a chat already running keeps its setting until its process restarts.",
        (v) => void save({ claude_native: v }))}

      {error && <p role="alert" className="text-[11px] text-error">{error}</p>}
    </div>
  );
}
