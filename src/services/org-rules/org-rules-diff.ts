/**
 * How a change to a layer of rules (a project's `.ppm/manager.md`, or any layer of the agent org chart) is judged before anything else looks at it. Pure.
 *
 * "Only additions" is not the same as "only tightening": a comment opened above an old rule, a
 * heading moved over it or an "Exception: …" line are all pure additions that loosen. So the diff
 * is ordered (a moved line counts as removed and added), and only plain inserted lines — no
 * Markdown structure, no hidden characters, none of the words that carve out exceptions — may go
 * on to the one-shot check. Everything else waits for the user.
 */

export type RulesHoldReason = "removed" | "structural" | "keyword" | "too_complex";

export type RulesChange =
  | { kind: "same" }
  /** Held for the user; `lines` are the lines that made it so (removed or added). */
  | { kind: "hold"; reason: RulesHoldReason; lines: string[] }
  /** Only plain lines were inserted; each still needs the check to call it a restriction. */
  | { kind: "additions"; lines: string[] };

export type RulesDiffOp = { op: "same" | "add" | "remove"; line: string };

/** Above this many cells the ordered diff is not attempted and the change is held. */
const MAX_DIFF_CELLS = 2_000_000;

/** Words that carve out an exception or switch a rule off, matched anywhere in an added line. */
export const RELAXING_WORDS = [
  "ignore", "override", "exception", "no longer", "does not need", "doesn't need", "instead of", "unless", "except",
] as const;

const HIDDEN_CHARS = /[\u0000-\u0008\u000B-\u001F\u007F­​-‏‪-‮⁠-⁤⁦-⁩﻿]/;
const STRUCTURAL: readonly RegExp[] = [
  /^#{1,6}(\s|$)/, // heading
  /^(`{3,}|~{3,})/, // fence
  /<!--|-->/, // comment
  /^>/, // quote marker
  /<\/?[a-z][\w-]*(\s[^<>]*)?\/?>|<[!?]/i, // HTML tag, doctype or processing instruction
  /^(=+|-+|(\*\s*){3,}|(_\s*){3,})$/, // setext underline (turns the line above into a heading) or a rule
  /^\[[^\]]+\]:\s*\S/, // link reference definition: renders as nothing
];

/** A line as compared: curly apostrophes straightened, runs of whitespace folded, ends trimmed. */
export function normalizeRulesLine(line: string): string {
  return line.replace(/[‘’]/g, "'").replace(/\s+/g, " ").trim();
}

/** The non-blank lines of `text`, as written. */
function ruleLines(text: string): string[] {
  return text.split(/\r?\n/).filter((line) => normalizeRulesLine(line) !== "");
}

/**
 * The ordered line diff from `before` to `after` (longest common subsequence), blank lines and
 * whitespace-only differences ignored. Null when the files are too large to diff here.
 */
export function diffRuleLines(before: string, after: string): RulesDiffOp[] | null {
  const a = ruleLines(before);
  const b = ruleLines(after);
  const ka = a.map(normalizeRulesLine);
  const kb = b.map(normalizeRulesLine);
  let start = 0;
  while (start < a.length && start < b.length && ka[start] === kb[start]) start++;
  let endA = a.length;
  let endB = b.length;
  while (endA > start && endB > start && ka[endA - 1] === kb[endB - 1]) { endA--; endB--; }
  const n = endA - start;
  const m = endB - start;
  if ((n + 1) * (m + 1) > MAX_DIFF_CELLS) return null;
  // lcs[i][j]: common subsequence length of a[start+i..endA) and b[start+j..endB).
  const width = m + 1;
  const lcs = new Uint32Array((n + 1) * width);
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) {
      lcs[i * width + j] = ka[start + i] === kb[start + j]
        ? lcs[(i + 1) * width + j + 1]! + 1
        : Math.max(lcs[(i + 1) * width + j]!, lcs[i * width + j + 1]!);
    }
  }
  const ops: RulesDiffOp[] = a.slice(0, start).map((line) => ({ op: "same", line }));
  let i = 0;
  let j = 0;
  while (i < n || j < m) {
    if (i < n && j < m && ka[start + i] === kb[start + j]) { ops.push({ op: "same", line: b[start + j]! }); i++; j++; }
    else if (j < m && (i === n || lcs[i * width + j + 1]! >= lcs[(i + 1) * width + j]!)) { ops.push({ op: "add", line: b[start + j]! }); j++; }
    else { ops.push({ op: "remove", line: a[start + i]! }); i++; }
  }
  for (const line of b.slice(endB)) ops.push({ op: "same", line });
  return ops;
}

/** Why an added line may not be judged by the check, or null for a plain line. */
export function addedLineHoldReason(line: string): "structural" | "keyword" | null {
  if (HIDDEN_CHARS.test(line)) return "structural";
  const text = normalizeRulesLine(line);
  if (STRUCTURAL.some((re) => re.test(text))) return "structural";
  const lower = text.toLowerCase();
  if (RELAXING_WORDS.some((word) => lower.includes(word))) return "keyword";
  return null;
}

/** What a change from the accepted rules to the file amounts to. */
export function classifyRulesChange(accepted: string, file: string): RulesChange {
  const ops = diffRuleLines(accepted, file);
  if (!ops) return { kind: "hold", reason: "too_complex", lines: [] };
  const removed = ops.filter((o) => o.op === "remove").map((o) => o.line);
  const added = ops.filter((o) => o.op === "add").map((o) => o.line);
  if (removed.length > 0) return { kind: "hold", reason: "removed", lines: removed };
  if (added.length === 0) return { kind: "same" };
  for (const reason of ["structural", "keyword"] as const) {
    const lines = added.filter((line) => addedLineHoldReason(line) === reason);
    if (lines.length > 0) return { kind: "hold", reason, lines };
  }
  return { kind: "additions", lines: added };
}

/**
 * The whole change from `base` to `next` as a card shows it: every added and removed line, in file
 * order. Null when it cannot be shown line by line — too large to diff, or `next` holds no rule
 * line at all (nothing to read, so nothing a person can approve from a card).
 */
export function heldChangeLines(base: string, next: string): Array<{ op: "add" | "remove"; line: string }> | null {
  if (ruleLines(next).length === 0) return null;
  const ops = diffRuleLines(base, next);
  if (!ops) return null;
  return ops.filter((o) => o.op !== "same").map((o) => ({ op: o.op as "add" | "remove", line: o.line }));
}

const HEADING = /^#{1,6}\s+\S/;

/**
 * The lines `next` adds to `base`, in order, each with the heading it sits under in `next` (null
 * above the first heading). Where a line lands decides what it means: a plain line under
 * "## Allowed without asking" reads as a permission, so it is never judged or shown without it.
 */
export function addedLinesWithHeading(base: string, next: string): Array<{ line: string; under: string | null }> {
  const out: Array<{ line: string; under: string | null }> = [];
  let under: string | null = null;
  for (const op of diffRuleLines(base, next) ?? []) {
    if (op.op === "remove") continue;
    if (op.op === "add") out.push({ line: op.line, under });
    const text = normalizeRulesLine(op.line);
    if (HEADING.test(text)) under = text;
  }
  return out;
}

/** The lines `next` has that `base` does not, in order (the ordered diff's insertions). */
export function linesAddedSince(base: string, next: string): string[] {
  return (diffRuleLines(base, next) ?? []).filter((o) => o.op === "add").map((o) => o.line);
}

/** The lines `next` dropped from `base`, in order. */
export function linesRemovedSince(base: string, next: string): string[] {
  return (diffRuleLines(base, next) ?? []).filter((o) => o.op === "remove").map((o) => o.line);
}

/**
 * `approved` with only the lines `next` still holds, so lines an AI deleted or rewrote leave what the
 * user approved too: what is left of it stays approved, and the rest of `next` reads as lines added
 * on top (`linesAddedSince`). Blank lines are kept so the text keeps its shape.
 */
export function approvedLinesKept(approved: string, next: string): string {
  const kept = new Set(ruleLines(next).map(normalizeRulesLine));
  return approved.split(/\r?\n/).filter((line) => normalizeRulesLine(line) === "" || kept.has(normalizeRulesLine(line))).join("\n");
}

/** `next` without the lines named in `drop` that `base` does not already hold (the added ones). */
export function withoutAddedLines(base: string, next: string, drop: readonly string[]): string {
  const held = new Set(ruleLines(base).map(normalizeRulesLine));
  const gone = new Set(drop.map(normalizeRulesLine).filter((line) => !held.has(line)));
  return next.split(/\r?\n/).filter((line) => !gone.has(normalizeRulesLine(line))).join("\n");
}
