/**
 * The PPM Assistant's news about memory waits that last (`child-chat-alerts.ts` decides which):
 * one line each, for the main Assistant session, carried by the wake queue like any other news —
 * never urgent, so quiet hours hold it, and under the hourly cap. Kept in memory; a restart drops
 * what was not told yet, and a wait still going is told again by the next server once it is due.
 *
 * Lines arrive before the Assistant hub may have started: until `bind` names the main session
 * they are dropped, since there is nobody to tell.
 */
import { resolveMigratedSession } from "../db.service.ts";
import type { MemoryWaitNews } from "../ppm-tasks/child-check/child-chat-alerts.ts";
import type { WakeItem, WakeSource } from "./assistant-wake-queue.ts";

const MAX_PENDING = 50;
const MAX_ATTEMPTS = 3;

export interface MemoryWaitNewsBinding {
  mainSession(): string | null;
  /** Called with the main session when news arrives, so the queue looks for it now. */
  onNews(assistantSessionId: string): void;
}

export function createMemoryWaitNewsSource() {
  let binding: MemoryWaitNewsBinding | null = null;
  const items: Array<MemoryWaitNews & { attempts: number }> = [];
  const main = (): string | null => {
    try { return binding?.mainSession() ?? null; } catch { return null; }
  };
  const remove = (gone: WakeItem[]) => {
    const keys = new Set(gone.map((i) => i.key));
    for (let i = items.length - 1; i >= 0; i--) if (keys.has(items[i]!.key)) items.splice(i, 1);
  };
  const source: WakeSource & { bind(b: MemoryWaitNewsBinding | null): void; add(news: readonly MemoryWaitNews[]): void; size(): number } = {
    name: "memory-waits",
    bind(b) { binding = b; if (!b) items.length = 0; },
    add(news) {
      const assistant = main();
      if (!assistant || news.length === 0) return;
      const known = new Set(items.map((i) => i.key));
      for (const n of news) if (!known.has(n.key)) items.push({ ...n, attempts: 0 });
      if (items.length > MAX_PENDING) items.splice(0, items.length - MAX_PENDING);
      binding?.onNews(assistant);
    },
    size: () => items.length,
    sessions: () => {
      const assistant = main();
      return assistant && items.length ? [assistant] : [];
    },
    pending(sessionId) {
      const assistant = main();
      if (!assistant || resolveMigratedSession(sessionId) !== resolveMigratedSession(assistant)) return [];
      return items.map((n) => ({
        key: n.key, at: n.at,
        news: { kind: "memory_wait" as const, key: n.key, project: n.projectName, sessionId: n.sessionId, at: n.at, text: n.text },
      }));
    },
    delivered: (_id, done) => remove(done),
    ended: (_id, done) => remove(done),
    failed(_id, tried) {
      const keys = new Set(tried.map((i) => i.key));
      for (const n of items) if (keys.has(n.key)) n.attempts++;
      remove(items.filter((n) => keys.has(n.key) && n.attempts >= MAX_ATTEMPTS));
      return items.some((n) => keys.has(n.key));
    },
  };
  return source;
}

/** The process-wide source: the checker adds to it, the Assistant cards' startup binds and registers it. */
export const memoryWaitNews = createMemoryWaitNewsSource();
