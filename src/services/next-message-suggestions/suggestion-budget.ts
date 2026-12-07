/**
 * What suggestions may spend, in list-price US dollars per local day, and the back-off that stops
 * offering them to someone who never takes one.
 *
 * Dollars rather than tokens: a token of Haiku and a token of a Codex model cost different
 * amounts, and the cap is the person's answer to "how much may this cost me". A call that reports
 * its own cost (`OneShotResult.costUsd`, Claude) is charged that; otherwise its tokens are priced
 * from `suggestion-pricing.ts`.
 *
 * Back-off (Claude Code does the same after 20 unused suggestions in a row): once `UNUSED_STREAK`
 * suggestions in a row went unused, only every `BACKOFF_EVERY`th eligible turn gets one, until one
 * is used.
 */
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";

export const UNUSED_STREAK = 20;
export const BACKOFF_EVERY = 4;

export interface BudgetState {
  /** Local calendar day the spend belongs to, YYYY-MM-DD. */
  day: string;
  spentUsd: number;
  unusedStreak: number;
  /** Eligible turns skipped by the back-off since the last suggestion. */
  skippedSinceOffer: number;
}

export function localDay(at: number): string {
  const d = new Date(at);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
}

export interface BudgetStore {
  load(): BudgetState | null;
  save(state: BudgetState): void;
}

/** A JSON file under the PPM folder, written whole through a rename so a crash leaves the old one. */
export function fileBudgetStore(path: string): BudgetStore {
  return {
    load() {
      try {
        if (!existsSync(path)) return null;
        const raw = JSON.parse(readFileSync(path, "utf8")) as Partial<BudgetState>;
        if (typeof raw.day !== "string") return null;
        return {
          day: raw.day,
          spentUsd: Number.isFinite(raw.spentUsd) ? Math.max(0, raw.spentUsd as number) : 0,
          unusedStreak: Number.isFinite(raw.unusedStreak) ? Math.max(0, Math.floor(raw.unusedStreak as number)) : 0,
          skippedSinceOffer: Number.isFinite(raw.skippedSinceOffer) ? Math.max(0, Math.floor(raw.skippedSinceOffer as number)) : 0,
        };
      } catch {
        return null;
      }
    },
    save(state) {
      mkdirSync(dirname(path), { recursive: true });
      const tmp = `${path}.tmp`;
      writeFileSync(tmp, JSON.stringify(state));
      renameSync(tmp, path);
    },
  };
}

export function memoryBudgetStore(initial: BudgetState | null = null): BudgetStore & { state: BudgetState | null } {
  const s = { state: initial, load: () => s.state, save: (v: BudgetState) => { s.state = { ...v }; } };
  return s;
}

export class SuggestionBudget {
  private state: BudgetState;

  constructor(private store: BudgetStore, private now: () => number = Date.now) {
    const today = localDay(now());
    const loaded = store.load();
    this.state = loaded ?? { day: today, spentUsd: 0, unusedStreak: 0, skippedSinceOffer: 0 };
  }

  private rollover(): void {
    const today = localDay(this.now());
    if (this.state.day !== today) this.state = { ...this.state, day: today, spentUsd: 0 };
  }

  spentToday(): number {
    this.rollover();
    return this.state.spentUsd;
  }

  /** Whether one more call fits under `capUsd` (0 means none fit). */
  canSpend(capUsd: number): boolean {
    this.rollover();
    return capUsd > 0 && this.state.spentUsd < capUsd;
  }

  charge(usd: number): void {
    if (!(usd > 0)) return;
    this.rollover();
    this.state.spentUsd += usd;
    this.store.save(this.state);
  }

  /**
   * Whether the back-off lets this eligible turn have a suggestion. Counts the turns it holds back,
   * so the next one through is every `BACKOFF_EVERY`th.
   */
  admit(): boolean {
    if (this.state.unusedStreak < UNUSED_STREAK) return true;
    if (this.state.skippedSinceOffer + 1 >= BACKOFF_EVERY) {
      this.state.skippedSinceOffer = 0;
      this.store.save(this.state);
      return true;
    }
    this.state.skippedSinceOffer += 1;
    this.store.save(this.state);
    return false;
  }

  used(): void {
    this.state.unusedStreak = 0;
    this.state.skippedSinceOffer = 0;
    this.store.save(this.state);
  }

  unused(): void {
    this.state.unusedStreak += 1;
    this.store.save(this.state);
  }

  snapshot(): BudgetState {
    this.rollover();
    return { ...this.state };
  }
}
