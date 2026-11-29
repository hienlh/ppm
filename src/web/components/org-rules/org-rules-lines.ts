/**
 * Line helpers for the Rules screen, kept out of the components so they can be tested on their
 * own: which lines of a text are rules, and what an edit adds and removes against the text in force.
 */

/** The lines of `text` that are rules: non-blank and not a Markdown heading. */
export function ruleLinesOf(text: string): string[] {
  return text.split(/\r?\n/).filter((line) => {
    const t = line.trim();
    return t !== "" && !/^#{1,6}(\s|$)/.test(t);
  });
}

const key = (line: string): string => line.replace(/\s+/g, " ").trim();

/**
 * What saving `next` over `current` adds and removes, line by line, compared without regard to
 * spacing. A line moved without change is neither; a repeated line counts once per copy.
 */
export function editedLines(current: string, next: string): { added: string[]; removed: string[] } {
  const left = new Map<string, number>();
  for (const line of ruleLinesOf(current)) left.set(key(line), (left.get(key(line)) ?? 0) + 1);
  const added: string[] = [];
  for (const line of ruleLinesOf(next)) {
    const k = key(line);
    const n = left.get(k) ?? 0;
    if (n > 0) left.set(k, n - 1);
    else added.push(line.trim());
  }
  const removed: string[] = [];
  const right = new Map<string, number>();
  for (const line of ruleLinesOf(next)) right.set(key(line), (right.get(key(line)) ?? 0) + 1);
  for (const line of ruleLinesOf(current)) {
    const k = key(line);
    const n = right.get(k) ?? 0;
    if (n > 0) right.set(k, n - 1);
    else removed.push(line.trim());
  }
  return { added, removed };
}

/** A size in KB with one decimal, the way the limits are worded. */
export const kilobytes = (bytes: number): string => `${(bytes / 1024).toFixed(1)} KB`;
