import { randomUUID } from "node:crypto";
import { constants } from "node:fs";
import { copyFile, lstat, mkdir, realpath, rename, rm, stat } from "node:fs/promises";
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
  // The path was a real file when the card took it. Replaced since by a link or a folder, it is
  // not the file the card was about: the copy is.
  const now = await lstat(file.sourcePath).catch(() => null);
  if (!now?.isFile()) return null;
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

/** Names Windows keeps for devices, with or without an extension (`CON`, `nul.txt`, `COM1.log`). */
const WINDOWS_DEVICE = /^(con|prn|aux|nul|com\d|lpt\d)(\..*)?$/i;

/** The file's name as a file name on any OS: no folder, nothing Windows refuses. */
export function viewFileName(name: string): string {
  const base = name.split(/[\\/]/).pop() ?? "";
  // eslint-disable-next-line no-control-regex
  const clean = base.replace(/[\u0000-\u001f<>:"|?*]/g, "_").replace(/[. ]+$/, "");
  if (!clean || clean === "." || clean === "..") return "file";
  return WINDOWS_DEVICE.test(clean) ? `_${clean}` : clean;
}

/**
 * PPM's copy under the file's own name in the uploads folder, made once: a card file's bytes never
 * change, so a copy that is there is kept, edits made to it in the editor included. Each copy is
 * written under a name of its own and renamed into place, so two Reads at once both succeed.
 */
async function viewCopy(file: Pick<StoredCardFile, "id" | "name">): Promise<string> {
  const dir = cardFileViewDir(file.id);
  const path = join(dir, viewFileName(file.name));
  if ((await stat(path).catch(() => null))?.isFile()) return path;
  await mkdir(dir, { recursive: true });
  const part = join(dir, `.${randomUUID()}.part`);
  try {
    await copyFile(cardFilePath(file.id), part, constants.COPYFILE_FICLONE);
    await rename(part, path);
  } catch (e) {
    await rm(part, { force: true }).catch(() => {});
    // Another Read put it in place first (Windows refuses a rename over a file in use).
    if ((await stat(path).catch(() => null))?.isFile()) return path;
    throw e;
  }
  return path;
}

export async function cardFileOpenTarget(file: StoredCardFile): Promise<CardFileOpenTarget> {
  return (await sourceTarget(file)) ?? { filePath: await viewCopy(file), projectName: null };
}
