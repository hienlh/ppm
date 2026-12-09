/**
 * Reads the bot's updates, and confirms each to Telegram only once it was handed on.
 *
 * Telegram forgets an update as soon as a poll asks past it. So the poll's offset never passes
 * an update still waiting (in a debounce, behind a slow message of the same chat); while one
 * waits, Telegram keeps returning it, and the poll — which then has nothing new — sleeps briefly
 * instead of spinning. The offset is saved after each change, so a restart neither runs a message
 * twice nor loses one that had not reached the Assistant. Updates handed on past a waiting one
 * are saved too (`BridgeStateStore.markHandled`): the offset cannot pass them yet, so Telegram
 * returns them after a restart, and they are skipped then.
 *
 * Only one process may read a bot (`lease`). Telegram gives an unconfirmed update to every
 * reader, so two PPMs reading one bot — on 09/12/2026, two servers started side by side after a
 * reboot — each ran every message, and the user got two different answers. A poller without the
 * lease does not poll; it asks again every few seconds and takes over when the holder exits.
 */
import type { TelegramBotClient } from "../telegram/telegram-bot-client.ts";
import type { TelegramUpdate } from "../telegram/telegram-types.ts";
import { messageKeyOf, type BridgeStateStore } from "./assistant-telegram-state.ts";
import { createLogger } from "../logger.ts";

const log = createLogger("assistant-telegram");

/** While an update waits it is not confirmed, so Telegram keeps returning it at once. */
const WAIT_FOR_DELIVERY_MS = 250;
/** After a failed poll Telegram named no wait for: a conflict, and anything else. */
const CONFLICT_RETRY_MS = 5000;
const RETRY_MS = 3000;
/** How often a poller without the lease asks for it again. */
export const LEASE_RETRY_MS = 5000;
/** The longest `retry_after` honoured. The client itself waits out one of up to 30 s. */
const MAX_RETRY_AFTER_MS = 300_000;

/** Waits `ms`, or until `signal` aborts, so `stop()` never sits out a back-off. */
function pause(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    if (signal.aborted) return resolve();
    const done = () => {
      clearTimeout(timer);
      signal.removeEventListener("abort", done);
      resolve();
    };
    const timer = setTimeout(done, ms);
    signal.addEventListener("abort", done, { once: true });
  });
}

/** How long to wait before polling again after Telegram refused or could not be reached. */
export function pollRetryDelayMs(errorCode: number | null, retryAfterS?: number): number {
  if (retryAfterS !== undefined && retryAfterS > 0) return Math.min(retryAfterS * 1000, MAX_RETRY_AFTER_MS);
  return errorCode === 409 ? CONFLICT_RETRY_MS : RETRY_MS;
}

/** The right to read a bot, held by one process at a time (`telegramReadLease`). */
export interface PollLease {
  /** Takes the lease, or finds it already taken by this poller. False while another holds it. */
  hold(): boolean;
  release(): void;
  /** Who holds it, for the message, when known. */
  holder(): number | null;
}

export class AssistantTelegramPoller {
  private readonly seen = new Set<number>();
  private readonly undelivered = new Set<number>();
  /** The message each waiting update carries, remembered once it is handed on. */
  private readonly messageKeys = new Map<number, string | null>();
  private nextOffset: number;
  private readonly abort = new AbortController();
  private loop: Promise<void> | null = null;
  /** Why the bot could not be read, for Settings; null while it is. */
  lastError: string | null = null;

  constructor(
    private readonly client: TelegramBotClient,
    private readonly state: BridgeStateStore,
    private readonly dispatch: (update: TelegramUpdate) => void,
    /** Every wait between polls; a test passes its own. Resolves early once `signal` aborts. */
    private readonly sleep: (ms: number, signal: AbortSignal) => Promise<void> = pause,
    private readonly lease: PollLease | null = null,
  ) {
    this.nextOffset = state.offset;
  }

  start(timeoutS: number): void {
    this.loop ??= this.poll(timeoutS);
  }

  async stop(): Promise<void> {
    this.abort.abort();
    await this.loop?.catch(() => {});
    this.lease?.release();
  }

  /** The update reached the Assistant or was answered: it may be confirmed. */
  delivered(updateId: number): void {
    // A stopped poller's state is stale: the bridge that replaced it reads and writes the same row,
    // and a late hand-off here would put this one's old offset back over it.
    if (this.abort.signal.aborted) return;
    if (this.undelivered.delete(updateId)) {
      this.state.markHandled(updateId, this.messageKeys.get(updateId) ?? null);
      this.messageKeys.delete(updateId);
    }
    this.advance();
  }

  private advance(): void {
    const waiting = this.undelivered.size ? Math.min(...this.undelivered) : null;
    const maxSeen = this.seen.size ? Math.max(...this.seen) : this.nextOffset - 1;
    const next = waiting ?? Math.max(this.nextOffset, maxSeen + 1);
    if (next !== this.nextOffset) {
      this.nextOffset = next;
      this.state.setOffset(next);
    }
    for (const id of this.seen) if (id < next - 1) this.seen.delete(id);
  }

  private async poll(timeoutS: number): Promise<void> {
    const signal = this.abort.signal;
    let conflictLogged = false;
    let leaseLogged = false;
    while (!signal.aborted) {
      if (this.lease && !this.lease.hold()) {
        const by = this.lease.holder();
        this.lastError = "Another PPM on this machine is reading this bot's messages.";
        if (!leaseLogged) log.warn(`Not reading Telegram: another PPM${by ? ` (PID ${by})` : ""} reads this bot; asking again every ${LEASE_RETRY_MS / 1000} s`);
        leaseLogged = true;
        await this.sleep(LEASE_RETRY_MS, signal);
        continue;
      }
      if (leaseLogged) { log.info("Took over reading Telegram"); leaseLogged = false; }
      const res = await this.client.getUpdates(this.nextOffset, this.undelivered.size ? 0 : timeoutS, signal);
      if (signal.aborted) return;
      if (!res.ok) {
        // 409: a webhook on this bot, or another program reading it.
        this.lastError = res.errorCode === 409 ? "Another program is reading this bot's messages." : res.description;
        if (res.errorCode === 401 || res.errorCode === 404) {
          log.error(`Telegram refused the bot token (${res.errorCode}); stopped reading`);
          return;
        }
        if (res.errorCode !== 409 || !conflictLogged) log.warn(`Telegram getUpdates failed: ${res.errorCode ?? "network"} ${res.description}`);
        conflictLogged ||= res.errorCode === 409;
        await this.sleep(pollRetryDelayMs(res.errorCode, res.retryAfter), signal);
        continue;
      }
      this.lastError = null;
      let fresh = 0;
      for (const update of res.result) {
        if (update.update_id < this.nextOffset || this.seen.has(update.update_id)) continue;
        this.seen.add(update.update_id);
        // Handed on before a restart (or under another update id): confirmed, never run again.
        if (this.state.wasHandled(update)) continue;
        fresh++;
        this.undelivered.add(update.update_id);
        this.messageKeys.set(update.update_id, messageKeyOf(update));
        this.dispatch(update);
      }
      this.advance();
      if (fresh === 0 && this.undelivered.size) await this.sleep(WAIT_FOR_DELIVERY_MS, signal);
    }
  }
}
