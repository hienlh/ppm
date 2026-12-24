/**
 * New PPM features, each decided once per install: on or off. Adding a feature means adding an
 * entry to `FEATURE_INTROS`; the tour, the server routes and the tool defaults all read this list.
 *
 * Who is asked: an install already in use (it has a chat) gets every feature it has not decided
 * on one screen, each with a switch set to its {@link FeatureIntro.recommended} answer. A new
 * install (no chat yet) is asked nothing: every feature takes its recommended answer, recorded as
 * decided (`via: "install"`), and Settings marks them NEW for one visit. To that install the
 * features are not new, so a question per feature only stood between it and PPM.
 *
 * A feature's tool switches are off until the user decides (`ppmToolOn` in `ppm-tools.ts`), and a
 * decision is always stored as explicit switches: Turn on / Turn off writes every tool of the
 * feature, and a switch flipped in Settings → Tools writes the feature's other tools at their
 * current state first (`patchPpmToolSwitches`). So `ai.ppm_tools` alone says whether a tool is
 * on, and every path that reads it (chat token minting, the MCP endpoints, Claude and Codex
 * options, the CLI) agrees with no extra state to pass around. The only way to have some of a
 * feature's switches set and others missing is a setting saved before the feature was
 * introduced; there the missing ones follow the set ones — on if any set one is on
 * (`answerFromSwitches`), which is also the answer recorded for a feature decided in Settings.
 *
 * A feature that is an editor setting rather than AI tools names a `uiPref` instead (and no
 * tools): the answer is that boolean in the `ui_prefs` row, unset means off, and the switch for it
 * in Settings, once saved, is the answer (`answerFromUiPrefs`).
 */
import type { PpmTool, PpmToolSwitches } from "./ppm-tools.ts";
import { SESSION_HISTORY_TOOLS } from "./session-history-tools.ts";
import { DESIGN_SHARE_TOOLS, SESSION_COLLAB_TOOLS } from "./session-collab.ts";
import { SESSION_SCHEDULE_PROPOSE_SCRIPT_TOOL, SESSION_SCHEDULE_TOOLS } from "./session-schedule-tools.ts";
import { CHAT_MODE_TOOLS } from "./chat-mode-tool.ts";
import { MEMORY_TOOLS } from "./memory-tools.ts";
import { OPEN_FOR_USER_TOOLS } from "./open-for-user.ts";
import { FIND_REFERENCES_TOOL } from "./find-references.ts";
import { NEXT_STEP_TOOL } from "./next-step.ts";

export interface FeatureIntro {
  /** Stable for the life of the install: the answer is stored under it. */
  id: string;
  title: string;
  /** Two to four short sentences. */
  body: string;
  /** The Settings → Tools switches the answer sets; empty for a feature that is a {@link setting} or a `uiPref`. */
  tools: readonly PpmTool[];
  /**
   * A feature that is one setting rather than tool switches: Turn on / Turn off writes it, and a
   * value already chosen in Settings settles the question (`feature-intros.service.ts`).
   */
  setting?: FeatureIntroSetting;
  /**
   * The answer a new install takes without being asked, and the switch's starting position on the
   * screen an install in use answers. "off" for anything that spends the user's account with
   * nobody watching, sends their data somewhere new, runs code on the machine, or acts for them
   * without a card; the trailing comment on each entry says which.
   */
  recommended: FeatureIntroAnswer;
  /** The `ui_prefs` boolean the answer sets, for a feature that is an editor setting, not AI tools. */
  uiPref?: FeatureUiPref;
  /** When the feature arrived, for the record. */
  since: string;
}

/**
 * Settings a feature introduction can stand for. `assistant_permission_mode`: on = Full, off = Ask.
 * `voice_messages`: `voice_message.enabled`. `voice_self_learning`: `voice_message.self_learning`,
 * asked only once voice messages are on (it means nothing without them).
 * `assistant_settings_tools`: `assistant.settings_tools`. `remembered_approvals`: `remembered_approvals.enabled`.
 * `web_browser`: `web_browser.enabled`. `telegram_card_desk`: `clawbot.card_desk`.
 * `agent_org`: `agent_org.enabled`. `smart_approvals`: `smart_approvals.enabled`; on also moves Ask
 * chats to Smart, makes Smart every provider's default and turns on remembered approvals.
 * `voice_replies`: `voice_reply.enabled`, asked only once voice messages are on, as self-learning is.
 * `next_message_suggestions`: `ai.next_message_suggestions.enabled`. `next_step_fallback`: `ai.next_step_fallback.enabled`.
 */
export type FeatureIntroSetting =
  | "assistant_permission_mode" | "voice_messages" | "voice_self_learning" | "assistant_settings_tools" | "remembered_approvals"
  | "web_browser" | "telegram_card_desk" | "agent_org" | "smart_approvals" | "voice_replies"
  | "next_message_suggestions" | "learn_reflector" | "learn_daily_card" | "learn_auto_save" | "learn_archive_offers" | "next_step_fallback";

/**
 * Settings that matter little until voice messages are on: the new-features screen asks about
 * them only beside voice messages, or once those are on. Settings itself still switches them freely.
 */
export const VOICE_DEPENDENT_SETTINGS: readonly FeatureIntroSetting[] = ["voice_self_learning", "voice_replies"];

/** The `ui_prefs` booleans a feature introduction may decide. Off while unset. */
export const FEATURE_UI_PREFS = ["gutterChanges"] as const;
export type FeatureUiPref = typeof FEATURE_UI_PREFS[number];
export const isFeatureUiPref = (value: unknown): value is FeatureUiPref => (FEATURE_UI_PREFS as readonly unknown[]).includes(value);

export const FEATURE_INTROS: readonly FeatureIntro[] = [
  {
    id: "session-tools-2026-11",
    title: "Sessions that read and message each other",
    body: "The AI can search this project's other chats and read their turns, open new PPM sessions to hand work to, "
      + "and message any session of the project. Everything it does shows up in PPM, where you can open or stop it. "
      + "It stays off until you choose.",
    tools: [...SESSION_HISTORY_TOOLS, ...SESSION_COLLAB_TOOLS],
    since: "2026-11",
    recommended: "off", // opens new sessions on the user's account
  },
  {
    // A question of its own: an install that turned the session tools on must not get a way to make public links silently.
    id: "design-share-2026-12",
    title: "Review links to your designs",
    body: "The AI can make a link to one of your designs for people outside PPM to review, list the links that are out, "
      + "and revoke them. Making a link always asks you first on a card. It stays off until you choose.",
    tools: DESIGN_SHARE_TOOLS,
    since: "2026-12",
    recommended: "off", // gives outside people access to a design
  },
  {
    // A question of its own: an install that turned the tools above on must not get these silently.
    id: "session-schedules-2026-11",
    title: "Scheduled prompts in a chat",
    body: "The AI can schedule a prompt into its own chat — every morning, or once at a set time — and list or delete "
      + "those schedules. They survive restarts and are delivered once the chat is idle; Settings → Schedules lists "
      + "them. It stays off until you choose.",
    tools: SESSION_SCHEDULE_TOOLS.filter((t) => t !== SESSION_SCHEDULE_PROPOSE_SCRIPT_TOOL),
    since: "2026-11",
    recommended: "off", // runs prompts on a timer, on the user's account, with nobody watching
  },
  {
    // A question of its own: turning prompts on never agreed to code that runs on this machine.
    id: "script-schedule-proposals-2026-11",
    title: "Script schedules the AI proposes",
    body: "The AI can propose a script schedule for its project: code PPM runs on this machine on a cron, which "
      + "messages a chat only when something changed. Nothing is created until you allow a card in PPM that shows the "
      + "whole script, where and when it runs, and which chats it messages. It stays off until you choose.",
    tools: [SESSION_SCHEDULE_PROPOSE_SCRIPT_TOOL],
    since: "2026-11",
    recommended: "off", // proposes code that runs on this machine
  },
  {
    id: "assistant-full-mode-2026-11",
    title: "PPM Assistant does what you ask without cards",
    body: "In a turn you start, in PPM or on Telegram, the Assistant does what you ask without an approval card, "
      + "like a chat in bypass mode. Pushing, publishing, sending to other people, database writes and the vault still "
      + "ask, and turns PPM starts on its own never act. Switch back any time in Settings → PPM Assistant or from the "
      + "Assistant window. It keeps asking until you choose.",
    tools: [],
    setting: "assistant_permission_mode",
    since: "2026-11",
    recommended: "off", // acts without approval cards
  },
  {
    id: "voice-messages-2026-11",
    title: "Voice messages",
    body: "Record a message instead of typing it: PPM transcribes it on this machine with Whisper and tidies it with "
      + "Claude Haiku using the chat's context, and you read the transcript before it is sent.",
    tools: [],
    setting: "voice_messages",
    since: "2026-11",
    recommended: "off", // sends what was said to Claude Haiku, on the user's account
  },
  {
    id: "voice-self-learning-2026-11",
    title: "Voice messages that learn your words",
    body: "PPM picks up names and task codes from your projects for Whisper, and learns a word once the clean-up has "
      + "fixed it, or the chat's AI has read it, the same way a few times — nobody has to edit a transcript. Learned "
      + "words work at once; see and undo them in Settings → Voice. Everything stays on this machine apart from the "
      + "clean-up and the chats you already use.",
    tools: [],
    setting: "voice_self_learning",
    since: "2026-11",
    recommended: "on", // stays on this machine; means nothing until voice messages are on
  },
  {
    id: "voice-replies-2026-12",
    title: "Auto-listen to answers",
    body: "Once the voice engine is installed (Settings → Voice Input), every answer has a Listen button beside Reply "
      + "that reads a short spoken version of it on this machine. Turn this on to have the answer to each voice message "
      + "read aloud and played by itself, and sent as a voice note on the PPM Assistant's Telegram bot. The written "
      + "answer stays as it is; each spoken version uses one short Claude Haiku call.",
    tools: [],
    setting: "voice_replies",
    since: "2026-12",
    recommended: "off", // spends a Haiku call per answer on the user's account without being asked
  },
  {
    id: "assistant-settings-tools-2026-11",
    title: "PPM Assistant changes settings for you",
    body: "Ask the Assistant to change PPM's settings — voice, notifications, theme, its own schedule — or to install "
      + "Whisper or a language server. In Full mode ordinary settings change without a card; security, permissions, "
      + "accounts and installs always ask, and tokens and passwords are never read. Every change can be undone in "
      + "Settings → PPM Assistant → Changes. It stays off until you choose.",
    tools: [],
    setting: "assistant_settings_tools",
    since: "2026-11",
    recommended: "on", // security, permissions, accounts and installs always ask
  },
  {
    id: "remembered-approvals-2026-11",
    title: "Approve a kind of request once, for good",
    body: "Approval cards get “Allow & remember”: the same kind of request in that project — a command like `git status`, "
      + "edits in one folder, opening a chat — is then approved without a card, with one line in the chat saying so. After "
      + "you allow the same kind three times, the card suggests it. Pushes, deploys, deletions, database changes and "
      + "anything that leaves the machine are never remembered. See and remove rules in Settings → Approvals. It stays "
      + "off until you choose.",
    tools: [],
    setting: "remembered_approvals",
    since: "2026-11",
    recommended: "on", // a rule is made only by the user's own press, never for risky requests
  },
  {
    id: "web-browser-2026-11",
    title: "A web browser inside PPM",
    body: "PPM runs its own Chrome on this machine and shows it in a window (a tab on a phone), with sound. It uses a "
      + "profile of its own, not your Chrome's logins. It can open this machine's local services and the devices on your "
      + "network, it works over PPM's public link too, and AI chats can drive it after you allow each chat once. "
      + "Each of those can be switched off in Settings → Web Browser.",
    tools: [],
    setting: "web_browser",
    since: "2026-11",
    recommended: "off", // opens this machine's local services and network, also over the public link
  },
  {
    id: "telegram-card-desk-2026-11",
    title: "One pinned list of the cards waiting for you on Telegram",
    body: "On Telegram, every card still waiting for you goes in one pinned message that keeps itself up to date: "
      + "it lists them all and shows one whole, with its buttons, so you can answer them one after another instead of "
      + "scrolling for them. New cards still arrive as their own messages, with a sound; /cards brings the list to the "
      + "bottom. Switch it in Settings → PPM Assistant → Sessions & Telegram.",
    tools: [],
    setting: "telegram_card_desk",
    since: "2026-11",
    recommended: "on", // does nothing until Telegram is connected
  },
  {
    id: "agent-org-2026-11",
    title: "Your team of agents",
    body: "Give a chat a lasting job — QL Mail, QL Review PR — with a title, an icon and someone it reports to, and "
      + "see every project's agents, departments and the chats they started as one org chart. Agents an AI proposes "
      + "always wait for your approval. It stays off until you choose.",
    tools: [],
    setting: "agent_org",
    since: "2026-11",
    recommended: "on", // agents an AI proposes wait for approval
  },
  {
    id: "chat-mode-tool-2026-11",
    title: "The Assistant and manager chats can change a chat's mode",
    body: "PPM Assistant, and a project's manager chat for that project, can switch one chat to another permission "
      + "mode. Making a chat stricter happens at once; giving it more rights waits for you to allow a card in PPM or "
      + "on Telegram, and Bypass is asked once per project. It stays off until you choose.",
    tools: CHAT_MODE_TOOLS,
    since: "2026-11",
    recommended: "on", // making a chat stricter is immediate; more rights still wait for a card
  },
  {
    id: "smart-approvals-2026-11",
    title: "Smart mode: fewer approval cards",
    body: "Edit automatically becomes Smart: reads and edits in the project run on their own, and a small AI on your "
      + "account decides the rest. Messages to other people, production, hard-to-undo deletes, money, secrets and permission changes "
      + "always ask in Smart and Ask; Bypass still runs everything with no card unless you turn that on in "
      + "Settings → Approvals. Turn on moves your Ask chats to Smart, makes Smart the default "
      + "for new chats and turns on Allow & remember.",
    tools: [],
    setting: "smart_approvals",
    since: "2026-11",
    recommended: "off", // a small AI on the user's account decides approvals: spends their usage and acts for them
  },
  {
    id: "ppm-memory-2026-11",
    title: "One memory for every provider",
    body: "PPM keeps one memory for Claude, Codex and Antigravity, filled from what each already remembers. "
      + "The AI can search, read, write and forget memories, so what one chat learns is there for the next. "
      + "It stays off until you choose.",
    tools: MEMORY_TOOLS,
    since: "2026-11",
    recommended: "off", // copies what every provider remembers into one store the AI writes without a card
  },
  {
    // An editor setting, not AI tools: every open editor re-reads git's index every few seconds.
    id: "editor-gutter-changes-2026-11",
    title: "Changed lines in the editor's gutter",
    body: "The editor can mark lines that differ from what git has staged, as VS Code does: green added, blue changed, "
      + "red where lines were removed. Each open editor checks git every few seconds while it is on screen. "
      + "Settings → Appearance has the switch. It stays off until you choose.",
    tools: [],
    uiPref: "gutterChanges",
    since: "2026-11",
    recommended: "off", // every open editor would read git's index every few seconds
  },
  {
    id: "next-message-suggestions-2026-12",
    title: "Suggested next message",
    body: "After an answer to something you typed, PPM suggests what you will probably send next: grey text in the "
      + "message box that Tab or → puts in (it never sends on its own), a chip on a phone, a button on the PPM "
      + "Assistant's Telegram. Each suggestion is one short Claude Haiku call on your account, capped at $0.50 a day; "
      + "the cap and the model are in Settings → AI Provider.",
    tools: [],
    setting: "next_message_suggestions",
    since: "2026-12",
    recommended: "off", // spends a Haiku call per answer on the user's account
  },
  {
    id: "next-step-box-2026-12",
    title: "Next-step box under the answer",
    body: "When an answer leaves you a decision, the AI puts its question and up to three reply buttons under it, its "
      + "recommendation first, in PPM and on Telegram. A button sends its label as your message; Ctrl/⌘+Enter presses "
      + "the first while the message box is empty. It costs nothing extra: the AI fills the box in the same turn.",
    tools: [NEXT_STEP_TOOL],
    since: "2026-12",
    recommended: "on", // a tool the chat's own AI calls in its turn: no extra spend, nothing acts without the user's press
  },
  {
    id: "next-step-fallback-2026-12",
    title: "Fill the next-step box when the AI did not",
    body: "When an answer to your message ends on a question but the AI left the box empty, one short call on the "
      + "suggestion model reads that answer and fills the box. It runs on your account by itself, capped at $0.25 a "
      + "day; the cap is in Settings → AI Provider.",
    tools: [],
    setting: "next_step_fallback",
    since: "2026-12",
    recommended: "off", // spends a one-shot call per question-ending answer on the user's account
  },
  {
    id: "open-for-user-2026-12",
    title: "Manager chats open a chat or file for you",
    body: "When you ask a project's manager chat to open something (\"open the chat working on this\"), it opens that "
      + "project's chat or file on the screen you last answered it from, or sends you the link on Telegram if you "
      + "answered there. It cannot open URLs, terminals or anything of another project, and it does not read your screen.",
    tools: OPEN_FOR_USER_TOOLS,
    since: "2026-12",
    recommended: "on", // opens only what the user asked for, of the manager's own project, on the device they used
  },
  {
    // ppm-rs only (ppm/245).
    id: "find-references-2026-12",
    title: "The AI can ask who uses a function",
    body: "With find_references a chat asks TypeScript itself where a function is declared and called, instead"
      + " of matching text, so same-named functions are not mixed up. Runs the TypeScript found in the"
      + " repository's own node_modules, without asking first. One process per checkout, about 1 to 2 GB of"
      + " memory while in use; it closes after 3 quiet minutes.",
    tools: [FIND_REFERENCES_TOOL],
    since: "2026-12",
    recommended: "off", // runs the repository's own TypeScript with no card
  },
  {
    // ppm-rs only (ppm/154 phase B): TS has no Learning.
    id: "learning-2026-12",
    title: "PPM learns from rough runs",
    body: "When a run goes badly (errors, a denied approval, you correcting it), PPM can review it once the chat is "
      + "quiet and propose one lesson for next time: a card you Save to memory or rules, or mark Not useful. Nothi"
      + "ng is kept without your Save. Each review is one Claude Haiku call on your account (about 2 cents), cappe"
      + "d at $0.50 a day; the cap and the model are in Settings \u2192 Learning.",
    tools: [],
    setting: "learn_reflector",
    since: "2026-12",
    recommended: "off", // reviews spend a Haiku call each on the user's account, with nobody watching
  },
  {
    // ppm-rs only (ppm/154 phase D).
    id: "learning-daily-card-2026-12",
    title: "One “Lessons today” card a day",
    body: "Lessons PPM proposes on its own wait on one card a day, with Save all and Review each, instead of a card "
      + "each. A light line under a chat says when PPM suggested a lesson from it. No tokens; switch it in Learnin"
      + "g → Settings.",
    tools: [],
    setting: "learn_daily_card",
    since: "2026-12",
    recommended: "on", // no tokens, nothing kept without a press
  },
  {
    // ppm-rs only (ppm/154 phase D).
    id: "learning-auto-save-2026-12",
    title: "PPM saves sure lessons on its own",
    body: "Only a new lesson with high confidence, after you corrected a run or a spec check judged it. It goes"
      + " to project memory (every chat of the project reads it), an agent's own rules, or a skill's lessons "
      + "file — a file in your repository, usually tracked by git, so it shows in your changes. Never the pro"
      + "ject's rules. Each one shows on the day's card and under its chat with Undo. Editing, merging or rem"
      + "oving a lesson always asks you.",
    tools: [],
    setting: "learn_auto_save",
    since: "2026-12",
    recommended: "off", // it keeps lessons with nobody watching
  },
  {
    // ppm-rs only (ppm/154 phase D).
    id: "learning-unused-archive-2026-12",
    title: "Archive lessons nobody uses",
    body: "Every change to what PPM learned is listed in Learning → Changes with Undo. A memory or skill lesson no r"
      + "un used for 30 days is offered for archive, on Learned and on the day's card; nothing is archived without"
      + " your press unless you turn on automatic archiving there. No tokens.",
    tools: [],
    setting: "learn_archive_offers",
    since: "2026-12",
    recommended: "on", // no tokens, archiving waits for a press
  },
];

export type FeatureIntroAnswer = "on" | "off";

/**
 * How a feature's question ended: answered in the tour, switched off after the last allowed
 * skip, settled because its switches were already set in Settings → Tools, or given its
 * recommended answer because the install was new (no chat yet) and so was never asked.
 */
export type FeatureIntroResolution = "tour" | "skips" | "settings" | "install";

export interface FeatureIntroState {
  answer: FeatureIntroAnswer | null;
  skips: number;
  answeredAt?: string;
  via?: FeatureIntroResolution;
  /** Settings → Tools was opened after the feature was decided without the user (skipping, a new install). */
  seenInSettings?: boolean;
  /** When the last skip that counted was recorded; another within the window is not counted. */
  lastSkipAt?: string;
}

/** The install-wide record, config key `feature_intros`, keyed by `FeatureIntro.id`. */
export type FeatureIntroStates = Record<string, FeatureIntroState>;

/** "Later" this many times and the feature counts as off, marked NEW in Settings → Tools. */
export const MAX_FEATURE_INTRO_SKIPS = 3;

/**
 * At most one skip counts per feature in this window. Several tabs and devices open at once each
 * close the question, and counting every close would use up all three skips in one sitting.
 */
export const FEATURE_INTRO_SKIP_WINDOW_MS = 12 * 60 * 60 * 1000;

/** `/ws/global` event sent after any change, so every open device can refresh. */
export const FEATURE_INTROS_CHANGED_EVENT = "feature-intros:changed";

/**
 * What changed: a device answered, put the question off, opened Settings, a switch settled it, or
 * a new install was given the recommended answers.
 */
export type FeatureIntroChangeKind = "answer" | "skip" | "seen" | "settings" | "install";

/**
 * The payload of {@link FEATURE_INTROS_CHANGED_EVENT}. `id` names the one feature a change was
 * about; `ids` the features one screen answered or put off together; neither when several may
 * have changed.
 */
export interface FeatureIntrosChangedEvent {
  type: typeof FEATURE_INTROS_CHANGED_EVENT;
  change: FeatureIntroChangeKind;
  id?: string;
  ids?: string[];
  answer?: FeatureIntroAnswer | null;
}

/** `POST /api/feature-intros/answers`: the one screen's switches, by feature id. */
export type FeatureIntroAnswers = Record<string, FeatureIntroAnswer>;

/** `GET /api/feature-intros`. */
export interface FeatureIntrosView {
  /** Not answered, not settled in Settings and skipped fewer than the allowed times. */
  pending: FeatureIntro[];
  /**
   * The install has at least one chat session. A project alone does not count: `ppm init` adds
   * every git repository it finds, and the basic tour's first step picks one.
   */
  isExistingUser: boolean;
  /**
   * Decided without the user — switched off by skipping, or given its recommended answer on a new
   * install — and not yet seen in Settings → Tools, which marks them NEW.
   */
  newInSettings: string[];
  /** The answer each of {@link newInSettings} was given, so Settings can say on or off. */
  newInSettingsAnswers: Record<string, FeatureIntroAnswer>;
}

export const featureIntroById = (id: string): FeatureIntro | undefined => FEATURE_INTROS.find((intro) => intro.id === id);

/** The introduced feature `tool` belongs to, if any. */
export const featureIntroOfTool = (tool: string): FeatureIntro | undefined =>
  FEATURE_INTROS.find((intro) => (intro.tools as readonly string[]).includes(tool));

/** What the switches already set for `intro` say: null while none of them is set. */
export function answerFromSwitches(switches: PpmToolSwitches | undefined, intro: FeatureIntro): FeatureIntroAnswer | null {
  const set = intro.tools.map((tool) => switches?.[tool]).filter((value): value is boolean => typeof value === "boolean");
  if (set.length === 0) return null;
  return set.includes(true) ? "on" : "off";
}

/** What the saved `ui_prefs` say about `intro`'s setting: null while it is unset or `intro` has none. */
export function answerFromUiPrefs(prefs: Record<string, unknown> | undefined, intro: FeatureIntro): FeatureIntroAnswer | null {
  const value = intro.uiPref ? prefs?.[intro.uiPref] : undefined;
  return typeof value === "boolean" ? (value ? "on" : "off") : null;
}

/** Explicit switches for every tool of `intro`, as an answer writes them. */
export const switchesForAnswer = (intro: FeatureIntro, answer: FeatureIntroAnswer): PpmToolSwitches =>
  Object.fromEntries(intro.tools.map((tool) => [tool, answer === "on"])) as PpmToolSwitches;
