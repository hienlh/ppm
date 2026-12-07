/**
 * Sends a session schedule's pending fire into its chat, as a turn of its own, once that chat is
 * idle: no turn running, no card on screen or waiting behind it. A busy chat is waited out on the
 * chat's own events (`turn_ended`, `approval_resolved`), never polled. One schedule turn per chat
 * at a time; several schedules pending for one chat go one turn after another.
 *
 * A fire counts as run only from the turn its own message opened, and a message in flight is
 * checked against the chat's live state now and then, so a turn end PPM never heard or a queued
 * message Stop took down cannot hold a chat's schedules forever.
 *
 * Stop holds the chat's pending schedules: a turn stopped on request means "not now", so a
 * scheduled message that went down with it (or was waiting behind it) is not sent again into the
 * chat the user just quieted. It stays pending and goes once a later turn in that chat ends, or a
 * fire of one of its schedules comes due (its cron time, Run now), whichever is first. The hold is
 * in memory only: a restart of PPM releases it, and the fire, stored as pending, goes then.
 *
 * A scheduled turn is an ordinary turn in the chat's own permission mode: its approvals are shown
 * and wait for the user. What happens when a schedule cannot go out (held up, failed, the chat
 * gone) is `session-schedule-setbacks.ts`; no chat is ever created.
 */
import type { ChatControl } from "../chat-control/chat-control.ts";
import type { ChatLifecycleEvents } from "../chat-control/chat-lifecycle.ts";
import { createLogger } from "../logger.ts";
import { getSchedule, retargetSessionSchedules } from "../scheduler-db.service.ts";
import {
  deliverable, isTransientDeliveryError, type Flight, type NoticeChat, type SessionScheduleDispatchEnv,
} from "./session-schedule-dispatch-types.ts";
import { watchFlight } from "./session-schedule-flight-watch.ts";
import { scheduleRunReference } from "./session-schedule-run-reference.ts";
import {
  recordOneShotDelivered, recordRunEnded, recordRunStarted, recordRunTurn, restoreRecurringFire, turnFailed,
} from "./session-schedule-run-records.ts";
import { SessionScheduleSetbacks } from "./session-schedule-setbacks.ts";
import { SessionScheduleWaitingList } from "./session-schedule-waiting-list.ts";
import { broadcastSchedulesChanged } from "./session-schedules-changed.ts";

export type { ScheduleNotice, SessionScheduleDispatchEnv } from "./session-schedule-dispatch-types.ts";

const log = createLogger("scheduler");

export class SessionScheduleDispatcher {
  private readonly waiting = new SessionScheduleWaitingList();
  private readonly flights = new Map<string, Flight>();
  private readonly retries = new Map<string, ReturnType<typeof setTimeout>>();
  /** Chats whose pending schedules wait after a Stop (see the file comment), by canonical id. */
  private readonly held = new Set<string>();
  private readonly setbacks: SessionScheduleSetbacks;
  private stops: Array<() => void> = [];

  constructor(private readonly env: SessionScheduleDispatchEnv) {
    this.setbacks = new SessionScheduleSetbacks(env, this.waiting, (sessionId) => {
      this.pump(sessionId).catch((e) => log.warn(`session=${sessionId} schedule retry failed: ${(e as Error).message}`));
    });
  }

  get running(): boolean { return this.stops.length > 0; }

  start(): void {
    if (this.running) return;
    const { lifecycle } = this.env;
    this.stops = [
      lifecycle.on("turn_ended", (p) => this.onTurnEnded(p)),
      lifecycle.on("approval_resolved", (p) => this.wake(p.sessionId)),
      lifecycle.on("stream", (p) => this.onStream(p)),
      lifecycle.on("migrated", (p) => this.onMigrated(p.oldSessionId, p.newSessionId)),
    ];
  }

  stop(): void {
    for (const stop of this.stops) stop();
    this.stops = [];
    for (const timer of this.retries.values()) clearTimeout(timer);
    this.retries.clear();
    this.setbacks.clear();
    this.waiting.clear();
    this.held.clear();
    for (const flight of this.flights.values()) if (flight.check) clearTimeout(flight.check);
    this.flights.clear();
  }

  /** The scheduler says this schedule has a fire waiting to be delivered. */
  due(scheduleId: number): Promise<void> {
    const schedule = getSchedule(scheduleId);
    if (!this.running || !deliverable(schedule)) return Promise.resolve();
    const sessionId = this.env.canonical(schedule.target_session_id!);
    // A chat renamed while PPM was not listening: the schedules follow it now.
    if (sessionId !== schedule.target_session_id && retargetSessionSchedules(schedule.target_session_id!, sessionId) > 0) {
      broadcastSchedulesChanged();
    }
    this.waiting.add(sessionId, scheduleId);
    // A fire coming due (or Run now) is the user's timer speaking again: it ends a Stop's hold.
    this.release(sessionId);
    return this.pump(sessionId);
  }

  /** This schedule's pending fire waits because the user stopped a turn in its chat. */
  isHeld(scheduleId: number): boolean {
    const schedule = getSchedule(scheduleId);
    if (!schedule?.target_session_id || !schedule.pending_since) return false;
    return this.held.has(this.env.canonical(schedule.target_session_id));
  }

  /** When this schedule's chat is tried again after a failed send or turn (epoch ms), or null. */
  retryAt(scheduleId: number): number | null {
    const schedule = getSchedule(scheduleId);
    if (!schedule?.target_session_id) return null;
    return this.setbacks.retryAt(this.env.canonical(schedule.target_session_id));
  }

  /** Sends the oldest pending schedule of this chat, if the chat is idle and nothing is in flight. */
  async pump(asked: string): Promise<void> {
    const sessionId = this.env.canonical(asked);
    if (!this.running || this.flights.has(sessionId)) return;
    // Stopped by the user: what is pending waits for a later turn's end or the next fire.
    if (this.held.has(sessionId)) return;
    // A send into this chat failed a moment ago: its backoff pumps it again, and every schedule
    // that comes due meanwhile waits in the list for that.
    if (this.setbacks.isBackingOff(sessionId)) return;
    const schedule = this.waiting.next(sessionId);
    if (!schedule) return;
    const resolved = this.env.target(sessionId);
    if (!resolved.ok) return this.setbacks.pauseAll(sessionId, resolved.reason);
    const { target } = resolved;
    const control = this.env.control();
    // The chat layer loads after the scheduler hands over pending fires: look again shortly.
    if (!control) return this.retryLater(sessionId);
    const chat: NoticeChat = { sessionId: target.sessionId, projectName: target.projectName, providerId: target.providerId };
    const live = control.liveState(sessionId);
    if (live && (live.card || live.queuedCards > 0)) return this.setbacks.heldUp(schedule, chat);
    if (live?.running) {
      // Its turn's end brings this back; a wait would hold that end off until the wait ran out.
      this.env.interruptWaits?.(sessionId);
      return;
    }

    const flight: Flight = { schedule, chat, clientMessageId: this.env.newClientMessageId(), phase: "sending", runId: null, idleChecks: 0 };
    this.flights.set(sessionId, flight);
    let result: Awaited<ReturnType<ChatControl["sendUserMessage"]>>;
    try {
      result = await control.sendUserMessage(sessionId, this.env.promptText(schedule.prompt), {
        origin: "schedule", projectName: target.projectName, providerId: target.providerId,
        clientMessageId: flight.clientMessageId, scheduleRun: scheduleRunReference(schedule, this.env.now()),
      });
    } catch (e) {
      result = { ok: false, error: (e as Error)?.message ?? String(e) };
    }
    const current = this.keyOf(flight) ?? sessionId;
    if (this.flights.get(current) !== flight) return; // stopped meanwhile
    if (!result.ok) {
      this.flights.delete(current);
      if (isTransientDeliveryError(result.error)) return this.retryLater(current);
      // Whether the chat is gone for good is the target's to say: deleted, its conversation gone
      // from disk, no longer a chat a schedule may reach. Any other refusal (the session would not
      // resume, the message could not be pushed) may pass, so it is tried again before pausing.
      const now = this.env.target(current);
      if (!now.ok) return this.setbacks.pauseAll(current, now.reason);
      // The chat's other pending schedules wait out the same backoff rather than fail into it too.
      return this.setbacks.failed(current, schedule, chat, `PPM could not send it into its chat: ${result.error}.`, false);
    }
    const early = flight.earlyEnd;
    flight.earlyEnd = undefined;
    if (result.delivered === undefined || result.delivered === "started") {
      this.begin(current, flight);
      if (early) this.end(current, flight, early);
      return;
    }
    // Queued behind a turn that began after the quiet check. Only the turn the provider names as
    // this message's own is its run: a turn ending says nothing, since Stop may have taken the
    // queued message down with the turn it waited behind.
    if (flight.opened) return this.begin(current, flight);
    // What streamed while it went in belonged to the turn it now waits behind.
    flight.worked = undefined;
    flight.phase = "queued";
    this.watch(flight, early ? this.env.queuedCheckMs : this.env.flightCheckMs);
  }

  private onTurnEnded(p: ChatLifecycleEvents["turn_ended"]): void {
    // A builtin command answered mid-turn: the running turn, a scheduled one included, goes on.
    // Whether the chat is free is still judged from its live state when the next fire is pumped.
    if (p.turnStillRunning) return;
    const sessionId = this.env.canonical(p.sessionId);
    // A turn stopped on request holds what is pending for this chat (a message queued behind that
    // turn included: it is still in the waiting list until its own turn opens); any other end
    // releases it, since the chat has moved on since the Stop.
    if (p.cancelledBy) {
      if (this.waiting.has(sessionId) && !this.held.has(sessionId)) {
        this.held.add(sessionId);
        // The footer chip and Settings say a held schedule is held, so they read again.
        broadcastSchedulesChanged();
        log.info(`session=${sessionId} turn stopped by ${p.cancelledBy}: its pending schedules wait for a later turn or their next fire`);
      }
    } else {
      this.release(sessionId);
    }
    const flight = this.flights.get(sessionId);
    if (!flight) return this.wake(sessionId);
    if (flight.phase === "sending") flight.earlyEnd = p;
    // The turn this message waited behind is over: its own should open now, and is looked for.
    else if (flight.phase === "queued") this.watch(flight, this.env.queuedCheckMs);
    else this.end(sessionId, flight, p);
  }

  /**
   * The provider names the turn a message opened (`turn_started`), which may come before any end;
   * and a scheduled turn's text or tool calls mark it as having done something.
   */
  private onStream(p: ChatLifecycleEvents["stream"]): void {
    if (this.flights.size === 0) return;
    const ev = p.event as { type?: unknown; clientMessageId?: unknown; turnId?: unknown; content?: unknown } | null;
    if (showsWork(ev)) {
      // Looked up by the id the event carries, not resolved: this runs for every streamed chunk.
      const flight = this.flights.get(p.sessionId);
      if (flight && (flight.phase !== "queued" || flight.opened)) flight.worked = true;
      return;
    }
    if (ev?.type !== "turn_started" || typeof ev.clientMessageId !== "string") return;
    const sessionId = this.env.canonical(p.sessionId);
    const flight = this.flights.get(sessionId);
    if (!flight || flight.clientMessageId !== ev.clientMessageId) return;
    flight.opened = true;
    if (typeof ev.turnId === "string" && !flight.turnId) {
      flight.turnId = ev.turnId;
      // The run may already be recorded: a message the chat took at once starts before its turn is named.
      if (flight.runId !== null) this.noteRunTurn(flight.runId, ev.turnId);
    }
    if (flight.phase === "queued") this.begin(sessionId, flight);
  }

  /** Look at the flight's chat again after `ms` (`session-schedule-flight-watch.ts`). */
  private watch(flight: Flight, ms: number): void {
    watchFlight(flight, ms, {
      keyOf: (f) => this.keyOf(f),
      control: () => this.env.control(),
      flightCheckMs: this.env.flightCheckMs,
      endedUnheard: (sessionId, f) => {
        log.warn(`session=${sessionId} schedule ${f.schedule.id}: its turn ended unheard; the run is closed`);
        this.end(sessionId, f, {
          sessionId, outcome: "stopped", error: "PPM did not hear how this turn ended.", projectName: "", providerId: "",
        }, true);
      },
      lost: (sessionId, f) => {
        this.flights.delete(sessionId);
        log.info(`session=${sessionId} schedule ${f.schedule.id}: its queued message was dropped before its turn opened; it stays pending`);
        this.wakeSoon(sessionId);
      },
    });
  }

  private noteRunTurn(runId: number, turnId: string): void {
    try {
      recordRunTurn(runId, turnId);
      broadcastSchedulesChanged();
    } catch (e) {
      log.warn(`could not record the turn of run ${runId}: ${(e as Error).message}`);
    }
  }

  private begin(sessionId: string, flight: Flight): void {
    flight.phase = "started";
    this.watch(flight, this.env.flightCheckMs);
    this.waiting.drop(sessionId, flight.schedule.id);
    this.setbacks.turnOpened(flight.schedule.id);
    try {
      // Read again: the schedule may have been edited or deleted while its message went in.
      const schedule = getSchedule(flight.schedule.id);
      if (schedule) flight.runId = recordRunStarted(schedule, sessionId, this.env.now(), flight.turnId);
    } catch (e) {
      log.warn(`could not record the run of schedule ${flight.schedule.id}: ${(e as Error).message}`);
    }
    broadcastSchedulesChanged();
  }

  /**
   * The schedule's turn is over. A one-shot goes only when that turn did not fail. A failed turn
   * that did nothing visible (no text, no tool call) is tried again, its fire pending; one that
   * failed after it had started working is not, since its tools may already have acted
   * (`failedPartway`). `unheard`: PPM closed the turn itself, having found the chat idle with no end
   * heard; the turn did open, so a one-shot counts as delivered.
   */
  private end(sessionId: string, flight: Flight, p: ChatLifecycleEvents["turn_ended"], unheard = false): void {
    if (flight.check) clearTimeout(flight.check);
    this.flights.delete(sessionId);
    if (flight.runId !== null) {
      try { recordRunEnded(flight.runId, p); } catch (e) {
        log.warn(`could not record the end of schedule ${flight.schedule.id}'s run: ${(e as Error).message}`);
      }
    }
    const schedule = getSchedule(flight.schedule.id);
    if (schedule && !unheard && turnFailed(p)) {
      const why = String(p.error ?? p.stop?.message.split("\n")[0] ?? `the turn ${p.outcome}`).replace(/\.$/, "");
      try {
        if (flight.worked || p.finalText?.trim()) {
          this.setbacks.failedPartway(sessionId, schedule, flight.chat, why);
        } else {
          if (schedule.recurring) restoreRecurringFire(schedule, flight.schedule.pending_since ?? new Date(this.env.now()).toISOString());
          this.setbacks.failed(sessionId, getSchedule(schedule.id) ?? schedule, flight.chat, `Its turn failed: ${why}.`, true);
        }
      } catch (e) {
        log.warn(`could not record how schedule ${schedule.id}'s failed turn is handled: ${(e as Error).message}`);
      }
    } else {
      if (schedule && !schedule.recurring) {
        try { recordOneShotDelivered(schedule, sessionId); } catch (e) {
          log.warn(`could not remove one-shot schedule ${schedule.id}: ${(e as Error).message}`);
        }
      }
      // Counted only once the turn is over: a turn that fails before doing anything is retried.
      this.setbacks.succeeded(sessionId);
      broadcastSchedulesChanged();
    }
    this.wakeSoon(sessionId);
  }

  /** A chat event that may have freed the chat: look again once the event has played out. */
  private wake(asked: string): void {
    const sessionId = this.env.canonical(asked);
    if (this.waiting.has(sessionId)) this.wakeSoon(sessionId);
  }

  /** Ends a Stop's hold on this chat, telling open schedule lists when there was one. */
  private release(sessionId: string): void {
    if (this.held.delete(sessionId)) broadcastSchedulesChanged();
  }

  private wakeSoon(sessionId: string): void {
    if (!this.waiting.has(sessionId)) return;
    setTimeout(() => { this.pump(sessionId).catch((e) => log.warn(`session=${sessionId} schedule delivery failed: ${(e as Error).message}`)); }, 0);
  }

  /** Busy with nothing announced to wake on (a message on its way in): one look later. */
  private retryLater(sessionId: string): void {
    if (this.retries.has(sessionId)) return;
    const timer = setTimeout(() => { this.retries.delete(sessionId); this.wakeSoon(sessionId); }, this.env.retryDelayMs);
    (timer as { unref?: () => void }).unref?.();
    this.retries.set(sessionId, timer);
  }

  private keyOf(flight: Flight): string | null {
    for (const [key, f] of this.flights) if (f === flight) return key;
    return null;
  }

  private onMigrated(oldId: string, newId: string): void {
    this.waiting.rename(oldId, newId);
    this.setbacks.rename(oldId, newId);
    if (this.held.delete(oldId)) this.held.add(newId);
    for (const map of [this.flights, this.retries] as Array<Map<string, unknown>>) {
      if (!map.has(oldId)) continue;
      map.set(newId, map.get(oldId));
      map.delete(oldId);
    }
  }
}

/** An event that shows the turn doing something: a piece of its answer, or a tool call. */
function showsWork(ev: { type?: unknown; content?: unknown } | null): boolean {
  if (ev?.type === "tool_use") return true;
  return ev?.type === "text" && typeof ev.content === "string" && ev.content.trim() !== "";
}
