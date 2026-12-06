/**
 * The install-wide record of which new features the tour has asked about (config key
 * `feature_intros`, see `src/shared/feature-intros.ts`). Answered on one device, no other device
 * asks. A new install (no chat yet) is never asked: {@link settleNewInstall} gives every feature
 * its recommended answer. The answer itself lives in `ai.ppm_tools` as explicit switches, or for a feature that is
 * one setting in that setting (the Assistant's permission mode, `voice_message.enabled`); this record only says whether,
 * how and when the question ended, and how many times it was put off.
 */
import { configService } from "./config.service.ts";
import { createLogger } from "./logger.ts";
import { chatHistory, installUse } from "./install-use-state.ts";
import { voiceMessagesEnabled } from "./voice-message/voice-settings.ts";
import { answerFromSetting, writeSettingAnswer } from "./feature-intro-setting-values.ts";
import {
  answerFromSwitches, FEATURE_INTRO_SKIP_WINDOW_MS, FEATURE_INTROS, featureIntroById, MAX_FEATURE_INTRO_SKIPS, switchesForAnswer,
  VOICE_DEPENDENT_SETTINGS,
  type FeatureIntro, type FeatureIntroAnswer, type FeatureIntroAnswers, type FeatureIntroSetting, type FeatureIntroState, type FeatureIntroStates,
  type FeatureIntrosView,
} from "../shared/feature-intros.ts";

const log = createLogger("feature-intros");

const isAnswer = (value: unknown): value is FeatureIntroAnswer => value === "on" || value === "off";

/** One stored entry, or null for anything malformed: a broken row must not decide a tool. */
function parseState(raw: unknown): FeatureIntroState | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const value = raw as Record<string, unknown>;
  const answer = isAnswer(value.answer) ? value.answer : null;
  const skips = typeof value.skips === "number" && Number.isInteger(value.skips) && value.skips >= 0 ? value.skips : 0;
  const state: FeatureIntroState = { answer, skips };
  if (typeof value.answeredAt === "string") state.answeredAt = value.answeredAt;
  if (value.via === "tour" || value.via === "skips" || value.via === "settings" || value.via === "install") state.via = value.via;
  if (value.seenInSettings === true) state.seenInSettings = true;
  if (typeof value.lastSkipAt === "string" && !Number.isNaN(Date.parse(value.lastSkipAt))) state.lastSkipAt = value.lastSkipAt;
  return state;
}

/** The stored record, with unknown ids and malformed entries dropped. */
export function readFeatureIntroStates(): FeatureIntroStates {
  const stored = configService.get("feature_intros") as unknown;
  const states: FeatureIntroStates = {};
  if (!stored || typeof stored !== "object" || Array.isArray(stored)) return states;
  for (const intro of FEATURE_INTROS) {
    const state = parseState((stored as Record<string, unknown>)[intro.id]);
    if (state) states[intro.id] = state;
  }
  return states;
}

const stateOf = (states: FeatureIntroStates, id: string): FeatureIntroState => states[id] ?? { answer: null, skips: 0 };

/**
 * Records "decided in Settings" for every unanswered feature whose switches are already set:
 * the user chose there, so the tour never asks. Returns whether anything was written.
 */
export function settleFeaturesDecidedInSettings(now = new Date()): boolean {
  const states = readFeatureIntroStates();
  let changed = false;
  for (const intro of FEATURE_INTROS) {
    const state = stateOf(states, intro.id);
    const fromSwitches = answerAlreadySet(intro);
    if (state.answer || !fromSwitches) continue;
    states[intro.id] = { ...state, answer: fromSwitches, answeredAt: now.toISOString(), via: "settings" };
    changed = true;
  }
  if (changed) configService.set("feature_intros", states);
  return changed;
}

/** What the feature's switches or its setting already say; null while nothing is set. */
function answerAlreadySet(intro: FeatureIntro): FeatureIntroAnswer | null {
  return intro.setting ? answerFromSetting(intro.setting) : answerFromSwitches(configService.get("ai").ppm_tools, intro);
}

const VOICE_MESSAGES_INTRO = FEATURE_INTROS.find((intro) => intro.setting === "voice_messages");

/** Not answered and skipped fewer than the allowed times. */
const stillOpen = (state: FeatureIntroState): boolean => !state.answer && state.skips < MAX_FEATURE_INTRO_SKIPS;

/**
 * A question that would mean nothing yet is not asked: self-learning and voice replies wait for
 * voice messages, unless voice messages are on the same screen, where their switches follow theirs.
 */
function introAskable(intro: FeatureIntro, states: FeatureIntroStates): boolean {
  if (!intro.setting || !VOICE_DEPENDENT_SETTINGS.includes(intro.setting)) return true;
  return voiceMessagesEnabled() || (!!VOICE_MESSAGES_INTRO && stillOpen(stateOf(states, VOICE_MESSAGES_INTRO.id)));
}

/** Writes `answer` where the feature lives: its tool switches, or its one setting. */
function applyAnswer(intro: FeatureIntro, answer: FeatureIntroAnswer): void {
  if (intro.setting) {
    writeSettingAnswer(intro.setting, answer);
    return;
  }
  const ai = configService.get("ai");
  configService.set("ai", { ...ai, ppm_tools: { ...ai.ppm_tools, ...switchesForAnswer(intro, answer) } });
}

/**
 * An install somebody has used: a chat session was ever recorded, even if every chat has since
 * been deleted (`install-use-state.ts`). Projects do not count, because `ppm init` adds every git
 * repository under the home directory and the basic tour's first step picks one, so a brand-new
 * install usually has projects before anyone has used it. Decides only whether the basic tour is
 * offered, so a failed read counts as new there, as it always has: the settle below never writes
 * on that answer.
 */
export function isExistingUser(): boolean {
  return chatHistory() === "chatted";
}

/**
 * A new install — no chat ever recorded, and nothing about features ever asked or set
 * ({@link installUse}) — is asked nothing: every feature not yet decided takes its recommended
 * answer, recorded as `via: "install"`, which Settings marks NEW for one visit. No tool switch can
 * be set here (any switch in `ai.ppm_tools` makes the install count as in use), but a setting can:
 * a new config is created with Smart and remembered approvals on. Such a feature keeps that value
 * and is recorded the same way, since it came from the defaults rather than a choice the user
 * made, so it is NEW to them like the rest. Returns whether anything was written.
 * An install in use is left alone: its features are new to it, and it answers them on one screen.
 * So is one whose database cannot be read: not knowing is never a reason to turn a feature on.
 * Run it before {@link settleFeaturesDecidedInSettings}, which would record those values as the
 * user's own choice.
 */
export function settleNewInstall(now = new Date()): boolean {
  const use = installUse();
  if (use !== "new") {
    if (use === "unknown") log.warn("Could not tell whether this install is new; its new features are left as they are");
    return false;
  }
  const states = readFeatureIntroStates();
  let changed = false;
  for (const intro of FEATURE_INTROS) {
    const current = stateOf(states, intro.id);
    if (current.answer) continue;
    const already = answerAlreadySet(intro);
    if (!already) applyAnswer(intro, intro.recommended);
    states[intro.id] = { ...current, answer: already ?? intro.recommended, answeredAt: now.toISOString(), via: "install" };
    changed = true;
  }
  if (changed) {
    configService.set("feature_intros", states);
    log.info("New install: every feature took its recommended answer, nothing asked");
  }
  return changed;
}

/** Decided without the user and not yet seen in Settings → Tools, which marks it NEW. */
const markedNew = (state: FeatureIntroState | undefined): boolean =>
  !!state && !state.seenInSettings && !!state.answer && (state.via === "install" || (state.via === "skips" && state.answer === "off"));

export function featureIntrosView(): FeatureIntrosView {
  settleFeaturesDecidedInSettings();
  const states = readFeatureIntroStates();
  const newInSettings = FEATURE_INTROS.filter((intro) => markedNew(states[intro.id])).map((intro) => intro.id);
  return {
    pending: FEATURE_INTROS.filter((intro) => stillOpen(stateOf(states, intro.id)) && introAskable(intro, states)),
    isExistingUser: isExistingUser(),
    newInSettings,
    newInSettingsAnswers: Object.fromEntries(newInSettings.map((id) => [id, states[id]!.answer!])),
  };
}

/** `changed` is false when the request was valid but nothing was written. */
export type FeatureIntroChange =
  | { ok: true; state: FeatureIntroState; changed: boolean }
  | { ok: false; status: 404; error: string };

const unknownIntro = (id: string): FeatureIntroChange => ({ ok: false, status: 404, error: `No feature introduction named "${id}"` });

/**
 * The tour's Turn on / Turn off: every tool of the feature is written as an explicit switch, and
 * nothing else in the AI settings moves (the session limits and ask-before-create keep theirs).
 *
 * A feature already decided — answered on another device, settled by a switch set in Settings,
 * or switched off by skipping — is left as it is and its current state returned: a device that
 * missed the change (its `/ws/global` was down) must not overwrite per-tool choices made since.
 */
export function answerFeatureIntro(id: string, answer: FeatureIntroAnswer, now = new Date()): FeatureIntroChange {
  const intro = featureIntroById(id);
  if (!intro) return unknownIntro(id);
  settleFeaturesDecidedInSettings(now);
  const states = readFeatureIntroStates();
  const current = stateOf(states, id);
  if (current.answer) {
    log.info(`Feature "${id}" already ${current.answer} (via ${current.via ?? "unknown"}); ignoring a late "${answer}"`);
    return { ok: true, state: current, changed: false };
  }
  applyAnswer(intro, answer);
  const state: FeatureIntroState = { ...current, answer, answeredAt: now.toISOString(), via: "tour" };
  delete state.seenInSettings;
  configService.set("feature_intros", { ...states, [id]: state });
  log.info(`Feature "${id}" turned ${answer} from the tour`);
  return { ok: true, state, changed: true };
}

/**
 * "Later", or closing the tour without answering. The last allowed skip settles the feature as
 * off, which Settings → Tools then marks NEW. A feature already settled is left as it is, and so
 * is one skipped within {@link FEATURE_INTRO_SKIP_WINDOW_MS}: every tab and device open at once
 * closing the question is one "later", not several.
 */
export function skipFeatureIntro(id: string, now = new Date()): FeatureIntroChange {
  if (!featureIntroById(id)) return unknownIntro(id);
  const states = readFeatureIntroStates();
  const current = stateOf(states, id);
  if (current.answer) return { ok: true, state: current, changed: false };
  if (current.lastSkipAt && now.getTime() - Date.parse(current.lastSkipAt) < FEATURE_INTRO_SKIP_WINDOW_MS) {
    return { ok: true, state: current, changed: false };
  }
  const skips = current.skips + 1;
  const lastSkipAt = now.toISOString();
  const state: FeatureIntroState = skips >= MAX_FEATURE_INTRO_SKIPS
    ? { answer: "off", skips, answeredAt: lastSkipAt, via: "skips", lastSkipAt }
    : { answer: null, skips, lastSkipAt };
  configService.set("feature_intros", { ...states, [id]: state });
  if (state.answer) log.info(`Feature "${id}" left off after ${skips} skips`);
  return { ok: true, state, changed: true };
}

/** Settings → Tools was opened while the feature was marked NEW there. */
export function markFeatureIntroSeenInSettings(id: string): FeatureIntroChange {
  if (!featureIntroById(id)) return unknownIntro(id);
  const states = readFeatureIntroStates();
  const current = stateOf(states, id);
  if (current.seenInSettings) return { ok: true, state: current, changed: false };
  const state: FeatureIntroState = { ...current, seenInSettings: true };
  configService.set("feature_intros", { ...states, [id]: state });
  return { ok: true, state, changed: true };
}

/** `changed` lists the features this call decided; the others were decided already. */
export type FeatureIntroBatchChange =
  | { ok: true; changed: string[]; states: FeatureIntroStates }
  | { ok: false; status: 404; error: string };

const unknownIds = (ids: readonly string[]): FeatureIntroBatchChange | null => {
  const unknown = ids.find((id) => !featureIntroById(id));
  return unknown ? { ok: false, status: 404, error: `No feature introduction named "${unknown}"` } : null;
};

/**
 * The one screen's Save: every switch on it, applied in registry order, so voice messages are on
 * before their self-learning is written. Each goes through {@link answerFeatureIntro}, so a
 * feature another device decided meanwhile keeps that decision. Nothing is written when any id is
 * unknown.
 */
export function answerFeatureIntros(answers: FeatureIntroAnswers, now = new Date()): FeatureIntroBatchChange {
  const invalid = unknownIds(Object.keys(answers));
  if (invalid) return invalid;
  const changed: string[] = [];
  for (const intro of FEATURE_INTROS) {
    const answer = answers[intro.id];
    if (!answer) continue;
    const result = answerFeatureIntro(intro.id, answer, now);
    if (result.ok && result.changed) changed.push(intro.id);
  }
  return { ok: true, changed, states: readFeatureIntroStates() };
}

/**
 * The one screen's "Later": one skip for each feature on it, under the same rules as a single
 * skip (one per feature per window, the last allowed one settles it as off).
 */
export function skipFeatureIntros(ids: readonly string[], now = new Date()): FeatureIntroBatchChange {
  const invalid = unknownIds(ids);
  if (invalid) return invalid;
  const changed: string[] = [];
  for (const id of ids) {
    const result = skipFeatureIntro(id, now);
    if (result.ok && result.changed) changed.push(id);
  }
  return { ok: true, changed, states: readFeatureIntroStates() };
}
