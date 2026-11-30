/**
 * The two sections of a journal page that PPM writes, `## Summary` (replaced whole by the daily
 * job) and `## Log` (one bullet appended per `journal_append`). Everything else on the page is the
 * user's and is never touched. Pure, so the store and the tests share one reading of a page.
 *
 * A section is its heading line, exactly, up to the next level-1 or level-2 heading outside a
 * fenced code block. A heading the user moved or renamed is no longer the section: the next write
 * adds a fresh one rather than guessing.
 */

const FENCE = /^\s{0,3}(`{3,}|~{3,})/;
const SECTION_BREAK = /^#{1,2}\s/;

interface Span {
  /** Index of the heading line. */
  head: number;
  /** Index of the first line after the section. */
  end: number;
}

function lines(body: string): string[] {
  return body.replace(/\r\n?/g, "\n").split("\n");
}

function findSpan(all: string[], heading: string): Span | null {
  let fence: string | null = null;
  let head = -1;
  for (let i = 0; i < all.length; i++) {
    const line = all[i]!;
    const f = FENCE.exec(line);
    if (f) {
      if (!fence) fence = f[1]![0]!;
      else if (f[1]![0] === fence) fence = null;
      continue;
    }
    if (fence) continue;
    if (head === -1) {
      if (line.trimEnd() === heading) head = i;
    } else if (SECTION_BREAK.test(line)) {
      return { head, end: i };
    }
  }
  return head === -1 ? null : { head, end: all.length };
}

const trimBlankEnds = (part: string[]): string[] => {
  let a = 0;
  let b = part.length;
  while (a < b && !part[a]!.trim()) a++;
  while (b > a && !part[b - 1]!.trim()) b--;
  return part.slice(a, b);
};

/** Blocks of lines, each without blank lines at its ends, one blank line between them. */
const joinBlocks = (...blocks: string[][]): string => {
  const kept = blocks.map(trimBlankEnds).filter((b) => b.length > 0);
  return kept.length ? `${kept.map((b) => b.join("\n")).join("\n\n")}\n` : "";
};

/** The text under `heading`, trimmed, or null when the page has no such section. */
export function sectionContent(body: string, heading: string): string | null {
  const all = lines(body);
  const span = findSpan(all, heading);
  return span ? trimBlankEnds(all.slice(span.head + 1, span.end)).join("\n") : null;
}

/** The page without the section (what the user and the chats wrote, for the daily job to read). */
export function withoutSection(body: string, heading: string): string {
  const all = lines(body);
  const span = findSpan(all, heading);
  if (!span) return body;
  return joinBlocks(all.slice(0, span.head), all.slice(span.end)).trim();
}

/**
 * The page with the section's text replaced by `content`; a page without the section gets it at
 * the top (`top`) or at the end (`bottom`).
 */
export function upsertSection(body: string, heading: string, content: string, where: "top" | "bottom"): string {
  const text = content.trim();
  const all = body.trim() ? lines(body) : [];
  const span = findSpan(all, heading);
  const section = text ? [heading, "", text] : [heading];
  if (span) return joinBlocks(all.slice(0, span.head), section, all.slice(span.end));
  return where === "top" ? joinBlocks(section, all) : joinBlocks(all, section);
}

/** The page with `line` added as the last line of the section, which is created at the end when missing. */
export function appendToSection(body: string, heading: string, line: string): string {
  const all = body.trim() ? lines(body) : [];
  const span = findSpan(all, heading);
  if (!span) return joinBlocks(all, [heading, "", line]);
  const inside = trimBlankEnds(all.slice(span.head + 1, span.end));
  return joinBlocks(all.slice(0, span.head), [heading, "", ...inside, line], all.slice(span.end));
}
