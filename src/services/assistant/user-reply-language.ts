/**
 * The language the user last wrote to a chat that works for them, kept across restarts: a manager
 * chat's rules and its language reminder name it, and the turns that need it most (another chat's
 * report, restart news) are exactly the ones where the user's own words are nowhere in view.
 *
 * Learned, not a setting: it moves only when the user's own words say otherwise (see
 * `user-reply-language-detect.ts`). Kept in `<ppm dir>/user-reply-language.json`, written only
 * when it changes, and read once per process. Unknown (nothing learned yet, the file unreadable)
 * is null, and callers keep the rule that names no language. The Assistant's words teach it too,
 * but only manager chats use it: the Assistant's rule sits in its instructions, which are fixed
 * when its stream starts, and its turns did not drift.
 */
import { existsSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createLogger } from "../logger.ts";
import { getPpmDir } from "../ppm-dir.ts";
import { userWordsLanguage, type ReplyLanguage } from "./user-reply-language-detect.ts";

const log = createLogger("reply-language");
const FILE = "user-reply-language.json";
const KNOWN: readonly ReplyLanguage[] = ["Vietnamese", "English"];

export class UserReplyLanguage {
  private loaded = false;
  private language: ReplyLanguage | null = null;
  /** Another language seen once, waiting for a second message in a row before it is adopted. */
  private pending: ReplyLanguage | null = null;

  constructor(private readonly dir: () => string = getPpmDir) {}

  /** The language last learned, or null. */
  current(): ReplyLanguage | null {
    this.load();
    return this.language;
  }

  /**
   * Learn from a message the user may have written to a manager chat or the Assistant. Returns the
   * language it now holds. Never throws: a turn is never refused over this.
   */
  observe(origin: string | undefined, message: string): ReplyLanguage | null {
    try {
      const seen = userWordsLanguage(origin, message);
      const known = this.current();
      if (!seen) return known;
      if (seen === known) this.pending = null;
      // A language already known changes only after two messages in a row say so: one pasted log,
      // one English instruction or one AI-written suggestion the user pressed is not a new language,
      // and every change re-sends every manager's rules.
      else if (known === null || this.pending === seen) {
        this.pending = null;
        this.set(seen);
      } else this.pending = seen;
    } catch (e) {
      log.warn(`could not read the language of a message: ${(e as Error).message}`);
    }
    return this.language;
  }

  /** Forget what was learned, on disk too (tests share one PPM folder per process). */
  _resetForTests(): void {
    this.loaded = false;
    this.language = null;
    this.pending = null;
    rmSync(join(this.dir(), FILE), { force: true });
  }

  private set(language: ReplyLanguage): void {
    this.language = language;
    const path = join(this.dir(), FILE);
    // Per process: a dev server and the live one share the PPM folder.
    const tmp = `${path}.${process.pid}.tmp`;
    try {
      writeFileSync(tmp, JSON.stringify({ language, at: new Date().toISOString() }));
      renameSync(tmp, path);
      log.info(`the user's reply language is now ${language}`);
    } catch (e) {
      log.warn(`could not save the reply language: ${(e as Error).message}`);
    }
  }

  private load(): void {
    if (this.loaded) return;
    this.loaded = true;
    const path = join(this.dir(), FILE);
    if (!existsSync(path)) return;
    try {
      const language = (JSON.parse(readFileSync(path, "utf8")) as { language?: unknown }).language;
      if (KNOWN.includes(language as ReplyLanguage)) this.language = language as ReplyLanguage;
    } catch (e) {
      log.warn(`could not read ${FILE}: ${(e as Error).message}`);
    }
  }
}

export const userReplyLanguage = new UserReplyLanguage();
