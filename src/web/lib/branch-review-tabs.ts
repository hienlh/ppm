/**
 * The rules of Branch Review tabs, apart from the screen: what a tab is called, which open tab already shows a comparison, and
 * when a tab reads its comparison again. Android follows the same rules, since a project's layout is shared with it.
 *
 * A tab's metadata is its whole state: `projectName, reviewId, repo?, base, head, uncommitted?, aiOpenAt?`. `repo` is set only
 * in a project whose folder is not itself a repository.
 */
import type { GitBranch } from "../../types/git";

/** The base a review defaults to: the branch a feature is normally cut from. */
export function defaultBase(branches: GitBranch[], current: string | undefined): string {
  const local = branches.filter((b) => !b.remote && b.name !== current);
  return (
    local.find((b) => b.name === "main")?.name ??
    local.find((b) => b.name === "master")?.name ??
    local[0]?.name ??
    ""
  );
}

/** `repoRelative` is the repository's `relative` from `/git/repos`, given only when the project root is not a repository. */
export function branchReviewTitle(base: string, head: string, repoRelative?: string): string {
  return `${base} ← ${head}${repoRelative ? ` · ${repoRelative}` : ""}`;
}

export function newReviewId(): string {
  return Math.random().toString(36).slice(2, 10).padEnd(8, "0");
}

export interface ReviewPair {
  projectName: string;
  /** Absent for a project that is a repository. */
  repo?: string | null;
  base: string;
  head: string;
}

/** Whether a tab already shows this comparison. A tab that has no pair yet never does. */
export function showsPair(metadata: Record<string, unknown> | undefined, pair: ReviewPair): boolean {
  return (
    !!metadata &&
    metadata.projectName === pair.projectName &&
    (metadata.repo ?? null) === (pair.repo ?? null) &&
    metadata.base === pair.base &&
    metadata.head === pair.head
  );
}

/** Whether a tab is one of this repository's that has no pair yet, which is what "Review branch…" without a pair goes back to. */
export function lacksPair(metadata: Record<string, unknown> | undefined, projectName: string, repo?: string | null): boolean {
  return (
    !!metadata &&
    metadata.projectName === projectName &&
    (metadata.repo ?? null) === (repo ?? null) &&
    !(metadata.base && metadata.head)
  );
}

/** At least this long between two automatic reads. */
export const RELOAD_MIN_MS = 500;

export interface Reloader {
  /** Something changed: read again soon. */
  poke: () => void;
  dispose: () => void;
}

/**
 * Automatic reads under a stream of changes: one in flight and at most one waiting, never cancelled by the next change, so a
 * session writing without pause still gets an answer. The wait grows with the time the last read took.
 */
export function createReloader(read: () => Promise<unknown>, minMs: number = RELOAD_MIN_MS): Reloader {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let running = false;
  let queued = false;
  let disposed = false;
  let lastMs = 0;
  const poke = () => {
    if (disposed) return;
    if (running) {
      queued = true;
      return;
    }
    timer ??= setTimeout(fire, Math.max(minMs, lastMs));
  };
  const fire = async () => {
    timer = undefined;
    running = true;
    const started = Date.now();
    try {
      await read();
    } finally {
      lastMs = Date.now() - started;
      running = false;
      if (queued) {
        queued = false;
        poke();
      }
    }
  };
  return {
    poke,
    dispose: () => {
      disposed = true;
      clearTimeout(timer);
    },
  };
}
