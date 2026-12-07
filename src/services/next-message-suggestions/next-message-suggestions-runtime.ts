/**
 * The one live suggestion service, wired to the running server. `chat.ts` starts it with the few
 * things only it knows (how to reach a chat's browsers, whether background work runs, the chat's
 * live permission mode); everything else comes from shared services. Telegram reads it through
 * `nextMessageSuggestions()`.
 */
import { join } from "node:path";
import { chatLifecycle } from "../chat-control/chat-lifecycle.ts";
import { chatControl } from "../chat-control/chat-control.ts";
import { configService } from "../config.service.ts";
import { createLogger } from "../logger.ts";
import { getPpmDir } from "../ppm-dir.ts";
import { readSystemCommit } from "../system-commit.ts";
import { turnSecretScrubber } from "../vault/turn-secret-scrubber.ts";
import { belowFreeGB, memoryGuardSettings } from "../../shared/memory-guard.ts";
import { redactLogText } from "../../shared/log-redact.ts";
import { resolveSuggestionSettings, type NextMessageSuggestionClearedEvent, type NextMessageSuggestionEvent } from "../../shared/next-message-suggestions.ts";
import { fileBudgetStore, localDay, SuggestionBudget } from "./suggestion-budget.ts";
import { NextMessageSuggestionService } from "./next-message-suggestions.service.ts";
import type { SuggestionProvider } from "./suggestion-target.ts";

const log = createLogger("suggestions");
let service: NextMessageSuggestionService | null = null;

export interface SuggestionChatHooks {
  publish(sessionId: string, event: NextMessageSuggestionEvent | NextMessageSuggestionClearedEvent): void;
  hasBackgroundWork(sessionId: string): boolean;
  /** The permission mode the chat's turns run in right now, when known. */
  liveMode(sessionId: string): string | undefined;
  /** The chat is a design session. */
  isDesign(sessionId: string): boolean;
  /**
   * A registered provider. Passed in rather than imported: the Telegram bridge reads this module,
   * and a static import of the provider registry from here closed an import cycle back to the bridge
   * (`Cannot access 'assistantTelegramBridge' before initialization` in the e2e fixture).
   */
  provider(id: string): SuggestionProvider | undefined;
}

export function suggestionSettings() {
  return resolveSuggestionSettings((configService.get("ai") as { next_message_suggestions?: unknown } | undefined)?.next_message_suggestions);
}

export function suggestionBudgetPath(): string {
  return join(getPpmDir(), "next-message-suggestions", "budget.json");
}

/** Starts the service once; later calls return the running one. */
export function startNextMessageSuggestions(hooks: SuggestionChatHooks): NextMessageSuggestionService {
  if (service) return service;
  service = new NextMessageSuggestionService({
    on: (name, listener) => chatLifecycle.on(name, listener),
    settings: suggestionSettings,
    liveState: (id) => chatControl()?.liveState(id) ?? null,
    hasBackgroundWork: hooks.hasBackgroundWork,
    sessionFacts: (id) => ({ planMode: hooks.liveMode(id) === "plan", design: hooks.isDesign(id) }),
    provider: hooks.provider,
    publish: hooks.publish,
    // Vault values held for the chat first, then anything shaped like a secret, a home path or an email.
    scrub: (text, id) => redactLogText(turnSecretScrubber.scrub(text, id), { home: true, email: true, chats: false, projects: [] }),
    heldSecretIn: (text, id) => turnSecretScrubber.find(text, id) !== null,
    memoryShort: async () => {
      try {
        const commit = await readSystemCommit();
        if (!commit) return false;
        return belowFreeGB(commit.freeMB, memoryGuardSettings(configService.get("ai") as never).blockFreeGB);
      } catch {
        return false;
      }
    },
    budget: new SuggestionBudget(fileBudgetStore(suggestionBudgetPath())),
    log,
  });
  service.start();
  return service;
}

/** What suggestions spent today, read from the store so it is right in any process. */
export function suggestionSpentToday(now: number = Date.now()): number {
  const state = fileBudgetStore(suggestionBudgetPath()).load();
  return state && state.day === localDay(now) ? state.spentUsd : 0;
}

/** The running service, or null before `chat.ts` started it (CLI, tests). */
export function nextMessageSuggestions(): NextMessageSuggestionService | null {
  return service;
}
