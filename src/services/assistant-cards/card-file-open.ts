import { constants } from "node:fs";
import { copyFile, mkdir, realpath, rename, rm, stat } from "node:fs/promises";
import { join, resolve, sep } from "node:path";
import { projectService } from "../project.service.ts";
import { resolveTabTarget } from "../tab-tools-mcp/tab-target.ts";
import { cardFilePath, cardFileViewDir, type StoredCardFile } from "./card-files-store.ts";

/**
 * What Read on a card's file opens: a path for the ordinary editor tab, the same thing the file
 * explorer or `open_file` would open.
 *
 * - The file itself, while it is still where the manager wrote it and the editor's own read rules
 *   allow it (`resolveTabTarget` → `assertReadPermitted`: not the PPM folder, not a credential
 *   store, on this machine's drives): relative to its project when it is inside a registered one
 *   (the innermost, when projects nest), absolute otherwise. Editable, and always the latest.
 * - Otherwise PPM's copy, placed once under the file's own name in the chat uploads folder
 *   (`cardFileViewDir`), the one part of the PPM folder the editor reads, and opened from there as
 *   a file outside any project. The card's own copy is never handed to the editor, so an edit made
 *   there never changes what the card or Telegram serve.
 */
export interface CardFileOpenTarget {
  filePath: string;
  projectName: string | null;
}

const isInside = (root: string, path: string): boolean => path.startsWith(root.endsWith(sep) ? root : root + sep);

/** The file where the manager wrote it, when the editor may open it there; null otherwise. */
async function sourceTarget(file: Pick<StoredCardFile, "sourcePath">): Promise<CardFileOpenTarget | null> {
  if (!file.sourcePath) return null;
  const real = await realpath(file.sourcePath).catch(() => null);
  if (!real) return null;
  const owners: { name: string; root: string }[] = [];
  for (const project of projectService.list()) {
    const root = await realpath(resolve(project.path)).catch(() => null);
    if (root && isInside(root, real)) owners.push({ name: project.name, root });
  }
  owners.sort((a, b) => b.root.length - a.root.length);
  const owner = owners[0];
  const outcome = await resolveTabTarget(real, {
    sessionId: "card-file", projectPath: owner?.root ?? null, projectName: owner?.name ?? null,
  });
  if (!outcome.ok || outcome.target.folder) return null;
  return { filePath: outcome.target.filePath, projectName: outcome.target.projectName };
}

/** The file's name as a file name on any OS: no folder, nothing Windows refuses. */
export function viewFileName(name: string): string {
  const base = name.split(/[\\/]/).pop() ?? "";
  // eslint-disable-next-line no-control-regex
  const clean = base.replace(/[\u0000-\u001f<>:"|?*]/g, "_").replace(/[. ]+$/, "");
  return clean && clean !== "." && clean !== ".." ? clean : "file";
}

/** PPM's copy under the file's own name in the uploads folder, made once. */
async function viewCopy(file: Pick<StoredCardFile, "id" | "name" | "size">): Promise<string> {
  const dir = cardFileViewDir(file.id);
  const path = join(dir, viewFileName(file.name));
  const have = await stat(path).catch(() => null);
  if (have?.isFile() && have.size === file.size) return path;
  await mkdir(dir, { recursive: true });
  const part = `${path}.part`;
  try {
    await copyFile(cardFilePath(file.id), part, constants.COPYFILE_FICLONE);
    await rename(part, path);
  } catch (e) {
    await rm(part, { force: true }).catch(() => {});
    throw e;
  }
  return path;
}

export async function cardFileOpenTarget(file: StoredCardFile): Promise<CardFileOpenTarget> {
  return (await sourceTarget(file)) ?? { filePath: await viewCopy(file), projectName: null };
}
