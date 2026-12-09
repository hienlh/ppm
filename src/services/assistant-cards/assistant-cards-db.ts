import { getDb } from "../db.service.ts";
import {
  ASSISTANT_CARD_KINDS, ASSISTANT_CARD_STATUSES, CARD_FOLLOWUP_STATES, WAITING_CARD_KINDS,
  type AssistantCardAnswer, type AssistantCardKind, type AssistantCardPayload, type AssistantCardStatus, type CardFollowUp,
} from "../../shared/assistant-cards.ts";
import { CARD_FOLLOWUP_ROUNDS_MAX } from "../../shared/assistant-limits.ts";

/**
 * Storage for the PPM Assistant's cards (`assistant_cards`, migration 65). Every status change is
 * compare-and-set on the status the caller read, so of two surfaces answering one card only the
 * first changes it. Kinds and statuses are checked here as well as by the table's CHECKs.
 */

export type CardWake = "none" | "pending" | "delivered";
export type CardOutbound = "pending" | "held" | "sent" | "skipped";

export interface CardRow {
  id: string;
  kind: AssistantCardKind;
  projectKey: string | null;
  sessionId: string | null;
  title: string;
  body: string;
  payload: AssistantCardPayload & { projectName?: string };
  status: AssistantCardStatus;
  /** Who answered the card, as stored (a stored follow-up rides along in it, for rewrites to keep). */
  answer: AssistantCardAnswer | null;
  /** The manager's answer to a reply on the card (stored in `answer_json` as `followUp`). */
  followUp?: CardFollowUp;
  /** Every kept round of reply and answer, in reply order, answered or not (`followUps`). */
  followUps?: CardFollowUp[];
  outbound: CardOutbound;
  wake: CardWake;
  /** The Telegram messages showing this card; a message id means something only with its chat. */
  telegramRefs: TelegramCardRef[];
  createdAt: number;
  updatedAt: number;
}

export interface TelegramCardRef {
  chatId: string;
  messageId: number;
  /**
   * The message is the manager's answer to a reply on the card, not the card: a reply to it reaches
   * the card's manager like a reply to the card, but it is never rewritten as the card or answered
   * under as one of the card's copies.
   */
  followUp?: true;
  /**
   * With `followUp`: the card's own message before the pinned desk moved the card down (one
   * Telegram would not delete). Kept apart from the manager's answers, so a move never pushes one
   * of those out of the few that are kept.
   */
  movedFrom?: true;
  /**
   * With `followUp`: one of the card's pictures or files in that chat. Kept so they can follow the
   * card when the pinned desk moves it down, after a restart too; a reply to one reaches the card.
   */
  media?: true;
}

interface Raw {
  id: string; kind: string; project_key: string | null; session_id: string | null; title: string; body: string;
  payload_json: string | null; status: string; answer_json: string | null; outbound: string; wake: string;
  telegram_refs_json: string | null; created_at: number; updated_at: number;
}

function parseRefs(json: string | null): TelegramCardRef[] {
  if (!json) return [];
  try {
    const value = JSON.parse(json) as unknown;
    if (!Array.isArray(value)) return [];
    return value.filter((r): r is TelegramCardRef =>
      !!r && typeof r === "object" && typeof r.chatId === "string" && Number.isInteger(r.messageId))
      .map((r) => ({
        chatId: r.chatId, messageId: r.messageId,
        ...(r.followUp === true ? { followUp: true as const } : {}),
        ...(r.followUp === true && r.movedFrom === true ? { movedFrom: true as const } : {}),
        ...(r.followUp === true && r.media === true ? { media: true as const } : {}),
      }));
  } catch {
    return [];
  }
}

function parse<T>(json: string | null, fallback: T): T {
  if (!json) return fallback;
  try {
    const value = JSON.parse(json) as unknown;
    return value && typeof value === "object" ? value as T : fallback;
  } catch {
    return fallback;
  }
}

function parseFollowUp(value: unknown): CardFollowUp | undefined {
  if (!value || typeof value !== "object") return undefined;
  const f = value as Record<string, unknown>;
  if (typeof f.text !== "string" || typeof f.truncated !== "boolean" || typeof f.at !== "number") return undefined;
  const newCards = Array.isArray(f.newCards)
    ? f.newCards.filter((c): c is { id: string; title: string } =>
      !!c && typeof (c as { id?: unknown }).id === "string" && typeof (c as { title?: unknown }).title === "string")
      .map((c) => ({ id: c.id, title: c.title }))
    : [];
  const reply = typeof f.reply === "string" && f.reply ? f.reply : undefined;
  const repliedAt = typeof f.repliedAt === "number" && Number.isFinite(f.repliedAt) ? f.repliedAt : undefined;
  const id = typeof f.id === "string" && f.id ? f.id : undefined;
  const state = (CARD_FOLLOWUP_STATES as readonly unknown[]).includes(f.state) ? f.state as CardFollowUp["state"] : undefined;
  return {
    ...(id ? { id } : {}), ...(state ? { state } : {}),
    text: f.text, truncated: f.truncated, at: f.at, ...(newCards.length ? { newCards } : {}), ...(reply ? { reply } : {}),
    ...(repliedAt !== undefined ? { repliedAt } : {}),
  };
}

/**
 * The rounds kept under a card, oldest first. A card answered before rounds were kept has only
 * `followUp`, which is then its one round.
 */
function parseFollowUps(value: unknown, latest: CardFollowUp | undefined): CardFollowUp[] {
  const rounds = Array.isArray(value)
    ? value.map(parseFollowUp).filter((f): f is CardFollowUp => !!f)
    : [];
  if (rounds.length === 0) return latest ? [latest] : [];
  return rounds;
}

/**
 * The stored answer, and the follow-up kept beside it. A card replied to with no answer of its own
 * stores only `{ followUp }`: that is no answer (nobody answered it), so `answer` stays null.
 */
function splitAnswer(json: string | null): { answer: AssistantCardAnswer | null; followUp?: CardFollowUp; followUps?: CardFollowUp[] } {
  const raw = parse<(Partial<AssistantCardAnswer> & { followUp?: unknown; followUps?: unknown }) | null>(json, null);
  const followUp = parseFollowUp(raw?.followUp);
  const followUps = parseFollowUps(raw?.followUps, followUp);
  const answer = raw && typeof raw.by === "string" ? raw as AssistantCardAnswer : null;
  return { answer, ...(followUp ? { followUp } : {}), ...(followUps.length ? { followUps } : {}) };
}

const toRow = (r: Raw): CardRow => ({
  id: r.id,
  kind: r.kind as AssistantCardKind,
  projectKey: r.project_key,
  sessionId: r.session_id,
  title: r.title,
  body: r.body,
  payload: parse(r.payload_json, {}),
  status: r.status as AssistantCardStatus,
  ...splitAnswer(r.answer_json),
  outbound: r.outbound as CardOutbound,
  wake: r.wake as CardWake,
  telegramRefs: parseRefs(r.telegram_refs_json),
  createdAt: r.created_at,
  updatedAt: r.updated_at,
});

export const CARD_COLUMNS = "id, kind, project_key, session_id, title, body, payload_json, status, answer_json, outbound, wake, telegram_refs_json, created_at, updated_at";
const COLUMNS = CARD_COLUMNS;

/** A stored row as the card store reads it; for the other storage modules of cards. */
export const rowFromDb = (raw: unknown): CardRow => toRow(raw as Raw);

export interface NewCardRow {
  kind: AssistantCardKind;
  projectKey: string | null;
  sessionId: string | null;
  title: string;
  body: string;
  payload: CardRow["payload"];
  status: AssistantCardStatus;
  wake: CardWake;
  at: number;
}

export function insertCardRow(input: NewCardRow): CardRow {
  if (!ASSISTANT_CARD_KINDS.includes(input.kind)) throw new Error(`Unknown card kind "${String(input.kind)}"`);
  if (!ASSISTANT_CARD_STATUSES.includes(input.status)) throw new Error(`Unknown card status "${String(input.status)}"`);
  const id = crypto.randomUUID();
  getDb().query(`INSERT INTO assistant_cards (id, kind, project_key, session_id, title, body, payload_json, status, wake, created_at, updated_at)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`).run(
    id, input.kind, input.projectKey, input.sessionId, input.title, input.body, JSON.stringify(input.payload),
    input.status, input.wake, input.at, input.at,
  );
  return getCardRow(id)!;
}

export function getCardRow(id: string): CardRow | null {
  const row = getDb().query(`SELECT ${COLUMNS} FROM assistant_cards WHERE id = ?`).get(id) as Raw | null;
  return row ? toRow(row) : null;
}

/** Moves a card from `from` to `to`; false when its status is no longer `from` (someone else won). */
export function casCardStatus(id: string, from: AssistantCardStatus, to: AssistantCardStatus, answer: AssistantCardAnswer | null, at: number): boolean {
  if (!ASSISTANT_CARD_STATUSES.includes(to)) throw new Error(`Unknown card status "${String(to)}"`);
  const db = getDb();
  // The rounds of reply and answer under the card outlive a change of status (a card opened again
  // because one reply's words never arrived still shows the others): carried into the new answer.
  return db.transaction(() => {
    const row = db.query("SELECT answer_json FROM assistant_cards WHERE id = ? AND status = ?").get(id, from) as { answer_json: string | null } | null;
    if (!row) return false;
    const old = parse<{ followUp?: unknown; followUps?: unknown } | null>(row.answer_json, null);
    const kept = { ...(old?.followUps !== undefined ? { followUps: old.followUps } : {}), ...(old?.followUp !== undefined ? { followUp: old.followUp } : {}) };
    const json = answer || Object.keys(kept).length ? JSON.stringify({ ...(answer ?? {}), ...kept }) : null;
    return db.query("UPDATE assistant_cards SET status = ?, answer_json = ?, updated_at = ? WHERE id = ? AND status = ?")
      .run(to, json, at, id, from).changes > 0;
  })();
}

/**
 * Merges `patch` into the payload of a card that is still open; false when it is not. A key set to
 * `undefined` in the patch is removed.
 */
export function patchOpenCardPayload(id: string, patch: Partial<AssistantCardPayload>, at: number): boolean {
  const row = getCardRow(id);
  if (!row || row.status !== "open") return false;
  const merged: Record<string, unknown> = { ...row.payload, ...patch };
  for (const [k, v] of Object.entries(patch)) if (v === undefined) delete merged[k];
  return getDb().query("UPDATE assistant_cards SET payload_json = ?, updated_at = ? WHERE id = ? AND status = 'open'")
    .run(JSON.stringify(merged), at, id).changes > 0;
}

/** Rewrites the answer of a card that is still `answered`; false when it is not (reopened, say). */
export function setAnsweredCardAnswer(id: string, answer: AssistantCardAnswer, at: number): boolean {
  return getDb().query("UPDATE assistant_cards SET answer_json = ?, updated_at = ? WHERE id = ? AND status = 'answered'")
    .run(JSON.stringify(answer), at, id).changes > 0;
}

/**
 * Keeps a round of reply and answer under a card that no longer waits — answered by that reply, or
 * closed before it and replied to anyway. A round with an `id` already kept is replaced in place
 * (its answer came, or it ended without one), so rounds stay in the order the replies were sent;
 * any other is added after them, and only the newest `CARD_FOLLOWUP_ROUNDS_MAX` are kept. An
 * answered round (no `state`) is also the card's `followUp`. A card with no answer (a done report)
 * gets the rounds alone: no answer is made up for it. False for an open card or one that is gone.
 */
export function setCardFollowUp(id: string, followUp: CardFollowUp, at: number): boolean {
  return editCardRounds(id, at, (rounds) => {
    const i = followUp.id ? rounds.findIndex((r) => r.id === followUp.id) : -1;
    if (i >= 0) rounds[i] = followUp;
    else rounds.push(followUp);
    return { rounds, ...(followUp.state ? {} : { latest: followUp }) };
  });
}

/** Takes a round off a card (its words never reached the manager chat); false when there was none. */
export function dropCardFollowUpRound(id: string, roundId: string, at: number): boolean {
  return editCardRounds(id, at, (rounds) => {
    const left = rounds.filter((r) => r.id !== roundId);
    return left.length === rounds.length ? null : { rounds: left };
  });
}

/**
 * Rounds still `waiting` on any card: nothing follows them once the process that sent them is gone
 * (the tracker is in memory), so at start they are said to have had no answer back.
 */
export function settleOrphanWaitingRounds(at: number): number {
  const rows = getDb().query(
    "SELECT id FROM assistant_cards WHERE status != 'open' AND answer_json LIKE '%\"state\":\"waiting\"%'",
  ).all() as Array<{ id: string }>;
  let settled = 0;
  for (const { id } of rows) {
    const changed = editCardRounds(id, at, (rounds) => {
      if (!rounds.some((r) => r.state === "waiting")) return null;
      return { rounds: rounds.map((r) => (r.state === "waiting" ? { ...r, state: "unanswered" as const } : r)) };
    });
    if (changed) settled++;
  }
  return settled;
}

/**
 * The newest `CARD_FOLLOWUP_ROUNDS_MAX` rounds. A round still waiting is the last to go: its answer
 * is on its way, and dropped it would come back at the end, out of order, pushing out another.
 */
function capRounds(rounds: CardFollowUp[]): CardFollowUp[] {
  const out = [...rounds];
  while (out.length > CARD_FOLLOWUP_ROUNDS_MAX) {
    const settled = out.findIndex((r) => r.state !== "waiting");
    out.splice(settled >= 0 ? settled : 0, 1);
  }
  return out;
}

/**
 * Reads a card's rounds, lets `edit` change them, and writes them back in one transaction, so two
 * rounds landing together are both kept. `edit` returns null to change nothing.
 */
function editCardRounds(
  id: string, at: number,
  edit: (rounds: CardFollowUp[]) => { rounds: CardFollowUp[]; latest?: CardFollowUp } | null,
): boolean {
  const db = getDb();
  return db.transaction(() => {
    const row = db.query("SELECT answer_json FROM assistant_cards WHERE id = ? AND status != 'open'")
      .get(id) as { answer_json: string | null } | null;
    if (!row) return false;
    const raw = parse<{ followUp?: unknown; followUps?: unknown } | null>(row.answer_json, null);
    const out = edit(parseFollowUps(raw?.followUps, parseFollowUp(raw?.followUp)));
    if (!out) return false;
    const rounds = capRounds(out.rounds);
    const latest = out.latest ? ", '$.followUp', json(?)" : "";
    const args = [JSON.stringify(rounds), ...(out.latest ? [JSON.stringify(out.latest)] : []), at, id];
    return db.query(`UPDATE assistant_cards
      SET answer_json = json_set(COALESCE(answer_json, '{}'), '$.followUps', json(?)${latest}),
          updated_at = ?
      WHERE id = ? AND status != 'open'`).run(...args).changes > 0;
  })();
}

/** Answered cards whose forwarded words have not reached their manager chat yet, oldest first. */
export function listUndeliveredAnswerRows(): CardRow[] {
  return (getDb().query(`SELECT ${COLUMNS} FROM assistant_cards
    WHERE status = 'answered' AND json_extract(answer_json, '$.delivery') = 'pending' ORDER BY updated_at`).all() as Raw[]).map(toRow);
}

/** How long a card that no longer waits is kept. */
export const CARD_RETENTION_MS = 90 * 24 * 60 * 60_000;

/**
 * Deletes cards that stopped waiting before `before` and carry no news still to tell. Open cards
 * are kept whatever their age. Bounds the table that every Telegram reply is matched against.
 */
export function pruneOldCardRows(before: number): number {
  return getDb().query("DELETE FROM assistant_cards WHERE created_at < ? AND status <> 'open' AND wake <> 'pending'").run(before).changes;
}

export function setCardWake(id: string, wake: CardWake, at: number): boolean {
  return getDb().query("UPDATE assistant_cards SET wake = ?, updated_at = ? WHERE id = ?").run(wake, at, id).changes > 0;
}

export interface CardQuery {
  /** Only cards created before this time (ms), newest first. */
  before?: number;
  limit: number;
  projectKey?: string;
}

export function listCardRows(q: CardQuery): CardRow[] {
  const where: string[] = [];
  const args: Array<string | number> = [];
  if (q.before !== undefined) { where.push("created_at < ?"); args.push(q.before); }
  if (q.projectKey !== undefined) { where.push("project_key = ?"); args.push(q.projectKey); }
  const sql = `SELECT ${COLUMNS} FROM assistant_cards ${where.length ? `WHERE ${where.join(" AND ")}` : ""}
    ORDER BY created_at DESC, rowid DESC LIMIT ?`;
  return (getDb().query(sql).all(...args, q.limit) as Raw[]).map(toRow);
}

/** Every open card of the given kinds (all waiting kinds by default), oldest first. */
export function listOpenCardRows(kinds: readonly AssistantCardKind[] = WAITING_CARD_KINDS): CardRow[] {
  const marks = kinds.map(() => "?").join(", ");
  return (getDb().query(`SELECT ${COLUMNS} FROM assistant_cards WHERE status = 'open' AND kind IN (${marks}) ORDER BY created_at`)
    .all(...kinds) as Raw[]).map(toRow);
}

export function listWakePendingRows(): CardRow[] {
  return (getDb().query(`SELECT ${COLUMNS} FROM assistant_cards WHERE wake = 'pending' ORDER BY created_at`).all() as Raw[]).map(toRow);
}

/** Cards a manager chat filed or raised since `since`, of the given kinds. */
export function countSessionCardsSince(sessionIds: readonly string[], kinds: readonly AssistantCardKind[], since: number): number {
  if (sessionIds.length === 0 || kinds.length === 0) return 0;
  const ids = sessionIds.map(() => "?").join(", ");
  const ks = kinds.map(() => "?").join(", ");
  const row = getDb().query(`SELECT COUNT(*) AS n FROM assistant_cards WHERE session_id IN (${ids}) AND kind IN (${ks}) AND created_at >= ?`)
    .get(...sessionIds, ...kinds, since) as { n: number };
  return row.n;
}

/** An open urgent card of this manager chat with exactly this title, created since `since`. */
export function findOpenUrgentTitled(sessionId: string, title: string, since: number): CardRow | null {
  const row = getDb().query(`SELECT ${COLUMNS} FROM assistant_cards
    WHERE status = 'open' AND kind = 'urgent' AND session_id = ? AND title = ? AND created_at >= ?
    ORDER BY created_at DESC LIMIT 1`).get(sessionId, title, since) as Raw | null;
  return row ? toRow(row) : null;
}

/** This manager's open cards of `kind` with exactly this title and body, newest first. */
export function findOpenSessionCardsWithText(sessionId: string, kind: AssistantCardKind, title: string, body: string): CardRow[] {
  return (getDb().query(`SELECT ${COLUMNS} FROM assistant_cards
    WHERE status = 'open' AND kind = ? AND session_id = ? AND title = ? AND body = ?
    ORDER BY created_at DESC`).all(kind, sessionId, title, body) as Raw[]).map(toRow);
}

/** The open card mirroring `requestId` in a manager chat, if any. */
export function findOpenRequestCard(requestId: string): CardRow | null {
  const row = getDb().query(`SELECT ${COLUMNS} FROM assistant_cards
    WHERE status = 'open' AND kind IN ('approval', 'question') AND json_extract(payload_json, '$.requestId') = ?
    ORDER BY created_at DESC LIMIT 1`).get(requestId) as Raw | null;
  return row ? toRow(row) : null;
}

/**
 * The open approval or question card mirroring what one of a project's chats (not a manager: only
 * a mirror carries `payload.chat`) waits on, newest first; null when it waits on none.
 */
export function findOpenChatMirrorCard(sessionIds: readonly string[], projectKey: string): CardRow | null {
  if (sessionIds.length === 0) return null;
  const ids = sessionIds.map(() => "?").join(", ");
  const row = getDb().query(`SELECT ${COLUMNS} FROM assistant_cards
    WHERE status = 'open' AND kind IN ('approval', 'question') AND session_id IN (${ids}) AND project_key = ?
      AND json_extract(payload_json, '$.chat') IS NOT NULL
    ORDER BY created_at DESC LIMIT 1`).get(...sessionIds, projectKey) as Raw | null;
  return row ? toRow(row) : null;
}

/** Open cards of one kind whose payload field equals `value` (a budget's session, a held rules hash). */
export function findOpenCardsBy(kind: AssistantCardKind, field: string, value: string): CardRow[] {
  if (!/^[a-zA-Z]+$/.test(field)) throw new Error("bad field");
  return (getDb().query(`SELECT ${COLUMNS} FROM assistant_cards
    WHERE status = 'open' AND kind = ? AND json_extract(payload_json, '$.${field}') = ? ORDER BY created_at`)
    .all(kind, value) as Raw[]).map(toRow);
}

/**
 * Cards `sessionId` withdrew in turn `turnId`, or — when the turn is not known — since `since`:
 * what the per-turn withdrawal limit counts.
 */
export function countWithdrawnBy(sessionId: string, turnId: string | null, since: number): number {
  const row = turnId
    ? getDb().query(`SELECT COUNT(*) AS n FROM assistant_cards WHERE status = 'dismissed'
        AND json_extract(answer_json, '$.withdrawn.sessionId') = ? AND json_extract(answer_json, '$.withdrawn.turnId') = ?`).get(sessionId, turnId)
    : getDb().query(`SELECT COUNT(*) AS n FROM assistant_cards WHERE status = 'dismissed'
        AND json_extract(answer_json, '$.withdrawn.sessionId') = ? AND updated_at >= ?`).get(sessionId, since);
  return (row as { n: number }).n;
}

/** Open cards of the given kinds in a project, oldest first: what a manager may withdraw. */
export function listOpenProjectCards(projectKey: string, kinds: readonly AssistantCardKind[]): CardRow[] {
  if (kinds.length === 0) return [];
  const ks = kinds.map(() => "?").join(", ");
  return (getDb().query(`SELECT ${COLUMNS} FROM assistant_cards WHERE status = 'open' AND project_key = ? AND kind IN (${ks}) ORDER BY created_at`)
    .all(projectKey, ...kinds) as Raw[]).map(toRow);
}

/** Open cards a manager tied to one of these tasks (`payload.aboutTask`), oldest first. */
export function listOpenCardsForTasks(taskIds: readonly string[]): CardRow[] {
  if (taskIds.length === 0) return [];
  const ids = taskIds.map(() => "?").join(", ");
  return (getDb().query(`SELECT ${COLUMNS} FROM assistant_cards
    WHERE status = 'open' AND json_extract(payload_json, '$.aboutTask.taskId') IN (${ids}) ORDER BY created_at`)
    .all(...taskIds) as Raw[]).map(toRow);
}

/** Cards in any state whose id starts with `prefix` (hex digits and dashes only), newest first. */
export function listCardsWithIdPrefix(prefix: string, limit: number): CardRow[] {
  if (!/^[0-9a-f-]+$/.test(prefix)) return [];
  return (getDb().query(`SELECT ${COLUMNS} FROM assistant_cards WHERE id LIKE ? ORDER BY created_at DESC LIMIT ?`)
    .all(`${prefix}%`, limit) as Raw[]).map(toRow);
}

/**
 * Cards the user answered or dismissed themselves, the latest answer first. `resolved` is in: Allow
 * or Deny pressed on Telegram ends a tool card that way.
 */
export function listUserAnsweredCardRows(limit: number): CardRow[] {
  return (getDb().query(`SELECT ${COLUMNS} FROM assistant_cards
    WHERE status IN ('answered', 'dismissed', 'resolved') AND json_extract(answer_json, '$.by') = 'user'
    ORDER BY json_extract(answer_json, '$.at') DESC, rowid DESC LIMIT ?`).all(limit) as Raw[]).map(toRow);
}

/** Cards one chat filed after `after` (ms), oldest first: what it did once a card was answered. */
export function listSessionCardsAfter(sessionId: string, after: number, limit: number): CardRow[] {
  return (getDb().query(`SELECT ${COLUMNS} FROM assistant_cards WHERE session_id = ? AND created_at > ? ORDER BY created_at LIMIT ?`)
    .all(sessionId, after, limit) as Raw[]).map(toRow);
}

/** Open cards whose id starts with `prefix` (hex digits and dashes only; checked by the caller). */
export function listOpenCardsWithIdPrefix(prefix: string): CardRow[] {
  if (!/^[0-9a-f-]+$/.test(prefix)) return [];
  return (getDb().query(`SELECT ${COLUMNS} FROM assistant_cards WHERE status = 'open' AND id LIKE ? ORDER BY created_at LIMIT 5`)
    .all(`${prefix}%`) as Raw[]).map(toRow);
}
