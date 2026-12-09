import mammoth from "mammoth";

/** Largest .docx a card file's preview converts; a project's own files keep no cap. */
export const DOCX_PREVIEW_MAX_BYTES = 50 * 1024 * 1024;

/**
 * A .docx as HTML, for every `docx-html` route (project, outside any project, card file). mammoth
 * does not sanitise, so the browser holds the result to its allow-list (`docx-html-sanitize.ts`)
 * before it reaches the page.
 */
export async function docxToHtml(abs: string): Promise<{ html: string; warnings: unknown[] }> {
  const result = await mammoth.convertToHtml({ buffer: Buffer.from(await Bun.file(abs).arrayBuffer()) });
  return { html: result.value, warnings: result.messages };
}
