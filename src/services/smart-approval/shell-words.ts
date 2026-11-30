/**
 * A shell command split into simple commands and their words, for the hard-limit rules. Not a
 * parser: it splits at `;`, `&&`, `||`, `|`, `&` and newlines outside quotes, honours single and
 * double quotes and backslashes, and drops what only wraps a program (`sudo`, `env`, `FOO=bar`,
 * `time`, `nohup`, `npx`, `bunx`, `exec`). The rules built on it lean towards matching: a command it
 * reads wrongly can only ask more often, never less, because every rule also looks at the raw text.
 */

const WRAPPERS = new Set(["sudo", "env", "time", "nohup", "nice", "exec", "command", "npx", "bunx", "pnpx", "doas", "stdbuf"]);
const ASSIGNMENT = /^[A-Za-z_][A-Za-z0-9_]*=/;

/**
 * `powershell`: a backslash is a path separator there, never an escape (PowerShell escapes with a
 * backtick), so `"$s\m7.csv"` keeps it. Read as bash, the backslash would vanish with the next
 * character's meaning.
 */
export function simpleCommands(command: string, opts: { powershell?: boolean } = {}): string[][] {
  const escapes = !opts.powershell;
  const out: string[][] = [];
  let words: string[] = [];
  let word = "";
  let inWord = false;
  let quote: "'" | '"' | null = null;
  const endWord = () => { if (inWord) words.push(word); word = ""; inWord = false; };
  const endCommand = () => { endWord(); if (words.length) out.push(unwrap(words)); words = []; };
  for (let i = 0; i < command.length; i++) {
    const ch = command[i]!;
    if (quote) {
      if (ch === quote) quote = null;
      else if (escapes && ch === "\\" && quote === '"' && i + 1 < command.length) word += command[++i];
      else word += ch;
      continue;
    }
    if (ch === "'" || ch === '"') { quote = ch; inWord = true; continue; }
    if (escapes && ch === "\\" && i + 1 < command.length) { word += command[++i]; inWord = true; continue; }
    if (ch === ";" || ch === "|" || ch === "&" || ch === "\n" || ch === "\r" || ch === "(" || ch === ")") { endCommand(); continue; }
    if (/\s/.test(ch)) { endWord(); continue; }
    word += ch;
    inWord = true;
  }
  endCommand();
  return out.filter((c) => c.length > 0);
}

/** Drops what only runs the program after it, so `sudo rm` and `npx vercel` are read as the program. */
function unwrap(words: string[]): string[] {
  let i = 0;
  while (i < words.length) {
    const w = words[i]!;
    if (ASSIGNMENT.test(w)) { i++; continue; }
    if (WRAPPERS.has(baseName(w))) {
      i++;
      // A wrapper's own flags (`sudo -u x`, `env -i`, `nice -n 5`) are skipped with it.
      while (i < words.length && words[i]!.startsWith("-")) i += /^-(u|n|g)$/.test(words[i]!) ? 2 : 1;
      continue;
    }
    break;
  }
  return words.slice(i).map((w, n) => (n === 0 ? baseName(w) : w));
}

/** `/usr/bin/rm` and `C:\\tools\\gh.exe` are `rm` and `gh`. */
export function baseName(word: string): string {
  const last = word.split(/[\\/]/).pop() ?? word;
  return last.replace(/\.(exe|cmd|bat|ps1)$/i, "").toLowerCase();
}
