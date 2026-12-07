/**
 * A `.git` directory git would recognise (`HEAD`, `objects`, `refs`), without running git.
 *
 * Discovery counts a folder as a repository only when its `.git` has those three, as git
 * does — an empty `.git` folder is what an interrupted `git init` leaves, and git calls it
 * "not a git repository". Tests that only need discovery to *see* a repository use this;
 * tests that run git against it still need a real `git init`.
 */
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

/** Creates `<workTree>/.git` with the entries git requires. Returns the `.git` path. */
export function makeFakeGitDir(workTree: string): string {
  const gitDir = join(workTree, ".git");
  mkdirSync(join(gitDir, "objects"), { recursive: true });
  mkdirSync(join(gitDir, "refs", "heads"), { recursive: true });
  writeFileSync(join(gitDir, "HEAD"), "ref: refs/heads/main\n");
  return gitDir;
}

/** A `.git` folder git rejects: what an interrupted `git init` or a copied template leaves. */
export function makeBrokenGitDir(workTree: string): string {
  const gitDir = join(workTree, ".git");
  mkdirSync(join(gitDir, "hooks"), { recursive: true });
  writeFileSync(join(gitDir, "description"), "Unnamed repository\n");
  return gitDir;
}
