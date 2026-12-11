/**
 * The repository a git surface should talk to, and the ways to address it.
 *
 * `gitUrl` builds a project-scoped git URL carrying the `repo=` scope of the
 * repository the panels are pointed at (status, log, graph, worktrees, and the
 * hunks and staging that act on what those panels list).
 *
 * A call about one file — blame, a file's diff, a blob — goes through
 * `fileScope` and `fileGitUrl` instead: a file has exactly one repository,
 * whatever Source Control is pointed at.
 *
 * For a project that *is* a repository — nearly all of them — every URL this
 * returns is byte-identical to what the call site built before, and every file
 * path is unchanged. That is deliberate: the container-folder case must not be
 * able to regress the ordinary one.
 */
import { useCallback, useEffect, useMemo } from "react";
import { projectUrl } from "@/lib/api-client";
import { useGitRepoStore } from "@/stores/git-repo-store";
import {
  hasNoRepo,
  needsPick,
  projectRelativePath,
  rebaseStatusPaths,
  fileGitScope,
  repoScopeKey,
  resolveRepo,
  withRepoParam,
  type FileGitScope,
  type GitRepoCandidate,
  type StatusPaths,
} from "@/lib/git-repo-scope";

export interface UseGitRepo {
  /** The resolved repository, or null while loading / awaiting a choice. */
  repo: GitRepoCandidate | null;
  /** Every repository under the project, for a picker. */
  repos: GitRepoCandidate[];
  /** True when the project root is not a repository but something under it is. */
  isNested: boolean;
  /** True when there is a choice to make and it has not been made. */
  needsPick: boolean;
  /**
   * True when nothing under the project is a repository — or when git itself
   * answered that the repository the panels point at is not one. Pollers stop
   * on it; "Scan again" (`reload`) clears the second kind.
   */
  noRepo: boolean;
  /** `gitUrl("/status")`, `gitUrl("/graph?max=50")` — scope included. */
  gitUrl: (suffix: string) => string;
  /**
   * Where a call about this one file goes, regardless of the choice. `undefined`
   * while discovery is pending, `null` when no repository holds the file.
   */
  fileScope: (projectRelative: string) => FileGitScope | null | undefined;
  /**
   * A git URL scoped to a `fileScope` answer's `repo` (`null`: no `repo=`). Its
   * identity follows the project only, so an effect depending on it does not
   * re-run when the choice changes.
   */
  fileGitUrl: (suffix: string, repo: GitRepoCandidate | null) => string;
  /** Repository-relative → project-relative, for paths git reported. */
  projectFile: (repoRelative: string) => string;
  /** A status answer with its paths in the project's terms, for the file tree. */
  rebaseStatus: <T extends StatusPaths>(status: T) => T;
  choose: (repoPath: string) => void;
  reload: () => void;
  /**
   * Record a "not a git repository" answer (`isNotAGitRepoError`) for a call
   * scoped to `repo` (`null`: no `repo=`), so nothing asks that folder again.
   */
  reportNotRepo: (repo: GitRepoCandidate | null) => void;
}

/**
 * `pinned` points this one surface at a repository of its own without touching the device's choice:
 * the Branch Review tab the AI's `open_branch_review` opened on a named repository. A pin no longer
 * among the discovered repositories is ignored, so the surface falls back to the choice rather than
 * asking for a pick its own picker could not satisfy.
 */
export function useGitRepo(projectName: string | undefined, pinned?: string): UseGitRepo {
  const discovery = useGitRepoStore((s) => (projectName ? s.discovery[projectName] : undefined));
  const storeChoice = useGitRepoStore((s) => (projectName ? s.chosen[projectName] : undefined));
  const chosen = pinned && discovery?.repos.some((r) => r.path === pinned) ? pinned : storeChoice;
  const load = useGitRepoStore((s) => s.load);
  const chooseInStore = useGitRepoStore((s) => s.choose);
  const notRepo = useGitRepoStore((s) => (projectName ? s.notRepo[projectName] : undefined));
  const markNotRepo = useGitRepoStore((s) => s.markNotRepo);

  useEffect(() => {
    if (projectName) void load(projectName);
  }, [projectName, load]);

  const repo = resolveRepo(discovery, chosen);
  const repoRefused = !!repo && !!notRepo?.[repoScopeKey(repo)];

  const gitUrl = useCallback(
    (suffix: string) => withRepoParam(`${projectUrl(projectName ?? "")}/git${suffix}`, repo),
    [projectName, repo],
  );

  const fileScope = useCallback(
    (projectRelative: string) => {
      const scope = fileGitScope(discovery, projectRelative);
      // Git already said this folder is no repository: nothing to ask it about.
      return scope && notRepo?.[repoScopeKey(scope.repo)] ? null : scope;
    },
    [discovery, notRepo],
  );

  const fileGitUrl = useCallback(
    (suffix: string, repo: GitRepoCandidate | null) =>
      withRepoParam(`${projectUrl(projectName ?? "")}/git${suffix}`, repo),
    [projectName],
  );

  const projectFile = useCallback(
    (repoRelative: string) => projectRelativePath(repoRelative, repo),
    [repo],
  );

  const rebaseStatus = useCallback(
    <T extends StatusPaths>(status: T) => rebaseStatusPaths(status, repo),
    [repo],
  );

  const choose = useCallback(
    (path: string) => {
      if (projectName) chooseInStore(projectName, path);
    },
    [projectName, chooseInStore],
  );

  const reload = useCallback(() => {
    if (projectName) void load(projectName, true);
  }, [projectName, load]);

  const reportNotRepo = useCallback(
    (scoped: GitRepoCandidate | null) => {
      if (projectName) markNotRepo(projectName, repoScopeKey(scoped));
    },
    [projectName, markNotRepo],
  );

  // Memoised because call sites name `gitRepo` itself in a dependency array —
  // a fresh object literal every render would re-create their `useCallback`s
  // every render, and an effect depending on one of those would re-fetch in a
  // loop. Every field is already stable: the store's own values, or a
  // `useCallback` keyed on the resolved repo.
  //
  // The store's in-flight flag used to be one of them. It went false → true →
  // false on every mount and nothing ever read it, so all it did was hand every
  // consumer three identities where one would do — and fire the first
  // `git blame`, `git status` and file diff three times. It is gone from the
  // store entirely now rather than merely left out here. The two identities
  // that remain are the ones that mean something: before discovery answers,
  // and after.
  return useMemo(
    () => ({
      repo,
      repos: discovery?.repos ?? [],
      isNested: !!discovery && !discovery.rootIsRepo && discovery.repos.length > 0,
      needsPick: needsPick(discovery, chosen),
      noRepo: hasNoRepo(discovery) || repoRefused,
      gitUrl,
      fileScope,
      fileGitUrl,
      projectFile,
      rebaseStatus,
      choose,
      reload,
      reportNotRepo,
    }),
    [repo, discovery, chosen, repoRefused, gitUrl, fileScope, fileGitUrl, projectFile, rebaseStatus, choose, reload, reportNotRepo],
  );
}
