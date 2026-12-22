/**
 * The two ways a user opens a Branch Review tab: Source Control's "Review branch…" and the tab's own "New comparison".
 */
import { api } from "@/lib/api-client";
import { usePanelStore } from "@/stores/panel-store";
import { DOCK_PANEL_ID, isWindowPanelId } from "@/stores/panel-utils";
import { branchReviewTitle, defaultBase, lacksPair, newReviewId, showsPair } from "./branch-review-tabs";
import type { GitBranch } from "../../types/git";

/** An open tab that `matches`, among the grid's panels, the dock and the floating windows. */
function findReviewTab(matches: (metadata: Record<string, unknown> | undefined) => boolean) {
  const { panels, grid, isMobile } = usePanelStore.getState();
  const onScreen = [...grid.flat(), DOCK_PANEL_ID];
  if (!isMobile()) onScreen.push(...Object.keys(panels).filter(isWindowPanelId));
  for (const id of onScreen) {
    const tab = panels[id]?.tabs.find((t) => t.type === "branch-review" && matches(t.metadata));
    if (tab) return tab;
  }
  return undefined;
}

function open(metadata: Record<string, unknown>, title: string): void {
  usePanelStore.getState().openTab({
    type: "branch-review",
    title,
    projectId: metadata.projectName as string,
    closable: true,
    metadata,
  });
}

/**
 * Opens the default comparison (main or master ← the checked-out branch) of the repository Source Control shows, or brings the
 * tab already showing it to the front.
 *
 * `repoUrl` is that repository's `gitUrl`; `repo` and `repoRelative` are given only when the project root is not a repository.
 */
export async function openBranchReview(
  projectName: string,
  repoUrl: (suffix: string) => string,
  repo?: { path: string; relative: string },
): Promise<void> {
  let base = "";
  let head = "";
  try {
    const branches = await api.get<GitBranch[]>(repoUrl("/branches"));
    head = branches.find((b) => b.current)?.name ?? "";
    base = defaultBase(branches, head || undefined);
  } catch {
    // The tab reads the branches itself and says what went wrong.
  }
  // Switched project meanwhile: the tab would land in the other project's panel, where its bar hides it.
  if (usePanelStore.getState().currentProject !== projectName) return;
  // With no whole pair (the only branch is the base itself, or HEAD is detached) a second press goes back to the first tab.
  const found = findReviewTab((metadata) =>
    base && head
      ? showsPair(metadata, { projectName, repo: repo?.path, base, head })
      : lacksPair(metadata, projectName, repo?.path),
  );
  // `openTab` focuses the tab holding this id wherever it is on screen.
  if (found) return open(found.metadata ?? {}, found.title);
  open(
    { projectName, reviewId: newReviewId(), ...(repo ? { repo: repo.path } : {}), ...(base && head ? { base, head } : {}) },
    base && head ? branchReviewTitle(base, head, repo?.relative) : "Branch Review",
  );
}

/** A second tab on the same comparison, whose pickers are then changed without losing the first. */
export function openNewComparison(metadata: Record<string, unknown>, title: string): void {
  const { aiOpenAt: _call, lastActiveAt: _seen, ...rest } = metadata;
  open({ ...rest, reviewId: newReviewId() }, title);
}
