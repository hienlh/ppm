import { useState, useEffect, useCallback } from "react";
import { AlertTriangle, ExternalLink, RefreshCw, Trash2 } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { getAISettings, updateAISettings, type AISettings } from "@/lib/api-settings";
import { api } from "@/lib/api-client";
import { useSettingsChanged } from "@/hooks/use-settings-changed";
import { ProviderBadge } from "@/components/chat/provider-selector";
import { AccountsStatusCallout } from "./accounts/accounts-status-callout";
import { openSettings } from "./open-settings";
import { CodexCliSettings } from "./codex-cli-settings";
import { CodexContextSettings } from "./codex-context-settings";
import { McpSignInList } from "@/components/mcp-auth/mcp-sign-in-list";
import { antigravityEffortOptions, antigravityModelSupportsXhigh, effortNotice, effortOptionsForModel, nearestSupportedEffort, noticeText, shownEffort } from "@/components/chat/model-thinking-selector-helpers";
import { autoModelLabel, modelDisplayName } from "@/lib/model-display-name";
import type { EffortStatus } from "../../../shared/effort-status";
import type { ModelOption } from "../../../types/chat";
import { DEFAULT_CLAUDE_MODEL } from "../../../types/claude-models";
import { LOG_ONLY_IDLE_MINUTES, leftoverIdleMinutes, MAX_LEFTOVER_IDLE_MINUTES } from "../../../shared/leftover-processes";
import { MemoryGuardSettingsFields } from "./memory-guard-settings";
import { ChatWakeSettingsFields } from "./chat-wake-settings";
import { MachineGuardSettingsFields } from "./machine-guard-settings";
import { NextMessageSuggestionsSettings } from "./next-message-suggestions-settings";
import { NextStepSettingsBlock } from "./next-step-settings";
import type { ProviderProbeStatus } from "../../../shared/provider-probe-status";

const PERMISSION_MODE_OPTIONS = [
  { value: "bypassPermissions", label: "Bypass permissions (default)" },
  { value: "default", label: "Ask before edits" },
  { value: "acceptEdits", label: "Smart (edits automatically)" },
  { value: "plan", label: "Plan mode" },
];

const PROVIDER_NAMES: Record<string, string> = {
  claude: "Claude",
  cursor: "Cursor",
  codex: "Codex",
  gemini: "Gemini",
  antigravity: "Antigravity",
};

export function AISettingsSection({ compact }: { compact?: boolean } = {}) {
  const [settings, setSettings] = useState<AISettings | null>(null);
  const [activeTab, setActiveTab] = useState<string>("");
  const [models, setModels] = useState<ModelOption[]>([]);
  const [modelsLoading, setModelsLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [revision, setRevision] = useState(0);
  const [probeStatuses, setProbeStatuses] = useState<ProviderProbeStatus[]>([]);
  const [probing, setProbing] = useState(false);

  useEffect(() => {
    getAISettings().then((s) => {
      setSettings(s);
      setActiveTab(s.default_provider ?? "claude");
    }).catch((e) => setError(e.message));
  }, []);

  // Changed elsewhere (another device, `ppm ai set`): read again, keeping the open tab; the
  // revision bump re-seeds the uncontrolled fields with what the server now holds.
  useSettingsChanged("ai", () => {
    getAISettings().then((s) => { setSettings(s); setRevision((r) => r + 1); }).catch(() => {});
  });

  // A provider keeps its config entry — and so its tab — once it has ever been
  // configured, which says nothing about whether chat can reach it now. Keyed on
  // the tab rather than on mount so switching back picks up a retry that has
  // since succeeded on its own; `activeRegistered` is deliberately NOT a
  // dependency, since it is derived from what this sets.
  useEffect(() => {
    if (!activeTab) return;
    api.get<ProviderProbeStatus[]>("/api/settings/ai/providers/status")
      .then(setProbeStatuses)
      .catch(() => setProbeStatuses([]));
  }, [activeTab]);

  const unavailable = probeStatuses.find((s) => s.id === activeTab && !s.registered);
  // A provider nothing probed (claude) is available by construction.
  const activeRegistered = !unavailable;

  // Fetch models when active tab changes — uses global settings endpoint.
  // `activeRegistered` is in the deps so a successful retry refetches the list
  // that came back empty while the provider was missing from the registry.
  useEffect(() => {
    if (!activeTab) return;
    setModelsLoading(true);
    api.get<ModelOption[]>(`/api/settings/ai/providers/${activeTab}/models`)
      .then(setModels)
      .catch(() => setModels([]))
      .finally(() => setModelsLoading(false));
  }, [activeTab, activeRegistered]);

  // `CLAUDE_CODE_EFFORT_LEVEL` or a cap in the user's Claude Code settings makes the default
  // below inert for every project, which the select alone would not show.
  const [effortStatus, setEffortStatus] = useState<EffortStatus | null>(null);
  const defaultModel = settings?.providers[activeTab]?.model;
  useEffect(() => {
    setEffortStatus(null);
    if (!activeTab) return;
    let active = true;
    const query = defaultModel ? `?model=${encodeURIComponent(defaultModel)}` : "";
    api.get<{ status: EffortStatus | null }>(`/api/settings/ai/providers/${activeTab}/effort-status${query}`)
      .then(({ status }) => { if (active) setEffortStatus(status); })
      .catch(() => {});
    return () => { active = false; };
  }, [activeTab, defaultModel]);

  const retryProbe = async () => {
    setProbing(true);
    try {
      const updated = await api.post<ProviderProbeStatus>(`/api/settings/ai/providers/${activeTab}/probe`);
      setProbeStatuses((prev) => prev.map((s) => (s.id === updated.id ? updated : s)));
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setProbing(false);
    }
  };

  const providerTabs = settings
    ? Object.keys(settings.providers)
        .filter((k) => k !== "mock")
        .map((id) => ({ id, name: PROVIDER_NAMES[id] ?? id }))
    : [];

  const config = settings?.providers[activeTab];
  const isSdkProvider = config?.type === "agent-sdk" || (!config?.type && activeTab === "claude");
  const effortOverride = effortNotice(
    shownEffort(config?.effort, effortStatus),
    effortStatus,
    config?.model ? modelDisplayName(config.model) : "the model",
  );

  const handleSettingsSave = async (patch: Partial<AISettings>) => {
    if (!settings) return false;
    setSaving(true);
    setError(null);
    try {
      const updated = await updateAISettings(patch);
      setSettings(updated);
      setRevision((r) => r + 1);
      return true;
    } catch (e) {
      setError((e as Error).message);
      return false;
    } finally {
      setSaving(false);
    }
  };

  const handleSave = (field: string, value: unknown) =>
    handleSettingsSave({ providers: { [activeTab]: { [field]: value } } });

  const labelSize = compact ? "text-[11px]" : "text-sm";
  const headingSize = compact ? "text-xs" : "text-sm";
  const gapSize = compact ? "space-y-2" : "space-y-4";
  const innerGap = compact ? "space-y-1.5" : "space-y-3";
  const fieldGap = compact ? "space-y-1" : "space-y-1.5";

  if (!settings) {
    return (
      <div className={innerGap}>
        <h3 className={`${headingSize} font-medium text-text-secondary`}>AI Settings</h3>
        <p className={`${labelSize} text-text-subtle`}>
          {error ? `Error: ${error}` : "Loading..."}
        </p>
      </div>
    );
  }

  // Model select options: use fetched models, with "auto" option for non-SDK providers
  const modelOptions = isSdkProvider
    ? models
    : [{ value: "__default__", label: autoModelLabel(models) }, ...models];

  const antigravityModel = activeTab === "antigravity"
    ? models.find((m) => m.value === (config?.model || models.find((x) => x.isDefault)?.value))
    : undefined;
  const antigravityEfforts = antigravityEffortOptions(antigravityModel, config?.effort === "xhigh");
  const antigravityEffortValue = antigravityModel && !antigravityModelSupportsXhigh(antigravityModel)
    && (config?.effort === "xhigh" || config?.effort === "max")
    ? "high"
    : (config?.effort ?? "high");

  const sdkModel = isSdkProvider
    ? models.find((m) => m.value === (config?.model ?? DEFAULT_CLAUDE_MODEL))
    : undefined;
  const sdkEfforts = effortOptionsForModel(activeTab, sdkModel);
  const sdkEffortValue = activeTab === "codex"
    // A Codex level the model lacks shows as the nearest one it takes, which is what the server sends.
    ? nearestSupportedEffort(config?.effort ?? "high", sdkModel?.supportedEfforts)
    : sdkModel?.supportedEfforts && !sdkEfforts.some((o) => o.value === (config?.effort ?? "high"))
      ? "high"
      : (config?.effort ?? "high");

  return (
    <div className={gapSize}>
      <h3 className={`${headingSize} font-medium text-text-secondary`}>AI Settings</h3>

      <div className={fieldGap}>
        <Label htmlFor="ai-new-chat-provider" className={compact ? labelSize : undefined}>New chat provider</Label>
        <Select
          value={settings.new_chat_provider_mode ?? "default"}
          disabled={saving}
          onValueChange={(value) => handleSettingsSave({ new_chat_provider_mode: value as "default" | "follow-focus" })}
        >
          <SelectTrigger id="ai-new-chat-provider" className={`w-full ${compact ? "h-7 text-[11px]" : ""}`}><SelectValue /></SelectTrigger>
          <SelectContent>
            <SelectItem value="follow-focus">Follow last focused chat</SelectItem>
            <SelectItem value="default">Always use default provider</SelectItem>
          </SelectContent>
        </Select>
        <p className={`${compact ? "text-[9px]" : "text-[11px]"} text-muted-foreground`}>
          {settings.new_chat_provider_mode === "follow-focus"
            ? "New tabs follow the last chat you focused in this project, across panels. Existing tabs keep their provider."
            : "New tabs always use the default provider. Existing tabs keep their provider."}
        </p>
      </div>

      <div className={fieldGap}>
        <Label htmlFor="ai-default-provider" className={compact ? labelSize : undefined}>Default provider</Label>
        <Select value={settings.default_provider} disabled={saving}
          onValueChange={(default_provider) => handleSettingsSave({ default_provider })}>
          <SelectTrigger id="ai-default-provider" className={`w-full ${compact ? "h-7 text-[11px]" : ""}`}><SelectValue /></SelectTrigger>
          <SelectContent>
            {providerTabs.map((p) => <SelectItem key={p.id} value={p.id}>{p.name}</SelectItem>)}
          </SelectContent>
        </Select>
        {settings.new_chat_provider_mode === "follow-focus" && (
          <p className={`${compact ? "text-[9px]" : "text-[11px]"} text-muted-foreground`}>
            Used when no chat has been focused in this project yet.
          </p>
        )}
      </div>

      <div className="flex items-start justify-between gap-3 rounded-md border border-border p-3">
        <div className={fieldGap}>
          <Label htmlFor="ai-share-provider-context" className={compact ? labelSize : undefined}>
            Share rules and memory between providers
          </Label>
          <p id="ai-share-provider-context-description" className={`${compact ? "text-[9px]" : "text-[11px]"} text-muted-foreground`}>
            Share project rules and memory, plus global instruction files, across providers.
            Applies from the next project-chat message. Turning off keeps context already sent.
          </p>
        </div>
        <Switch
          id="ai-share-provider-context"
          aria-describedby="ai-share-provider-context-description"
          checked={settings.share_provider_context ?? true}
          disabled={saving}
          onCheckedChange={(checked) => handleSettingsSave({ share_provider_context: checked })}
        />
      </div>

      <div className="flex items-start justify-between gap-3 rounded-md border border-border p-3">
        <div className={fieldGap}>
          <Label htmlFor="ai-resume-recovery" className={compact ? labelSize : undefined}>
            Recover lost Claude chats
          </Label>
          <p id="ai-resume-recovery-description" className={`${compact ? "text-[9px]" : "text-[11px]"} text-muted-foreground`}>
            When Claude Code no longer has a chat (its folder was deleted, the chat is over 30 days old, or it
            moved to another machine), start a new Claude session in that chat with the messages and answers PPM
            kept. Off, the chat says the history is gone and the next message starts fresh.
          </p>
        </div>
        <Switch
          id="ai-resume-recovery"
          aria-describedby="ai-resume-recovery-description"
          checked={settings.resume_recovery !== false}
          disabled={saving}
          onCheckedChange={(checked) => handleSettingsSave({ resume_recovery: checked })}
        />
      </div>

      <div className={fieldGap}>
        <Label htmlFor="ai-leftover-idle" className={compact ? labelSize : undefined}>
          Stop leftover processes after (idle minutes, 0 = log only)
        </Label>
        <Input
          key={`leftover-${revision}`}
          id="ai-leftover-idle"
          type="number"
          min={0}
          max={MAX_LEFTOVER_IDLE_MINUTES}
          defaultValue={leftoverIdleMinutes(settings)}
          aria-describedby="ai-leftover-idle-description"
          className={compact ? "h-7 text-[11px]" : undefined}
          onBlur={(e) => {
            // min/max bound only the spinner: a typed number is brought into range here, and a
            // cleared field shows the saved value again rather than looking saved.
            const val = parseInt(e.target.value);
            const minutes = isNaN(val) ? null : Math.min(Number(e.target.max), Math.max(Number(e.target.min), val));
            e.target.value = String(minutes ?? leftoverIdleMinutes(settings));
            if (minutes !== null) handleSettingsSave({ leftover_processes_idle_minutes: minutes });
          }}
        />
        <p id="ai-leftover-idle-description" className={`${compact ? "text-[9px]" : "text-[11px]"} text-muted-foreground`}>
          Servers, emulators and other processes a chat&apos;s commands started and left running are stopped once
          the chat has been idle this long, and at once when the chat is deleted. At 0 nothing is stopped: the
          server log names what {LOG_ONLY_IDLE_MINUTES} idle minutes would have stopped. Linux with systemd only.
        </p>
      </div>

      <MemoryGuardSettingsFields
        settings={settings}
        revision={revision}
        compact={compact}
        labelSize={labelSize}
        fieldGap={fieldGap}
        onSave={(patch) => handleSettingsSave(patch)}
      />

      <ChatWakeSettingsFields
        settings={settings}
        revision={revision}
        compact={compact}
        labelSize={labelSize}
        fieldGap={fieldGap}
        onSave={(patch) => handleSettingsSave(patch)}
      />

      <MachineGuardSettingsFields
        settings={settings.machine_guard}
        disabled={saving}
        compact={compact}
        labelSize={labelSize}
        fieldGap={fieldGap}
        onSave={(patch) => handleSettingsSave({ machine_guard: patch })}
      />

      <NextMessageSuggestionsSettings
        providers={providerTabs.filter((p) => !probeStatuses.some((st) => st.id === p.id && !st.registered))}
        compact={compact}
        labelSize={labelSize}
        fieldGap={fieldGap}
      />

      <NextStepSettingsBlock compact={compact} labelSize={labelSize} fieldGap={fieldGap} />

      {/* Provider tabs */}
      {providerTabs.length > 1 && (
        <div className="flex gap-0.5 border-b border-border/50 -mx-1 px-1">
          {providerTabs.map((p) => (
            <button
              key={p.id}
              onClick={() => setActiveTab(p.id)}
              className={`flex items-center gap-1 px-2 py-1 text-[11px] rounded-t transition-colors ${
                activeTab === p.id
                  ? "text-primary border-b-2 border-primary font-medium"
                  : "text-text-subtle hover:text-text-secondary"
              }`}
            >
              <ProviderBadge providerId={p.id} />
              <span className="capitalize">{p.name}</span>
            </button>
          ))}
        </div>
      )}

      <div className={innerGap}>
        {/* Why chat is not offering this provider. Without it the only record is a
            log line at startup, and the composer's provider chip is hidden while
            one provider is registered — so the option does not even render. */}
        {unavailable && (
          <div className="flex items-start gap-2 rounded-md border border-warning/30 bg-warning/5 px-2.5 py-2">
            <AlertTriangle className="size-3.5 text-warning shrink-0 mt-0.5" />
            <div className="min-w-0 flex-1 space-y-1.5">
              <p className={`${labelSize} text-text-secondary`}>
                {PROVIDER_NAMES[activeTab] ?? activeTab} is not available in chat — PPM could not start it.
              </p>
              <p className="text-[11px] text-muted-foreground break-words">{unavailable.reason}</p>
              {unavailable.nextProbeAt && (
                <p className="text-[11px] text-text-subtle">
                  Checking again at {new Date(unavailable.nextProbeAt).toLocaleTimeString()}
                </p>
              )}
              <Button
                variant="outline"
                size="sm"
                onClick={retryProbe}
                disabled={probing}
                className="gap-1.5 cursor-pointer min-h-11 md:min-h-8"
              >
                <RefreshCw className={`size-3.5 ${probing ? "animate-spin" : ""}`} />
                {probing ? "Checking..." : "Check again"}
              </Button>
            </div>
          </div>
        )}

        {/* Sign-ins live on the Accounts page — this tab is about how the provider runs. One line says how
            its accounts stand, with the way there. */}
        {compact ? (
          // The chat footer's small popover keeps a plain link: the line would read every account each time it opens.
          (activeTab === "claude" || activeTab === "codex" || activeTab === "antigravity") && (
            <button type="button" onClick={() => openSettings("accounts")}
              className="w-full flex items-center justify-between gap-2 rounded-md border border-border px-2.5 py-2 text-left cursor-pointer hover:bg-surface-elevated transition-colors">
              <span className={`${labelSize} text-text-secondary`}>{PROVIDER_NAMES[activeTab] ?? activeTab} accounts &amp; usage</span>
              <ExternalLink className="size-3.5 text-text-subtle shrink-0" />
            </button>
          )
        ) : <AccountsStatusCallout provider={activeTab} />}

        {/* Default permission mode first, in the same place for every provider: Claude's own fields are
            long enough to push it out of sight at the bottom. */}
        <div className={fieldGap}>
          <Label htmlFor="ai-permission-mode" className={compact ? labelSize : undefined}>Default Permission Mode</Label>
          <Select
            value={config?.permission_mode ?? "bypassPermissions"}
            onValueChange={(v) => handleSave("permission_mode", v)}
          >
            <SelectTrigger id="ai-permission-mode" className={`w-full ${compact ? "h-7 text-[11px]" : ""}`}>
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {PERMISSION_MODE_OPTIONS.map((opt) => (
                <SelectItem key={opt.value} value={opt.value}>
                  {opt.label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>

        {/* Model selector — dynamic, works for all providers */}
        {models.length > 0 && (
          <div className={fieldGap}>
            <Label htmlFor="ai-model" className={compact ? labelSize : undefined}>Model</Label>
            <Select
              value={isSdkProvider ? (config?.model ?? DEFAULT_CLAUDE_MODEL) : (config?.model || "__default__")}
              onValueChange={(v) => {
                const nextModel = v === "__default__" ? undefined : v;
                if (activeTab === "antigravity" && (config?.effort === "xhigh" || config?.effort === "max")) {
                  const target = models.find((m) => m.value === (nextModel || models.find((x) => x.isDefault)?.value));
                  if (target && !antigravityModelSupportsXhigh(target)) {
                    handleSettingsSave({ providers: { antigravity: { model: nextModel, effort: "high" } } });
                    return;
                  }
                } else if (isSdkProvider && config?.effort === "xhigh") {
                  const target = models.find((m) => m.value === nextModel);
                  if (target?.supportedEfforts && !target.supportedEfforts.includes("xhigh")) {
                    handleSettingsSave({ providers: { [activeTab]: { model: nextModel, effort: "high" } } });
                    return;
                  }
                }
                handleSave("model", nextModel);
              }}
              disabled={modelsLoading}
            >
              <SelectTrigger id="ai-model" className={`w-full ${compact ? "h-7 text-[11px]" : ""}`}>
                <SelectValue placeholder={modelsLoading ? "Loading models..." : "Select model"} />
              </SelectTrigger>
              <SelectContent className="max-h-[300px]">
                {modelOptions.map((opt) => (
                  <SelectItem key={opt.value} value={opt.value}>
                    {opt.label}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
        )}

        {activeTab === "antigravity" && (
          <div className={fieldGap}>
            <Label htmlFor="ai-antigravity-effort" className={compact ? labelSize : undefined}>Effort</Label>
            <Select
              value={antigravityEffortValue}
              onValueChange={(v) => handleSave("effort", v)}
            >
              <SelectTrigger id="ai-antigravity-effort" className={`w-full ${compact ? "h-7 text-[11px]" : ""}`}>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {antigravityEfforts.map((opt) => (
                  <SelectItem key={opt.value} value={opt.value}>
                    {opt.label}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
        )}

        {activeTab === "codex" && (
          <CodexCliSettings version={settings.codex_cli_version} compact={compact} saving={saving}
            onSave={(codex_cli_version) => handleSettingsSave({ codex_cli_version })} />
        )}

        {activeTab === "codex" && (
          <CodexContextSettings key={JSON.stringify([config?.model_context_window, config?.model_auto_compact_token_limit])} config={config}
            compact={compact} saving={saving}
            onSave={(patch) => handleSettingsSave({ providers: { codex: patch } })} />
        )}

        {/* SDK-specific fields */}
        {isSdkProvider && (
          <>
            <div className={fieldGap} data-settings-field="ai.providers.base_url">
              <Label htmlFor="ai-base-url" className={compact ? labelSize : undefined}>Base URL</Label>
              <Input
                key={`baseurl-${activeTab}-${revision}`}
                id="ai-base-url"
                type="url"
                defaultValue={config?.base_url ?? ""}
                placeholder="https://api.anthropic.com (default)"
                className={compact ? "h-7 text-[11px]" : undefined}
                onBlur={(e) => {
                  const val = e.target.value.trim();
                  handleSave("base_url", val || undefined);
                }}
              />
            </div>

            <div className={fieldGap} data-settings-field="ai.providers.api_key">
              <Label htmlFor="ai-api-key" className={compact ? labelSize : undefined}>API Key / Token</Label>
              <Input
                key={`apikey-${activeTab}-${revision}`}
                id="ai-api-key"
                type="password"
                defaultValue={config?.api_key ?? ""}
                placeholder="sk-ant-... (optional, overrides accounts)"
                className={compact ? "h-7 text-[11px] font-mono" : "font-mono"}
                onBlur={(e) => {
                  const val = e.target.value.trim();
                  if (val.startsWith("••••")) return;
                  handleSave("api_key", val || undefined);
                }}
              />
              <p className={`${compact ? "text-[9px]" : "text-[11px]"} text-muted-foreground`}>
                Direct API key or OAuth token. Leave empty to use connected accounts.
              </p>
            </div>

            <div className={fieldGap}>
              <Label htmlFor="ai-effort" className={compact ? labelSize : undefined}>Effort</Label>
              <Select
                value={sdkEffortValue}
                onValueChange={(v) => handleSave("effort", v)}
              >
                <SelectTrigger id="ai-effort" className={`w-full ${compact ? "h-7 text-[11px]" : ""}`}>
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {sdkEfforts.map((opt) => (
                    <SelectItem key={opt.value} value={opt.value}>
                      {opt.label}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
              {effortOverride && (
                <div role="note" className="flex items-start gap-2 rounded-md border border-warning/30 bg-warning/5 px-2.5 py-2">
                  <AlertTriangle className="size-3.5 text-warning shrink-0 mt-0.5" />
                  <div className="min-w-0 flex-1 space-y-1">
                    <p className={`${labelSize} text-text-secondary`}>{effortOverride.title}</p>
                    <p className="text-[11px] text-muted-foreground break-words">{noticeText(effortOverride.detail)}</p>
                  </div>
                </div>
              )}
            </div>

            <div className={fieldGap}>
              <Label htmlFor="ai-max-turns" className={compact ? labelSize : undefined}>Max Turns (up to 1000, 0 = no limit)</Label>
              <Input
                key={`turns-${activeTab}-${revision}`}
                id="ai-max-turns"
                type="number"
                min={0}
                max={1000}
                defaultValue={config?.max_turns ?? 100}
                className={compact ? "h-7 text-[11px]" : undefined}
                onBlur={(e) => {
                  // min/max bound only the spinner: a typed number is brought into range here, and a
                  // cleared field shows the saved value again rather than looking saved.
                  const val = parseInt(e.target.value);
                  const turns = isNaN(val) ? null : Math.min(Number(e.target.max), Math.max(Number(e.target.min), val));
                  e.target.value = String(turns ?? config?.max_turns ?? 100);
                  if (turns !== null) handleSave("max_turns", turns);
                }}
              />
              {(config?.max_turns === 0 || (config?.max_turns ?? 0) > 500) && (
                <p className={`flex items-start gap-1.5 ${compact ? "text-[9px]" : "text-[11px]"} text-muted-foreground`}>
                  <AlertTriangle className="size-3 text-warning shrink-0 mt-px" />
                  Every step is a paid model call. With a limit this high, or none, a task left running unattended can go on for hours and run up a large bill.
                </p>
              )}
            </div>

            <div className={fieldGap}>
              <Label htmlFor="ai-budget" className={compact ? labelSize : undefined}>Max Budget (USD)</Label>
              <Input
                key={`budget-${activeTab}-${revision}`}
                id="ai-budget"
                type="number"
                step={0.1}
                min={0.01}
                max={50}
                defaultValue={config?.max_budget_usd ?? ""}
                placeholder="No limit"
                className={compact ? "h-7 text-[11px]" : undefined}
                onBlur={(e) => {
                  const val = parseFloat(e.target.value);
                  handleSave("max_budget_usd", isNaN(val) ? undefined : val);
                }}
              />
            </div>

            <div className={fieldGap}>
              <Label htmlFor="ai-thinking" className={compact ? labelSize : undefined}>Thinking Budget (tokens)</Label>
              <Input
                key={`thinking-${activeTab}-${revision}`}
                id="ai-thinking"
                type="number"
                min={0}
                defaultValue={config?.thinking_budget_tokens ?? ""}
                placeholder="Adaptive (model decides)"
                className={compact ? "h-7 text-[11px]" : undefined}
                onBlur={(e) => {
                  const val = parseInt(e.target.value);
                  handleSave("thinking_budget_tokens", isNaN(val) ? undefined : val);
                }}
              />
            </div>

            <div className="flex items-center justify-between gap-2">
              <div>
                <Label htmlFor="ai-agent-teams" className={compact ? labelSize : undefined}>Agent Teams</Label>
                <p className={`${compact ? "text-[9px]" : "text-[11px]"} text-muted-foreground`}>
                  Experimental. Enables multi-agent collaboration with shared tasks and messaging. Uses ~7x more tokens.
                </p>
              </div>
              <Switch
                id="ai-agent-teams"
                checked={config?.agent_teams ?? false}
                onCheckedChange={(v) => handleSave("agent_teams", v)}
              />
            </div>

            {config?.agent_teams && (
              <TeamListSection compact={compact} />
            )}

            <SavedApprovalsSection compact={compact} />

            <div className="flex items-center justify-between gap-2">
              <div>
                <Label htmlFor="ai-context-1m" className={compact ? labelSize : undefined}>1M Context Window</Label>
                <p className={`${compact ? "text-[9px]" : "text-[11px]"} text-muted-foreground`}>
                  On by default: Opus and Sonnet chats get a 1M-token window; off holds them to 200K. Needs an account with 1M access.
                </p>
              </div>
              <Switch
                id="ai-context-1m"
                checked={config?.context_1m ?? true}
                onCheckedChange={(v) => handleSave("context_1m", v)}
              />
            </div>

            <div className="flex items-center justify-between gap-2">
              <div>
                <Label htmlFor="ai-inherit-mcp" className={compact ? labelSize : undefined}>Inherit Claude Code MCP</Label>
                <p className={`${compact ? "text-[9px]" : "text-[11px]"} text-muted-foreground`}>
                  Auto-load MCP servers from Claude Code's ~/.claude.json (global + per-project). Your own MCP servers override inherited ones.
                </p>
              </div>
              <Switch
                id="ai-inherit-mcp"
                checked={config?.inherit_claude_mcp ?? true}
                onCheckedChange={(v) => handleSave("inherit_claude_mcp", v)}
              />
            </div>

            <div className={fieldGap}>
              <Label className={compact ? labelSize : undefined}>MCP sign-in</Label>
              <p className={`${compact ? "text-[9px]" : "text-[11px]"} text-muted-foreground`}>
                Servers that use OAuth stay unavailable to Claude until someone signs in. Project-scoped servers are listed in the project's AI Resources panel.
              </p>
              <div className="-mx-2">
                <McpSignInList showWhenEmpty />
              </div>
            </div>
          </>
        )}

        {/* Common field: system prompt (all providers) */}
        <div className={fieldGap}>
          <Label htmlFor="ai-system-prompt" className={compact ? labelSize : undefined}>Additional Instructions</Label>
          <textarea
            key={`sysprompt-${activeTab}-${revision}`}
            id="ai-system-prompt"
            rows={compact ? 3 : 4}
            defaultValue={config?.system_prompt ?? ""}
            placeholder={`Enter additional instructions for ${activeTab}...`}
            aria-describedby={activeTab === "antigravity" ? "ai-system-prompt-description" : undefined}
            className={`w-full rounded-md border border-input bg-background px-3 py-2 ring-offset-background placeholder:text-muted-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 ${compact ? "text-[11px]" : "text-sm"}`}
            onBlur={(e) => {
              const val = e.target.value.trim();
              handleSave("system_prompt", val || undefined);
            }}
          />
          {activeTab === "antigravity" && (
            <p id="ai-system-prompt-description" className={`${compact ? "text-[9px]" : "text-[11px]"} text-muted-foreground`}>
              Antigravity reads these only when PPM starts a new chat, and a chat keeps the ones it started with.
            </p>
          )}
        </div>
      </div>

      {saving && <p className="text-xs text-text-subtle">Saving...</p>}
      {error && <p className="text-xs text-error">{error}</p>}
    </div>
  );
}

/**
 * What "Always in this project" on a Claude approval card allowed, by project, each removable.
 * Hidden while there is none.
 */
function SavedApprovalsSection({ compact }: { compact?: boolean }) {
  const [rules, setRules] = useState<{ projectPath: string; key: string; label: string; savedAt: string }[]>([]);
  const load = useCallback(() => { api.get<typeof rules>("/api/settings/approval-rules").then(setRules).catch(() => {}); }, []);
  useEffect(() => { load(); }, [load]);
  if (rules.length === 0) return null;
  const remove = async (projectPath: string, key: string) => {
    try {
      await api.del("/api/settings/approval-rules", { projectPath, key });
      setRules((prev) => prev.filter((r) => !(r.projectPath === projectPath && r.key === key)));
    } catch { load(); }
  };
  return (
    <div className="space-y-1.5" data-saved-approvals="">
      <Label className={compact ? "text-[11px]" : undefined}>Always allowed in a project ({rules.length})</Label>
      <p className="text-[11px] text-text-subtle">Saved from Claude approval cards. These calls run without asking in every chat of that project.</p>
      {rules.map((r) => (
        <div key={r.projectPath + "\u0000" + r.key} className="flex items-center justify-between gap-2 rounded bg-surface-elevated p-2 text-xs">
          <div className="min-w-0">
            <div className="truncate font-medium">{r.key.startsWith("bash-exact:") ? r.key.slice("bash-exact:".length) : r.label}</div>
            <div className="truncate text-text-subtle" title={r.projectPath}>{r.projectPath}</div>
          </div>
          <button
            onClick={() => void remove(r.projectPath, r.key)}
            className="ml-2 shrink-0 p-1 text-text-subtle hover:text-error"
            aria-label={"Remove " + r.label}
          >
            <Trash2 className="size-3.5" />
          </button>
        </div>
      ))}
    </div>
  );
}

/** Team list shown below the Agent Teams toggle in AI Settings */
function TeamListSection({ compact }: { compact?: boolean }) {
  const [teams, setTeams] = useState<any[]>([]);
  const [loading, setLoading] = useState(false);
  const [deleteConfirm, setDeleteConfirm] = useState<string | null>(null);

  const fetchTeams = useCallback(async () => {
    setLoading(true);
    try {
      const data = await api.get<any[]>("/api/teams");
      setTeams(data ?? []);
    } catch {}
    setLoading(false);
  }, []);

  useEffect(() => { fetchTeams(); }, [fetchTeams]);

  const handleDelete = async (name: string) => {
    try {
      await api.del(`/api/teams/${encodeURIComponent(name)}`);
      setTeams((prev) => prev.filter((t) => t.name !== name));
      setDeleteConfirm(null);
    } catch {}
  };

  if (teams.length === 0 && !loading) return null;

  return (
    <div className="space-y-1.5">
      <div className="flex items-center justify-between">
        <Label className={compact ? "text-[11px]" : undefined}>
          Teams ({teams.length})
        </Label>
        <button onClick={fetchTeams} className="text-text-subtle hover:text-foreground p-1" aria-label="Refresh teams">
          <RefreshCw className={`size-3 ${loading ? "animate-spin" : ""}`} />
        </button>
      </div>
      {teams.map((team) => (
        <div key={team.name} className="flex items-center justify-between p-2 rounded bg-surface-elevated text-xs">
          <div className="min-w-0">
            <div className="font-medium truncate">{team.name}</div>
            {team.description && <div className="text-text-subtle truncate">{team.description}</div>}
            <div className="text-text-subtle">
              {team.members?.length ?? team.memberCount ?? 0} members
              {team.createdAt ? ` · ${new Date(team.createdAt).toLocaleDateString()}` : ""}
            </div>
          </div>
          {deleteConfirm === team.name ? (
            <div className="flex gap-1 shrink-0 ml-2">
              <button
                onClick={() => handleDelete(team.name)}
                className="px-2 py-1 bg-error text-white rounded text-[10px]"
              >
                Delete
              </button>
              <button
                onClick={() => setDeleteConfirm(null)}
                className="px-2 py-1 bg-panel-2 text-text rounded text-[10px]"
              >
                Cancel
              </button>
            </div>
          ) : (
            <button
              onClick={() => setDeleteConfirm(team.name)}
              className="shrink-0 text-text-subtle hover:text-error p-1 ml-2"
              aria-label={`Delete team ${team.name}`}
            >
              <Trash2 className="size-3.5" />
            </button>
          )}
        </div>
      ))}
    </div>
  );
}
