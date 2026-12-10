/**
 * Chats of a manager that stopped where nothing will start them again, found from what the chat
 * itself says rather than from a task's transcript, and told through the handed-off work checker
 * (`child-check-runner.ts`: one unattended wake of the manager per project, its card fallback):
 *
 * - `turn_failed`: a turn of the chat ended `failed` (the provider threw, or PPM released its
 *   subprocess mid-turn). The chat sits idle after it, and the manager that handed it work would
 *   otherwise only find out by looking. Told at the next tick. A turn the user stopped, or one cut
 *   short by a rate limit or an overloaded provider, is not told.
 * - `memory_wait`: the chat has waited {@link MEMORY_WAIT_ALERT_MS} for free memory. PPM put it
 *   there and wakes it, so a wait that lasts is PPM's to say: what the chat waits to run, how much it
 *   asked for and how much is free. Told to the manager (when the chat is one of its) and, as one
 *   news line, to the PPM Assistant, whatever chat waits.
 * - `wake_unanswered`: PPM woke the chat, or a background task it started ended, and no turn has
 *   answered (`child-wake-debts.ts`).
 *
 * A manager hears of a chat only when it handed that chat work: it opened the chat (directly or
 * through its children), or the chat works on an open task of the project. A chat the user opened
 * themself is not the manager's to nudge, and the manager's own failures are `manager-signals.ts`'s.
 *
 * Duplicates: a chat's failures form an episode that ends with a turn that ends normally or that
 * someone stopped; an episode is told at most {@link MAX_FAILED_ALERTS_PER_EPISODE} times, each time
 * for a new failure (the first, and one more if the chat fails again after the manager nudged it).
 * Until someone writes to the chat after a failure was told, the checker does not also call it
 * "went idle" (`covers`); once someone has, a stall of the turn that follows is the checker's again.
 * A memory wait — or several asked one after another, at most {@link MEMORY_WAIT_CHAIN_GAP_MS}
 * apart — is told once when it reaches {@link MEMORY_WAIT_ALERT_MS}, and once more at
 * {@link MEMORY_WAIT_REPEAT_MS} only if the chat asked for a new wait in between. Everything is kept
 * in memory: a restart forgets it, and restart news already names the chats a restart cut off.
 *
 * The lifecycle listeners only record; the work happens in `collect`, on the checker's tick.
 */
import type { ChatLifecycleEvents } from "../../chat-control/chat-lifecycle.ts";
import { isTransientStop } from "../../assistant-cards/manager-signals.ts";
import type { MemoryWait } from "../../memory-guard/memory-waits.ts";
import { describeTurnStop } from "../../../shared/turn-stop.ts";
import { cleanedDetail, type Finding } from "./child-check-findings.ts";
import { createWakeDebts } from "./child-wake-debts.ts";

export { WAKE_ANSWER_MS } from "./child-wake-debts.ts";

/** How long a memory wait goes untold. The thresholds are proposals, not yet tuned on real data. */
export const MEMORY_WAIT_ALERT_MS = 30 * 60_000;
/** When a chain of memory waits is told a second time. */
export const MEMORY_WAIT_REPEAT_MS = 2 * MEMORY_WAIT_ALERT_MS;
/** A new memory_wait asked within this long of the previous one carries the same wait on. */
export const MEMORY_WAIT_CHAIN_GAP_MS = 10 * 60_000;
/** Failed turns told per chat between two turns that end normally. */
export const MAX_FAILED_ALERTS_PER_EPISODE = 2;
const MAX_TRACKED = 500;

/** A chat as the alerts see it; `target` answers null for a PPM Assistant session or an unknown chat. */
export interface ChatTarget {
  projectKey: string;
  projectName: string;
  /** Its manager hears of it: the project has a manager chat, and that manager handed this chat work. */
  managed: boolean;
  /** The open task the chat works on, named in the line; null when none. */
  task: Finding["task"];
  chatTitle: string | null;
}

/** One line for the PPM Assistant about a memory wait. */
export interface MemoryWaitNews {
  key: string;
  sessionId: string;
  projectName: string;
  text: string;
  at: number;
}

export interface ChatAlertsDeps {
  now(): number;
  target(sessionId: string): ChatTarget | null;
  /** The id a session goes by now (a provider may migrate it). */
  resolve(sessionId: string): string;
  /** Whether a turn runs or a card is on screen in the chat now; never when left out. */
  busy?(sessionId: string): boolean;
}

interface FailedEpisode {
  pending: { at: number; reason: string } | null;
  told: number;
  /** Told, and nobody has written to the chat since: its idleness is that failure's. */
  quiet: boolean;
}
interface MemoryChain {
  since: number; chainStart: number; lastSeenAt: number;
  /** The wait the first telling was about: the second needs a new one. */
  firstToldSince: number | null;
  managerLevel: number; assistantLevel: number; dueLevel: number;
}

const minutes = (ms: number): number => Math.max(1, Math.round(ms / 60_000));
const gb = (mb: number): string => (mb / 1024).toFixed(1);

/** "waiting for free memory for 35 min: needs 12 GB free, 7.5 GB free now; its note: '…'". */
export function memoryWaitText(w: Pick<MemoryWait, "freeGB" | "note">, waitedMs: number, freeMB: number | null): string {
  const free = freeMB === null ? "free memory unknown" : `${gb(freeMB)} GB free now`;
  const note = w.note?.trim() ? `; its note: '${cleanedDetail(w.note)}'` : "";
  return `waiting for free memory (memory_wait) for ${minutes(waitedMs)} min: needs ${w.freeGB} GB free, ${free}${note}`;
}

function bounded<K, V>(map: Map<K, V>): void {
  while (map.size > MAX_TRACKED) map.delete(map.keys().next().value as K);
}

export function createChatAlerts(deps: ChatAlertsDeps) {
  const episodes = new Map<string, FailedEpisode>();
  const chains = new Map<string, MemoryChain>();
  const wakes = createWakeDebts({ now: deps.now, resolve: deps.resolve, busy: (id) => deps.busy?.(id) ?? false });

  function turnEnded(p: ChatLifecycleEvents["turn_ended"]): void {
    wakes.turnEnded(p);
    if (p.turnStillRunning) return;
    const ends = p.outcome === "done" || !!p.cancelledBy;
    if (ends && episodes.size === 0) return;
    const id = deps.resolve(p.sessionId);
    if (ends) { episodes.delete(id); return; }
    if (p.outcome !== "failed" || isTransientStop(p)) return;
    const ep = episodes.get(id) ?? { pending: null, told: 0, quiet: false };
    if (ep.told >= MAX_FAILED_ALERTS_PER_EPISODE) return;
    const why = p.stop ? describeTurnStop(p.stop).title : "an error";
    ep.pending = { at: deps.now(), reason: cleanedDetail([why, p.error].filter(Boolean).join(": ")) };
    episodes.set(id, ep);
    bounded(episodes);
  }

  /** Someone wrote to the chat: a failure not told yet is theirs to see now, and what follows is new. */
  function userMessage(sessionId: string): void {
    if (episodes.size === 0) return;
    const ep = episodes.get(deps.resolve(sessionId));
    if (ep) { ep.pending = null; ep.quiet = false; }
  }

  function chainOf(w: MemoryWait, now: number): MemoryChain {
    const old = chains.get(w.sessionId);
    if (old && old.since === w.since) { old.lastSeenAt = now; return old; }
    const carried = old && w.since - old.lastSeenAt <= MEMORY_WAIT_CHAIN_GAP_MS;
    const chain: MemoryChain = carried
      ? { ...old!, since: w.since, lastSeenAt: now }
      : { since: w.since, chainStart: w.since, lastSeenAt: now, firstToldSince: null, managerLevel: 0, assistantLevel: 0, dueLevel: 0 };
    chains.set(w.sessionId, chain);
    bounded(chains);
    return chain;
  }

  /**
   * What is due now: findings for managers (failed turns, long memory waits of their chats) and news
   * lines for the Assistant. `freeMB` is read only when a memory wait is due.
   */
  async function collect(waits: readonly MemoryWait[], freeMB: () => Promise<number | null>): Promise<{ findings: Finding[]; news: MemoryWaitNews[] }> {
    const now = deps.now();
    const findings: Finding[] = [];
    const news: MemoryWaitNews[] = [];
    for (const [id, ep] of episodes) {
      if (!ep.pending) continue;
      const t = deps.target(id);
      if (!t?.managed) { ep.pending = null; continue; }
      findings.push({
        task: t.task, projectKey: t.projectKey, sessionId: id, chatTitle: t.chatTitle,
        state: "turn_failed", reason: ep.pending.reason, since: ep.pending.at, quoted: [],
      });
    }
    for (const w of wakes.due()) {
      const t = deps.target(w.sessionId);
      if (!t?.managed) { wakes.drop(w.sessionId); continue; }
      findings.push({ task: t.task, projectKey: t.projectKey, sessionId: w.sessionId, chatTitle: t.chatTitle, state: "wake_unanswered", reason: w.reason, since: w.since, quoted: [] });
    }
    let free: number | null | undefined;
    const waiting = new Set<string>();
    for (const w of waits) {
      const id = deps.resolve(w.sessionId);
      waiting.add(id);
      const chain = chainOf({ ...w, sessionId: id }, now);
      const waited = now - chain.chainStart;
      const again = chain.firstToldSince !== null && chain.since !== chain.firstToldSince;
      chain.dueLevel = waited >= MEMORY_WAIT_REPEAT_MS && again ? 2 : waited >= MEMORY_WAIT_ALERT_MS ? 1 : 0;
      if (chain.dueLevel <= Math.min(chain.managerLevel, chain.assistantLevel)) continue;
      const t = deps.target(id);
      if (!t) { chain.managerLevel = chain.assistantLevel = chain.dueLevel; continue; }
      if (free === undefined) free = await freeMB().catch(() => null);
      if (chain.firstToldSince === null) chain.firstToldSince = chain.since;
      const text = memoryWaitText(w, waited, free);
      if (chain.dueLevel > chain.assistantLevel) {
        const chat = t.chatTitle ? `"${cleanedDetail(t.chatTitle, 100)}" (${id})` : id;
        news.push({ key: `memwait:${id}:${chain.since}:${chain.dueLevel}`, sessionId: id, projectName: t.projectName, text: `Chat ${chat}: ${text}`, at: now });
        chain.assistantLevel = chain.dueLevel;
      }
      if (!t.managed) chain.managerLevel = chain.dueLevel;
      else if (chain.dueLevel > chain.managerLevel) {
        findings.push({ task: t.task, projectKey: t.projectKey, sessionId: id, chatTitle: t.chatTitle, state: "memory_wait", reason: text, since: chain.chainStart, quoted: [] });
      }
    }
    for (const [id, chain] of chains) if (!waiting.has(id) && now - chain.lastSeenAt > MEMORY_WAIT_CHAIN_GAP_MS) chains.delete(id);
    return { findings, news };
  }

  /** The manager was told (or a card went out instead): the finding is not told again. */
  function told(f: Finding): void {
    if (f.state === "turn_failed") {
      const ep = episodes.get(f.sessionId);
      if (ep) { ep.pending = null; ep.told++; ep.quiet = true; }
    } else if (f.state === "wake_unanswered") {
      wakes.told(f.sessionId);
    } else if (f.state === "memory_wait") {
      const chain = chains.get(f.sessionId);
      if (chain) chain.managerLevel = Math.max(chain.managerLevel, chain.dueLevel);
    }
  }

  /** A failure or an unanswered wake of this chat was told and is still why it is idle: its idleness is not news. */
  const covers = (sessionId: string): boolean => (episodes.get(sessionId)?.quiet ?? false) || wakes.covers(sessionId);

  /** The provider renamed the chat: its failures, memory waits and wakes follow the new id. */
  function migrated(oldId: string, newId: string): void {
    wakes.migrated(oldId, newId);
    for (const map of [episodes, chains] as Array<Map<string, unknown>>) {
      const v = map.get(oldId);
      if (v !== undefined) { map.delete(oldId); map.set(newId, v); }
    }
  }

  return { turnEnded, userMessage, collect, told, covers, migrated, woken: wakes.woken, cardShown: wakes.cardShown };
}

export type ChatAlerts = ReturnType<typeof createChatAlerts>;
