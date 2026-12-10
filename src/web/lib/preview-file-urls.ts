/**
 * Where the editor's read-only viewers (`image-preview.tsx`, `pdf-preview.tsx`,
 * `docx-preview.tsx`, `xlsx-preview.tsx`, `useBlobUrl`) fetch a file from, in one place:
 *
 * - a project file: `/api/project/<name>/files/...?path=<relative path>`;
 * - a file outside any project (an absolute path): `/api/fs/...?path=<absolute path>`;
 * - a file on a report card (`cardFileId`): `/api/card-files/<id>/...`, PPM's copy of what a
 *   manager attached, behind the same login and checks as the card's own viewer.
 *
 * A viewer keeps its `filePath` (for a card file, its name: the label and the extension) and
 * asks here for the URL, so no viewer builds one by hand. Kept free of React so it runs under
 * `bun:test`.
 */
import { getAuthToken, projectUrl } from "@/lib/api-client";

export interface PreviewFileRef {
  /** A project-relative path, an absolute path, or (with `cardFileId`) the card file's name. */
  filePath: string;
  projectName?: string;
  /** A report card's file: read through `/api/card-files/<id>` instead of a path. */
  cardFileId?: string;
}

const isAbsolutePath = (p: string) => /^(\/|[A-Za-z]:[/\\])/.test(p);

function cardBase(id: string): string {
  return `/api/card-files/${encodeURIComponent(id)}`;
}

/** The file's bytes (no token: send it as a header, or use {@link withTokenQuery}). */
export function previewRawUrl(ref: PreviewFileRef): string {
  if (ref.cardFileId) return cardBase(ref.cardFileId);
  const q = `path=${encodeURIComponent(ref.filePath)}`;
  return isAbsolutePath(ref.filePath) ? `/api/fs/raw?${q}` : `${projectUrl(ref.projectName!)}/files/raw?${q}`;
}

/** A .docx converted to HTML by the server (mammoth). */
export function previewDocxHtmlUrl(ref: PreviewFileRef): string {
  if (ref.cardFileId) return `${cardBase(ref.cardFileId)}/docx-html`;
  const q = `path=${encodeURIComponent(ref.filePath)}`;
  return isAbsolutePath(ref.filePath) ? `/api/fs/docx-html?${q}` : `${projectUrl(ref.projectName!)}/files/docx-html?${q}`;
}

/** One sheet of a workbook, read and cut to size by the server. */
export function previewXlsxSheetUrl(ref: PreviewFileRef, sheet: number): string {
  if (ref.cardFileId) return `${cardBase(ref.cardFileId)}/xlsx-sheet?sheet=${sheet}`;
  const q = `path=${encodeURIComponent(ref.filePath)}&sheet=${sheet}`;
  return isAbsolutePath(ref.filePath) ? `/api/fs/xlsx-sheet?${q}` : `${projectUrl(ref.projectName!)}/files/xlsx-sheet?${q}`;
}

/** A link that downloads the file as an attachment (a card file; a project file uses `downloadFile`). */
export function previewCardDownloadUrl(cardFileId: string): string {
  return withTokenQuery(`${cardBase(cardFileId)}?download=1`);
}

/**
 * `url` with the session token in its query, for an `<iframe>`/`<img>`/`<video>` that cannot send
 * a header. Only the raw routes take `?token=` (`middleware/auth.ts`).
 */
export function withTokenQuery(url: string): string {
  const token = getAuthToken();
  return token ? `${url}${url.includes("?") ? "&" : "?"}token=${encodeURIComponent(token)}` : url;
}

/**
 * Whether a `file:changed` event is about this file. A card file is PPM's own copy and never
 * changes, so it matches none.
 */
export function isPreviewFileChange(ref: PreviewFileRef, detail: { projectName?: string; path?: string } | undefined): boolean {
  return !ref.cardFileId && !!detail && detail.projectName === ref.projectName && detail.path === ref.filePath;
}
