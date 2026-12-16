/**
 * A title for a shell command the AI sent without a `description` (ppm/188).
 *
 * Claude's VS Code extension does this only for a few simple commands (`cat`, `ls`, `grep`, `git status`, a test
 * run) and shows a bare "Bash" for the rest, which was 581 of 589 real calls measured here. This is PPM's own,
 * wider rule, not the extension's: what each step's program does when that is plain ("Read a.ts"), else its name
 * ("Run node"). It reads only the programs and their first words, never guesses at intent, and the whole command
 * is drawn right under it.
 */
import { tokenizeShell } from "./shell-highlight";

const MAX_COMMAND = 20_000;
/** Steps that only set the scene: never worth naming. */
const SILENT = new Set([
  "cd", "pushd", "popd", "pwd", "echo", "printf", "export", "unset", "set", "shopt", "source", ".", ":", "true", "false", "test", "[", "[[",
  "for", "case", "select", "function", "done", "fi", "esac", "read", "wait", "sleep", "exit", "return", "break", "continue", "local", "declare", "trap", "date",
]);
/** Words that come before the real program. */
const WRAPPERS = new Set(["xargs", "sudo", "env", "time", "nohup", "exec", "command", "builtin", "nice", "timeout", "stdbuf", "!", "if", "then", "else", "elif", "do", "while", "until"]);
/** Flags that take the next word as their value (`env -u NAME`, `xargs -I {}`, `uv run --with pkg`). */
const VALUE_FLAGS = new Set(["-u", "-n", "-k", "-s", "-C", "-I", "-P", "-L", "-p", "--with", "--from", "--python", "--project", "--directory", "--package"]);
/** Programs that, fed by a pipe, only shape the output. Anything else a pipe feeds is a step (`| bash`, `| xargs rm`). */
const FILTERS = new Set([
  "head", "tail", "grep", "egrep", "fgrep", "rg", "sed", "awk", "cut", "sort", "uniq", "wc", "tr", "jq", "yq", "cat", "less", "more", "column", "nl", "tac", "rev", "fold", "fmt", "paste",
]);
const ASSIGNMENT = /^[A-Za-z_]\w*\+?=/;
const PLAIN_WORD = /^[A-Za-z][\w:-]*$/;
const SHELLS = new Set(["bash", "sh", "zsh", "dash"]);
const INTERPRETERS = new Set(["node", "bun", "deno", "python", "python3", "ruby", "perl", "php", "tsx", ...SHELLS]);
/** Tools named with their subcommand: how many words to keep. */
const SUBCOMMANDS: Record<string, number> = {
  gh: 2, npm: 2, pnpm: 2, yarn: 2, bun: 2, cargo: 1, go: 1, docker: 2, kubectl: 1, systemctl: 1, uv: 1, ppm: 2, brew: 1, pip: 1, make: 1,
};
const GIT: Record<string, string> = {
  status: "Check git status", diff: "Read the diff", show: "Read a commit", log: "Read the commit history",
  grep: "Search files", add: "Stage files", commit: "Commit changes", push: "Push commits", fetch: "Fetch from git", pull: "Pull from git",
};
const SIMPLE: Record<string, string> = {
  find: "Find files", fd: "Find files", tree: "List files", cp: "Copy files", mv: "Move files", rm: "Delete files", mkdir: "Create folders", wc: "Count lines",
  vitest: "Run tests", jest: "Run tests", pytest: "Run tests",
  "get-childitem": "List files", gci: "List files", dir: "List files", "select-string": "Search files", "get-content": "Read files",
};
const TEST_RUN = /^(?:(?:npm|pnpm|yarn|bun)(?: run)? test|(?:npx|bunx) (?:vitest|jest)|(?:cargo|go) test|uv run pytest|python3? -m pytest)(?: |$)/;

const unquote = (word: string): string => /^(['"])([\s\S]*)\1$/.exec(word)?.[2] ?? word;
const basename = (path: string): string => path.replace(/[\\/]+$/, "").split(/[\\/]/).pop() ?? path;

/** The text without heredoc bodies: they are data or another language, not shell steps. */
function withoutHeredocs(src: string): string {
  return src.replace(/(<<-?[ \t]*(['"]?)([A-Za-z_]\w*)\2[^\n]*)\n[\s\S]*?(?:\n[ \t]*\3(?=\s|$)|$)/g, "$1");
}

interface Step {
  words: string[];
  piped: boolean;
  /** The file its output goes to. */
  out?: string;
}

function stepsOf(src: string): Step[] {
  const steps: Step[] = [];
  let words: string[] = [];
  let out: string | undefined;
  let piped = false;
  let redirect: "in" | "out" | null = null;
  const end = () => { if (words.length > 0) steps.push({ words, piped, out }); words = []; out = undefined; redirect = null; };
  for (const { text, kind } of tokenizeShell(src)) {
    if (kind === "space") { if (text === "\n") { end(); piped = false; } continue; }
    if (kind === "operator") {
      if (/^(?:\d*|&)[<>]/.test(text)) { redirect = /&\d$/.test(text) ? null : /^[1&]?>/.test(text) ? "out" : "in"; continue; }
      end();
      if (text === "|" || text === "|&") piped = true;
      else if (text !== "(" && text !== ")") piped = false;
      continue;
    }
    if (redirect) { if (redirect === "out" && !text.startsWith("/dev/")) out = text; redirect = null; continue; }
    words.push(text);
  }
  end();
  return steps;
}

/** The index of the first word at or after `i` that is neither a flag nor a flag's value. */
function skipFlags(words: string[], i: number): number {
  while (words[i]?.startsWith("-")) i += VALUE_FLAGS.has(words[i]!) ? 2 : 1;
  return i;
}

/** A step's words from its program on: assignments and `sudo`, `env -u X`, `timeout 60`… dropped. */
function unwrap(words: string[]): string[] {
  let i = 0;
  while (i < words.length) {
    if (ASSIGNMENT.test(words[i]!)) { i += 1; continue; }
    if (!WRAPPERS.has(words[i]!)) break;
    const timeout = words[i] === "timeout";
    i += 1;
    i = skipFlags(words, i);
    if (timeout) i += 1;
  }
  return words.slice(i);
}

/** "Read a.ts" when one file is named, "Read files" otherwise. */
function onFile(verb: string, args: string[]): string {
  const files = args.map(unquote).filter((a) => /^[\w./~@+-]*[\w]$/.test(a) && /[A-Za-z]/.test(a) && !a.startsWith("-"));
  return files.length === 1 ? `${verb} ${basename(files[0]!)}` : `${verb} files`;
}

/** The first words of `args` that read as a subcommand, at most `max`. */
function subcommand(args: string[], max: number): string[] {
  const end = args.findIndex((a) => !PLAIN_WORD.test(a));
  return args.slice(0, Math.min(max, end < 0 ? args.length : end));
}

/** A script's file name; an `index.js` gets the folder or the subcommand that tells it from another. */
function scriptName(path: string, args: string[]): string {
  const parts = path.split("/").filter((p) => p && p !== ".");
  const file = parts.pop() ?? path;
  if (!/^(?:index|main|cli|run|__main__)\.\w+$/.test(file)) return file;
  const folder = parts.reverse().find((p) => /^[\w-]+$/.test(p) && !/^(?:src|dist|bin|lib|scripts?|build)$/.test(p));
  return folder ? `${folder}/${file}` : [file, ...subcommand(args, 2)].join(" ");
}

function titleOfStep(step: Step, depth: number): string | undefined {
  const words = unwrap(step.words);
  const program = basename(unquote(words[0] ?? ""));
  const args = words.slice(1);
  const operands = args.filter((a) => !a.startsWith("-"));
  if (program === "tee") return onFile("Write", args);
  if (step.out && (program === "cat" || program === "echo" || program === "printf")) return onFile("Write", [step.out]);
  // `| grep` only filters; `| xargs grep` searches.
  if (step.piped && words.length === step.words.length && FILTERS.has(program)) return undefined;
  if (!/^[A-Za-z_][\w.+-]*$/.test(program) || SILENT.has(program)) return undefined;
  if (TEST_RUN.test([program, ...args].join(" "))) return "Run tests";

  if (program === "git") {
    let i = 0;
    while (args[i]?.startsWith("-")) i += args[i] === "-C" || args[i] === "-c" ? 2 : 1;
    const sub = args[i];
    return sub && PLAIN_WORD.test(sub) ? GIT[sub] ?? `Run git ${sub}` : "Run git";
  }
  if (/^(?:grep|egrep|fgrep|rg|ag)$/.test(program)) {
    const pattern = unquote(operands[0] ?? "");
    return /^[\w.-]{2,40}$/.test(pattern) ? `Search for ${pattern}` : "Search files";
  }
  if (program === "cat" || program === "less" || program === "bat") return onFile("Read", args);
  if (program === "head" || program === "tail") return onFile("Read", args.filter((a) => !/^\d+$/.test(a)));
  if (program === "sed") return args.some((a) => /^-[a-zA-Z]*i/.test(a)) ? onFile("Edit", operands.slice(1)) : onFile("Read", operands.slice(1));
  if (program === "ls") return operands.length === 0 ? "List files" : onFile("List", args);
  const simple = SIMPLE[program.toLowerCase()];
  // `find … -delete` or `-exec` does more than find.
  if (simple && !args.some((a) => /^-(?:delete|exec|execdir|ok)$/.test(a))) return simple;
  if ((program === "uv" && args[0] === "run") || program === "npx" || program === "bunx") {
    const rest = args.slice(skipFlags(args, program === "uv" ? 1 : 0));
    if (rest.length > 0) return titleOfStep({ words: rest, piped: false }, depth);
  }

  if (SHELLS.has(program) && depth === 0) {
    // `bash -lc "…"` is how Codex sends every command: name what is inside.
    const c = args.findIndex((a) => /^-[a-z]*c$/.test(a));
    if (c >= 0 && args[c + 1]) return titleOf(unquote(args[c + 1]!), depth + 1);
  }
  if (INTERPRETERS.has(program)) {
    const at = args.findIndex((a) => !a.startsWith("-"));
    const script = unquote(args[at] ?? "");
    const inline = args.length === 0 || /^-(?:e|c|p|-eval|-print)?$/.test(args[0]!);
    if (!inline && /^[\w./~@+-]+\.\w+$/.test(script)) return `Run ${scriptName(script, args.slice(at + 1))}`;
    if (inline) return `Run a ${program} script`;
  }
  return ["Run", program, ...subcommand(args, SUBCOMMANDS[program] ?? 0)].join(" ");
}

const lowerFirst = (s: string): string => s.charAt(0).toLowerCase() + s.slice(1);

function titleOf(command: string, depth: number): string | undefined {
  const titles: string[] = [];
  for (const step of stepsOf(withoutHeredocs(command))) {
    const title = titleOfStep(step, depth);
    if (title && !titles.includes(title)) titles.push(title);
  }
  const [first, second] = titles;
  if (!first || !second) return first;
  return titles.length === 2 ? `${first} and ${lowerFirst(second)}` : `${first}, ${lowerFirst(second)} and ${titles.length - 2} more`;
}

/** What to call `command` when the AI gave it no description; nothing when no step is worth naming (`cd src`). */
export function commandTitle(command: string): string | undefined {
  return command.length > MAX_COMMAND ? undefined : titleOf(command, 0);
}
