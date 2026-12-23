import { useState, useEffect, useRef } from "react";
import { Copy } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import { getProxySettings, updateProxySettings, setProxyOauthToolPassthrough, getAISettings, type ProxySettings } from "@/lib/api-settings";
import { ProxyOauthToolPassthroughRow } from "./proxy-oauth-tool-passthrough-row";
import { copyToClipboard } from "@/lib/clipboard";
import { useSettingsChanged } from "@/hooks/use-settings-changed";
import { ProxyTestButton } from "./proxy-test-section";
import { ProxyAuthKeyRow } from "./proxy-auth-key-row";
import { proxyEndpoints } from "@/lib/proxy-endpoints";

export function ProxySettingsSection() {
  /** Provider the connection info targets; "" is the unscoped Claude path. */
  const [provider, setProvider] = useState("");
  /** Providers reachable as agents, minus the internal mock. */
  const [agentProviders, setAgentProviders] = useState<string[]>([]);

  useEffect(() => {
    getAISettings()
      .then((s) => setAgentProviders(Object.keys(s.providers ?? {}).filter((id) => id !== "mock" && id !== "claude")))
      .catch(() => setAgentProviders([]));
  }, []);

  const [settings, setSettings] = useState<ProxySettings | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState<string | null>(null);

  // The whole key is fetched only once this device asked for it (Show, Copy, Generate).
  const revealedRef = useRef(false);
  revealedRef.current = !!settings?.authKeyRevealed;

  const load = (reveal = revealedRef.current) => {
    setLoading(true);
    getProxySettings(reveal)
      .then(setSettings)
      .catch((e) => setError(e.message))
      .finally(() => setLoading(false));
  };

  useEffect(() => load(false), []);
  // Changed elsewhere (another device, `ppm proxy`): read again, revealing only if this pane had.
  useSettingsChanged("proxy", () => load());

  const update = async (params: Parameters<typeof updateProxySettings>[0]) => {
    setSaving(true);
    setError(null);
    try {
      const updated = await updateProxySettings(params, revealedRef.current || !!params.generateKey);
      setSettings(updated);
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setSaving(false);
    }
  };

  const setToolPassthrough = async (on: boolean) => {
    setSaving(true);
    setError(null);
    try {
      const { oauthToolPassthrough } = await setProxyOauthToolPassthrough(on);
      setSettings((s) => (s ? { ...s, oauthToolPassthrough } : s));
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setSaving(false);
    }
  };

  /** The settings with the whole key, asking the server for it when this pane has not yet. */
  const revealed = async (): Promise<ProxySettings | null> => {
    if (settings?.authKeyRevealed) return settings;
    try {
      const full = await getProxySettings(true);
      setSettings(full);
      return full;
    } catch (e) {
      setError((e as Error).message);
      return null;
    }
  };

  const handleCopy = (text: string, label: string) => {
    void copyToClipboard(text);
    setCopied(label);
    setTimeout(() => setCopied(null), 2000);
  };

  /** Copies what `text` builds from the whole key, revealing it first when needed. */
  const copyWithKey = async (text: (key: string) => string, label: string) => {
    const full = await revealed();
    if (full?.authKey) handleCopy(text(full.authKey), label);
  };

  if (loading || !settings) {
    return (
      <div className="space-y-2">
        <h3 className="text-xs font-medium text-text-secondary">API Proxy</h3>
        <p className="text-[11px] text-text-subtle">{error ? `Error: ${error}` : "Loading..."}</p>
      </div>
    );
  }

  const hasKey = !!settings.authKey;
  const hasTunnel = !!settings.tunnelUrl;
  // Local endpoint from server (actual port), NOT window.location which may be tunnel
  const localEndpoint = settings.localEndpoint;
  const localBaseUrl = localEndpoint.replace(/\/proxy\/v1\/messages$/, "");

  // Every URL below comes from the shared helper, which the Test dialog also
  // uses — that is what keeps the card and the request it fires in agreement.
  const ep = proxyEndpoints(hasTunnel ? settings.tunnelUrl! : localBaseUrl, provider);
  const anthropicEndpoint = ep.anthropicMessages;
  const openAiEndpoint = ep.openAiChatCompletions;
  const fullKey = settings.authKeyRevealed ? settings.authKey : null;
  const anthropicEnvWith = (key: string) => `ANTHROPIC_BASE_URL=${ep.anthropicBase}\nANTHROPIC_API_KEY=${key}`;
  const openAiEnvWith = (key: string) => `OPENAI_BASE_URL=${ep.openAiBase}\nOPENAI_API_KEY=${key}`;
  const anthropicEnv = anthropicEnvWith(settings.authKey ?? "");
  const openAiEnv = openAiEnvWith(settings.authKey ?? "");

  return (
    <div className="space-y-4">
      <div className="space-y-1.5">
        <p className="text-[11px] text-muted-foreground">
          Expose your accounts as an API that speaks both the Anthropic and OpenAI
          formats, so most SDKs need only a new base URL. The default path answers
          from your Claude accounts; pick a provider below to run its agent instead,
          which also unlocks image generation.
        </p>
      </div>

      {/* Enable/Disable toggle */}
      <div className="flex items-center justify-between" data-settings-field="proxy.enabled">
        <div className="space-y-0.5">
          <Label className="text-xs">Enable Proxy</Label>
          <p className="text-[11px] text-muted-foreground">
            Accept API requests under /proxy
          </p>
        </div>
        <Switch
          checked={settings.enabled}
          onCheckedChange={(checked) => update({ enabled: checked })}
          disabled={saving}
        />
      </div>

      <ProxyOauthToolPassthroughRow
        checked={!!settings.oauthToolPassthrough}
        disabled={saving}
        onChange={(checked) => void setToolPassthrough(checked)}
      />

      <ProxyAuthKeyRow
        authKey={settings.authKey}
        revealed={!!fullKey}
        saving={saving}
        copied={copied === "key"}
        onShow={() => void revealed()}
        onCopy={() => void copyWithKey((key) => key, "key")}
        onGenerate={() => void update({ generateKey: true })}
      />

      {/* Endpoint info */}
      {settings.enabled && hasKey && (
        <div className="space-y-2 rounded-md border p-3 bg-muted/30">
          <div className="flex items-center justify-between">
            <h4 className="text-[11px] font-medium">Connection Info</h4>
            {fullKey ? (
              <ProxyTestButton authKey={fullKey} baseUrl={window.location.origin} provider={provider} />
            ) : (
              <Button variant="outline" size="sm" className="h-6 text-[10px] cursor-pointer" onClick={() => void revealed()}>
                Show key to test
              </Button>
            )}
          </div>

          {/* Target provider — the only thing that differs between the two
              dialects below, so both are derived from one prefix. */}
          <div className="space-y-1">
            <Label className="text-[10px] text-muted-foreground">Provider</Label>
            <div className="flex flex-wrap gap-1.5">
              {[{ id: "", label: "Claude (default)" }, ...agentProviders.map((id) => ({ id, label: id }))].map((p) => (
                <button
                  key={p.id || "default"}
                  type="button"
                  onClick={() => setProvider(p.id)}
                  className={`text-[10px] px-2.5 min-h-[36px] rounded-md border transition-colors cursor-pointer ${
                    provider === p.id ? "border-primary bg-primary/15" : "border-border bg-muted/40 hover:bg-muted"
                  }`}
                >
                  {p.label}
                </button>
              ))}
            </div>
            {provider && (
              <p className="text-[10px] text-muted-foreground">
                Runs the {provider} agent per request (read-only sandbox, one turn). Slower than the default path.
              </p>
            )}
          </div>

          {/* Anthropic endpoint */}
          <div className="space-y-1">
            <Label className="text-[10px] text-muted-foreground">Anthropic Endpoint</Label>
            <div className="flex gap-1.5 items-center">
              <code className="text-[10px] font-mono bg-muted px-1.5 py-0.5 rounded flex-1 truncate">
                {anthropicEndpoint}
              </code>
              <Button
                variant="ghost"
                size="sm"
                className="h-6 px-1.5 cursor-pointer shrink-0"
                onClick={() => handleCopy(anthropicEndpoint, "anthropic")}
              >
                {copied === "anthropic" ? "Copied!" : <Copy className="size-3" />}
              </Button>
            </div>
          </div>

          {/* OpenAI endpoint */}
          <div className="space-y-1">
            <Label className="text-[10px] text-muted-foreground">OpenAI-Compatible Endpoint</Label>
            <div className="flex gap-1.5 items-center">
              <code className="text-[10px] font-mono bg-muted px-1.5 py-0.5 rounded flex-1 truncate">
                {openAiEndpoint}
              </code>
              <Button
                variant="ghost"
                size="sm"
                className="h-6 px-1.5 cursor-pointer shrink-0"
                onClick={() => handleCopy(openAiEndpoint, "openai")}
              >
                {copied === "openai" ? "Copied!" : <Copy className="size-3" />}
              </Button>
            </div>
          </div>

          {/* Images live only under a provider — the unscoped path has no such route. */}
          {ep.imagesGenerations && ep.imagesEdits && (
            <div className="space-y-1">
              <Label className="text-[10px] text-muted-foreground">Image Endpoints</Label>
              <code className="block text-[10px] font-mono bg-muted px-1.5 py-0.5 rounded truncate">
                {ep.imagesGenerations}
              </code>
              <code className="block text-[10px] font-mono bg-muted px-1.5 py-0.5 rounded truncate">
                {ep.imagesEdits}
              </code>
            </div>
          )}

          {!hasTunnel && (
            <p className="text-[10px] text-muted-foreground">
              Start a Cloudflare tunnel (Share) to get a public URL.
            </p>
          )}

          {/* Usage examples */}
          <div className="space-y-1 pt-1">
            <Label className="text-[10px] text-muted-foreground">Anthropic Format</Label>
            <div className="relative">
              <pre className="text-[9px] font-mono bg-muted p-2 rounded overflow-x-auto whitespace-pre">{anthropicEnv}</pre>
              <Button
                variant="ghost"
                size="sm"
                className="absolute top-1 right-1 h-5 px-1 cursor-pointer"
                onClick={() => void copyWithKey(anthropicEnvWith, "anthropic-env")}
              >
                {copied === "anthropic-env" ? "Copied!" : <Copy className="size-2.5" />}
              </Button>
            </div>
          </div>

          <div className="space-y-1">
            <Label className="text-[10px] text-muted-foreground">OpenAI Format</Label>
            <div className="relative">
              <pre className="text-[9px] font-mono bg-muted p-2 rounded overflow-x-auto whitespace-pre">{openAiEnv}</pre>
              <Button
                variant="ghost"
                size="sm"
                className="absolute top-1 right-1 h-5 px-1 cursor-pointer"
                onClick={() => void copyWithKey(openAiEnvWith, "openai-env")}
              >
                {copied === "openai-env" ? "Copied!" : <Copy className="size-2.5" />}
              </Button>
            </div>
          </div>

          {/* Stats */}
          <div className="flex items-center gap-3 pt-1">
            <span className="text-[10px] text-muted-foreground">
              Requests served: <span className="font-mono">{settings.requestCount}</span>
            </span>
          </div>
        </div>
      )}

      {saving && <p className="text-[11px] text-text-subtle">Saving...</p>}
      {error && <p className="text-[11px] text-error">{error}</p>}
    </div>
  );
}
