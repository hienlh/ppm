/**
 * How a git route answers when the git command behind it failed.
 *
 * Git finding no repository is not a server fault: the folder is simply not one, and
 * saying so with a 500 turned a background poll into a stream of server errors (one
 * project produced over two thousand a day). That case is a 409 with a `code` the
 * browser recognises and stops asking on; every other failure stays a 500 carrying
 * git's message, as before.
 */
import type { Context } from "hono";
import { err } from "../../types/api.ts";
import { isNotAGitRepoMessage, NOT_A_GIT_REPO_CODE, NOT_A_GIT_REPO_MESSAGE } from "../../shared/git-not-a-repo.ts";

/**
 * The error body for "not a git repository", shared with the `?repo=` guard. `detail`
 * keeps git's own words, so nothing it said is lost behind the plain message.
 */
export function notAGitRepoBody(message: string = NOT_A_GIT_REPO_MESSAGE, detail?: string) {
  return { ...err(message), code: NOT_A_GIT_REPO_CODE, ...(detail ? { detail } : {}) };
}

export function gitFailure(c: Context, e: unknown): Response {
  const message = e instanceof Error ? e.message : String(e);
  if (isNotAGitRepoMessage(message)) return c.json(notAGitRepoBody(NOT_A_GIT_REPO_MESSAGE, message.trim()), 409);
  return c.json(err(message), 500);
}
