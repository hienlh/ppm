import { useCallback, useEffect } from "react";
import { create } from "zustand";
import { api } from "@/lib/api-client";
import { useGitRepo } from "@/hooks/use-git-repo";
import { isNotAGitRepoError } from "@/lib/git-repo-scope";
import type { GitStatus } from "../../types/git";

/** Git status letter for file tree decorations */
export type GitFileStatus = "M" | "A" | "D" | "R" | "C" | "U";

/** Colors matching git-status-panel.tsx STATUS_COLORS */
export const GIT_STATUS_COLORS: Record<GitFileStatus, string> = {
  M: "text-warning",
  A: "text-success",
  D: "text-error",
  R: "text-primary",
  C: "text-accent-2",
  U: "text-text-3",
};

/** Per-project file status map: filePath → status letter */
type FileStatusMap = Map<string, GitFileStatus>;

/** Branch/upstream summary shown in the status bar. */
export interface GitMeta {
  branch: string | null;
  ahead: number;
  behind: number;
  tracking: string | null;
}

interface GitStatusStore {
  /** Total changed files count per project (staged + unstaged + untracked) */
  counts: Map<string, number>;
  /** Per-file git status for tree decorations: projectName → (filePath → status) */
  fileStatuses: Map<string, FileStatusMap>;
  /** Per-folder aggregate status: projectName → (folderPath → status) */
  folderStatuses: Map<string, Map<string, GitFileStatus>>;
  /** Branch/ahead/behind per project (status bar). */
  meta: Map<string, GitMeta>;

  setCount: (projectName: string, count: number) => void;
  setFileStatuses: (projectName: string, data: GitStatus) => void;
  setMeta: (projectName: string, data: GitStatus) => void;
}

/**
 * Compute per-file status map from GitStatus response.
 * Priority: staged > unstaged > untracked.
 */
function buildFileStatusMap(data: GitStatus): FileStatusMap {
  const map: FileStatusMap = new Map();
  // Untracked first (lowest priority)
  for (const path of data.untracked) {
    map.set(path, "U");
  }
  // Unstaged overrides untracked
  for (const change of data.unstaged) {
    const status = change.status === "?" ? "U" : change.status as GitFileStatus;
    map.set(change.path, status);
  }
  // Staged overrides unstaged
  for (const change of data.staged) {
    const status = change.status === "?" ? "U" : change.status as GitFileStatus;
    map.set(change.path, status);
  }
  return map;
}

/**
 * Compute folder aggregate statuses from file statuses.
 * A folder gets the "most significant" status of any descendant.
 * Priority: D > A > M > R > C > U
 */
function buildFolderStatusMap(fileMap: FileStatusMap): Map<string, GitFileStatus> {
  const priority: Record<GitFileStatus, number> = { D: 5, A: 4, M: 3, R: 2, C: 1, U: 0 };
  const folders = new Map<string, GitFileStatus>();

  for (const [filePath, status] of fileMap) {
    const parts = filePath.split("/");
    // Walk parent paths: "src", "src/web", "src/web/hooks"
    for (let i = 1; i < parts.length; i++) {
      const folderPath = parts.slice(0, i).join("/");
      const existing = folders.get(folderPath);
      if (!existing || priority[status] > priority[existing]) {
        folders.set(folderPath, status);
      }
    }
  }
  return folders;
}

export const useGitStatusStore = create<GitStatusStore>()((set) => ({
  counts: new Map(),
  fileStatuses: new Map(),
  folderStatuses: new Map(),
  meta: new Map(),

  setCount: (projectName, count) => {
    set((state) => {
      if (state.counts.get(projectName) === count) return state;
      const next = new Map(state.counts);
      next.set(projectName, count);
      return { counts: next };
    });
  },

  setFileStatuses: (projectName, data) => {
    const fileMap = buildFileStatusMap(data);
    const folderMap = buildFolderStatusMap(fileMap);
    set((state) => {
      const nextFile = new Map(state.fileStatuses);
      nextFile.set(projectName, fileMap);
      const nextFolder = new Map(state.folderStatuses);
      nextFolder.set(projectName, folderMap);
      return { fileStatuses: nextFile, folderStatuses: nextFolder };
    });
  },

  setMeta: (projectName, data) => {
    set((state) => {
      const prev = state.meta.get(projectName);
      if (prev && prev.branch === data.current && prev.ahead === data.ahead &&
          prev.behind === data.behind && prev.tracking === data.tracking) {
        return state;
      }
      const next = new Map(state.meta);
      next.set(projectName, {
        branch: data.current,
        ahead: data.ahead,
        behind: data.behind,
        tracking: data.tracking,
      });
      return { meta: next };
    });
  },
}));

/**
 * One status fetch pushed into the store: the badge count, the tree decorations
 * and the status bar's branch, all from the same answer.
 *
 * A function rather than only the poller's body because a checkout has to land
 * at once — leaving the branch name in the status bar naming the branch the
 * user just left, for up to ten seconds, reads as a checkout that did not work.
 */
export async function refreshGitStatus(
  projectName: string,
  gitUrl: (suffix: string) => string,
  rebaseStatus: (status: GitStatus) => GitStatus,
  onNotRepo?: () => void,
): Promise<void> {
  const { setCount, setFileStatuses, setMeta } = useGitStatusStore.getState();
  try {
    const data = await api.get<GitStatus>(gitUrl("/status"));
    setCount(
      projectName,
      data.staged.length + data.unstaged.length + data.untracked.length,
    );
    // The tree decorates nodes by project-relative path, and git answered in
    // the repository's terms — which for a subfolder is one directory short.
    setFileStatuses(projectName, rebaseStatus(data));
    setMeta(projectName, data);
  } catch (e) {
    // The badge keeps its last-known value. "Not a git repository" is the one
    // answer that will not change by asking again, so the caller stops asking.
    if (isNotAGitRepoError(e)) onNotRepo?.();
  }
}

/** How long after a `git:changed` the status is read, so a burst of writes costs one read. */
const CHANGED_DELAY_MS = 300;

/**
 * Polls git status in the background so sidebar badge + file decorations stay fresh.
 * Skips polling when GitStatusPanel is mounted (it has its own 5s poll).
 *
 * Every write made through PPM's git routes — a push from the Git Graph, a checkout from the
 * branch picker — is read again at once (`git:changed`): on the poll alone the status bar kept
 * the old ahead/behind for up to ten seconds after a sync had finished. The Git Graph's own
 * menus run git themselves and are still read at the next poll.
 */
export function useGitChangesPoller(
  projectName: string | undefined,
  skip?: boolean,
) {
  // The project folder is not always the repository — see `use-git-repo`.
  const { repo, noRepo, gitUrl, rebaseStatus, reportNotRepo } = useGitRepo(projectName);

  const poll = useCallback(async () => {
    if (!projectName || !repo || noRepo) return;
    await refreshGitStatus(projectName, gitUrl, rebaseStatus, () => reportNotRepo(repo));
  }, [projectName, repo, noRepo, gitUrl, rebaseStatus, reportNotRepo]);

  useEffect(() => {
    // No interval at all for a folder git refused: one that only returns early
    // would still wake the tab every ten seconds for nothing.
    if (skip || noRepo) return;
    poll();
    const interval = setInterval(poll, 10_000);
    let soon: ReturnType<typeof setTimeout> | undefined;
    const ours = (e: Event) => {
      if ((e as CustomEvent<{ projectName?: string }>).detail?.projectName !== projectName) return;
      clearTimeout(soon);
      soon = setTimeout(() => void poll(), CHANGED_DELAY_MS);
    };
    window.addEventListener("git:changed", ours);
    return () => {
      clearInterval(interval);
      clearTimeout(soon);
      window.removeEventListener("git:changed", ours);
    };
  }, [poll, skip, noRepo, projectName]);
}
