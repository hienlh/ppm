/**
 * Which repository a git surface is looking at, when the project is not one.
 *
 * A workspace folder is often a container whose *children* are the
 * repositories — a folder of checkouts, a monorepo of unrelated services. The
 * server discovers them (`GET /git/repos`) and accepts a `?repo=` scope; these
 * are the pure decisions the UI makes on top of that answer, kept out of the
 * store so they can be tested without React.
 *
 * Two rules are load-bearing:
 *
 * - **The parameter is omitted when the repository *is* the project root.**
 *   Every URL for an ordinary single-repo project stays byte-identical to what
 *   it was, so nothing about the common case can regress on this path.
 * - **A file outside the chosen repository resolves to `null`, not to a
 *   best-effort path.** `git blame -- ../docs/x.md` does not error usefully; it
 *   answers about a path the repository does not track, or reports the file as
 *   untracked, and the annotation quietly shows nothing rather than saying why.
 */
import { NOT_A_GIT_REPO_CODE } from "../../shared/git-not-a-repo";

export interface GitRepoCandidate {
  path: string;
  name: string;
  /** Path relative to the project root; `.` when it is the root. */
  relative: string;
}

export interface GitRepoDiscovery {
  root: string;
  rootIsRepo: boolean;
  repos: GitRepoCandidate[];
}

/**
 * The repository to run git in, or `null` when the answer is not yet decided.
 *
 * A single candidate is chosen without asking: a picker offering one option is
 * a click that cannot go any other way.
 */
export function resolveRepo(
  discovery: GitRepoDiscovery | undefined,
  chosen: string | undefined,
): GitRepoCandidate | null {
  if (!discovery) return null;
  if (discovery.rootIsRepo) return discovery.repos[0] ?? null;
  if (chosen) {
    const match = discovery.repos.find((r) => r.path === chosen);
    if (match) return match;
  }
  return discovery.repos.length === 1 ? discovery.repos[0]! : null;
}

/**
 * The repository a file belongs to, whatever the panels have chosen.
 *
 * A file-scoped question — blame, above all — has exactly one right answer: the
 * repository whose working tree holds the file. Going by the user's choice
 * instead left blame silent in a container folder until the right repository
 * happened to be picked in Source Control, and with no choice at all it ran git
 * in the container itself, which is not a repository.
 *
 * The innermost candidate wins, though discovery does not descend into a found
 * repository today, so two never nest. `null` before discovery answers, and for
 * a file under no repository.
 */
export function repoContainingFile(
  discovery: GitRepoDiscovery | undefined,
  projectRelative: string,
): GitRepoCandidate | null {
  if (!discovery) return null;
  const path = projectRelative.replace(/^\.?\//, "");
  let best: GitRepoCandidate | null = null;
  for (const repo of discovery.repos) {
    const contains = repo.relative === "." || path === repo.relative || path.startsWith(`${repo.relative}/`);
    if (!contains) continue;
    if (!best || best.relative === "." || repo.relative.length > best.relative.length) best = repo;
  }
  return best;
}

/** Where a file-scoped git call goes: `repo` as its `repo=`, `path` as its file. */
export interface FileGitScope {
  /** `null` means no `repo=` at all — git runs in the project folder. */
  repo: GitRepoCandidate | null;
  /** The file, relative to wherever git runs. */
  path: string;
}

/**
 * The scope for one file's git call — blame, the file diff, a blob.
 *
 * The file's own repository when discovery found it. When discovery found no
 * repository anywhere, the call goes out unscoped as it always did: a project
 * folder *inside* a repository (`<repo>/packages/web`) has no `.git` of its own
 * and none below it, yet git run there finds the enclosing repository and
 * answers. Refusing that case would take blame away from a layout that had it.
 *
 * `undefined` while discovery has not answered — not yet known, so a caller
 * waits rather than guessing. `null` for a file under none of the repositories
 * discovery did find: there is nothing to ask git.
 */
export function fileGitScope(
  discovery: GitRepoDiscovery | undefined,
  projectRelative: string,
): FileGitScope | null | undefined {
  if (!discovery) return undefined;
  const repo = repoContainingFile(discovery, projectRelative);
  if (repo) return { repo, path: repoRelativePath(projectRelative, repo) ?? "" };
  if (hasNoRepo(discovery)) return { repo: null, path: repoRelativePath(projectRelative, null) ?? "" };
  return null;
}

/** True when there is a choice to make and it has not been made. */
export function needsPick(
  discovery: GitRepoDiscovery | undefined,
  chosen: string | undefined,
): boolean {
  if (!discovery || discovery.rootIsRepo) return false;
  return discovery.repos.length > 1 && !resolveRepo(discovery, chosen);
}

/** True when nothing under the project is a repository at all. */
export function hasNoRepo(discovery: GitRepoDiscovery | undefined): boolean {
  return !!discovery && !discovery.rootIsRepo && discovery.repos.length === 0;
}

/**
 * The key a "not a git repository" answer is remembered under: the `repo=` the
 * request carried, or `.` for none. Unscoped and root-scoped calls build the same
 * URL (`withRepoParam` drops the root), so they share one answer as well.
 */
export function repoScopeKey(repo: GitRepoCandidate | null): string {
  return !repo || repo.relative === "." ? "." : repo.path;
}

/**
 * True when a git route answered that its folder is not a git repository
 * (`409`, `code: NOT_A_GIT_REPO`, or the `?repo=` guard's 400 with that code).
 * Duck-typed on `code` so this module stays free of the API client.
 */
export function isNotAGitRepoError(error: unknown): boolean {
  return (error as { code?: unknown } | null)?.code === NOT_A_GIT_REPO_CODE;
}

/**
 * Add `repo=` to a git URL, unless the repository is the project root — in
 * which case the URL is left exactly as it was before any of this existed.
 */
export function withRepoParam(url: string, repo: GitRepoCandidate | null): string {
  if (!repo || repo.relative === ".") return url;
  const separator = url.includes("?") ? "&" : "?";
  return `${url}${separator}repo=${encodeURIComponent(repo.path)}`;
}

/**
 * Rebase a project-relative file path onto the chosen repository.
 *
 * `null` means the file is not inside it — the caller has nothing to ask git.
 */
export function repoRelativePath(
  projectRelative: string,
  repo: GitRepoCandidate | null,
): string | null {
  const path = projectRelative.replace(/^\.?\//, "");
  if (!repo || repo.relative === ".") return path;
  const prefix = `${repo.relative}/`;
  if (path === repo.relative) return "";
  if (!path.startsWith(prefix)) return null;
  return path.slice(prefix.length);
}

/**
 * The inverse: a path git reported, expressed relative to the project.
 *
 * `git status` run inside the repository names files relative to *it*, and a
 * tab's `filePath` is relative to the project — so opening a changed file from
 * the panel without this lands one directory too high and the editor shows an
 * empty buffer for a file that plainly exists.
 */
export function projectRelativePath(
  repoRelative: string,
  repo: GitRepoCandidate | null,
): string {
  const path = repoRelative.replace(/^\.?\//, "");
  if (!repo || repo.relative === ".") return path;
  return path ? `${repo.relative}/${path}` : repo.relative;
}

/** The shape of `GitStatus` this module needs, without importing it. */
export interface StatusPaths {
  staged: { path: string; oldPath?: string }[];
  unstaged: { path: string; oldPath?: string }[];
  untracked: string[];
}

/**
 * A status answer, with its paths moved into the project's terms.
 *
 * Only for the *file tree*, which decorates nodes keyed by project-relative
 * path. The panel's own copy stays as git reported it, because that is what
 * `stage`, `unstage`, `discard` and the hunk picker send straight back — a
 * rebased path there would name a file the repository does not have.
 */
export function rebaseStatusPaths<T extends StatusPaths>(
  status: T,
  repo: GitRepoCandidate | null,
): T {
  if (!repo || repo.relative === ".") return status;
  const move = (path: string): string => projectRelativePath(path, repo);
  const moveFile = <F extends { path: string; oldPath?: string }>(file: F): F => ({
    ...file,
    path: move(file.path),
    ...(file.oldPath ? { oldPath: move(file.oldPath) } : {}),
  });
  return {
    ...status,
    staged: status.staged.map(moveFile),
    unstaged: status.unstaged.map(moveFile),
    untracked: status.untracked.map(move),
  };
}

/**
 * Whether an extension command's path argument should be the repository rather
 * than the project folder.
 *
 * Every dispatch site hands over the active project's path, and for anything
 * that is not running git that is still the right answer — an extension was
 * told about a workspace folder, not about one checkout inside it. Only the git
 * views are re-pointed, and they are recognised by their command namespace, so
 * another extension opts in the same way.
 */
export function commandRunsGit(command: string): boolean {
  return command.startsWith("git-graph.");
}
