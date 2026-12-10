import { realpath } from "node:fs/promises";
import { resolve, sep } from "node:path";
import { projectService } from "../project.service.ts";
import { resolveTabTarget } from "../tab-tools-mcp/tab-target.ts";
import type { StoredCardFile } from "./card-files-store.ts";

/**
 * Where a card's file still lives in a registered project, so Read can open the file itself in
 * that project's editor (to edit it and to see its latest version) rather than PPM's copy.
 *
 * Only a copy that recorded its `sourcePath` can say; the file must still be there and inside a
 * registered project (the innermost one, when projects nest), and it goes through the editor's
 * own read rules (`resolveTabTarget` → `assertReadPermitted`, which refuses the PPM directory,
 * credential stores and paths off this machine's drives). Anything else answers null and the
 * card opens its copy.
 */
export interface CardFileSource {
  projectName: string;
  /** Relative to the project, `/`-separated, as the explorer names it. */
  filePath: string;
}

const isInside = (root: string, path: string): boolean => path.startsWith(root.endsWith(sep) ? root : root + sep);

export async function cardFileSource(file: Pick<StoredCardFile, "sourcePath">): Promise<CardFileSource | null> {
  const source = file.sourcePath;
  if (!source) return null;
  const real = await realpath(source).catch(() => null);
  if (!real) return null;
  // Every project whose folder holds the file, innermost first (a project inside another one).
  const owners: { name: string; root: string }[] = [];
  for (const project of projectService.list()) {
    const root = await realpath(resolve(project.path)).catch(() => null);
    if (root && isInside(root, real)) owners.push({ name: project.name, root });
  }
  owners.sort((a, b) => b.root.length - a.root.length);
  for (const owner of owners) {
    const outcome = await resolveTabTarget(real, { sessionId: "card-file", projectPath: owner.root, projectName: owner.name });
    if (outcome.ok && outcome.target.projectName && !outcome.target.folder) {
      return { projectName: outcome.target.projectName, filePath: outcome.target.filePath };
    }
  }
  return null;
}
