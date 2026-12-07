/**
 * Next-message suggestions for every provider. Listens to `chatLifecycle` (every provider's events,
 * normalised), keeps the last exchanges of each chat, and when a turn the person typed ends cleanly
 * asks a cheap model (one-shot, `completeOnce`) what they will type next. The answer goes to the
 * chat's browsers (`publish`) and to in-server listeners (Telegram), and is withdrawn the moment
 * anything newer happens in the chat.
 *
 * Claude chats can use Claude's own suggestion instead (`claude_native`), which `chat.ts` hands in
 * through `nativeSuggestion`. Those are paid for by the CLI on every turn whatever happens here, so
 * they are shown under the same rules but not charged to the cap.
 */
import { randomUUID } from "node:crypto";
import type { ChatLifecycleEvents } from "../chat-control/chat-lifecycle.ts";
import type { LiveChatState } from "../chat-control/chat-control.ts";
import type { NextMessageSuggestionClearedEvent, NextMessageSuggestionEvent, NextMessageSuggestionSettings, SuggestionSkipReason } from "../../shared/next-message-suggestions.ts";
import { OneShotError } from "../../providers/one-shot-error.ts";
import { SuggestionContextBuffer, type ClosedTurn } from "./suggestion-context-buffer.ts";
import { buildSuggestionPrompt, sensitiveTopic, SUGGESTION_SYSTEM_PROMPT } from "./suggestion-prompt.ts";
import { cleanSuggestion } from "./suggestion-filter.ts";
import { suggestionGate } from "./suggestion-gate.ts";
import type { SuggestionBudget } from "./suggestion-budget.ts";
import { estimateUsd } from "./suggestion-pricing.ts";
import { SuggestionTargets, type SuggestionProvider } from "./suggestion-target.ts";

/** How long a native suggestion may take after its turn, or wait for its turn to end. */
export const NATIVE_WAIT_MS = 10_000;
export const ONE_SHOT_TIMEOUT_MS = 20_000;

type Listener<K extends keyof ChatLifecycleEvents> = (p: ChatLifecycleEvents[K]) => void;

export interface SuggestionDeps {
  on<K extends keyof ChatLifecycleEvents>(name: K, listener: Listener<K>): () => void;
  settings(): NextMessageSuggestionSettings;
  liveState(sessionId: string): LiveChatState | null;
  hasBackgroundWork(sessionId: string): boolean;
  sessionFacts(sessionId: string): { planMode: boolean; design: boolean };
  provider(id: string): SuggestionProvider | undefined;
  publish(sessionId: string, event: NextMessageSuggestionEvent | NextMessageSuggestionClearedEvent): void;
  scrub(text: string, sessionId: string): string;
  heldSecretIn(text: string, sessionId: string): boolean;
  /** Under PPM's block threshold for free memory: a one-shot starts a process, so none then. */
  memoryShort(): Promise<boolean>;
  budget: SuggestionBudget;
  log: { info(m: string): void; warn(m: string): void; debug(m: string): void };
  now?(): number;
  newId?(): string;
}

export interface ShownSuggestion {
  id: string;
  sessionId: string;
  turnId?: string;
  text: string;
  source: "one-shot" | "native";
  used?: boolean;
}

export type SuggestionNews =
  | { kind: "suggested"; suggestion: ShownSuggestion }
  | { kind: "cleared"; sessionId: string; id: string };

export class NextMessageSuggestionService {
  private buffer: SuggestionContextBuffer;
  private targets: SuggestionTargets;
  private shown = new Map<string, ShownSuggestion>();
  private inflight = new Map<string, AbortController>();
  /** Chats whose turn passed the gate and now wait for Claude's own suggestion. */
  private awaitingNative = new Map<string, { turnId?: string; timer: ReturnType<typeof setTimeout> }>();
  /** A native suggestion that arrived before its turn's end was handled. */
  private earlyNative = new Map<string, { text: string; at: number }>();
  private queue: Promise<void> = Promise.resolve();
  private listeners = new Set<(n: SuggestionNews) => void>();
  private unsubscribe: Array<() => void> = [];
  private now: () => number;
  private newId: () => string;
  /** The last reason each chat got no suggestion, for tests and the trace. */
  readonly lastSkip = new Map<string, SuggestionSkipReason>();

  constructor(private deps: SuggestionDeps) {
    this.now = deps.now ?? Date.now;
    this.newId = deps.newId ?? randomUUID;
    this.buffer = new SuggestionContextBuffer(this.now);
    this.targets = new SuggestionTargets((id) => deps.provider(id), this.now);
  }

  start(): void {
    const d = this.deps;
    this.unsubscribe.push(
      d.on("user_message", (p) => {
        // Nothing of a chat is kept while the feature is off.
        if (this.enabledNow()) this.buffer.userMessage(p.sessionId, p.text, !!p.traceOrigin);
        this.withdraw(p.sessionId);
      }),
      d.on("stream", (p) => {
        if (this.enabledNow()) this.buffer.streamEvent(p.sessionId, p.event);
        if ((p.event as { type?: unknown } | null)?.type === "turn_started") this.withdraw(p.sessionId);
      }),
      d.on("turn_ended", (p) => this.turnEnded(p)),
      d.on("migrated", (p) => this.renamed(p.oldSessionId, p.newSessionId)),
    );
  }

  stop(): void {
    for (const u of this.unsubscribe.splice(0)) u();
    for (const ac of this.inflight.values()) ac.abort();
    for (const w of this.awaitingNative.values()) clearTimeout(w.timer);
  }

  /** Whether the feature is on, read at most once a second: `stream` fires per streamed chunk. */
  private enabledCache = { at: -Infinity, on: false };
  private enabledNow(): boolean {
    const t = this.now();
    if (t - this.enabledCache.at > 1000) this.enabledCache = { at: t, on: this.deps.settings().enabled };
    return this.enabledCache.on;
  }

  /** Where a chat lives now, following any renames since a call for it started. */
  private renamedTo = new Map<string, string>();
  private resolve(sid: string): string {
    for (let i = 0; i < 8 && this.renamedTo.has(sid); i++) sid = this.renamedTo.get(sid)!;
    return sid;
  }

  onNews(fn: (n: SuggestionNews) => void): () => void {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  /** The suggestion on screen for a chat, for a reconnecting browser. */
  current(sessionId: string): ShownSuggestion | null {
    return this.shown.get(sessionId) ?? null;
  }

  /** The person took or dismissed a suggestion, on a PPM screen or on Telegram. */
  feedback(id: string, action: "used" | "dismissed"): void {
    for (const s of this.shown.values()) {
      if (s.id !== id) continue;
      if (action === "used" && !s.used) { s.used = true; this.deps.budget.used(); }
      return;
    }
  }

  /** Claude's own suggestion for the turn that just ended in `sessionId`. */
  nativeSuggestion(sessionId: string, text: string): void {
    const waiting = this.awaitingNative.get(sessionId);
    if (!waiting) {
      // Held for its turn's end only while that turn is still finishing: one arriving while the
      // next turn already runs belongs to an older turn.
      if (!this.deps.liveState(sessionId)?.running) {
        this.earlyNative.set(sessionId, { text, at: this.now() });
      }
      return;
    }
    clearTimeout(waiting.timer);
    this.awaitingNative.delete(sessionId);
    this.offer(sessionId, waiting.turnId, text, "native");
  }

  forget(sessionId: string): void {
    this.withdraw(sessionId);
    this.buffer.forget(sessionId);
  }

  private skip(sessionId: string, reason: SuggestionSkipReason): void {
    this.lastSkip.set(sessionId, reason);
    this.deps.log.debug(`session=${sessionId} no suggestion: ${reason}`);
  }

  private turnEnded(p: ChatLifecycleEvents["turn_ended"]): void {
    // A PPM builtin answered inside a running turn: that turn has not ended.
    if (p.turnStillRunning) return;
    const sid = p.sessionId;
    const settings = this.deps.settings();
    this.enabledCache = { at: this.now(), on: settings.enabled };
    this.buffer.forgetIdle();
    const closed = this.buffer.closeTurn(sid);
    const live = this.deps.liveState(sid);
    const facts = settings.enabled ? this.deps.sessionFacts(sid) : { planMode: false, design: false };
    const gate = suggestionGate({
      enabled: settings.enabled,
      outcome: p.outcome,
      cancelled: !!p.cancelledBy,
      turnStillRunning: false,
      running: !!live?.running,
      card: !!live?.card,
      queuedCards: live?.queuedCards ?? 0,
      backgroundWork: settings.enabled ? this.deps.hasBackgroundWork(sid) : false,
      turnOrigin: live?.turnOrigin,
      machineSent: closed.machineSent,
      planMode: facts.planMode,
      design: facts.design,
      usedVault: closed.usedVault,
      sensitive: sensitiveTopic(closed.exchanges),
      hasContext: closed.exchanges.length > 0,
    });
    const early = this.earlyNative.get(sid);
    this.earlyNative.delete(sid);
    if (!gate.ok) { this.skip(sid, gate.reason); return; }
    const turnId = live?.turnId;

    if (settings.claude_native && p.providerId === "claude") {
      if (early && this.now() - early.at <= NATIVE_WAIT_MS) { this.offer(sid, turnId, early.text, "native"); return; }
      const timer = setTimeout(() => { this.awaitingNative.delete(sid); this.skip(sid, "native"); }, NATIVE_WAIT_MS);
      (timer as { unref?: () => void }).unref?.();
      this.awaitingNative.set(sid, { turnId, timer });
      return;
    }
    if (!this.deps.budget.canSpend(settings.daily_budget_usd)) { this.skip(sid, "budget"); return; }
    if (!this.deps.budget.admit()) { this.skip(sid, "backoff"); return; }
    this.runOneShot(sid, turnId, p.providerId, closed, settings);
  }

  private runOneShot(sid: string, turnId: string | undefined, chatProviderId: string, closed: ClosedTurn, settings: NextMessageSuggestionSettings): void {
    this.inflight.get(sid)?.abort();
    const ac = new AbortController();
    this.inflight.set(sid, ac);
    // One suggestion call at a time across the machine: each starts a process.
    this.queue = this.queue.then(() => this.oneShot(sid, turnId, chatProviderId, closed, settings, ac.signal)).catch((e) => {
      this.deps.log.warn(`session=${sid} suggestion failed: ${(e as Error).message}`);
      this.skip(sid, "error");
    }).finally(() => {
      if (this.inflight.get(sid) === ac) this.inflight.delete(sid);
    });
  }

  private async oneShot(sid: string, turnId: string | undefined, chatProviderId: string, closed: ClosedTurn, settings: NextMessageSuggestionSettings, signal: AbortSignal): Promise<void> {
    if (signal.aborted) return this.skip(sid, "superseded");
    if (await this.deps.memoryShort()) return this.skip(sid, "memory");
    const exchanges = closed.exchanges.map((e) => ({ user: this.deps.scrub(e.user, sid), assistant: this.deps.scrub(e.assistant, sid) }));
    const prompt = buildSuggestionPrompt(exchanges, { maxTurns: settings.context_turns, maxChars: settings.context_chars });
    if (!prompt) return this.skip(sid, "no-context");
    const targets = await this.targets.pick({ provider: settings.provider, model: settings.model }, chatProviderId);
    if (!targets.length) return this.skip(sid, "no-provider");
    for (const target of targets) {
      if (signal.aborted) return this.skip(sid, "superseded");
      try {
        const r = await target.provider.completeOnce!({
          prompt, systemPrompt: SUGGESTION_SYSTEM_PROMPT, model: target.model,
          effort: "low", noThinking: true, timeoutMs: ONE_SHOT_TIMEOUT_MS, signal,
        });
        this.deps.budget.charge(r.costUsd ?? estimateUsd(target.model, r.inputTokens, r.outputTokens));
        this.deps.log.info(`session=${sid} suggestion via ${target.provider.id}/${target.model}: in=${r.inputTokens} out=${r.outputTokens} usd=${(r.costUsd ?? estimateUsd(target.model, r.inputTokens, r.outputTokens)).toFixed(5)}`);
        if (signal.aborted) return this.skip(sid, "superseded");
        // The chat may have been renamed while the call ran (Codex names a new chat mid-turn).
        const now = this.resolve(sid);
        const live = this.deps.liveState(now);
        if (live?.running || (turnId && live?.turnId && live.turnId !== turnId)) return this.skip(now, "superseded");
        this.offer(now, turnId, r.text, "one-shot");
        return;
      } catch (e) {
        if (e instanceof OneShotError) {
          if (e.usage) this.deps.budget.charge(estimateUsd(target.model, e.usage.inputTokens, e.usage.outputTokens));
          if (e.code === "ABORTED") return this.skip(sid, "superseded");
          if (e.code === "NO_ACCOUNT" || e.code === "RATE_LIMITED" || e.code === "PROVIDER_UNAVAILABLE") {
            this.targets.bench(target.provider.id);
            this.deps.log.warn(`session=${sid} ${target.provider.id} cannot answer suggestions for now (${e.code})`);
            continue;
          }
        }
        throw e;
      }
    }
    this.skip(sid, "no-provider");
  }

  private offer(sid: string, turnId: string | undefined, raw: string, source: ShownSuggestion["source"]): void {
    const cleaned = cleanSuggestion(raw, { containsHeldSecret: (t) => this.deps.heldSecretIn(t, sid) });
    if (!cleaned.ok) return this.skip(sid, cleaned.reason === "empty" || cleaned.reason === "placeholder" ? "empty" : "filtered");
    this.withdraw(sid);
    const s: ShownSuggestion = { id: this.newId(), sessionId: sid, ...(turnId ? { turnId } : {}), text: cleaned.text, source };
    this.shown.set(sid, s);
    this.lastSkip.delete(sid);
    this.deps.publish(sid, { type: "next_message_suggestion", sessionId: sid, id: s.id, ...(turnId ? { turnId } : {}), text: s.text });
    this.emit({ kind: "suggested", suggestion: s });
  }

  /** Something newer happened in the chat: drop what is shown and stop what is being asked. */
  private withdraw(sid: string): void {
    this.inflight.get(sid)?.abort();
    // A native suggestion held for a turn that is now over belongs to no turn.
    this.earlyNative.delete(sid);
    const waiting = this.awaitingNative.get(sid);
    if (waiting) { clearTimeout(waiting.timer); this.awaitingNative.delete(sid); }
    const s = this.shown.get(sid);
    if (!s) return;
    this.shown.delete(sid);
    if (!s.used) this.deps.budget.unused();
    this.deps.publish(sid, { type: "next_message_suggestion_cleared", sessionId: sid, id: s.id });
    this.emit({ kind: "cleared", sessionId: sid, id: s.id });
  }

  private renamed(oldId: string, newId: string): void {
    if (oldId !== newId) this.renamedTo.set(oldId, newId);
    if (this.renamedTo.size > 1000) this.renamedTo.delete(this.renamedTo.keys().next().value!);
    this.buffer.rename(oldId, newId);
    for (const map of [this.shown, this.inflight, this.awaitingNative, this.earlyNative] as Map<string, unknown>[]) {
      const v = map.get(oldId);
      if (v === undefined) continue;
      map.delete(oldId);
      map.set(newId, v);
    }
    const s = this.shown.get(newId);
    if (s) s.sessionId = newId;
  }

  private emit(n: SuggestionNews): void {
    for (const fn of this.listeners) {
      try { fn(n); } catch (e) { this.deps.log.warn(`suggestion listener failed: ${(e as Error).message}`); }
    }
  }
}
