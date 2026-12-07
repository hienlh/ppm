/**
 * Which provider and model a suggestion one-shot runs on. The configured one first (Claude Haiku
 * 5.5 unless changed); when that provider cannot answer (no account, a usage limit, an outage) it is
 * benched for a while and the chat's own provider answers on its cheapest model; when neither can,
 * there is no suggestion. Cursor and Antigravity have no one-shot, so they only ever use the
 * configured provider.
 */
import type { ModelOption, OneShotInput, OneShotResult } from "../../types/chat.ts";
import { cheapModelOf } from "./suggestion-pricing.ts";

export interface SuggestionProvider {
  id: string;
  completeOnce?(input: OneShotInput): Promise<OneShotResult>;
  listModels?(): Promise<ModelOption[]>;
}

export interface SuggestionTarget {
  provider: SuggestionProvider;
  model: string;
}

/** How long a provider that could not answer is left out. */
export const BENCH_MS = 10 * 60_000;

export class SuggestionTargets {
  private benchedUntil = new Map<string, number>();

  constructor(private lookup: (id: string) => SuggestionProvider | undefined, private now: () => number = Date.now) {}

  bench(providerId: string): void {
    this.benchedUntil.set(providerId, this.now() + BENCH_MS);
  }

  private usable(p: SuggestionProvider | undefined): p is SuggestionProvider & Required<Pick<SuggestionProvider, "completeOnce">> {
    if (!p || typeof p.completeOnce !== "function") return false;
    const until = this.benchedUntil.get(p.id);
    return !until || until <= this.now();
  }

  /** The targets to try, in order: the configured one, then the chat's own provider. */
  async pick(configured: { provider: string; model: string }, chatProviderId: string): Promise<SuggestionTarget[]> {
    const out: SuggestionTarget[] = [];
    const primary = this.lookup(configured.provider);
    if (this.usable(primary)) out.push({ provider: primary, model: configured.model });
    if (chatProviderId !== configured.provider) {
      const own = this.lookup(chatProviderId);
      if (this.usable(own)) {
        let model: string | null = null;
        try { model = cheapModelOf(await own.listModels?.() ?? []); } catch { model = null; }
        if (model) out.push({ provider: own, model });
      }
    }
    return out;
  }
}
