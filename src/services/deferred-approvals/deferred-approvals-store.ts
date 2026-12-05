/**
 * Where deferred approvals are kept across restarts: a small JSON file beside the database they
 * belong to (`deferred-approvals.json` beside `ppm.db`, `deferred-approvals.dev.json` beside
 * `ppm.dev.db`). One file per database, as `vault-files` and `avatars` are: a dev server must never
 * see, let alone carry out, a card production's chats proposed. A file rather than a table, so this
 * takes no migration number while other branches hold the next ones. Written whole, atomically
 * (temp file then rename), on every change — there are a handful at most.
 *
 * A database with no file (`:memory:` in tests) keeps them in memory only.
 */
import { closeSync, copyFileSync, existsSync, fsyncSync, mkdirSync, openSync, readFileSync, renameSync, writeSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import { createLogger } from "../logger.ts";
import type { DeferredApprovalKind, DeferredApprovalStatus } from "../../shared/deferred-approvals.ts";
import type { SessionCollabApprovalInput } from "../../shared/session-collab.ts";

const log = createLogger("deferred-approvals");

/** One deferred card as stored. `payload` is what its kind's executor needs, as plain JSON. */
export interface DeferredApprovalRecord {
  id: string;
  sessionId: string;
  projectName: string;
  projectPath: string;
  providerId: string;
  kind: DeferredApprovalKind;
  input: SessionCollabApprovalInput;
  payload: unknown;
  /** Same request asked again while this one waits: answered with this card, not a new one. */
  dedupeKey: string;
  /**
   * SHA-256 of the card as shown and the request it runs, taken when the card was made and checked
   * again before it runs. It has no key, so it catches a damaged file or a careless edit of one
   * field, not someone who edits the request on purpose and writes a matching hash beside it (they
   * could as well write PPM's database: same user, same rights).
   */
  contentHash?: string;
  status: DeferredApprovalStatus;
  createdAt: number;
  expiresAt: number;
  decidedAt?: number;
  /** One line on how it ended, as told to the chat. */
  outcome?: string;
}

export interface DeferredApprovalsStore {
  load(): DeferredApprovalRecord[];
  /** Throws when the records could not be written: a caller that must not go on unsaved stops. */
  save(records: readonly DeferredApprovalRecord[]): void;
}

/** The file beside `dbPath`; null for a database with no file. */
export function deferredApprovalsFileFor(dbPath: string | null | undefined): string | null {
  if (!dbPath || dbPath === ":memory:") return null;
  const stem = basename(dbPath).replace(/\.db$/, "");
  const profile = stem === "ppm" ? "" : stem.replace(/^ppm\./, "");
  return join(dirname(dbPath), profile ? `deferred-approvals.${profile}.json` : "deferred-approvals.json");
}

export function memoryDeferredApprovalsStore(): DeferredApprovalsStore {
  let kept: DeferredApprovalRecord[] = [];
  return { load: () => kept.map((r) => ({ ...r })), save: (records) => { kept = records.map((r) => ({ ...r })); } };
}

function isRecord(v: unknown): v is DeferredApprovalRecord {
  if (!v || typeof v !== "object") return false;
  const r = v as Record<string, unknown>;
  return typeof r.id === "string" && typeof r.sessionId === "string" && typeof r.kind === "string"
    && typeof r.status === "string" && typeof r.createdAt === "number" && typeof r.expiresAt === "number"
    && !!r.input && typeof r.input === "object";
}

/**
 * A store on `file`. A file that cannot be read whole is set aside as `<file>.corrupt-<ms>`
 * (never overwritten, so its cards can still be recovered by hand) and read as empty rather than
 * failing a tool call; the chats whose cards it held are told at start (`startDeferredApprovals`).
 * Writes go to a temp file that is flushed to disk before it replaces the old one, so a power cut
 * leaves the old file or the new one, never an empty one.
 */
export function fileDeferredApprovalsStore(file: string): DeferredApprovalsStore {
  const setAside = (why: string, move: boolean) => {
    const aside = `${file}.corrupt-${Date.now()}`;
    try {
      if (move) renameSync(file, aside); else copyFileSync(file, aside);
      log.warn(`${file} ${why}; kept as ${aside}`);
    } catch (e) {
      log.warn(`${file} ${why}, and could not be set aside: ${(e as Error).message}`);
    }
  };
  return {
    load() {
      if (!existsSync(file)) return [];
      let parsed: { records?: unknown };
      try {
        parsed = JSON.parse(readFileSync(file, "utf8")) as { records?: unknown };
      } catch (e) {
        setAside(`unreadable (${(e as Error).message}), starting empty`, true);
        return [];
      }
      if (!Array.isArray(parsed?.records)) {
        setAside("holds no list of cards, starting empty", true);
        return [];
      }
      const records = parsed.records.filter(isRecord);
      if (records.length < parsed.records.length) setAside(`had ${parsed.records.length - records.length} unreadable card(s), which are dropped`, false);
      return records;
    },
    save(records) {
      mkdirSync(dirname(file), { recursive: true });
      const tmp = `${file}.${process.pid}.tmp`;
      const fd = openSync(tmp, "w", 0o600);
      try {
        writeSync(fd, JSON.stringify({ version: 1, records }));
        fsyncSync(fd);
      } finally {
        closeSync(fd);
      }
      renameSync(tmp, file);
    },
  };
}
