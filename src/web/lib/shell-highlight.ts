/**
 * A small shell tokenizer for drawing a command (ppm/152, the Bash "Terminal block" look): enough
 * to set the program names in bold and quiet the operators, never a parser. Unknown input falls
 * back to plain text, so a command is always drawn whole and in order.
 */

export type ShellTokenKind = "command" | "string" | "operator" | "flag" | "var" | "plain" | "space";
export interface ShellToken { text: string; kind: ShellTokenKind }

/** After these the next word is a program again. */
const RESETS = new Set(["&&", "||", "|", "|&", ";", ";;", "&", "(", "$(", "`", "{", "\n"]);
/** Words that keep the next word in program position (`sudo rm`, `if grep`, `time make`). */
const PREFIXES = new Set(["sudo", "env", "time", "nohup", "exec", "xargs", "command", "builtin", "nice", "!", "if", "then", "else", "elif", "do", "while", "until"]);
const OPERATORS = ["2>&1", "1>&2", "&>>", "&&", "||", "|&", ";;", ">>", "<<<", "<<", "&>", "$(", "|", ";", "&", "(", ")", ">", "<", "`", "{", "}"];
const STOP = /[\s|&;()<>`]/;
const ASSIGNMENT = /^[A-Za-z_][A-Za-z0-9_]*=/;

/** Reads a quoted run starting at `i` (the quote itself); returns the index after its close. */
function quoteEnd(src: string, i: number): number {
  const q = src[i]!;
  let j = i + 1;
  while (j < src.length && src[j] !== q) j += q === '"' && src[j] === "\\" ? 2 : 1;
  return Math.min(j + 1, src.length);
}

/** The command split into tokens whose texts, joined, are exactly `src`. */
export function tokenizeShell(src: string): ShellToken[] {
  const out: ShellToken[] = [];
  let atCommand = true;
  let i = 0;
  while (i < src.length) {
    const ch = src[i]!;
    if (ch === "\n") { out.push({ text: ch, kind: "space" }); atCommand = true; i += 1; continue; }
    if (/\s/.test(ch)) {
      let j = i + 1;
      while (j < src.length && /\s/.test(src[j]!) && src[j] !== "\n") j += 1;
      out.push({ text: src.slice(i, j), kind: "space" });
      i = j;
      continue;
    }
    // A line continuation keeps its place: `\` + newline is not an operator.
    if (ch === "\\" && src[i + 1] === "\n") { out.push({ text: "\\\n", kind: "plain" }); i += 2; continue; }
    const digitRedirect = /^\d+[<>]/.exec(src.slice(i, i + 4));
    const op = digitRedirect ? null : OPERATORS.find((o) => src.startsWith(o, i));
    if (digitRedirect || op) {
      let text = op ?? "";
      if (digitRedirect) {
        const m = /^\d+(>&\d+|>>|>|<)/.exec(src.slice(i))!;
        text = m[0];
      }
      out.push({ text, kind: "operator" });
      if (RESETS.has(text)) atCommand = true;
      i += text.length;
      continue;
    }
    if (ch === "'" || ch === '"') {
      const j = quoteEnd(src, i);
      out.push({ text: src.slice(i, j), kind: "string" });
      atCommand = false;
      i = j;
      continue;
    }
    // A word: up to whitespace or an operator, carrying any quotes inside it (`--x="a b"`).
    let j = i;
    while (j < src.length && !STOP.test(src[j]!)) {
      if (src[j] === "'" || src[j] === '"') j = quoteEnd(src, j);
      else if (src[j] === "\\") j += 2;
      else j += 1;
    }
    j = Math.min(j, src.length);
    const word = src.slice(i, j);
    let kind: ShellTokenKind;
    if (atCommand && ASSIGNMENT.test(word)) kind = "var";
    else if (atCommand) {
      kind = "command";
      atCommand = PREFIXES.has(word);
    } else if (word.startsWith("-")) kind = "flag";
    else if (word.startsWith("$")) kind = "var";
    else kind = "plain";
    out.push({ text: word, kind });
    i = j;
  }
  return out;
}
