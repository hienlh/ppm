/**
 * Files the user handed one PPM Assistant session from Telegram, which that session may read
 * without a card. The Assistant's rule is that PPM's own folder is private (every read asks), and
 * uploads live inside it; the user chose that a file they send to the bot is theirs to read at
 * once. So the exception is as narrow as that choice:
 *
 *  - one exact file, as its real path when the bridge delivered it, never a folder: a Glob, a Grep
 *    or a command walking the uploads folder still asks;
 *  - only a file the bridge saved itself (`isStoredTelegramFilePath`), never a composer upload, a
 *    file of another chat or a path the AI makes up;
 *  - only in the session the message was delivered to (followed through a Codex rename), and only
 *    once the message reached it, so a file whose message failed is never granted;
 *  - in memory: a restart forgets every grant, and a read after it asks again.
 *
 * Reading the file is the whole grant: its contents stay data (the message says so), and nothing
 * here lets the Assistant run, move or write anything.
 */
import { canonicalPath } from "../design/design-tool-policy.ts";
import { isStoredTelegramFilePath } from "../assistant-telegram/assistant-telegram-documents.ts";
import { resolveMigratedSession, sessionIdAliases } from "../db.service.ts";
import { createLogger } from "../logger.ts";

const log = createLogger("assistant-policy");

/** Plenty for a conversation; the oldest grant of a session goes first beyond it. */
const MAX_FILES_PER_SESSION = 200;
/** Sessions remembered; the one granted longest ago goes first beyond it. */
const MAX_SESSIONS = 500;

class SentFileGrants {
  private readonly bySession = new Map<string, string[]>();

  /** The session's id as grants are kept: the chat a Codex rename moved it to, if any. */
  private key(sessionId: string): string {
    try {
      return resolveMigratedSession(sessionId);
    } catch {
      return sessionId;
    }
  }

  /** Records that these files reached `sessionId`; a path the bridge did not save is ignored. */
  grant(sessionId: string, paths: readonly string[]): void {
    if (!sessionId || !paths.length) return;
    const key = this.key(sessionId);
    const list = this.bySession.get(key) ?? [];
    for (const path of paths) {
      if (!isStoredTelegramFilePath(path)) {
        log.warn(`session=${key}: a file grant for a path the Telegram bridge did not save was refused`);
        continue;
      }
      const real = canonicalPath(path);
      if (real && !list.includes(real)) list.push(real);
    }
    if (!list.length) return;
    while (list.length > MAX_FILES_PER_SESSION) list.shift();
    // Re-inserted, so the map's order is the order sessions were last granted in.
    this.bySession.delete(key);
    this.bySession.set(key, list);
    while (this.bySession.size > MAX_SESSIONS) this.bySession.delete(this.bySession.keys().next().value!);
  }

  /**
   * The real paths of every file granted to any of these ids, and to every id the session was
   * known by before a Codex rename (a grant made under the first id still counts after it).
   */
  forSessions(sessionIds: readonly string[]): string[] {
    const keys = new Set<string>();
    for (const id of sessionIds.filter(Boolean)) {
      keys.add(id);
      try {
        for (const alias of sessionIdAliases(id)) keys.add(alias);
      } catch { /* no database: the id itself only */ }
    }
    return [...new Set([...keys].flatMap((k) => this.bySession.get(k) ?? []))];
  }

  /** Takes back a grant whose message did not reach the session after all. */
  revoke(sessionId: string, paths: readonly string[]): void {
    const key = this.key(sessionId);
    const list = this.bySession.get(key);
    if (!list) return;
    const gone = new Set(paths.map((p) => canonicalPath(p)).filter((p): p is string => !!p));
    const kept = list.filter((p) => !gone.has(p));
    if (kept.length) this.bySession.set(key, kept);
    else this.bySession.delete(key);
  }

  /** Tests only. */
  clear(): void {
    this.bySession.clear();
  }
}

export const sentFileGrants = new SentFileGrants();
