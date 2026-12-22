/**
 * The ticks of one comparison, as this device holds them.
 *
 * Several tabs can show one comparison, so a change is made to the stored record as it is now, touching only the files it is
 * about, and every tab showing that key reads it again.
 */
import { useCallback, useEffect, useState } from "react";
import {
  REVIEWED_EVENT, isReviewed, loadReviewed, pruneReviewed, reviewKey, saveReviewed, setAllReviewed, type ReviewState,
} from "@/lib/branch-review-state";
import type { BranchDiffFile } from "../../../types/git";

interface Comparison {
  projectName: string | undefined;
  base: string;
  head: string;
  /** Given only in a project that holds several repositories. */
  repoRelative: string | undefined;
  /** The whole file list, when paths missing from it may be forgotten. */
  pruneBy: BranchDiffFile[] | null;
}

export function useReviewedFiles({ projectName, base, head, repoRelative, pruneBy }: Comparison) {
  const key = projectName && base && head ? reviewKey(projectName, base, head, repoRelative) : null;
  // Where a container project's ticks were kept before the key named the repository.
  const olderKey = key && repoRelative ? reviewKey(projectName!, base, head) : undefined;
  // Held with its key, so one comparison's ticks are never drawn on another's list.
  const [held, setHeld] = useState<{ key: string | null; state: ReviewState }>({ key: null, state: {} });
  const reviewed = held.key === key ? held.state : {};

  useEffect(() => {
    const read = () => setHeld({ key, state: key ? loadReviewed(key, olderKey) : {} });
    read();
    const saved = (event: Event) => {
      if ((event as CustomEvent<string>).detail === key) read();
    };
    window.addEventListener(REVIEWED_EVENT, saved);
    return () => window.removeEventListener(REVIEWED_EVENT, saved);
  }, [key, olderKey]);

  const change = useCallback(
    (apply: (stored: ReviewState) => ReviewState) => {
      // An emptied record stays where an older key exists, or its ticks would come back.
      if (key) saveReviewed(key, apply(loadReviewed(key, olderKey)), !!olderKey);
    },
    [key, olderKey],
  );

  useEffect(() => {
    if (!key || !pruneBy) return;
    const stored = loadReviewed(key, olderKey);
    const pruned = pruneReviewed(stored, pruneBy);
    if (Object.keys(pruned).length !== Object.keys(stored).length) change(() => pruned);
  }, [key, olderKey, pruneBy, change]);

  return {
    key,
    reviewed,
    /** Sets the file to the opposite of what is on screen, whatever another tab has stored meanwhile. */
    toggle: (file: BranchDiffFile) => change((stored) => setAllReviewed(stored, [file], !isReviewed(reviewed, file))),
    /** Only the listed files: a list without untracked ones must not clear their ticks. */
    markAll: (files: BranchDiffFile[], done: boolean) => change((stored) => setAllReviewed(stored, files, done)),
  };
}
