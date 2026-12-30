import type { CapState, UsageCaps, UsageCapsPatch } from "../../shared/account-usage-caps";
import { api } from "./api-client";
import { clearChatPreparationCache } from "./chat-preparation-cache";
import { writeChatPreparationSettings } from "./chat-preference-local-cache";
import type { PpmToolSwitches } from "../../shared/ppm-tools";
import type { SessionCollabSettings } from "../../shared/session-collab-settings";
import type {
  RetentionLimitsInput,
  SessionTraceLimitsInput,
  StorageCardFiles,
  StorageOverview,
  StorageSessionBaselines,
  StorageSessionTrace,
} from "../../shared/storage-settings";

export interface OAuthProfileData {
  account?: {
    uuid?: string;
    full_name?: string;
    display_name?: string;
    email?: string;
    has_claude_max?: boolean;
    has_claude_pro?: boolean;
    created_at?: string;
  };
  organization?: {
    uuid?: string;
    name?: string;
    organization_type?: string;
    billing_type?: string;
    rate_limit_tier?: string;
    has_extra_usage_enabled?: boolean;
    subscription_status?: string;
    subscription_created_at?: string;
  };
  application?: {
    uuid?: string;
    name?: string;
    slug?: string;
  };
}

export interface AccountInfo {
  id: string;
  label: string | null;
  email: string | null;
  expiresAt: number | null;
  status: "active" | "cooldown" | "disabled";
  /** The Daily guard switch (off unless turned on). */
  dailyGuardEnabled?: boolean;
  cooldownUntil: number | null;
  priority: number;
  totalRequests: number;
  lastUsedAt: number | null;
  profileData: OAuthProfileData | null;
  createdAt: number;
  hasRefreshToken: boolean;
  sameAccountAs?: { id: string; label: string | null }[];
  usageCooldownSeconds?: number | null;
  usageEarlyRetryAvailable?: boolean;
  usageCooldownSource?: "usage_endpoint" | "message_probe" | null;
  /** Unix seconds until which chats skip this account (a usage or spend limit refused it), when still ahead. */
  limitUntil?: number | null;
  /** Why the account is on hold, as the refusal named it. */
  limitReason?: string | null;
  /** When the current sign-in was made. Null for accounts added before PPM recorded it. */
  grantedAt: number | null;
  /** The OAuth server rejected this account's refresh token; only signing in again fixes it. */
  reauthRequired: boolean;
  /** When the sign-in stops working, server-reported where available. Null when unknown. */
  grantExpiresAt: number | null;
  /** The share of each quota window PPM may spend on this account (whole percent; unset = 100). */
  usageCaps?: UsageCaps;
  /** What the server says holds the account back now. */
  capState?: CapState;
}

export interface VerifyResult {
  valid: boolean;
  email?: string;
  orgName?: string;
  subscriptionType?: string;
  authMethod?: string;
  profileData?: OAuthProfileData;
}

export interface AccountSettings {
  strategy: "round-robin" | "fill-first" | "lowest-usage";
  maxRetry: number;
  cooldownEnabled: boolean;
  activeCount: number;
}

export function getAccounts(): Promise<AccountInfo[]> {
  return api.get<AccountInfo[]>("/api/accounts");
}

export function getActiveAccount(): Promise<AccountInfo | null> {
  return api.get<AccountInfo | null>("/api/accounts/active");
}

/** An account claimed for a chat tab — the one its first message will run on. */
export interface PickedAccount {
  id: string;
  label: string | null;
}

/**
 * Claim the account a new chat tab will use.
 *
 * Consumes a pick rather than previewing one, so call it once per tab and keep the answer.
 * Null means nothing is usable right now (Claude) or no managed account exists (Codex, which
 * then runs on the ambient ~/.codex login). Every other provider has no account pool at all,
 * so it gets null without a request: sending it to Claude's `/pick` would advance Claude's
 * round-robin for a chat that never runs on a Claude account.
 */
export function pickAccountForTab(providerId: string, signal?: AbortSignal): Promise<PickedAccount | null> {
  if (providerId !== "claude" && providerId !== "codex" && providerId !== "antigravity") {
    return Promise.resolve(null);
  }
  const path =
    providerId === "codex"
      ? "/api/codex-accounts/pick"
      : providerId === "antigravity"
        ? "/api/antigravity-accounts/pick"
        : "/api/accounts/pick";
  return api.post<PickedAccount | null>(path, undefined, { signal });
}

export function addAccount(params: { apiKey: string; label?: string }): Promise<AccountInfo> {
  return api.post<AccountInfo>("/api/accounts", params);
}

export function deleteAccount(id: string): Promise<void> {
  return api.del(`/api/accounts/${id}`);
}

export function patchAccount(id: string, updates: { status?: string; label?: string; usageCaps?: UsageCapsPatch; dailyGuardEnabled?: boolean; priority?: number }): Promise<AccountInfo | null> {
  return api.patch<AccountInfo | null>(`/api/accounts/${id}`, updates);
}

export function getAccountSettings(): Promise<AccountSettings> {
  return api.get<AccountSettings>("/api/accounts/settings");
}

export function updateAccountSettings(s: Partial<Omit<AccountSettings, "activeCount">>): Promise<AccountSettings> {
  return api.put<AccountSettings>("/api/accounts/settings", s);
}

export interface AccountUsageEntry {
  accountId: string;
  accountLabel: string | null;
  accountStatus: string;
  isOAuth: boolean;
  usage: {
    lastFetchedAt?: string;
    session?: import("../../types/chat").LimitBucket;
    weekly?: import("../../types/chat").LimitBucket;
    weeklyOpus?: import("../../types/chat").LimitBucket;
    weeklySonnet?: import("../../types/chat").LimitBucket;
    /** Per-model weekly limits ("Fable", …). */
    weeklyScoped?: import("../../types/chat").ScopedLimitBucket[];
    /** Free limit resets the account holds. */
    limitResets?: import("../../types/chat").ClaudeLimitResets;
    /** The server's reading of the Daily guard; absent when no weekly window is running. */
    dailyGuard?: import("../../shared/daily-guard.ts").DailyGuardUsage;
    /**
     * `"rateLimitHeaders"`: read from a one-token message's rate-limit headers, because the token
     * (a 1-year `claude setup-token` one) may not read the usage endpoint. Only the 5-hour and
     * weekly windows are then known.
     */
    source?: string;
  };
  /** Why the last usage read failed, while none has succeeded since (kept in the server's memory). */
  usageError?: { message: string; at: string };
}

export function verifyAccount(id: string): Promise<VerifyResult> {
  return api.post<VerifyResult>(`/api/accounts/${id}/verify`);
}

export function getOAuthUrl(): Promise<{ url: string; state: string }> {
  return api.get<{ url: string; state: string }>("/api/accounts/oauth/url");
}

export function exchangeOAuthCode(code: string, state: string): Promise<AccountInfo> {
  return api.post<AccountInfo>("/api/accounts/oauth/exchange", { code, state });
}

/** `refresh` asks Anthropic for every account before answering (Settings' refresh button); otherwise the stored readings. */
export function getAllAccountUsages(opts?: { refresh?: boolean }): Promise<AccountUsageEntry[]> {
  return api.get<AccountUsageEntry[]>(opts?.refresh ? "/api/accounts/usage?refresh=1" : "/api/accounts/usage");
}

export interface UsageSnapshot {
  id: number;
  account_id: string | null;
  five_hour_util: number | null;
  weekly_util: number | null;
  weekly_opus_util: number | null;
  weekly_sonnet_util: number | null;
  /** What has no column of its own, as JSON: the per-model weekly limits (`scoped`), free resets. */
  extra_json?: string | null;
  recorded_at: string;
}

export function getUsageHistory(accountId: string): Promise<UsageSnapshot[]> {
  return api.get<UsageSnapshot[]>(`/api/accounts/${accountId}/usage-history`);
}

export function importAccounts(params: { data: string; password: string }): Promise<{ imported: number; refreshed: number }> {
  return api.post<{ imported: number; refreshed: number }>("/api/accounts/import", params);
}

export interface TokenTestResult {
  accessToken: { status: string; code?: number; error?: string };
  refreshToken?: { status: string; code?: number; expiresIn?: number; newRefreshToken?: boolean; error?: string };
}

export function testAccountToken(id: string, testRefresh = false): Promise<TokenTestResult> {
  return api.post<TokenTestResult>(`/api/accounts/${id}/test-token`, { testRefresh });
}

export interface ExportedTokenInfo {
  id: string;
  label: string;
  email: string;
  preExportToken: string | null;
  preExportTokenFull: string | null;
  exportedToken: string | null;
  exportedTokenFull: string | null;
  postExportToken: string | null;
  postExportTokenFull: string | null;
  preExportExpires: number | null;
  exportedExpires: number | null;
  postExportExpires: number | null;
  tokenChanged: boolean;
}

/** `ppmPassword` is PPM's own password, typed again: the server refuses to hand tokens out without it. */
export function testExport(accountIds: string[], includeRefreshToken: boolean, ppmPassword: string): Promise<ExportedTokenInfo[]> {
  return api.post<ExportedTokenInfo[]>("/api/accounts/test-export", { accountIds, includeRefreshToken, ppmPassword });
}

export function testRawToken(token: string): Promise<{ status: string; code?: number; error?: string }> {
  return api.post<{ status: string; code?: number; error?: string }>("/api/accounts/test-raw-token", { token });
}

export interface AIProviderSettings {
  type?: string;
  api_key_env?: string;
  api_key?: string;
  base_url?: string;
  model?: string;
  effort?: string;
  max_turns?: number;
  max_budget_usd?: number;
  thinking_budget_tokens?: number;
  permission_mode?: string;
  system_prompt?: string;
  agent_teams?: boolean;
  context_1m?: boolean;
  model_context_window?: number | null;
  model_auto_compact_token_limit?: number | null;
  inherit_claude_mcp?: boolean;
}

export interface AISettings {
  default_provider: string;
  new_chat_provider_mode?: "default" | "follow-focus";
  share_provider_context?: boolean;
  tab_tools?: boolean;
  ppm_tools?: PpmToolSwitches;
  /** Claude chats lose CronCreate/CronList/CronDelete while PPM's schedule tool is on; unset is true. */
  hide_builtin_cron?: boolean;
  /** Tell every project chat which PPM features it has and when to use them; unset is on. */
  feature_hints?: boolean;
  /** Recover a chat Claude Code lost with the history PPM kept; unset is on. */
  resume_recovery?: boolean;
  /** Always complete in a server answer; a PUT may send any part of it. */
  session_collab?: Partial<SessionCollabSettings>;
  leftover_processes_idle_minutes?: number;
  memory_warn_free_gb?: number;
  memory_block_free_gb?: number;
  idle_cli_release_minutes?: number;
  chat_memory_max_gb?: number;
  heavy_queue_enabled?: boolean;
  heavy_max_parallel?: number;
  /** PPM wakes a quiet chat on duty after this many minutes (10 when unset, 0 = off): `src/shared/chat-wakes.ts`. */
  stall_wake_minutes?: number;
  /** PPM wakes a chat another chat waits on after this many minutes (15 when unset, 0 = off). */
  wait_chain_wake_minutes?: number;
  /** The machine guard: commands PPM refuses for every chat on this machine. A PUT may send any part of it. */
  machine_guard?: MachineGuardSettings;
  /** `path` or a version; unset is PPM's default. A PUT of `null` removes the choice. */
  codex_cli_version?: string | null;
  providers: Record<string, AIProviderSettings>;
}

/** `ai.machine_guard`. Unset: the database rule on, the build rule off, nothing let through. */
export interface MachineGuardSettings {
  no_native_rust_build?: boolean;
  block_ppm_db?: boolean;
  allow?: string[];
}

export function updateDeviceName(device_name: string): Promise<{ device_name: string }> {
  return api.put<{ device_name: string }>("/api/settings/device-name", { device_name });
}

export function getAISettings(): Promise<AISettings> {
  return api.get<AISettings>("/api/settings/ai");
}

export function updateAISettings(settings: Partial<AISettings>): Promise<AISettings> {
  return api.put<AISettings>("/api/settings/ai", settings).then((result) => {
    clearChatPreparationCache();
    // Keep the local cache's answer in sync with what the server just accepted, so the
    // next tab opened (even before a fresh `/chat/prepare` lands) resolves warm from it.
    writeChatPreparationSettings(result);
    return result;
  });
}

// ── Proxy ────────────────────────────────────────────────────────────

export interface ProxySettings {
  enabled: boolean;
  /** Tool requests on a subscription account are passed straight to Anthropic (off unless switched on). */
  oauthToolPassthrough?: boolean;
  /** Only its first characters unless asked for with `reveal` (`authKeyRevealed` then true). */
  authKey: string | null;
  authKeyRevealed?: boolean;
  requestCount: number;
  localEndpoint: string;
  localOpenAiEndpoint: string;
  tunnelUrl: string | null;
  proxyEndpoint: string | null;
  openAiEndpoint: string | null;
}

/** `reveal`: the whole auth key, asked for when the user presses Show. */
export function getProxySettings(reveal = false): Promise<ProxySettings> {
  return api.get<ProxySettings>(`/api/settings/proxy${reveal ? "?reveal=1" : ""}`);
}

export function updateProxySettings(
  params: { enabled?: boolean; authKey?: string; generateKey?: boolean },
  reveal = false,
): Promise<ProxySettings> {
  return api.put<ProxySettings>(`/api/settings/proxy${reveal ? "?reveal=1" : ""}`, params);
}

/** Switches only the tool pass-through on subscription accounts; answers the switch as stored. */
export function setProxyOauthToolPassthrough(enabled: boolean): Promise<{ oauthToolPassthrough: boolean }> {
  return api.put<{ oauthToolPassthrough: boolean }>("/api/settings/proxy/oauth-tool-passthrough", { enabled });
}

export interface QueryAuditSettings {
  retention_days: number;
  max_size_mb: number;
  size_bytes: number;
  entry_count: number;
}

export function getQueryAuditSettings(): Promise<QueryAuditSettings> {
  return api.get<QueryAuditSettings>("/api/settings/query-audit");
}

export function updateQueryAuditSettings(
  params: { retention_days?: number; max_size_mb?: number },
): Promise<QueryAuditSettings> {
  return api.put<QueryAuditSettings>("/api/settings/query-audit", params);
}

export function clearQueryAuditLogs(): Promise<void> {
  return api.del("/api/settings/query-audit/logs");
}

export function getStorageOverview(): Promise<StorageOverview> {
  return api.get<StorageOverview>("/api/settings/storage");
}

export function updateSessionTraceLimits(params: SessionTraceLimitsInput): Promise<StorageSessionTrace> {
  return api.put<StorageSessionTrace>("/api/settings/session-trace", params);
}

export function updateCardFilesLimits(params: RetentionLimitsInput): Promise<StorageCardFiles> {
  return api.put<StorageCardFiles>("/api/settings/card-files", params);
}

export function updateSessionBaselinesLimits(params: RetentionLimitsInput): Promise<StorageSessionBaselines> {
  return api.put<StorageSessionBaselines>("/api/settings/session-baselines", params);
}

/** Refresh only this account; errors remain visible to the caller. */
export function refreshAccountUsage(id: string): Promise<unknown> {
  return api.post(`/api/accounts/${encodeURIComponent(id)}/usage/refresh`, {});
}
