/**
 * Branch Review — a whole branch's changes as one reviewable list.
 *
 * The surface this exists for: a feature branch with a dozen commits, where
 * opening each commit in turn shows the same file several times in states that
 * were never meant to be read on their own. This shows the end state of every
 * file against where the branch left the base, once.
 *
 * Two things are load-bearing and easy to get wrong:
 *
 * - Every file is opened at `mergeBase`, the commit the server measured the
 *   list against — never at `base` itself. The base branch keeps moving while a
 *   branch is in review, and diffing against its tip renders the base's own
 *   later commits as deletions inside the branch's review.
 * - Paths from the git API are **repository**-relative, and `DiffViewer` takes
 *   **project**-relative ones (it rebases them back itself). A project whose
 *   root is a container of checkouts is where those differ, and handing the
 *   viewer the wrong one shows an empty diff for a file that plainly exists.
 */
import { useCallback, useEffect, useMemo, useState } from "react";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { usePanelStore } from "@/stores/panel-store";
import { DiffViewer } from "@/components/editor/diff-viewer";
import { Button } from "@/components/ui/button";
import { ScrollArea } from "@/components/ui/scroll-area";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { GitRepoBar, GitRepoChoice, GitNoRepo } from "@/components/git/git-repo-picker";
import { buildTree, compactTree } from "@/lib/git-file-tree";
import { TreeRow } from "./branch-review-tree-row";
import { useBranchComparison } from "./use-branch-comparison";
import { useReviewedFiles } from "./use-reviewed-files";
import { StartEllipsis } from "@/components/ui/start-ellipsis";
import { BranchSelect } from "@/components/git/branch-select";
import { FileText, Loader2, RefreshCw, ListChecks, ArrowRight, Plus } from "@/lib/icons";
import { openNewComparison } from "@/lib/open-branch-review";
import { firstReviewable, nextUnreviewed, reviewedCount } from "@/lib/branch-review-state";

interface BranchReviewTabProps {
  metadata?: Record<string, unknown>;
  tabId?: string;
}

export function BranchReviewTab({ metadata, tabId }: BranchReviewTabProps) {
  const {
    projectName, gitRepo, repo, repoMissing, branches, base, head, headCheckedOut, diff, error, loading,
    includeUncommitted, offersUncommitted, chooseRepo, setBase, setHead, setIncludeUncommitted, reload,
  } = useBranchComparison(metadata, tabId);
  const isMobile = useIsMobile();
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [collapsed, setCollapsed] = useState<Set<string>>(new Set());
  const [listOpen, setListOpen] = useState(false);

  // What the list compares is what the server says it compared, never what the box says.
  const withUncommitted = diff?.uncommitted === true;
  const files = useMemo(() => diff?.files ?? [], [diff]);
  const byPath = useMemo(() => new Map(files.map((f) => [f.path, f])), [files]);

  // The open file stays open across reads, while it is still in the list.
  useEffect(() => {
    if (!diff) return;
    setSelectedPath((open) =>
      open && diff.files.some((f) => f.path === open) ? open : firstReviewable(diff.files)?.path ?? null,
    );
  }, [diff]);

  const { reviewed, key: stateKey, toggle, markAll } = useReviewedFiles({
    projectName,
    base,
    head,
    repoRelative: gitRepo.isNested ? repo?.relative : undefined,
    // Pruning needs the whole list of a comparison. The checked-out branch has two lists (with untracked files and without),
    // and pruning by the shorter one would drop the longer one's ticks.
    pruneBy: diff && !withUncommitted && !headCheckedOut ? diff.files : null,
  });

  // Which directories are folded describes one file tree. Carrying it into the
  // next comparison collapses paths that are not the same paths, so a review
  // opens with folders shut for reasons belonging to the review before it.
  useEffect(() => { setCollapsed(new Set()); }, [stateKey]);

  const doneCount = useMemo(() => reviewedCount(reviewed, files), [reviewed, files]);

  // `buildTree` speaks the Source Control panel's shape; only path and status
  // are read from it, and `T` (a mode-only change) has no equivalent there.
  const tree = useMemo(
    () => compactTree(buildTree(files.map((f) => ({
      path: f.path,
      status: f.status === "T" ? "M" : f.status,
    })))),
    [files],
  );

  const selected = selectedPath ? byPath.get(selectedPath) ?? null : null;

  const goToNextUnreviewed = useCallback(() => {
    const next = nextUnreviewed(reviewed, files, selectedPath);
    if (next) {
      setSelectedPath(next.path);
      setListOpen(false);
    }
  }, [reviewed, files, selectedPath]);

  const newComparison = () => {
    const tab = Object.values(usePanelStore.getState().panels).flatMap((p) => p.tabs).find((t) => t.id === tabId);
    if (tab) openNewComparison(tab.metadata ?? {}, tab.title);
  };

  if (gitRepo.noRepo) return <GitNoRepo onReload={gitRepo.reload} />;
  if (gitRepo.needsPick || repoMissing) return <GitRepoChoice repos={gitRepo.repos} onChoose={chooseRepo} />;

  const emptyText = withUncommitted
    ? `${head} has no changes since it branched from ${base}, including uncommitted ones.`
    : `${head || "This branch"} has no changes since it branched from ${base || "the base"}. Uncommitted changes are not part of a branch review.`;

  const fileList = (
    <ScrollArea className="h-full">
      <div className="py-1">
        {files.length === 0 && !loading && (
          <div className="px-3 py-6 text-center text-xs text-text-3">
            {error ? "—" : emptyText}
          </div>
        )}
        {tree.map((node) => (
          <TreeRow
            key={node.fullPath}
            node={node}
            depth={0}
            byPath={byPath}
            reviewed={reviewed}
            selectedPath={selectedPath}
            collapsed={collapsed}
            onToggleCollapse={(path) => setCollapsed((c) => {
              const next = new Set(c);
              if (next.has(path)) next.delete(path); else next.add(path);
              return next;
            })}
            onSelect={(path) => { setSelectedPath(path); setListOpen(false); }}
            onToggleReviewed={toggle}
          />
        ))}
        {!!diff?.omitted && (
          // Said rather than silently dropped: a list that simply ends looks
          // like a branch with fewer changes than it has, and the count is the
          // only clue that reviewing this one file-by-file is the wrong tool.
          <div className="px-3 py-3 text-center text-xs text-text-3">
            {diff.omitted.toLocaleString()} more {diff.omitted === 1 ? "file" : "files"} not listed.
          </div>
        )}
      </div>
    </ScrollArea>
  );

  return (
    <div className="flex flex-col h-full overflow-hidden bg-bg">
      {gitRepo.isNested && repo && (
        <GitRepoBar repo={repo} repos={gitRepo.repos} onChoose={chooseRepo} />
      )}

      {/*
        A searchable picker rather than a native `<select>`: the list is the
        whole problem here — hundreds of branches, all sharing a prefix — and a
        native picker cannot be filtered. See `branch-select.tsx`.
      */}
      <div className="flex items-center gap-2 px-2 py-1.5 border-b border-border shrink-0 flex-wrap">
        <BranchSelect
          value={base}
          branches={branches}
          onChange={setBase}
          label="Base branch"
          testId="branch-review-base"
          className="max-w-[38%]"
        />
        <ArrowRight className="size-3.5 text-text-3 shrink-0" />
        <BranchSelect
          value={head}
          branches={branches}
          onChange={setHead}
          label="Branch to review"
          testId="branch-review-head"
          className="max-w-[38%]"
        />

        {offersUncommitted && (
          <label className="flex min-h-11 cursor-pointer select-none items-center gap-1.5 text-xs text-text-2 md:min-h-0">
            <input
              type="checkbox"
              className="size-3.5 accent-primary"
              checked={includeUncommitted}
              onChange={(e) => setIncludeUncommitted(e.target.checked)}
            />
            Include uncommitted changes
          </label>
        )}
        {offersUncommitted && includeUncommitted && diff?.uncommitted === false && (
          <span className="text-xs text-text-3">Uncommitted changes are not available for this folder.</span>
        )}

        <div className="ml-auto flex items-center gap-2">
          <span className="text-xs text-text-2 tabular-nums" data-testid="branch-review-progress">
            {doneCount}/{files.length} reviewed
          </span>
          <Button
            variant="ghost"
            size="icon-xs"
            title={doneCount === files.length && files.length > 0 ? "Clear all" : "Mark all reviewed"}
            disabled={files.length === 0}
            onClick={() => markAll(files, doneCount !== files.length)}
          >
            <ListChecks className="size-3.5" />
          </Button>
          <Button variant="ghost" size="icon-xs" title="New comparison" onClick={newComparison}>
            <Plus className="size-3.5" />
          </Button>
          <Button variant="ghost" size="icon-xs" title="Reload" onClick={reload}>
            <RefreshCw className={loading ? "animate-spin" : ""} />
          </Button>
        </div>
      </div>

      {error && (
        <div className="px-3 py-1.5 text-xs text-destructive bg-destructive/10 shrink-0">{error}</div>
      )}

      <div className="flex-1 flex min-h-0">
        {!isMobile && (
          <div className="w-72 shrink-0 border-r border-border flex flex-col min-h-0">
            {fileList}
          </div>
        )}

        <div className="flex-1 min-w-0 flex flex-col">
          {selected ? (
            <DiffViewer
              // Remount per file: the viewer keys its fetch off the props it was
              // mounted with, and a shared instance would keep the previous
              // file's contents while the next one loads.
              // A working file is read again when its blob moves.
              key={`${selected.path}:${diff?.mergeBase}:${diff?.headCommit}${withUncommitted ? `:${selected.blob}` : ""}`}
              metadata={{
                filePath: gitRepo.projectFile(selected.path),
                projectName,
                ref1: diff?.mergeBase,
                // With uncommitted changes the right side is the file on disk (no `ref2`). Otherwise the resolved commit,
                // never `head` itself: a ref name moves, and a commit landing mid-review would show the new tip beside a
                // row whose counts and blob id describe the old one.
                ...(withUncommitted ? { fresh: true } : { ref2: diff?.headCommit }),
              }}
            />
          ) : (
            <div className="flex-1 flex items-center justify-center text-xs text-text-3">
              {loading ? <Loader2 className="size-4 animate-spin" /> : "Nothing to review."}
            </div>
          )}
        </div>
      </div>

      {/* Thumb zone: on a phone the file list and "next" are the two controls
          used constantly, so they sit at the bottom rather than in the header. */}
      {isMobile && (
        <div className="flex items-center gap-2 border-t border-border p-2 shrink-0">
          <Button variant="secondary" size="sm" className="flex-1 min-h-11" onClick={() => setListOpen(true)}>
            <FileText className="size-4" />
            {files.length} files
          </Button>
          <Button variant="secondary" size="sm" className="flex-1 min-h-11" onClick={goToNextUnreviewed}>
            Next unreviewed
          </Button>
        </div>
      )}

      {isMobile && (
        <BottomSheet open={listOpen} onClose={() => setListOpen(false)}>
          <div className="max-h-[70vh] overflow-hidden flex flex-col">{fileList}</div>
        </BottomSheet>
      )}

      {!isMobile && selected && (
        <div className="flex items-center gap-2 border-t border-border px-2 py-1 shrink-0">
          <StartEllipsis>{selected.path}</StartEllipsis>
          <Button variant="ghost" size="xs" onClick={goToNextUnreviewed}>
            Next unreviewed
          </Button>
        </div>
      )}
    </div>
  );
}

