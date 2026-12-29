/**
 * The PPM Assistant's cards: what needs the user, built by PPM from a manager chat's report or from
 * what PPM saw in that chat, and stored so every surface (the Assistant window, Telegram, the
 * morning digest) shows the same thing. Shared by the server and the browser.
 */
import type { DailyLessonsData, LessonCardData, RetireCardData } from "./learn-items.ts";
import type { DigestJournalSuggestion, DigestProject, DigestResurfacedTask, DigestVoiceLearned } from "./assistant-digest.ts";
import type { CardFile } from "./card-files.ts";

export type { CardFile } from "./card-files.ts";

export const ASSISTANT_CARD_KINDS = [
  "needs_decision", "urgent", "approval", "question", "done", "failed", "digest", "rules_note", "rules_change", "budget",
  // ppm-rs only (ppm/154): "PPM learned something", decided in the Learning window through `/api/learn/items`.
  "lesson",
] as const;
export type AssistantCardKind = (typeof ASSISTANT_CARD_KINDS)[number];

export const ASSISTANT_CARD_STATUSES = ["open", "answered", "dismissed", "resolved", "gone", "info"] as const;
export type AssistantCardStatus = (typeof ASSISTANT_CARD_STATUSES)[number];

/** Kinds that wait on the user's decision while open. */
export const WAITING_CARD_KINDS: readonly AssistantCardKind[] = [
  "needs_decision", "urgent", "approval", "question", "rules_change", "budget",
];

/**
 * Reports a manager filed: open until the user dismisses them, so an open one is a report the user
 * has not seen yet.
 */
export const REPORT_CARD_KINDS: readonly AssistantCardKind[] = ["done", "failed"];

/**
 * What "Waiting on you" lists and counts while open: the decisions and the reports not seen yet
 * (the Rust server's `GET /cards/open` and `GET /waiting`). The two are told apart on screen.
 */
export const SHOWN_WAITING_CARD_KINDS: readonly AssistantCardKind[] = [...WAITING_CARD_KINDS, ...REPORT_CARD_KINDS];

/** Kinds the user may dismiss. */
export const DISMISSABLE_CARD_KINDS: readonly AssistantCardKind[] = ["needs_decision", "urgent", "done", "failed", "budget"];

/** Kinds answered through `POST /cards/:id/answer`. */
export const ANSWERABLE_CARD_KINDS: readonly AssistantCardKind[] = ["approval", "question"];

/** Kinds that may take the user's OK (`POST /cards/:id/ok`). */
export const OK_CARD_KINDS: readonly AssistantCardKind[] = ["needs_decision", "urgent"];

/** Kinds whose reply goes to the card's manager chat; any other card's reply goes to the Assistant. */
export const MANAGER_REPLY_CARD_KINDS: readonly AssistantCardKind[] = [
  "needs_decision", "urgent", "approval", "question", "done", "failed",
];

/** The kinds a manager chat may file with `report_to_assistant`. */
export const REPORT_KINDS = ["needs_decision", "urgent", "done", "failed", "digest"] as const;
export type ReportKind = (typeof REPORT_KINDS)[number];

/**
 * The kinds a manager chat (or the PPM Assistant) may withdraw or replace: its own reports. A chat's
 * approval or question mirror ends with its request, and a rules change or a budget pause is the
 * user's own decision, so those never are.
 */
export const WITHDRAWABLE_CARD_KINDS: readonly AssistantCardKind[] = ["needs_decision", "urgent", "done", "failed"];

/** How a card its author took back was taken back: stored with the card's answer. */
export interface CardWithdrawal {
  /** The chat that withdrew it (a manager chat, or the PPM Assistant). */
  sessionId: string;
  reason: string;
  /** The card that replaces it, when one does. */
  supersededBy?: { id: string; title: string };
  /** The turn of that chat it was withdrawn in, when PPM knew it (what the per-turn limit counts). */
  turnId?: string;
}

/** Who answered a card, where, and when. */
export interface AssistantCardAnswer {
  /**
   * `manager` and `assistant`: the card's author took it back (`withdrawn`); nobody answered it, so
   * the card is `dismissed` and any surface may tell the user so.
   */
  by: "user" | "ppm" | "manager" | "assistant";
  channel: "ppm" | "telegram" | "chat";
  at: number;
  /** For an approval: whether it was allowed. */
  approved?: boolean;
  /** What happened, in a few words ("No longer waiting", "Sent with your OK on Telegram"). */
  note?: string;
  /** The user's OK on a needs-decision card, forwarded to its manager. */
  ok?: boolean;
  /** The option the user picked on a card that offered choices, as the card showed it. */
  choice?: { id: string; label: string };
  /** A multi-select card: every option that was sent, in the card's order (`choice` then holds them joined). */
  choices?: Array<{ id: string; label: string }>;
  /**
   * The user's words forwarded to the manager chat: `pending` until the chat took them into a turn
   * (they may wait behind an approval), `delivered` once it did. A card whose words never arrive
   * is opened again with a note, so an answer is never lost while the card says it was given.
   */
  delivery?: "pending" | "delivered";
  /** The id the forwarded words were sent under, which the turn they open is announced with. */
  clientMessageId?: string;
  /** The manager chat the words went to. */
  deliveredTo?: string;
  /** Set when the card's author withdrew it (or replaced it with another card). */
  withdrawn?: CardWithdrawal;
  /** Set when the card went in a bulk dismissal of old reports; its batch brings them back together. */
  bulk?: { batch: string; olderThanDays: number; by: "user" | "assistant"; project?: string };
}

/**
 * One round of the user's reply on a card and the manager's answer to it, shown under the card.
 * The round is kept from the moment the reply is sent (`state: "waiting"`), and the answer is put
 * into the same round when it comes.
 */
export interface CardReplyRequest {
  id: string; cardId: string; state: "pending" | "blocked" | "result" | "closed";
  reply: string; result?: string; outcome?: string; resultCard?: string | null;
  createdAt: number; updatedAt: number; unread: boolean; revision?: number;
  managerReminded?: boolean; userNotified?: boolean; delivery?: string;
}
export interface CardFollowUp {
  /** The id the reply was sent under: the round the answer belongs to. Absent on older rounds. */
  id?: string;
  /**
   * Absent once answered. `waiting`: sent, no answer yet. `stopped`: the manager's turn was stopped
   * or failed before it answered. `unanswered`: no answer came back to the card (the turn wrote
   * nothing, or PPM could not tell which turn answered); the manager chat has what happened.
   */
  state?: CardFollowUpState;
  /** The turn's answer; empty when the manager answered with a new card (`newCards`), or none yet. */
  text: string;
  truncated: boolean;
  /** When the answer came; for a round with no answer, when the reply was sent. */
  at: number;
  /**
   * The cards the manager opened to answer: then they are the answer, and only they are named here
   * — the turn's text repeats what they say.
   */
  newCards?: Array<{ id: string; title: string }>;
  /**
   * The user's reply this answers, after the vault scrubber, cut to `CARD_FOLLOWUP_REPLY_MAX_CHARS`
   * (ending in "…" then): the card shows it above the answer, a folded card one line of it.
   * Older answers hold only a one-line plain-text preview here, the oldest nothing; a reply of
   * images only has none.
   */
  reply?: string;
  /** When the user sent that reply, on the Assistant's clock; absent on older answers. */
  repliedAt?: number;
}

/**
 * The rounds of reply and answer a card shows, in the order the replies were sent: `followUps`
 * when the server kept them, else the one `followUp` an older server sent.
 */
export function followUpRounds(card: Pick<AssistantCard, "followUp" | "followUps">): CardFollowUp[] {
  if (card.followUps?.length) return card.followUps;
  return card.followUp ? [card.followUp] : [];
}

export const CARD_FOLLOWUP_STATES = ["waiting", "stopped", "unanswered"] as const;
export type CardFollowUpState = (typeof CARD_FOLLOWUP_STATES)[number];

/** A design screenshot on a card: the kept shot's id and what it shows. */
export interface CardImage {
  id: string;
  /** The design's title and the variant's file and label, as the card names the picture. */
  designTitle: string;
  file: string;
  label: string;
}

/**
 * One of the choices a manager offers on a decision card: a button of its own, in PPM and on
 * Telegram. `id` is the manager's short name for it, `label` what the button says.
 */
export interface CardOption {
  id: string;
  label: string;
  /** What pressing it does and when (the manager's `does`), shown whole on every surface. */
  description?: string;
  /** Pressing it touches production or cannot be undone: it warns and acts only on a second press. */
  irreversible?: boolean;
  /** The PPM Settings pressing it changes, as PPM checked and stored them when the card was filed. */
  effects?: CardEffect[];
  /** PPM's own line about them, shown under the button: "Changes in Settings: …". */
  effectsText?: string;
}

/** One setting a choice (or an OK) changes: the key, the value, and the catalog's label and formatting of it. */
export interface CardEffect {
  setting: string;
  value: unknown;
  label: string;
  shown: string;
}

/** What a button's `does` may say: one sentence with the consequence and its time. */
export const CARD_OPTION_DOES_MAX = 160;
/** How the server's question for a button that cannot be undone starts (`card_actions.rs`). */
export const IRREVERSIBLE_QUESTION_PREFIX = "This cannot be undone.";
/** The refusal a first press on such a button gets: the surface asks again with the question. */
export const CONFIRM_IRREVERSIBLE = "confirm_irreversible";

/** The fewest and most options a multi-select card takes (as the server stores them), or null for a single-choice card. */
export function multiSelectLimits(payload: Pick<AssistantCardPayload, "multiple" | "min" | "max" | "options">): { min: number; max: number } | null {
  const count = payload.options?.length ?? 0;
  if (payload.multiple !== true || count < 2) return null;
  return { min: Math.max(1, payload.min ?? 1), max: Math.min(count, payload.max ?? count) };
}

/** "Choose 1 or more", "Choose exactly 2", "Choose up to 3", "Choose 2 to 3": what a multi-select card asks. */
export function multiSelectHint({ min, max }: { min: number; max: number }, count: number): string {
  if (min === max) return `Choose exactly ${min}`;
  if (min <= 1 && max >= count) return "Choose one or more";
  if (min <= 1) return `Choose up to ${max}`;
  return `Choose ${min} to ${max}`;
}

/** What a decision card's OK does, when it says: its own `does`, or sending its draft. */
export function okDoes(payload: Pick<AssistantCardPayload, "does" | "draft">): string | undefined {
  if (payload.does?.trim()) return payload.does.trim();
  return payload.draft ? `Sends this message to ${payload.draft.to}.` : undefined;
}

/** Whether a decision card's OK cannot be undone (a card with choices marks each choice instead). */
export const okIrreversible = (payload: Pick<AssistantCardPayload, "irreversible" | "options">): boolean =>
  payload.irreversible === true && !(payload.options?.length);

/** Fewest and most choices one card offers, and how long their parts may be. */
export const CARD_OPTIONS_MIN = 2;
export const CARD_OPTIONS_MAX = 6;
export const CARD_OPTION_ID_MAX = 32;
export const CARD_OPTION_LABEL_MAX = 80;
export const CARD_OPTION_DESCRIPTION_MAX = 300;
/** A choice's id: short, lower-case, safe to show and to put in a message as it is. */
export const CARD_OPTION_ID_RE = /^[a-z0-9][a-z0-9_-]{0,31}$/;

/** One chat an MCP sign-in card stands for, as PPM recorded it when the chat lost the server. */
export interface McpSignInChat {
  sessionId: string;
  projectName: string | null;
  /** Where the chat runs: the folder whose MCP configuration says whether it still has the server. */
  projectPath?: string;
  title?: string;
  providerId?: string;
}

/** A draft message a manager asks the user to approve sending. */
export interface CardDraft {
  to: string;
  text: string;
  sha256: string;
  /**
   * The permalink of the thread, PR, issue or ticket the draft replies into (`draft_link`), checked
   * by `safeHttpsUrl` (`card-draft-link.ts`). Not part of `sha256`: it is where the user looks, not
   * what is sent.
   */
  link?: string;
}

/** What a card carries beyond its title and body; every field is optional and kind-specific. */
/** The `rulesScope.kind` of a held edit of a project's card glossary (`.ppm/glossary.md`). */
export const GLOSSARY_SCOPE = "glossary";
/** The `rulesScope.kind` of a held edit of a project's rules for child chats (`.ppm/child.md`). */
export const CHILD_RULES_SCOPE = "child_rules";

/** The reply a card answers: the older card the user typed it on, which reply, and what was needed to show it before loading. */
export interface CardReplyTo {
  cardId: string;
  replyId: string;
  title?: string;
  /** When the user replied (ms). */
  at?: number;
  channel?: "telegram";
  chatId?: string;
}

export interface AssistantCardPayload {
  /** Cards that answer a reply the user typed on an older card (the manager's own, or the one PPM filed). */
  replyTo?: CardReplyTo;
  /** PPM filed this card itself, because the manager's turn ended without one for the reply. */
  filedByPpm?: boolean;
  /** Report cards: the manager's draft. */
  draft?: CardDraft;
  /**
   * Decision cards: the choices the manager offers, each a button in place of OK. Never with a
   * draft: the button the user presses is the whole answer.
   */
  options?: CardOption[];
  /**
   * Decision cards with choices: the user may tick several and send them together. The server fills in
   * `min` (1) and `max` (the number of choices) when it stores the card, so a card that says `multiple`
   * always has both.
   */
  multiple?: boolean;
  min?: number;
  max?: number;
  /** Decision cards with no choices: what the OK does and when. */
  does?: string;
  /** Decision cards with no choices: the OK cannot be undone, so it asks again before it acts. */
  irreversible?: boolean;
  /** Decision cards with no choices: the PPM Settings the OK changes, and PPM's line about them. */
  effects?: CardEffect[];
  effectsText?: string;
  /**
   * How many times the manager rewrote the card in place (`report_update`); absent = never. A press
   * names the version it was drawn for, and one on an older version is refused.
   */
  rev?: number;
  /** When the manager last rewrote the card, and why (shown under it). */
  updatedAt?: number;
  updateNote?: string;
  /** Digest cards before the digest was put together by PPM: one manager's items. */
  items?: string[];
  /** Rules notes: a button opens the agent org chart's Rules screen for this project. */
  openRules?: { project: string };
  /**
   * Rules notes about the team, not the rules: an agent an AI created or changed without asking.
   * Each field as it was (null for a new agent) and as it is; the card opens the agent's chat.
   */
  teamChange?: {
    project: string;
    agentSessionId: string;
    agentTitle: string;
    providerId: string | null;
    facts: Array<{ label: string; from: string | null; to: string }>;
    /** What the card says it is when it is not about the team (a chat's model changed): replaces "Team changed". */
    heading?: string;
  };
  /** Digest cards: the user's local date the digest belongs to ("YYYY-MM-DD"). */
  date?: string;
  /** Digest cards: one section per project that was asked, in the order they were asked. */
  projects?: DigestProject[];
  /** Digest cards: tasks back from a snooze that day (PPM's own section, not a manager's words). */
  resurfaced?: DigestResurfacedTask[];
  /** Digest cards, Mondays: the words voice self-learning added this past week (informs only). */
  voiceLearned?: DigestVoiceLearned[];
  /** Digest cards: projects whose journal page of the day before has a Suggestions section (PPM's own pointer). */
  journalSuggestions?: DigestJournalSuggestion[];
  /** Digest cards (ppm/154, ppm-rs only): lessons waiting on the person. */
  learning?: { waiting: number };
  /** Digest cards, Mondays: last week's figures for decision cards, one line of PPM's own (not a project). */
  cardStats?: { line: string };
  /**
   * Report cards: design screenshots the manager attached (`design_screenshot` ids), shown on the
   * card and sent to Telegram with it as pictures.
   */
  images?: CardImage[];
  /**
   * Report cards: files from the manager's disk (`report_to_assistant { files }`), copied into PPM's
   * card-file store when the report was filed; shown on the card and sent to Telegram after it.
   */
  files?: CardFile[];
  /** Report cards: filed by a subagent of the manager rather than the manager itself. */
  subagent?: boolean;
  /** Report cards: the manager asked for urgent, and the per-window cap turned it into a decision. */
  urgentCapped?: boolean;
  /** Approval and question cards: the request in the manager chat this mirrors. */
  requestId?: string;
  /**
   * Approval and question cards of a chat that is not a manager (`sessionId` is that chat): its
   * name and provider as PPM recorded them when the card was made. Absent on a manager's card.
   */
  chat?: { title: string; providerId: string };
  /** Approval cards: when the request gives up by itself if nobody answers (ms since the epoch). */
  expiresAt?: number;
  /**
   * Approval cards answered in the chat in PPM only: a `db_execute` change or a vault unlock, both
   * of which take a password typed into PPM. Such a card has no Allow or Deny anywhere else.
   */
  answerInPpm?: "db_execute" | "vault" | "design" | "mcp_sign_in" | "review_in_ppm";
  /**
   * Approval and question cards: the card waits behind another card of the same chat, so it cannot
   * be answered yet anywhere (no buttons). Cleared when it reaches the front.
   */
  queued?: boolean;
  /**
   * Approval and question cards left unanswered past `APPROVAL_OVERDUE_MS`: when the chat started
   * waiting on it (ms since the epoch). The chat has done nothing since.
   */
  waitingSince?: number;
  /** Which reminder of a card unanswered too long was told last (0 the first). */
  overdueRound?: number;
  /** An overdue card of a turn a schedule started: nobody is at that chat, and its schedule is stuck too. */
  scheduledTurn?: boolean;
  /** A Design chat's card (`answerInPpm: "design"`): the design that opens it. */
  design?: { slug: string };
  /** An MCP sign-in card (`answerInPpm: "mcp_sign_in"`): the server that needs signing in to. */
  mcpServer?: string;
  /**
   * An MCP sign-in card: every chat that called the server and lost it, in the order they did. One
   * card per server stands for all of them. Absent on a card made before it existed, which stands
   * for its own `sessionId` only (`mcpSignInChats`).
   */
  mcpChats?: McpSignInChat[];
  /**
   * Approval cards: what "approve this kind next time" would remember, and whether the card
   * suggests it (the user approved the same kind by hand often enough). Worked out by PPM.
   */
  remember?: { label: string; suggest: boolean };
  /** Approval cards: the part a person must see before Allow means anything. */
  deciding?: {
    kind: string; title: string; facts: Array<{ label: string; value: string }>; text: string;
    label?: string; lang?: string; complete: boolean; incompleteReason?: string;
  };
  /** Question cards: the questions, as every surface answers them by id. */
  questions?: Array<{
    id: string; question: string; header?: string; multiSelect?: boolean; allowsFreeText?: boolean;
    options: Array<{ label: string; description?: string }>;
  }>;
  /** Rules notes: the lines added and removed. */
  added?: string[];
  removed?: string[];
  /** A held rules change: every added and removed line, in file order, as the card shows them. */
  changes?: Array<{ op: "add" | "remove"; line: string }>;
  /**
   * A held rules change: `changes` is the whole change, every line uncut and unaltered, so
   * Approve on the card approves exactly what it shows. Absent means decide in Settings.
   */
  rulesComplete?: boolean;
  rulesHash?: string;
  rulesReason?: string;
  /**
   * A held change of a layer of the agent org chart's rules other than a managed project's: the
   * layer its buttons decide (`/api/org/rules/layer/decision`). Absent on a manager's own change,
   * which is decided through the project.
   */
  rulesScope?: { kind: string; id: string };
  baseHash?: string;
  sourceMessage?: { sessionId: string; messageId: string; turnId?: string; project?: string; providerId?: string };
  /** Budget cards: the Assistant session that paused. */
  assistantSessionId?: string;
  /** Failed cards PPM raised: how the turn ended. */
  detected?: boolean;
  /**
   * Overnight cards (ppm/162): the night and its level; on the morning report, how it went
   * (`waiting` when something waits for the user, `partly` and `not_done` when items are left).
   */
  overnight?: { nightId?: string; night?: string; autonomy?: string; badge?: string; outcome?: "done" | "waiting" | "partly" | "not_done"; project?: string };
  /**
   * Cards the handed-off work checker raised: the tasks it found, each with the chat working on it,
   * so every surface can offer "Open chat" per task (and open the task by id).
   */
  tasks?: Array<{
    taskId: string; sessionId: string; ref: string;
    /** The task's title when the card was made; absent on cards made before it was carried. */
    title?: string;
  }>;
  /**
   * The "made N task changes while you were away" card: each change with the history row that
   * undoes it (null for a settings change, which cannot be undone), so a surface can offer Undo
   * per change.
   */
  taskChanges?: Array<{
    historyId: number | null; taskId: string | null; ref: string | null; summary: string;
    /** The change's project, so a surface can keep a title-only project's details off a phone. */
    projectKey?: string;
  }>;
  /** Changes past the ones listed in `taskChanges` (each task's History in PPM has them). */
  taskChangesMore?: number;
  /**
   * A report card the PPM Assistant wrote (the "while you were away" task changes card), not a
   * manager: its provenance line names the Assistant.
   */
  byAssistant?: boolean;
  /** Report cards: the earlier cards of the same manager this card replaces (they were withdrawn). */
  supersedes?: Array<{ id: string; title: string }>;
  /** Report cards: the PPM task the manager said the card is about (`report_to_assistant` `task`). */
  aboutTask?: { taskId: string; ref: string; title?: string };
  /** Report cards about a task: what the user said or chose on earlier cards about it (newest first, at most 3). */
  userSaid?: Array<{ at: number; text: string }>;
  /**
   * needs_decision and urgent reports: the chat of the project, other than the manager itself, the
   * report named as what the decision is about (`report_to_assistant` `chat`). Kept so the card can
   * open it ({@link AssistantCard.openChat}); its title and provider are read live.
   */
  aboutChat?: { sessionId: string };
  /**
   * A card whose `aboutTask` was closed since: the card stays open (only its author or the user
   * closes it), and says so. Cleared when the task is opened again.
   */
  taskClosed?: { closedAs: "done" | "dropped" | null; at: number };
  /** Lesson cards (ppm/154, ppm-rs only): the `learn_items` row the card proposes, and what it says. */
  learnItem?: string;
  learn?: LessonCardData;
  /** A retire card (phase C): the lesson PPM measured as hurting or unused, decided Remove / Keep / Lock. */
  retire?: RetireCardData;
  /** The day's "Lessons today" card (phase D3). */
  daily?: DailyLessonsData;
  /** The daily memory job's card (ppm-rs only): the proposals it lists, by id. */
  memoryJob?: { day: string; items: number[] };
}

/** How long a card back from a snooze stays on top ("Reminders"); after that it takes its usual place (server: `card_snooze.rs`). */
export const REMINDER_ON_TOP_MS = 12 * 60 * 60_000;

/** When an open card came back from a snooze, while it is still on top (within `REMINDER_ON_TOP_MS`); else null. */
export function reminderSince(card: Pick<AssistantCard, "status" | "resurfacedAt">, now = Date.now()): number | null {
  const at = card.resurfacedAt;
  return card.status === "open" && typeof at === "number" && at >= now - REMINDER_ON_TOP_MS ? at : null;
}

export interface AssistantCard {
  id: string;
  kind: AssistantCardKind;
  /** The project's name as PPM lists it, when the card belongs to one. */
  projectName: string | null;
  projectKey: string | null;
  /** The manager chat the card came from, when it came from one. */
  sessionId: string | null;
  title: string;
  body: string;
  payload: AssistantCardPayload;
  status: AssistantCardStatus;
  wakeStatus?: "none" | "pending" | "delivered" | "exhausted";
  answer: AssistantCardAnswer | null;
  /**
   * The manager's answer to the user's reply on this card: the text of the turn the reply opened,
   * cut to `CARD_FOLLOWUP_MAX_CHARS` (`truncated` then; the rest is in the manager chat). Kept apart
   * from `answer`, because a card replied to after it closed (a done report) has no answer, and
   * none may be made up for it.
   */
  followUp?: CardFollowUp;
  /**
   * Every round of reply and answer the card keeps, in the order the replies were sent, at most
   * `CARD_FOLLOWUP_ROUNDS_MAX`: answered ones, and ones still waiting (or that got no answer).
   * `followUp` is the latest answered one. Absent when there is none.
   */
  followUps?: CardFollowUp[];
  replyRequests?: CardReplyRequest[];
  /** An open decision card: how many cards of the same matter PPM holds behind it (series queue), when any. */
  heldBehind?: number;
  /**
   * Snoozed until this time (ms): the card is still open (the chat that asked keeps waiting) but out of Waiting on you
   * and its counts, under "Snoozed". Absent when not snoozed.
   */
  snoozedUntil?: number | null;
  snoozedAt?: number | null;
  snoozeBy?: "user" | "assistant" | null;
  snoozeChannel?: "ppm" | "telegram" | "chat" | null;
  /** When it came back from a snooze (on time, or by Show now): such a card is listed first. */
  resurfacedAt?: number | null;
  /** Server-written line separating a manager's own words from PPM's ("Written by the X manager AI"). */
  provenance: string | null;
  /**
   * A needs-decision card may take "OK, send" (or "OK"), or on a card with `payload.options` a
   * press on one of its choices: the title, body, draft and choices are shown whole and nothing in
   * them was hidden as a secret. Worked out by the server, on every surface alike.
   */
  okOffered?: boolean;
  /** An open decision with no OK in PPM because a value in it was hidden as a secret (length never withholds it in PPM). */
  okWithheld?: "hidden";
  /**
   * Whether the card went to Telegram: `sent`, `held` for the end of quiet hours, `skipped` (no
   * Telegram chat could be reached when it was made), `pending` before it was decided.
   */
  outbound?: "pending" | "held" | "sent" | "skipped";
  /**
   * The chat doing the work a manager's report is about, worked out by PPM each time the card is
   * read (never stored): what the card's "Open chat" row and the Telegram link open. Absent when the
   * card names no chat other than the manager's own ({@link pickCardOpenChat}).
   */
  openChat?: CardOpenChat;
  createdAt: number;
  updatedAt: number;
}

/** A chat a card can open for the user, as PPM knows it now. */
export interface CardOpenChat {
  sessionId: string;
  providerId: string;
  title: string;
  /** How the card names it: the chat the report named, or the chat working on the report's task. */
  via: "chat" | "task";
  /** The task's code when `via` is `task` (`ppm/12`). */
  taskRef?: string;
}

/** The report kinds whose card offers the chat doing the work. */
export const OPEN_CHAT_CARD_KINDS: readonly AssistantCardKind[] = ["needs_decision", "urgent", "done", "failed"];

/**
 * Which chat a manager's report card opens: the chat the report named (`aboutChat`) before the chat
 * working on its task. The named chat wins because the manager chose it for this very decision when
 * it filed the card, while a task's working chat is only inferred and can since have been handed to
 * another chat (or back to the manager). Neither counts when it is the manager chat itself, which
 * the card already opens, or a chat PPM no longer knows. Null when nothing is left.
 */
export function pickCardOpenChat(
  card: { kind: AssistantCardKind; sessionId: string | null },
  named: Omit<CardOpenChat, "via"> | null,
  taskChat: Omit<CardOpenChat, "via"> | null,
): CardOpenChat | null {
  if (!OPEN_CHAT_CARD_KINDS.includes(card.kind)) return null;
  if (named && named.sessionId !== card.sessionId) return { ...named, via: "chat" };
  if (taskChat && taskChat.sessionId !== card.sessionId) return { ...taskChat, via: "task" };
  return null;
}

export interface AssistantWaiting {
  /** The same decision/report split for each project, including unassigned cards. */
  byProjectSplit?: Record<string, { decisions: number; reports: number; replies?: number }>;
  /** Everything "Waiting on you" lists: decisions and unseen reports. */
  total: number;
  byProject: Record<string, number>;
  /** How `total` splits; absent from a server that does not count reports. */
  decisions?: number;
  replies?: number;
  reports?: number;
}

export interface AssistantCardsPage {
  cards: AssistantCard[];
  /** Pass as `before` to read the next older page; null when there is none. */
  nextBefore: number | null;
}

/** The whole final text of a wake turn that has nothing to tell the user. */
export const NO_REPLY_TEXT = "[no reply]";

/** Whether a turn's final text is the "nothing to say" answer, so it can be collapsed. */
export function isNoReplyText(text: string | null | undefined): boolean {
  return typeof text === "string" && text.trim().toLowerCase() === NO_REPLY_TEXT;
}

/** The withdrawal on a card its author took back; null for any other card. */
export function cardWithdrawal(card: { status: AssistantCardStatus; answer: AssistantCardAnswer | null }): CardWithdrawal | null {
  return card.status === "dismissed" && card.answer?.withdrawn ? card.answer.withdrawn : null;
}

/** Whether a card went in a bulk dismissal of old reports (and so Restore can bring it back). */
export function dismissedInBulk(card: AssistantCard): boolean {
  return card.status === "dismissed" && typeof card.answer?.bulk?.batch === "string";
}

/**
 * "Task ppm/76 was closed (done)." on an open card whose task closed since it was filed, as every
 * surface says it; null when there is nothing to say. A card that has ended says nothing of it.
 */
export function cardTaskClosedText(card: { status?: AssistantCardStatus; payload: Pick<AssistantCardPayload, "taskClosed" | "aboutTask"> }): string | null {
  const closed = card.payload.taskClosed;
  const task = card.payload.aboutTask;
  if ((card.status ?? "open") !== "open" || !closed || !task) return null;
  return `Task ${task.ref} was closed${closed.closedAs ? ` (${closed.closedAs})` : ""}.`;
}

/** The server-written line on a report card the PPM Assistant wrote itself. */
export const ASSISTANT_PROVENANCE = "Written by the PPM Assistant";

/** The server-written line on the morning digest PPM put together. */
export const DIGEST_PROVENANCE = "Put together by PPM; each item was written by that project's manager AI";

/**
 * The server-written line on a card filed by a manager chat; null for PPM's own cards, a failure
 * PPM saw itself (`detected`) included.
 */
export function reportProvenanceLine(kind: AssistantCardKind, projectName: string | null, subagent: boolean, detected = false, byAssistant = false): string | null {
  if (detected || !(REPORT_KINDS as readonly string[]).includes(kind)) return null;
  if (byAssistant) return ASSISTANT_PROVENANCE;
  // The digest is PPM's card; only its items are the managers' words.
  if (kind === "digest" && !projectName) return DIGEST_PROVENANCE;
  const project = projectName ?? "project";
  if (subagent) return `From a subagent of the ${project} manager`;
  if (kind === "urgent") return `Marked urgent by the ${project} manager AI`;
  return `Written by the ${project} manager AI`;
}
