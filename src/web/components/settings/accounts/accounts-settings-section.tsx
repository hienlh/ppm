/**
 * Accounts pane: every provider's sign-ins in one place, one sub-tab each, each drawn as the same
 * compact table (summary, toolbar, one row per account).
 *
 * The providers share nothing underneath (separate endpoints, login flows and rotation models), so
 * each tab keeps its own section; what they share is the drawing and the question the user came
 * here to answer: which accounts can take a chat now, and when do the others come back?
 *
 * A provider's tab only appears when that provider is configured. Only Claude ships in the default
 * config, so a fresh install would otherwise offer a Codex tab for something the user never set up.
 */

import { useCallback, useEffect, useRef, useState } from "react";
import { ArrowUpRight, Bot, Loader2 } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { ProviderBadge } from "@/components/chat/provider-selector";
import { getAISettings } from "../../../lib/api-settings";
import { openSettings } from "../open-settings";
import { ClaudeAccountsSection } from "./claude-accounts-section";
import { CodexAccountsSection } from "./codex-accounts-section";
import { AntigravityAccountsSection } from "./antigravity-accounts-section";
import { ACCOUNT_FOCUS_EVENT, revealAccountCard, takeAccountFocus, type AccountFocus } from "./account-focus";

/** Providers with an account manager, in tab order. Others have no credentials to manage. */
const PROVIDER_TABS = [
  { id: "claude", label: "Claude" },
  { id: "codex", label: "Codex" },
  { id: "antigravity", label: "Antigravity" },
] as const;

type ProviderTabId = (typeof PROVIDER_TABS)[number]["id"];
/** "usable of total" for a tab whose accounts have been read this visit. */
export type TabCount = { n: number; of: number };

export function AccountsSettingsSection() {
  // Claude is always present, so it is a safe first paint while the provider list loads.
  const [configured, setConfigured] = useState<Set<string> | null>(null);
  // An account the chat asked to be shown: its provider's tab opens on it, with its row open.
  const [focus, setFocus] = useState<AccountFocus | null>(() => takeAccountFocus());
  const [active, setActive] = useState<ProviderTabId>(focus?.provider ?? "claude");
  const [counts, setCounts] = useState<Partial<Record<ProviderTabId, TabCount>>>({});
  const paneRef = useRef<HTMLDivElement>(null);

  const reportCount = useCallback((provider: ProviderTabId, c: TabCount) => {
    setCounts((prev) => (prev[provider]?.n === c.n && prev[provider]?.of === c.of ? prev : { ...prev, [provider]: c }));
  }, []);

  useEffect(() => {
    const onFocus = () => {
      const f = takeAccountFocus();
      if (f) { setActive(f.provider); setFocus(f); }
    };
    window.addEventListener(ACCOUNT_FOCUS_EVENT, onFocus);
    return () => window.removeEventListener(ACCOUNT_FOCUS_EVENT, onFocus);
  }, []);

  useEffect(() => {
    if (!focus) return;
    return revealAccountCard(() => paneRef.current, focus.accountId);
  }, [focus]);

  useEffect(() => {
    let cancelled = false;
    getAISettings()
      .then((s) => { if (!cancelled) setConfigured(new Set(Object.keys(s.providers ?? {}))); })
      // A failed lookup must not hide Claude accounts — fall back to Claude only.
      .catch(() => { if (!cancelled) setConfigured(new Set(["claude"])); });
    return () => { cancelled = true; };
  }, []);

  const tabs = PROVIDER_TABS.filter((t) => t.id === "claude" || configured?.has(t.id));
  const focusId = focus?.provider === active ? focus.accountId : null;

  return (
    <div ref={paneRef} className="space-y-3" data-testid="accounts-pane" data-provider={active}>
      <div className="flex items-center gap-1 border-b border-border/50">
        {tabs.map((tab) => (
          <button
            key={tab.id}
            onClick={() => setActive(tab.id)}
            data-testid={`accounts-tab-${tab.id}`}
            aria-current={active === tab.id ? "page" : undefined}
            className={`flex cursor-pointer items-center gap-1.5 rounded-t px-3 py-2 text-xs transition-colors ${
              active === tab.id ? "border-b-2 border-primary font-medium text-primary" : "text-text-subtle hover:text-text-secondary"
            }`}
          >
            <ProviderBadge providerId={tab.id} />
            {tab.label}
            {counts[tab.id] && <span className="font-mono text-[10.5px] text-text-subtle" data-testid={`accounts-tab-count-${tab.id}`}>{counts[tab.id]!.n}/{counts[tab.id]!.of}</span>}
          </button>
        ))}
        <span className="flex-1" />
        <Button size="sm" variant="ghost" className={TEXT_BUTTON} onClick={() => openSettings("ai-provider")} data-testid="accounts-open-ai-provider">
          <Bot className="size-3.5" />AI Provider settings<ArrowUpRight className="size-3.5" />
        </Button>
      </div>

      {configured === null && tabs.length === 1 && (
        <div className="flex items-center gap-2 text-xs text-muted-foreground">
          <Loader2 className="size-3 animate-spin" /> Checking configured providers...
        </div>
      )}

      {active === "claude" ? (
        <ClaudeAccountsSection focusAccountId={focusId} onCount={(c) => reportCount("claude", c)} />
      ) : active === "codex" ? (
        <CodexAccountsSection focusAccountId={focusId} onCount={(c) => reportCount("codex", c)} />
      ) : (
        <AntigravityAccountsSection focusAccountId={focusId} onCount={(c) => reportCount("antigravity", c)} />
      )}
    </div>
  );
}
