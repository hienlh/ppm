/**
 * The browser half of the tour's "PPM has new features" part: the `/api/feature-intros` calls,
 * a guard for what comes back, and the decision of when the part may show.
 */
import { api } from "@/lib/api-client";
import { isPpmTool } from "../../../shared/ppm-tools";
import { isFeatureUiPref, type FeatureIntro, type FeatureIntroAnswer, type FeatureIntroAnswers, type FeatureIntroSetting, type FeatureIntrosView } from "../../../shared/feature-intros";
import type { OnboardingStatus } from "./onboarding-types";

const base = (id: string) => `/api/feature-intros/${encodeURIComponent(id)}`;

const KNOWN_SETTINGS: readonly FeatureIntroSetting[] = [
  "assistant_permission_mode", "voice_messages", "voice_self_learning", "assistant_settings_tools", "remembered_approvals",
  "web_browser", "telegram_card_desk", "agent_org", "smart_approvals", "voice_replies", "next_message_suggestions",
  "learn_reflector", "learn_daily_card", "learn_auto_save", "learn_archive_offers", "next_step_fallback",
];
const isKnownSetting = (value: unknown): value is FeatureIntroSetting =>
  typeof value === "string" && (KNOWN_SETTINGS as readonly string[]).includes(value);

/**
 * Where a feature's own switch lives in Settings, for the step's "decide there instead" link. A
 * feature made of tool switches is decided in Tools; a feature that is one setting, on its pane;
 * an editor setting (`uiPref`), in Appearance.
 */
export function featureIntroSettingsLink(intro: Pick<FeatureIntro, "setting" | "uiPref">): { category: "tools" | "assistant" | "voice" | "approvals" | "web-browser" | "appearance" | "ai-provider"; label: string; assistantTab?: "changes" | "sessions" } | null {
  if (intro.uiPref) return { category: "appearance", label: "Choose in Settings → Appearance instead" };
  // The org chart has no Settings pane of its own yet: the tour is the only place to decide.
  if (intro.setting === "agent_org") return null;
  // Learning's switches are in the Learning window, which Settings does not link to.
  if (intro.setting?.startsWith("learn_")) return null;
  if (intro.setting === "remembered_approvals" || intro.setting === "smart_approvals") return { category: "approvals", label: "Choose in Settings → Approvals instead" };
  if (intro.setting === "next_step_fallback") return { category: "ai-provider", label: "Choose in Settings → AI Provider instead" };
  if (intro.setting === "web_browser") return { category: "web-browser", label: "Choose in Settings → Web Browser instead" };
  if (intro.setting === "next_message_suggestions") return { category: "ai-provider", label: "Choose in Settings → AI Provider instead" };
  if (intro.setting === "voice_messages" || intro.setting === "voice_self_learning" || intro.setting === "voice_replies") {
    return { category: "voice", label: "Choose in Settings → Voice Input instead" };
  }
  if (intro.setting === "assistant_permission_mode") return { category: "assistant", label: "Choose in Settings → PPM Assistant instead" };
  if (intro.setting === "telegram_card_desk") return { category: "assistant", label: "Choose in Settings → PPM Assistant → Sessions & Telegram instead", assistantTab: "sessions" };
  if (intro.setting === "assistant_settings_tools") return { category: "assistant", label: "Choose in Settings → PPM Assistant → Changes instead", assistantTab: "changes" };
  return { category: "tools", label: "Change single tools in Settings → Tools" };
}

function parseIntro(raw: unknown): FeatureIntro | null {
  if (!raw || typeof raw !== "object") return null;
  const value = raw as Record<string, unknown>;
  if (typeof value.id !== "string" || typeof value.title !== "string" || typeof value.body !== "string") return null;
  if (!Array.isArray(value.tools) || !value.tools.every(isPpmTool)) return null;
  // A feature that is one setting keeps it: the step links to where that setting lives.
  const setting = isKnownSetting(value.setting) ? { setting: value.setting } : {};
  // An unknown or missing recommendation starts the switch off: never on by a guess.
  const recommended: FeatureIntroAnswer = value.recommended === "on" ? "on" : "off";
  const intro: FeatureIntro = {
    id: value.id, title: value.title, body: value.body, tools: value.tools, ...setting, recommended,
    since: typeof value.since === "string" ? value.since : "",
  };
  if (isFeatureUiPref(value.uiPref)) intro.uiPref = value.uiPref;
  return intro;
}

/** The server's answer, or null when it is not one: an unexpected shape shows nothing. */
export function parseFeatureIntrosView(raw: unknown): FeatureIntrosView | null {
  if (!raw || typeof raw !== "object") return null;
  const value = raw as Record<string, unknown>;
  if (!Array.isArray(value.pending) || typeof value.isExistingUser !== "boolean") return null;
  const newInSettings = Array.isArray(value.newInSettings) ? value.newInSettings.filter((id): id is string => typeof id === "string") : [];
  const rawAnswers = value.newInSettingsAnswers && typeof value.newInSettingsAnswers === "object" ? value.newInSettingsAnswers as Record<string, unknown> : {};
  const newInSettingsAnswers: Record<string, FeatureIntroAnswer> = {};
  for (const id of newInSettings) {
    const answer = rawAnswers[id];
    if (answer === "on" || answer === "off") newInSettingsAnswers[id] = answer;
  }
  return {
    pending: value.pending.map(parseIntro).filter((intro): intro is FeatureIntro => intro !== null),
    isExistingUser: value.isExistingUser,
    newInSettings,
    newInSettingsAnswers,
  };
}

export const fetchFeatureIntros = async (): Promise<FeatureIntrosView | null> =>
  parseFeatureIntrosView(await api.get<unknown>("/api/feature-intros"));

/** The one screen's Save: every switch on it in one request. */
export const postFeatureIntroAnswers = (answers: FeatureIntroAnswers): Promise<unknown> =>
  api.post("/api/feature-intros/answers", { answers });

/** The one screen's "Later": one skip for each feature on it, in one request. */
export const postFeatureIntroSkips = (ids: readonly string[]): Promise<unknown> =>
  api.post("/api/feature-intros/skip", { ids });

export const postFeatureIntroSeenInSettings = (id: string): Promise<unknown> => api.post(`${base(id)}/seen-in-settings`);

/** The basic tour is under way in this browser: being set up, running, or paused (a reload pauses a running tour). */
const TOUR_IN_PROGRESS: readonly OnboardingStatus[] = ["choosing", "active", "paused"];

/**
 * Whether the part may show now. A basic tour under way in this browser always goes first, for
 * any install: "existing user" is the server's word and turns true as soon as the new user sends
 * the tour's own chat, so on its own it would put this part on top of a tour still running after
 * a reload. Otherwise someone who already uses PPM gets it straight away (the tour is never
 * started for them), and a new install waits until its basic tour is finished or dismissed.
 */
export function featurePartAllowed(input: { remaining: number; isExistingUser: boolean; tourStatus: OnboardingStatus; closed: boolean }): boolean {
  if (input.closed || input.remaining === 0) return false;
  if (TOUR_IN_PROGRESS.includes(input.tourStatus)) return false;
  return input.isExistingUser || input.tourStatus === "finished" || input.tourStatus === "dismissed";
}
