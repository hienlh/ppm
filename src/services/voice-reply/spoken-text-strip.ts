/**
 * The part of an answer that can be read aloud, by rule: no code blocks, tables, links' targets,
 * file paths, tool lines, `<ppm-…>` blocks or the "Hiểu là: …" line, and Markdown marks removed.
 * Pure, and the first step of every spoken reply (Haiku is given this, not the raw answer).
 */
import { splitUnderstoodLine } from "../../shared/voice-understood.ts";

/** An answer this short, with nothing a voice would misread, is read as it is (no Haiku call). */
export const DIRECT_READ_MAX_CHARS = 350;

export function stripForSpeech(markdown: string): string {
  let text = markdown.replace(/\r\n?/g, "\n");
  // The line the AI opens a voice answer with ("Hiểu là: BPM → PPM") is for the chat, not the ear.
  const understood = splitUnderstoodLine(text, { complete: true });
  if (understood) text = understood.rest;
  text = text
    .replace(/<(ppm-[a-z0-9-]+)[^>]*>[\s\S]*?<\/\1>/gi, " ")
    .replace(/```[\s\S]*?(```|$)/g, " ")
    .replace(/~~~[\s\S]*?(~~~|$)/g, " ");
  const lines: string[] = [];
  for (const raw of text.split("\n")) {
    const line = raw.trim();
    if (!line) { lines.push(""); continue; }
    if (/^\|.*\|$/.test(line) || /^[|:\-\s]+$/.test(line) && line.includes("-")) continue; // table rows and rules
    if (/^🔧/.test(line)) continue; // tool lines the Telegram mirror adds
    if (/^(-{3,}|\*{3,}|_{3,})$/.test(line)) continue; // horizontal rules
    lines.push(line
      .replace(/^#{1,6}\s+/, "")
      .replace(/^>\s?/, "")
      .replace(/^([-*+]|\d+[.)])\s+/, ""));
  }
  return lines.join("\n")
    .replace(/!\[[^\]]*\]\([^)]*\)/g, " ") // images
    .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1") // links keep their words
    .replace(/<?https?:\/\/[^\s>)]+>?/g, " ") // bare URLs
    .replace(/`([^`]*)`/g, (_, code: string) => (looksLikePath(code) ? " " : code))
    .replace(/(^|\s)(?:[A-Za-z]:\\|~\/|\.{0,2}\/)[^\s]*/g, " ") // file paths
    .replace(/\*\*|__|(?<!\w)[*_](?!\s)|(?<!\s)[*_](?!\w)|~~/g, "")
    .replace(/<\/?[a-z][^>]*>/gi, " ")
    .replace(/[ \t]+/g, " ")
    .replace(/ *\n */g, "\n")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
}

function looksLikePath(code: string): boolean {
  return /[\\/]/.test(code) && !/\s/.test(code) || /\.(ts|tsx|js|json|md|sh|ps1|py|yml|yaml)$/i.test(code);
}

/**
 * Whether stripped text can be read without Haiku rewriting it: short, and nothing a voice model
 * reads wrong — digits ("0.26.39" came out as noise in the trial) or acronyms ("PPM" as "PP mềm").
 */
export function readableAsIs(stripped: string): boolean {
  if (!stripped || stripped.length > DIRECT_READ_MAX_CHARS) return false;
  if (/\d/.test(stripped)) return false;
  if (/\b[A-Z]{2,}\b/.test(stripped)) return false;
  return true;
}

/**
 * The opening sentences of `text`, up to about `maxChars`: what is read when Haiku cannot write a
 * summary. Cut at a sentence end when there is one, else at a word.
 */
export function leadingSentences(text: string, maxChars = 400): string {
  const flat = text.replace(/\s*\n+\s*/g, " ").trim();
  if (flat.length <= maxChars) return flat;
  const cut = flat.slice(0, maxChars);
  const end = Math.max(cut.lastIndexOf(". "), cut.lastIndexOf("? "), cut.lastIndexOf("! "), cut.lastIndexOf("。"));
  if (end > maxChars * 0.4) return cut.slice(0, end + 1).trim();
  return cut.slice(0, cut.lastIndexOf(" ") > 0 ? cut.lastIndexOf(" ") : maxChars).trim();
}

/** Vietnamese letters with marks no other Latin-script language uses: a hint when nothing else is known. */
export function looksVietnamese(text: string): boolean {
  return /[ăđơưạảấầẩẫậắằẳẵặẹẻẽếềểễệỉịọỏốồổỗộớờởỡợụủứừửữựỳỵỷỹ]/i.test(text);
}
