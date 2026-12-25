/**
 * What the "Waiting on you" inbox shows, as pure functions: the three groups (plus the
 * "waiting for the manager" rows a reply opened), the type filter and its counts, the short time on
 * a row, the header's summary line and the keys the list answers to. Nothing here reads a store, so
 * every rule can be tested on its own.
 */
import { reminderSince, type AssistantCard } from "../../../../shared/assistant-cards";
import { waitingSplit } from "@/stores/assistant-open-cards-store";
import { ownTier, rankWaitingCards, WAITING_TIER, type WaitingTier } from "@/lib/waiting-card-priority-order";
import { waitingView, type WaitingKind } from "./window-model";

/** `all`: the single flat run a time sort draws (no group heading). */
export type WaitingGroupId = "reminder" | "urgent" | "answer" | "read" | "result" | "all";

const GROUP_OF_TIER: Record<WaitingTier, WaitingGroupId> = {
  [WAITING_TIER.reminder]: "reminder", [WAITING_TIER.urgent]: "urgent", [WAITING_TIER.answer]: "answer", [WAITING_TIER.read]: "read", [WAITING_TIER.result]: "result",
};

/** In the order the list draws them. */
export const WAITING_GROUPS: ReadonlyArray<readonly [WaitingGroupId, string]> = [
  ["reminder", "Reminders"], ["urgent", "Urgent"], ["answer", "Needs your answer"], ["read", "To read"], ["result", "Waiting for result"],
];

/** When an open card came back from a snooze, while it still sits on top; else null. */
export const resurfacedAt = (card: AssistantCard): number | null => reminderSince(card);

/** The group a card's own kind and state put it in; {@link groupWaitingRows} may list it higher (see there). */
export function waitingGroupOf(card: AssistantCard): WaitingGroupId {
  return GROUP_OF_TIER[ownTier(card)];
}

export interface WaitingGroup { id: WaitingGroupId; label: string; rows: AssistantCard[] }

/**
 * `rows` split into the groups that have something in them, each in priority order: reminders the latest back first,
 * then by the task's urgency and importance. A decision whose task has a later urgent card is listed under Urgent, in
 * front of it.
 */
export function groupWaitingRows(rows: readonly AssistantCard[]): WaitingGroup[] {
  const ranked = rankWaitingCards(rows);
  return WAITING_GROUPS
    .map(([id, label]) => ({ id, label, rows: ranked.filter(r => GROUP_OF_TIER[r.tier] === id).map(r => r.card) }))
    .filter(g => g.rows.length > 0);
}

/** The order the list is drawn in and `↑`/`↓` and "2 of 7" walk. */
export const orderedWaitingRows = (rows: readonly AssistantCard[]): AssistantCard[] => groupWaitingRows(rows).flatMap(g => g.rows);

/** The segmented control; each segment is one of the existing kind filters. */
export const TYPE_FILTERS = [
  { id: "all", label: "All", kind: null },
  { id: "answer", label: "Needs answer", kind: "decisions" },
  { id: "reports", label: "Reports", kind: "reports" },
] as const satisfies ReadonlyArray<{ id: string; label: string; kind: WaitingKind | null }>;

/** A kind a link or the Assistant asked for that the segmented control has no segment for. */
export const isExtraKind = (kind: WaitingKind | null): boolean => kind !== null && !TYPE_FILTERS.some(t => t.kind === kind);

/** How many cards each segment holds for `project`; the same views the list is made from. */
export function typeCounts(cards: readonly AssistantCard[], project: string | null): Record<(typeof TYPE_FILTERS)[number]["id"], number> {
  return {
    all: waitingView(cards, project, null).length,
    answer: waitingView(cards, project, "decisions").length,
    reports: waitingView(cards, project, "reports").length,
  };
}

/** "5 need an answer · 2 to read", with the manager's pending results named when there are any. */
export function waitingSummary(cards: readonly AssistantCard[]): string {
  if (!cards.length) return "All caught up";
  const { decisions, reports, replies } = waitingSplit(cards);
  return [`${decisions} need${decisions === 1 ? "s" : ""} an answer`, `${reports} to read`, ...(replies ? [`${replies} waiting for result`] : [])].join(" · ");
}

/** "20m", "3h", "2d": how long a card has waited, in the fewest words. */
export function shortSpan(ms: number): string {
  const minutes = Math.max(0, Math.floor(ms / 60_000));
  if (minutes < 1) return "now";
  if (minutes < 60) return `${minutes}m`;
  if (minutes < 1440) return `${Math.floor(minutes / 60)}h`;
  return `${Math.floor(minutes / 1440)}d`;
}

/** The time on a row: red "due 20m" for a card that gives up by itself, else how long it has waited. */
export function rowTime(card: AssistantCard, now = Date.now()): { text: string; due: boolean } {
  const expires = card.payload.expiresAt;
  if (expires && card.status === "open") return expires > now ? { text: `due ${shortSpan(expires - now)}`, due: true } : { text: "overdue", due: true };
  return { text: shortSpan(now - card.createdAt), due: false };
}

/** The same, written out for the detail: "Waiting 20m". */
export const waitedLabel = (card: AssistantCard, now = Date.now()): string => {
  const t = rowTime(card, now);
  return t.due ? (t.text === "overdue" ? "Overdue" : `Due in ${t.text.slice(4)}`) : t.text === "now" ? "Just now" : `Waiting ${t.text}`;
};

/** The modifier of "send the ticked answers": Cmd on a Mac, Ctrl elsewhere. */
export const sendModifier = (platform = typeof navigator === "undefined" ? "" : navigator.platform ?? ""): "⌘" | "Ctrl" =>
  /Mac|iPhone|iPad/i.test(platform) ? "⌘" : "Ctrl";

/** Whether a key press is that chord (Ctrl+Enter, or Cmd+Enter), with no other modifier and no input method composing. */
export const isSendChord = (e: { key: string; ctrlKey?: boolean; metaKey?: boolean; altKey?: boolean; shiftKey?: boolean; isComposing?: boolean }): boolean =>
  e.key === "Enter" && Boolean(e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey && !e.isComposing;

/** A button the keys press, named by its `data-waiting-act`: approve/Allow, decline/Deny/Reject, changes, dismiss, chat. */
export type KeyedAct = "approve" | "decline" | "changes" | "dismiss" | "chat" | "snooze";

export type ShortcutAction =
  | { type: "move"; by: 1 | -1 }
  | { type: "choose"; index: number }
  | { type: "read" }
  | { type: "reply" }
  | { type: "act"; act: KeyedAct };

/** One letter per button, none of them ↑↓ j k, E, R, a digit or Esc: A approve/allow, D decline, C ask for changes, X dismiss, O open chat, Z snooze. */
export const ACT_KEYS: Record<string, KeyedAct> = { a: "approve", d: "decline", c: "changes", x: "dismiss", o: "chat", z: "snooze" };

/** The key that marks a report read, and the key that goes to the reply field. */
export const READ_KEY = "e";
export const REPLY_KEY = "r";

/**
 * What a key is drawn as on a key cap: a letter in capitals. Every cap in the inbox is made with this from the same constant
 * `waitingShortcut` listens for, so the label and the handler cannot name different keys.
 */
export const keyCap = (key: string): string => (key.length === 1 ? key.toUpperCase() : key);

/** The key that presses the button for `act`, as `waitingShortcut` listens for it. */
export function actKey(act: KeyedAct): string {
  const found = Object.entries(ACT_KEYS).find(([, a]) => a === act);
  if (!found) throw new Error(`no key presses ${act}`);
  return found[0];
}

/** The key cap of the button for `act`. */
export const actCap = (act: KeyedAct): string => keyCap(actKey(act));

export interface ShortcutKey { key: string; ctrlKey?: boolean; metaKey?: boolean; altKey?: boolean; inField: boolean }
export interface ShortcutContext { hasCurrent: boolean; isReport: boolean; choices: number }

/**
 * What a key does in the list: ↑/↓ (or k/j) move, 1–9 choose that answer, E marks a report read, R
 * opens the reply. Nothing fires while the user types, with a modifier held, or with nothing open.
 */
export function waitingShortcut(e: ShortcutKey, ctx: ShortcutContext): ShortcutAction | null {
  if (e.inField || e.ctrlKey || e.metaKey || e.altKey || !ctx.hasCurrent) return null;
  const key = e.key.toLowerCase();
  if (key === "arrowdown" || key === "j") return { type: "move", by: 1 };
  if (key === "arrowup" || key === "k") return { type: "move", by: -1 };
  if (/^[1-9]$/.test(key)) return Number(key) <= ctx.choices ? { type: "choose", index: Number(key) - 1 } : null;
  if (key === READ_KEY) return ctx.isReport ? { type: "read" } : null;
  if (key === REPLY_KEY) return { type: "reply" };
  if (Object.hasOwn(ACT_KEYS, key)) return { type: "act", act: ACT_KEYS[key]! };
  return null;
}
