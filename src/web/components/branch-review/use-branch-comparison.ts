/**
 * What one Branch Review tab is comparing, and the reads that answer it.
 *
 * The tab's metadata is the whole choice (repository, pair, whether uncommitted changes are in), so two tabs never move each
 * other and a tab comes back as it was after a reload. Nothing here writes Source Control's choice of repository.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { api } from "@/lib/api-client";
import { useGitRepo } from "@/hooks/use-git-repo";
import { usePanelStore } from "@/stores/panel-store";
import { DOCK_PANEL_ID, isWindowPanelId } from "@/stores/panel-utils";
import { branchReviewTitle, createReloader, defaultBase, type Reloader } from "@/lib/branch-review-tabs";
import type { BranchDiff, GitBranch } from "../../../types/git";

const text = (value: unknown): string => (typeof value === "string" ? value : "");

/** Changes a tab's metadata, on top of what the tab holds now. An `undefined` value removes its key. */
function writeTab(tabId: string | undefined, patch: Record<string, unknown>, title?: string): void {
  if (!tabId) return;
  const store = usePanelStore.getState();
  const tab = Object.values(store.panels).flatMap((p) => p.tabs).find((t) => t.id === tabId);
  if (!tab) return;
  const metadata: Record<string, unknown> = { ...tab.metadata, ...patch };
  for (const [key, value] of Object.entries(patch)) if (value === undefined) delete metadata[key];
  store.updateTab(tabId, { metadata, ...(title ? { title } : {}) });
}

/** Whether the tab is the one its panel shows, on a page that is in front. A hidden tab keeps its size, so nothing can watch it. */
function useTabVisible(tabId: string | undefined): boolean {
  const shown = usePanelStore((s) => {
    if (!tabId) return true;
    const ids = [...s.grid.flat(), ...Object.keys(s.panels).filter(isWindowPanelId), ...(s.dock.visible ? [DOCK_PANEL_ID] : [])];
    return ids.some((id) => s.panels[id]?.activeTabId === tabId);
  });
  const [pageVisible, setPageVisible] = useState(() => document.visibilityState !== "hidden");
  useEffect(() => {
    const change = () => setPageVisible(document.visibilityState !== "hidden");
    document.addEventListener("visibilitychange", change);
    return () => document.removeEventListener("visibilitychange", change);
  }, []);
  return shown && pageVisible;
}

export function useBranchComparison(metadata: Record<string, unknown> | undefined, tabId: string | undefined) {
  const projectName = metadata?.projectName as string | undefined;
  const repoMeta = text(metadata?.repo) || undefined;
  const base = text(metadata?.base);
  const head = text(metadata?.head);
  const includeUncommitted = metadata?.uncommitted === true;
  // A later `open_branch_review` on this tab moves it: read again.
  const aiOpenAt = metadata?.aiOpenAt;

  const gitRepo = useGitRepo(projectName, repoMeta);
  // The tab names a repository this folder no longer has. It asks, rather than showing another one's branches as this one's.
  const repoMissing = gitRepo.isNested && !!repoMeta && !gitRepo.repos.some((r) => r.path === repoMeta);
  const repo = repoMissing ? null : gitRepo.repo;
  const repoPath = repo?.path;
  const visible = useTabVisible(tabId);
  const title = usePanelStore((s) => {
    for (const panel of Object.values(s.panels)) {
      const tab = panel.tabs.find((t) => t.id === tabId);
      if (tab) return tab.title;
    }
    return undefined;
  });

  // `read` is false for a list kept, or left empty, because the latest read of it failed.
  const [branches, setBranches] = useState<{ repo: string; list: GitBranch[]; read: boolean } | null>(null);
  const [branchesError, setBranchesError] = useState<string | null>(null);
  const branchesRequest = useRef<AbortController | null>(null);

  // Every read here carries a signal, so it never joins an identical request that started before the change it is meant to see.
  const readBranches = useCallback(async () => {
    if (!repoPath) return;
    branchesRequest.current?.abort();
    const request = new AbortController();
    branchesRequest.current = request;
    try {
      const list = await api.get<GitBranch[]>(gitRepo.gitUrl("/branches"), { signal: request.signal });
      if (request.signal.aborted) return;
      setBranches({ repo: repoPath, list, read: true });
      setBranchesError(null);
    } catch (e) {
      if (request.signal.aborted) return;
      setBranchesError(e instanceof Error ? e.message : "Could not list branches");
      // A pair the tab already names can still be compared.
      setBranches((held) => ({ repo: repoPath, list: held?.repo === repoPath ? held.list : [], read: false }));
    }
  }, [repoPath, gitRepo]);

  useEffect(() => {
    void readBranches();
    return () => branchesRequest.current?.abort();
  }, [readBranches]);

  const list = branches && branches.repo === repoPath ? branches.list : null;
  const current = list?.find((b) => b.current)?.name;
  const shownBase = base || (list ? defaultBase(list, current) : "");
  const shownHead = head || current || "";
  /** Only a checked-out branch has uncommitted changes. */
  const headCheckedOut = !!shownHead && shownHead === current;

  const url = (() => {
    if (!list || !shownBase || !shownHead) return null;
    const params = new URLSearchParams({ base: shownBase, head: shownHead });
    if (headCheckedOut) params.set("uncommitted", includeUncommitted ? "1" : "0");
    return gitRepo.gitUrl(`/branch-diff?${params}`);
  })();
  const urlRef = useRef(url);
  urlRef.current = url;
  const repoRef = useRef(repoPath);
  repoRef.current = repoPath;

  const [answer, setAnswer] = useState<{ url: string; repo: string | undefined; diff: BranchDiff } | null>(null);
  const [failure, setFailure] = useState<{ url: string; message: string } | null>(null);
  const [loading, setLoading] = useState(false);
  const diffRequest = useRef<AbortController | null>(null);
  const inFlight = useRef<Promise<void>>(Promise.resolve());

  /** Reads the comparison chosen now. The newest read is the only one allowed to write. */
  const loadDiff = useCallback((): Promise<void> => {
    diffRequest.current?.abort();
    const target = urlRef.current;
    if (!target) {
      setLoading(false);
      return Promise.resolve();
    }
    const request = new AbortController();
    diffRequest.current = request;
    const scope = repoRef.current;
    setLoading(true);
    setFailure(null);
    inFlight.current = (async () => {
      try {
        const diff = await api.get<BranchDiff>(target, { signal: request.signal });
        if (request.signal.aborted) return;
        setAnswer({ url: target, repo: scope, diff });
      } catch (e) {
        if (request.signal.aborted) return;
        setAnswer(null);
        setFailure({ url: target, message: e instanceof Error ? e.message : "Could not compare these branches" });
      } finally {
        if (!request.signal.aborted) setLoading(false);
      }
    })();
    return inFlight.current;
  }, []);

  useEffect(() => {
    void loadDiff();
  }, [url, aiOpenAt, loadDiff]);
  useEffect(() => () => diffRequest.current?.abort(), []);

  // The list for what is chosen now, or nothing: an older pair's list must not be shown or ticked under this one.
  const diff = answer && answer.url === url ? answer.diff : null;
  const error = (failure && failure.url === url ? failure.message : null) ?? branchesError;

  // The server said no where the branch list said yes: the branch may have been switched outside PPM. Once per answer.
  const readBranchesRef = useRef(readBranches);
  readBranchesRef.current = readBranches;
  useEffect(() => {
    if (answer?.diff.uncommitted === false && answer.url.includes("uncommitted=1")) void readBranchesRef.current();
  }, [answer]);

  // Following changes. Nothing polls: PPM's own writes and the file watcher say when, and a hidden tab only notes it.
  const visibleRef = useRef(visible);
  visibleRef.current = visible;
  const includeRef = useRef(includeUncommitted);
  includeRef.current = includeUncommitted;
  const stale = useRef(false);
  const reloader = useRef<Reloader | null>(null);
  useEffect(() => {
    const own = createReloader(async () => {
      if (!visibleRef.current) {
        stale.current = true;
        return;
      }
      await inFlight.current;
      await Promise.all([readBranchesRef.current(), includeRef.current ? loadDiff() : undefined]);
    });
    reloader.current = own;
    const changed = (evenWhenOff: boolean) => (event: Event) => {
      if ((event as CustomEvent<{ projectName?: string }>).detail?.projectName !== projectName) return;
      if (!includeRef.current && !evenWhenOff) return;
      if (visibleRef.current) own.poke();
      else stale.current = true;
    };
    // A git write can switch the branch, which decides whether the box is offered; an edited file cannot.
    const onGit = changed(true);
    const onFile = changed(false);
    window.addEventListener("git:changed", onGit);
    window.addEventListener("file:changed", onFile);
    return () => {
      own.dispose();
      window.removeEventListener("git:changed", onGit);
      window.removeEventListener("file:changed", onFile);
    };
  }, [projectName, loadDiff]);

  const wasVisible = useRef(visible);
  useEffect(() => {
    if (visible && !wasVisible.current && (includeRef.current || stale.current)) {
      stale.current = false;
      reloader.current?.poke();
    }
    wasVisible.current = visible;
  }, [visible]);

  // A tab with no pair, or a container tab with no repository, is given what it shows now, so it stays on it. Written only from
  // a tab someone is looking at, and only when it differs: the layout is shared with the user's other devices.
  const isNested = gitRepo.isNested;
  const relative = repo?.relative;
  useEffect(() => {
    if (!visible || !repoPath) return;
    const patch: Record<string, unknown> = {};
    if (isNested && !repoMeta) patch.repo = repoPath;
    const pair = shownBase && shownHead;
    if (pair && (!base || !head)) Object.assign(patch, { base: shownBase, head: shownHead });
    const named = pair ? branchReviewTitle(shownBase, shownHead, isNested ? relative : undefined) : undefined;
    if (Object.keys(patch).length > 0 || (named && named !== title)) writeTab(tabId, patch, named);
  }, [visible, repoPath, relative, isNested, repoMeta, base, head, shownBase, shownHead, title, tabId]);

  return {
    projectName,
    gitRepo,
    repo,
    repoMissing,
    branches: list ?? [],
    base: shownBase,
    head: shownHead,
    diff,
    /**
     * The files whose ticks may be kept while the others are forgotten, or null. That takes the whole list of the comparison: the
     * checked-out branch has two lists (with untracked files and without), so it needs the branches to have been read, to know
     * the head is another one.
     */
    pruneBy: diff && diff.uncommitted !== true && branches?.repo === repoPath && branches?.read && !headCheckedOut ? diff.files : null,
    error,
    loading,
    includeUncommitted,
    /** The box is offered only by a server that answered with the field, and stays through a failed read so it can be cleared. */
    offersUncommitted:
      headCheckedOut &&
      ((answer?.repo === repoPath && typeof answer?.diff.uncommitted === "boolean") ||
        (!!error && includeUncommitted)),
    chooseRepo: (path: string) => {
      if (path !== repoMeta) writeTab(tabId, { repo: path, base: undefined, head: undefined }, "Branch Review");
    },
    setBase: (value: string) => writeTab(tabId, { base: value }),
    setHead: (value: string) => writeTab(tabId, { head: value }),
    setIncludeUncommitted: (on: boolean) => writeTab(tabId, { uncommitted: on || undefined }),
    reload: () => {
      void readBranches();
      void loadDiff();
    },
  };
}
