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
 * True for git's own wording: `fatal: not a git repository (or any of the parent
 * directories): .git`, and the `--git-dir` variant `not a git repository: '<path>'`.
 */
export function isNotAGitRepoMessage(message: string): boolean {
  return /\bnot a git repository\b/i.test(message);
}
