import { CLAUDE_MODEL_IDS } from "./claude-models.ts";
import { DEFAULT_NOTIFICATION_SETTINGS, type NotificationSettings } from "../shared/notification-settings.ts";
import { DEFAULT_LOG_LEVEL, type LogLevel } from "../shared/log-levels.ts";
import { DEFAULT_UPDATE_CHANNEL, type UpdateChannel } from "../shared/update-channel.ts";
import { DEFAULT_ASSISTANT_SETTINGS, type AssistantSettings } from "../shared/assistant-settings.ts";
import type { PpmToolSwitches } from "../shared/ppm-tools.ts";
import type { FeatureIntroStates } from "../shared/feature-intros.ts";
import { DEFAULT_TRANSCRIPT_FIX, type VoiceMessageConfig } from "../shared/voice-message.ts";
import { DEFAULT_VOICE_REPLY_CONFIG, type VoiceReplyConfig } from "../shared/voice-reply-settings.ts";
import type { SessionCollabSettings } from "../shared/session-collab-settings.ts";
import { isValidLeftoverIdleMinutes } from "../shared/leftover-processes.ts";
import { DEFAULT_WEB_BROWSER_SETTINGS, type WebBrowserSettings } from "../shared/web-browser-settings.ts";

export interface TelegramConfig {
  bot_token: string;
  /** The bot's @username, read from Telegram's getMe when the token is saved. Needed for t.me links. */
  bot_username?: string;
}

/** An ntfy server and topic that notifications are published to. */
export interface NtfyConfig {
  /** Base URL, normalised: `https://ntfy.sh`. Empty when ntfy is not set up. */
  server: string;
  topic: string;
  /** Access token (`tk_…`) for a server that requires sign-in; empty for an open topic. */
  token: string;
}

/**
 * The Telegram side of PPM Assistant, kept under the `clawbot` key PPMBot used so existing
 * settings carry over. A row saved by PPMBot may still hold its other fields
 * (`default_provider`, `permission_mode`, `show_thinking`, `system_prompt`): they are ignored.
 */
export interface PPMBotConfig {
  /** The bridge between the Assistant and the Telegram bot runs. */
  enabled: boolean;
  /** An answer on Telegram names the tools it ran (never their input or output). */
  show_tool_calls: boolean;
  /** Messages sent this close together are one message to the Assistant. */
  debounce_ms: number;
  /**
   * While the user is at PPM, what reaches Telegram goes out without a sound. On unless false
   * (`assistant-telegram-silence.ts`).
   */
  quiet_while_in_ppm?: boolean;
  /**
   * A card sent without a sound gets one reminder if nobody answers it. On unless false
   * (`assistant-telegram-card-reminders.ts`).
   */
  card_reminders?: boolean;
  /** Minutes before that reminder, 1 to 240; 5 when unset. */
  card_reminder_minutes?: number;
  /**
   * One pinned message per chat listing every card still waiting, where each can be answered in
   * turn. Off unless true: asked once as a new feature (`telegram-card-desk-2026-11`)
   * (`assistant-telegram-cards-desk.ts`).
   */
  card_desk?: boolean;
}

export type ThemeMode = "light" | "dark" | "system";

/** Persisted theme selection: a visual style + mode, plus optional imported-theme id. */
export interface ThemeConfig {
  style: string;
  mode: ThemeMode;
  customThemeId?: string;
}

export interface AndroidConfig {
  /** SDK root the user picked. Empty/absent = discover it (env, then the per-OS default). */
  sdk_root?: string;
  /** How many emulators PPM may have running at once. Plan §1 keeps this at 1 by default:
   *  each one costs gigabytes of host RAM, and two is the design test rather than the target. */
  max_concurrent?: number;
  /** Window mode for emulators PPM starts. `no-window` needs no display; `qt-hide-window`
   *  creates a hidden Qt window and therefore needs one. */
  window_mode?: "no-window" | "qt-hide-window" | "window";
  /** `-gpu` argument. Left unset the emulator picks; `swiftshader_indirect` is the safe
   *  software fallback on a host with no usable GPU for the guest. */
  gpu_mode?: string;
}

export interface PpmConfig {
  device_name: string;
  port: number;
  host: string;
  theme: ThemeConfig;
  auth: AuthConfig;
  projects: ProjectConfig[];
  ai: AIConfig;
  telegram?: TelegramConfig;
  ntfy?: NtfyConfig;
  clawbot?: PPMBotConfig;
  notifications?: NotificationSettings;
  cloud_url?: string;
  query_audit: QueryAuditConfig;
  session_trace: SessionTraceConfig;
  tunnel: TunnelConfig;
  share_host: ShareHostConfig;
  android?: AndroidConfig;
  /** Settings → PPM Assistant: the Assistant's own provider, model, instructions and MCP servers. */
  assistant?: AssistantSettings;
  /** Lowest level written to ppm.log. `PPM_LOG_LEVEL` overrides it; see `services/logger.ts`. */
  log_level?: LogLevel;
  /**
   * This machine's update channel; missing means `stable`. Like `log_level`, it is not in
   * `CONFIG_TABLE_KEYS`: Settings and `ppm config set` write the row from whichever process,
   * and the upgrade check reads it straight from the database (`readUpdateChannel`).
   */
  update_channel?: UpdateChannel;
  /**
   * Which new features the tour has asked about, install-wide. Read through
   * `readFeatureIntroStates` (`services/feature-intros.service.ts`), which drops malformed entries.
   */
  feature_intros?: FeatureIntroStates;
  /**
   * Remembered approvals (`services/remembered-approvals/`): off until the user turns it on. The
   * rules themselves live in `approval_rules`; this is only the switch.
   */
  remembered_approvals?: { enabled?: boolean };
  /**
   * Smart approvals' upgrade answer (`smart-approvals-upgrade.ts`): set once the install has said
   * whether its Ask chats move to Smart and Smart becomes the default. A new install starts with it on.
   */
  smart_approvals?: { enabled?: boolean };
  /**
   * Whether the always-ask limits also ask in Bypass (Settings → Approvals). Off by default: Bypass
   * runs every tool with no card, as before Smart approvals. A key of its own, because the two
   * writers of `smart_approvals` replace that whole object.
   */
  hard_limits_in_bypass?: boolean;
  /**
   * The agent org chart (`services/org/`): off until the user turns it on. The team itself lives
   * in `org_members` and `org_departments`; this is only the switch.
   */
  /**
   * `managerOnlyAnnounced`: project keys whose "project rules now reach only the manager chat" note
   * was filed, once per project. `rulesAnnounced` was the old "rules now apply to the team" note's,
   * no longer read or written.
   */
  agent_org?: { enabled?: boolean; rulesAnnounced?: string[]; managerOnlyAnnounced?: string[] };
  /**
   * Voice messages: on/off, review before send, and the word lists. Read through
   * `readVoiceSettings` (`services/voice-message/voice-settings.ts`), which validates the shape.
   */
  voice_message?: VoiceMessageConfig;
  /**
   * Voice replies: the answer to a voice message also read aloud on this host. Read through
   * `readVoiceReplySettings` (`services/voice-reply/voice-reply-settings.ts`).
   */
  voice_reply?: VoiceReplyConfig;
  /**
   * PPM's own web browser (a Chrome on this host, streamed into a window or a phone tab). Read
   * through `parseWebBrowserSettings` (`shared/web-browser-settings.ts`); `enabled` stays absent
   * until the user decides, which is how the tour tells "never asked" from "turned off".
   */
  web_browser?: WebBrowserSettings;
}

/**
 * Persisted named-tunnel state. `namedTunnelToken` is secret-by-contract —
 * guarded by the config-key denylist and never returned unmasked by any route.
 * `zoneID`/`accountID` are pinned at setup and re-checked on every reuse.
 */
export interface TunnelConfig {
  /**
   * Master switch for the public tunnel. `false` means the supervisor spawns no
   * cloudflared at all, whatever `mode` says — a machine reached over a LAN, a
   * VPN or Tailscale gains nothing from a public URL and pays for it in
   * exposure. Absent in rows written before this switch existed, so every
   * reader must default it to `true`: the tunnel used to be unconditional.
   */
  enabled: boolean;
  mode: "quick" | "named";
  namedTunnelName?: string;
  namedTunnelHostname?: string;
  namedTunnelToken?: string;
  zoneID?: string;
  accountID?: string;
  /** User answered "no domain" — popup must never nag again. */
  dismissed?: boolean;
}

/**
 * The share host: a public address for design review links that reaches the review pages and
 * nothing else of PPM (`src/services/share-host/`). `token` (named mode only) is secret, like
 * `tunnel.namedTunnelToken`. The fields are kept when `mode` changes, so going back is one click.
 */
export interface ShareHostConfig {
  /** Off until turned on: nothing is published for review links without it. */
  enabled: boolean;
  /** `quick`: its own temporary address; `named`: its own tunnel on a domain; `shared`: a hostname on PPM's tunnel. */
  mode: "quick" | "named" | "shared";
  hostname?: string;
  /** The share host's own tunnel (`named`), kept after switching mode: this installation created it. */
  tunnelName?: string;
  /** Run token of that tunnel. Secret, like `namedTunnelToken`. */
  token?: string;
  zoneID?: string;
  accountID?: string;
}

export interface QueryAuditConfig {
  /** Entries older than this are pruned. */
  retention_days: number;
  /** Hard ceiling for query-audit.db; oldest entries go first once it is hit. */
  max_size_mb: number;
}

export interface SessionTraceConfig {
  /** Rows older than this are pruned. */
  retention_days: number;
  /** Hard ceiling for session-trace.db; oldest rows go first once it is hit. */
  max_size_mb: number;
}

export interface AuthConfig {
  enabled: boolean;
  token: string;
}

export interface ProjectConfig {
  path: string;
  name: string;
  color?: string;
  /** Filename (e.g. `<sha256>.webp`) of a custom avatar under getPpmDir()/avatars/. */
  image?: string;
}

export type NewChatProviderMode = "default" | "follow-focus";

export interface AIConfig {
  default_provider: string;
  /** Next-message suggestions (`src/shared/next-message-suggestions.ts`); off unless set. */
  next_message_suggestions?: Partial<import("../shared/next-message-suggestions.ts").NextMessageSuggestionSettings>;
  /** Missing in legacy settings: use the configured default provider. */
  new_chat_provider_mode?: NewChatProviderMode;
  /** Share project rules and memory between providers. Unset defaults to true. */
  share_provider_context?: boolean;
  /**
   * PPM's shared memory store. Read through `src/services/memory/memory-settings.ts`: an unset
   * `enabled` follows the memory tools' switches, and memory is off whenever
   * `share_provider_context` is.
   */
  memory?: MemoryConfig;
  /** PPM Journal's daily summary (`src/services/journal/journal-settings.ts` has the defaults). */
  journal?: JournalConfig;
  /**
   * The one switch the tab tools had before `ppm_tools`: `open_file` and `open_preview` follow it
   * until the user switches either in Settings → Tools. Unset defaults to false.
   */
  tab_tools?: boolean;
  /** PPM's own AI tools, on or off one by one (`src/shared/ppm-tools.ts` has the defaults). */
  ppm_tools?: PpmToolSwitches;
  /**
   * Spawn Claude chats without Claude Code's own cron tools while PPM's schedule tool is on, so the
   * model schedules through the one that survives restarts. Unset defaults to true; Claude only
   * (`src/providers/claude-builtin-cron.ts`).
   */
  hide_builtin_cron?: boolean;
  /**
   * When Claude Code no longer has a chat's transcript ("No conversation found"), start a new
   * Claude session under the same id carrying the history PPM kept in the session trace. Unset is
   * on; false stops the turn with a note offering a fresh start (`claude-session-missing.ts`).
   */
  resume_recovery?: boolean;
  /**
   * Idle minutes after which PPM stops what a chat left running — servers, emulators and daemons
   * its commands started. Unset or 0 never stops them, and the server log names what 30 idle
   * minutes would have stopped. Linux with systemd only
   * (`src/services/chat-session-processes/`).
   */
  leftover_processes_idle_minutes?: number;
  /**
   * The memory guard (`src/shared/memory-guard.ts`): warn when free commit falls under this many
   * GB (15), refuse new heavy commands from chats and release quiet chats' subprocesses under the
   * block threshold (10), and release a chat's subprocess after this many quiet minutes even with
   * a tab open (60; 0 keeps it while a tab is open). A threshold of 0 is off.
   */
  memory_warn_free_gb?: number;
  memory_block_free_gb?: number;
  idle_cli_release_minutes?: number;
  /** ppm-rs: GB a chat's commands may hold at once (its systemd slice), 16 when unset, 0 = off. Linux only. */
  chat_memory_max_gb?: number;
  /** ppm-rs: heavy jobs (tests, builds) queue behind each other; on when unset. `src/shared/memory-guard.ts`. */
  heavy_gate_enabled?: boolean;
  /** ppm-rs: heavy jobs that may run at once with the queue on, 1 when unset, 0 = no limit. */
  heavy_max_parallel?: number;
  /** ppm-rs: the same limit as an older version saved it; read while `heavy_max_parallel` is unset. */
  heavy_jobs_max?: number;
  /** ppm-rs: minutes before PPM wakes a quiet chat on duty (10 when unset, 0 = off); `src/shared/chat-wakes.ts`. */
  stall_wake_minutes?: number;
  /** ppm-rs: minutes before PPM wakes a chat another chat waits on (15 when unset, 0 = off). */
  wait_chain_wake_minutes?: number;
  /**
   * Limits for sessions that open and message each other. Read through
   * `resolveSessionCollabSettings` (`src/shared/session-collab-settings.ts`), which fills defaults
   * and clamps, so a field missing here means its default.
   */
  session_collab?: Partial<SessionCollabSettings>;
  providers: Record<string, AIProviderConfig>;
}

export type MemoryEmbeddingSource = "off" | "local" | "api";

/** Where memory vectors come from. `api_key` is a secret (`SECRET_CONFIG_KEYS`) and never reaches a browser. */
export interface MemoryEmbeddingConfig {
  source: MemoryEmbeddingSource;
  /** Base URL of an OpenAI-compatible API, e.g. `https://api.openai.com/v1`. */
  api_url?: string;
  api_model?: string;
  api_key?: string;
}

export interface JournalConfig {
  /** Write each active project's summary once a day. Unset: on. */
  daily_summary?: boolean;
  /** "HH:MM" on the machine's clock. Unset: 23:00. */
  summary_time?: string;
}

export interface MemoryConfig {
  enabled?: boolean;
  embedding?: MemoryEmbeddingConfig;
}

export const VALID_PERMISSION_MODES =["default", "acceptEdits", "plan", "bypassPermissions"] as const;
export type PermissionMode = typeof VALID_PERMISSION_MODES[number];

export interface AIProviderConfig {
  type: "agent-sdk" | "cli" | "mock";

  // Common fields (all providers)
  permission_mode?: PermissionMode;
  system_prompt?: string;
  model?: string;

  // SDK-specific (Claude)
  api_key_env?: string;
  api_key?: string;
  base_url?: string;
  effort?: "low" | "medium" | "high" | "xhigh" | "max";
  // Steps one message may take, at most 1000; 0 = no limit.
  max_turns?: number;
  max_budget_usd?: number;
  thinking_budget_tokens?: number;
  agent_teams?: boolean;
  // 1M context window for Opus and Sonnet ([1m] model name). Unset means on: it is
  // written only when the switch is turned; false holds chats to 200K.
  context_1m?: boolean;
  // Inherit MCP servers from Claude Code's ~/.claude.json (global + project-scoped
  // by cwd). PPM's own MCP servers override inherited ones on name conflict.
  // Defaults to true when unset.
  inherit_claude_mcp?: boolean;

  // CLI-specific (Cursor, Codex, Gemini)
  cli_command?: string;

  // Codex config overrides in tokens. Null/unset inherits Codex's configuration.
  model_context_window?: number | null;
  model_auto_compact_token_limit?: number | null;
}

export const DEFAULT_CONFIG: PpmConfig = {
  device_name: "",
  port: 8080,
  host: "0.0.0.0",
  theme: { style: "aurora", mode: "system" },
  auth: { enabled: true, token: "" },
  projects: [],
  ai: {
    default_provider: "claude",
    new_chat_provider_mode: "follow-focus",
    share_provider_context: true,
    providers: {
      claude: {
        type: "agent-sdk",
        api_key_env: "ANTHROPIC_API_KEY",
        model: "claude-opus-5-6",
        effort: "high",
        max_turns: 1000,
        permission_mode: "acceptEdits",
        inherit_claude_mcp: true,
      },
    },
  },
  query_audit: {
    retention_days: 30,
    max_size_mb: 500,
  },
  session_trace: {
    retention_days: 30,
    max_size_mb: 500,
  },
  telegram: {
    bot_token: "",
  },
  ntfy: { server: "", topic: "", token: "" },
  notifications: structuredClone(DEFAULT_NOTIFICATION_SETTINGS),
  assistant: structuredClone(DEFAULT_ASSISTANT_SETTINGS),
  clawbot: {
    enabled: false,
    show_tool_calls: true,
    debounce_ms: 2000,
  },
  tunnel: {
    enabled: true,
    mode: "quick",
  },
  share_host: {
    enabled: false,
    mode: "quick",
  },
  log_level: DEFAULT_LOG_LEVEL,
  // Read back by `ppm config get` and the generic setter; never written by `save()`.
  update_channel: DEFAULT_UPDATE_CHANNEL,
  feature_intros: {},
  voice_message: {
    review_before_send: true, transcript_fix: { ...DEFAULT_TRANSCRIPT_FIX }, learn_auto_vocabulary: true, learn_from_cleanup: true, learn_from_chat: true,
    weekly_summary: true, vietnamese_fixes: true, words: [], projects: {}, language: "auto",
  },
  // Present so `load()` reads the stored row back: it only takes keys this object has, and a key
  // missing here made every restart forget Auto-listen, the voice and the speed.
  voice_reply: { ...DEFAULT_VOICE_REPLY_CONFIG },
  web_browser: { ...DEFAULT_WEB_BROWSER_SETTINGS },
};

/**
 * Every top-level key of `PpmConfig`: the config rows `load()` reads into it. Not `DEFAULT_CONFIG`'s
 * keys, which leave out the switches that stay absent until the user decides (`agent_org`,
 * `smart_approvals`…) — loading only those dropped every such choice at each restart. `satisfies`
 * makes a key added to `PpmConfig` without an entry here, or an entry that is no key of it, a type error.
 */
export const PPM_CONFIG_KEYS = {
  device_name: true, port: true, host: true, theme: true, auth: true, projects: true, ai: true,
  telegram: true, ntfy: true, clawbot: true, notifications: true, cloud_url: true, query_audit: true,
  session_trace: true, tunnel: true, share_host: true, android: true, assistant: true, log_level: true,
  update_channel: true, feature_intros: true, remembered_approvals: true, smart_approvals: true,
  hard_limits_in_bypass: true, agent_org: true, voice_message: true, voice_reply: true, web_browser: true,
} as const satisfies Record<keyof PpmConfig, true>;

/** Whether a config row's key is a key of `PpmConfig` (own keys only: never `toString` and the like). */
export function isPpmConfigKey(key: string): key is keyof PpmConfig {
  return Object.hasOwn(PPM_CONFIG_KEYS, key);
}

const VALID_TYPES = ["agent-sdk", "cli", "mock"] as const;
const VALID_EFFORTS = ["low", "medium", "high", "xhigh", "max"] as const;
const VALID_MODELS = CLAUDE_MODEL_IDS;
/** Allowed CLI commands for CLI providers (prevents command injection) */
const VALID_CLI_COMMANDS = ["cursor-agent", "codex", "gemini", "agentapi", "agy"] as const;
/** Only these values are allowed for default_provider in config */
export const VALID_PROVIDERS = ["claude", "cursor", "codex", "antigravity"] as const;
const VALID_THEME_MODES: ThemeMode[] = ["light", "dark", "system"];

/**
 * Coerce a persisted theme value into the `{style, mode}` object shape.
 * Migrates the legacy string form (`"dark"` → `{style:"aurora", mode:"dark"}`).
 * Anything unrecognised falls back to `mode: "system"`, matching DEFAULT_CONFIG.
 * Returns null if the input is already a valid object (no change needed).
 */
function migrateThemeValue(theme: unknown): ThemeConfig | null {
  if (typeof theme === "string") {
    const mode = (VALID_THEME_MODES as string[]).includes(theme) ? (theme as ThemeMode) : "system";
    return { style: "aurora", mode };
  }
  if (theme && typeof theme === "object") {
    const t = theme as Partial<ThemeConfig>;
    const style = typeof t.style === "string" && t.style ? t.style : "aurora";
    const mode = (VALID_THEME_MODES as string[]).includes(t.mode as string) ? (t.mode as ThemeMode) : "system";
    const next: ThemeConfig = { style, mode };
    if (typeof t.customThemeId === "string") next.customThemeId = t.customThemeId;
    // Signal change only when the incoming object was malformed.
    if (t.style === style && t.mode === mode && t.customThemeId === next.customThemeId) return null;
    return next;
  }
  return { style: "aurora", mode: "system" };
}

/** Validate AI provider config fields. Returns array of error messages (empty = valid). */
export function validateAIProviderConfig(config: Partial<AIProviderConfig>): string[] {
  const errors: string[] = [];
  errors.push(...validateCodexContextConfig(config));
  if (config.type != null && !VALID_TYPES.includes(config.type as any)) {
    errors.push(`type must be one of: ${VALID_TYPES.join(", ")}`);
  }

  // CLI-specific validation
  if (config.type === "cli") {
    if (!config.cli_command) {
      errors.push("cli_command is required for CLI providers");
    } else if (!VALID_CLI_COMMANDS.includes(config.cli_command as any)) {
      errors.push(`cli_command must be one of: ${VALID_CLI_COMMANDS.join(", ")}`);
    }
    // CLI providers accept any model string — skip VALID_MODELS check
  } else {
    // SDK/mock model validation
    if (config.model != null && !VALID_MODELS.includes(config.model as any)) {
      errors.push(`model must be one of: ${VALID_MODELS.join(", ")}`);
    }
  }

  if (config.effort && !VALID_EFFORTS.includes(config.effort as any)) {
    errors.push(`effort must be one of: ${VALID_EFFORTS.join(", ")}`);
  }
  if (config.max_turns != null && (!Number.isInteger(config.max_turns) || config.max_turns < 0 || config.max_turns > 1000)) {
    errors.push("max_turns must be a whole number from 0 to 1000, 0 for no limit");
  }
  if (config.max_budget_usd != null && (config.max_budget_usd < 0.01 || config.max_budget_usd > 50)) {
    errors.push("max_budget_usd must be 0.01-50.00");
  }
  if (config.thinking_budget_tokens != null && (!Number.isInteger(config.thinking_budget_tokens) || config.thinking_budget_tokens < 0)) {
    errors.push("thinking_budget_tokens must be integer >= 0");
  }
  if (config.permission_mode != null && !VALID_PERMISSION_MODES.includes(config.permission_mode as any)) {
    errors.push(`permission_mode must be one of: ${VALID_PERMISSION_MODES.join(", ")}`);
  }
  if (config.base_url != null) {
    if (typeof config.base_url !== "string") {
      errors.push("base_url must be a string");
    } else if (config.base_url && !/^https?:\/\/.+/.test(config.base_url)) {
      errors.push("base_url must be a valid HTTP(S) URL");
    }
  }
  if (config.system_prompt != null) {
    if (typeof config.system_prompt !== "string") {
      errors.push("system_prompt must be a string");
    } else if (config.system_prompt.length > 10000) {
      errors.push("system_prompt must be 10000 characters or less");
    }
  }
  return errors;
}

/** Also validate the merged provider config so partial updates cannot break the pair. */
export function validateCodexContextConfig(config: Partial<AIProviderConfig>): string[] {
  const errors: string[] = [];
  for (const key of ["model_context_window", "model_auto_compact_token_limit"] as const) {
    const value = config[key];
    if (value != null && (!Number.isSafeInteger(value) || value < 1)) {
      errors.push(`${key} must be a positive safe integer or null`);
    }
  }
  if (config.model_context_window != null && config.model_auto_compact_token_limit != null
    && config.model_auto_compact_token_limit > config.model_context_window) {
    errors.push("model_auto_compact_token_limit must not exceed model_context_window");
  }
  return errors;
}

/** Validate default_provider references an existing provider key */
export function validateDefaultProvider(defaultProvider: string, providers: Record<string, unknown>): string | null {
  if (!Object.hasOwn(providers, defaultProvider)) {
    return `default_provider "${defaultProvider}" not found in providers`;
  }
  return null;
}

/**
 * Sanitize a loaded config — fix invalid values to defaults.
 * Returns true if any field was corrected (caller should save).
 */
export function sanitizeConfig(config: PpmConfig): boolean {
  let dirty = false;

  // Preserve legacy behavior on upgrade; only fresh configs opt into following focus.
  if (config.ai.new_chat_provider_mode !== "default" && config.ai.new_chat_provider_mode !== "follow-focus") {
    config.ai.new_chat_provider_mode = "default";
    dirty = true;
  }

  if (typeof config.ai.share_provider_context !== "boolean") {
    config.ai.share_provider_context = true;
    dirty = true;
  }

  if ("leftover_processes_idle_minutes" in config.ai && !isValidLeftoverIdleMinutes(config.ai.leftover_processes_idle_minutes)) {
    delete config.ai.leftover_processes_idle_minutes;
    dirty = true;
  }

  // Migrate/repair theme (legacy string → {style, mode})
  const migrated = migrateThemeValue(config.theme);
  if (migrated) {
    config.theme = migrated;
    dirty = true;
  }

  // Fix invalid default_provider — must be in VALID_PROVIDERS or be a registered provider key
  if (!VALID_PROVIDERS.includes(config.ai.default_provider as any) &&
      !config.ai.providers[config.ai.default_provider]) {
    config.ai.default_provider = DEFAULT_CONFIG.ai.default_provider;
    dirty = true;
  }

  // Ensure the default provider has a config entry matching its provider type
  if (!config.ai.providers[config.ai.default_provider]) {
    if (config.ai.default_provider === "codex") {
      config.ai.providers.codex = {
        type: "cli",
        cli_command: "codex",
        permission_mode: "acceptEdits",
      };
    } else if (config.ai.default_provider === "antigravity") {
      config.ai.providers.antigravity = {
        type: "cli",
        cli_command: "agy",
        permission_mode: "acceptEdits",
      };
    } else if (config.ai.default_provider === "cursor") {
      config.ai.providers.cursor = {
        type: "cli",
        cli_command: "cursor-agent",
        permission_mode: "acceptEdits",
      };
    } else {
      config.ai.providers[config.ai.default_provider] =
        structuredClone(DEFAULT_CONFIG.ai.providers[DEFAULT_CONFIG.ai.default_provider]!);
    }
    dirty = true;
  }

  for (const provider of Object.values(config.ai.providers)) {
    // Fix invalid permission_mode
    if (provider.permission_mode != null && !["default", "acceptEdits", "plan", "bypassPermissions"].includes(provider.permission_mode)) {
      provider.permission_mode = "bypassPermissions";
      dirty = true;
    }
  }

  // Only repair `tunnel` when storage itself is malformed (wrong type / bad enum).
  // Never strip namedTunnel*/zoneID/accountID just because mode is "quick" or the
  // combination looks "incomplete" — that degrade-to-quick judgment belongs to
  // the runtime resolver (resolveTunnelConfig), or /disable's "keep the config so
  // Retry works" contract silently breaks.
  if (typeof config.tunnel !== "object" || config.tunnel === null ||
      (config.tunnel.mode !== "quick" && config.tunnel.mode !== "named")) {
    config.tunnel = structuredClone(DEFAULT_CONFIG.tunnel);
    dirty = true;
  } else if (typeof config.tunnel.enabled !== "boolean") {
    // Written before the master switch existed, when the tunnel was
    // unconditional — so an absent flag must read as on, never off.
    config.tunnel.enabled = true;
    dirty = true;
  }

  // Same rule as `tunnel`: repair only a malformed row; incomplete identities are the resolver's call.
  const shareHost = config.share_host as ShareHostConfig | null | undefined;
  if (typeof shareHost !== "object" || shareHost === null || typeof shareHost.enabled !== "boolean" ||
      (shareHost.mode !== "quick" && shareHost.mode !== "named" && shareHost.mode !== "shared")) {
    config.share_host = structuredClone(DEFAULT_CONFIG.share_host);
    dirty = true;
  }

  return dirty;
}
