/**
 * "This folder is not a git repository", as the server says it and the browser hears it.
 *
 * Every git route used to turn that answer into a 500, and the UI polls git status
 * every few seconds — so one project folder that only looked like a repository
 * produced a server error every ten seconds for as long as a tab was open, and the
 * UI, having swallowed each one, kept asking. The server now answers 409 with this
 * `code`, and the browser stops asking that folder until someone scans again.
 */

/** The `code` on a git route's error body when git found no repository there. */
export const NOT_A_GIT_REPO_CODE = "NOT_A_GIT_REPO";

/** What the response says instead of git's own `fatal: …` line. */
export const NOT_A_GIT_REPO_MESSAGE = "This folder is not a git repository.";

/**
 * True only for git's "found no repository at all" wording: `fatal: not a git repository
 * (or any of the parent directories): .git`, or `(or any parent up to mount point …)` when
 * the search stopped at a filesystem boundary.
 *
 * Not the bare phrase. A valid repository whose submodule lost its git directory makes
 * `git status` fail with `fatal: not a git repository: s/../.git/modules/s` — the
 * repository is fine and `git log` and `git blame` still answer, so calling the whole
 * project "not a repository" (and stopping every poll on it) would hide a working one.
 * A `.git` file naming a missing git directory is the same wording, and discovery and the
 * `?repo=` guard already refuse that case before git runs.
 *
 * English only: git's messages follow the host's locale, and on a localised git this
 * answers false, which leaves the old behaviour (a 500) in place.
 */
export function isNotAGitRepoMessage(message: string): boolean {
  return /not a git repository \(or any (?:of the parent directories|parent up to mount point)/i.test(message);
}
