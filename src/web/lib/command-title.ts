/**
 * A title for a shell command the AI sent without a `description` (ppm/188).
 *
 * Claude's VS Code extension does this only for a few simple commands (`cat`, `ls`, `grep`, `git status`, a test
 * run) and shows a bare "Bash" for the rest, which was 581 of 589 real calls measured here. This is PPM's own,
 * wider rule, not the extension's: what each step's program does when that is plain ("Read a.ts"), else its name
 * ("Run node"). It reads only the programs and their first words, never guesses at intent, and the whole command
 * is drawn right under it.
 *
 * A wrong title is worse than none: a step known to write or delete is always in the title. This is no shell
 * parser, so a command it cannot follow (`unsure`) gets no title at all.
 */
import { tokenizeShell } from "./shell-highlight";

const MAX_COMMAND = 20_000;
/** Steps that only set the scene: never worth naming. */
const SILENT = new Set([
  "cd", "pushd", "popd", "pwd", "echo", "printf", "export", "unset", "set", "shopt", ":", "true", "false", "test", "[", "[[",
  "for", "select", "done", "fi", "read", "wait", "sleep", "exit", "return", "break", "continue", "local", "declare", "date",
]);
/** Words that come before the real program: the flags that take the next word, and those that stand alone. */
const NO_FLAGS: [RegExp, RegExp] = [/^$/, /^$/];
const WRAPPERS = new Map<string, [takesValue: RegExp, alone: RegExp]>([
  ["xargs", [/^-[IndPLsaE]$/, /^(?:-[0rtx]+|-0?[IndPLsaE].+|--(?:null|no-run-if-empty)|--[a-z-]+=.*)$/]],
  ["sudo", [/^-[ugpCDRTrth]$/, /^(?:-[nEHSbkPA]+|--[a-z-]+=.*)$/]],
  ["env", [/^(?:-[uC]|--unset|--chdir)$/, /^(?:-|-i|--ignore-environment|--(?:unset|chdir)=.*)$/]],
  ["timeout", [/^(?:-[ks]|--signal|--kill-after)$/, /^(?:-v|--foreground|--preserve-status|--(?:signal|kill-after)=.*)$/]],
  ["nice", [/^-n$/, /^-n?-?\d+$/]],
  ["stdbuf", [/^-[ioe]$/, /^-[ioe].+$/]],
  ["time", [/^$/, /^-p$/]],
  ...["nohup", "exec", "command", "builtin", "!", "if", "then", "else", "elif", "do", "while", "until", "{", "}"].map((w) => [w, NO_FLAGS] as [string, [RegExp, RegExp]]),
]);
/** `npx tool`, `uv run tool`: the same two kinds of flags. */
const RUNNER_FLAGS: [RegExp, RegExp] = [/^(?:-p|--package|--with|--from|--python|--project|--directory)$/, /^(?:-[yqm]|--(?:yes|quiet|bun|no-install|no-sync|no-project|isolated|frozen|locked|offline)|--[a-z-]+=.*)$/];
/** Programs that, fed by a pipe, only shape the output. Anything else a pipe feeds is a step (`| bash`, `| xargs rm`). */
const FILTERS = new Set([
  "head", "tail", "grep", "egrep", "fgrep", "rg", "sed", "awk", "cut", "sort", "uniq", "wc", "tr", "jq", "yq", "cat", "less", "more", "column", "nl", "tac", "rev", "fold", "fmt", "paste",
]);
/** Arguments with which a program that otherwise only reads writes a file or runs another program. */
const WRITES = new Map<string, RegExp>([
  ["sed", /^(?:-[a-zA-Z]*i|--in)/],
  ["yq", /^(?:-[a-zA-Z]*i|--in)/],
  ["sort", /^(?:-[a-zA-Z]*o|--o|--comp)/],
  ["awk", /^-[if]|^--|[>|]|system|getline/],
  ["perl", /^-[a-zA-Z]*i/],
  ["ruby", /^-[a-zA-Z]*i/],
  ["less", /^(?:-[oO]|--log|--LOG|\+)/],
  ["rg", /^--pre(?:=|$)/],
  ["find", /^-(?:exec|ok|fls|fprint)/],
  ["fd", /^(?:-[a-zA-Z]*[xX]|--exec)/],
  ["tree", /^-o/],
  ["git", /^(?:--output(?:=|$)|-O|--open)/],
]);
/** One `sed` command that only prints, deletes or replaces lines of the output: no `w file`, no `e command`. */
const SED_READS = /^\s*(?:(?:\d+|\$|\/[^/]*\/)(?:[,~]\+?(?:\d+|\$|\/[^/]*\/))?\s*!?[pdq=]|s([/|#,@])(?:(?!\1).)*\1(?:(?!\1).)*\1[gpI\d]*)?\s*$/;
const ASSIGNMENT = /^[A-Za-z_]\w*\+?=/;
const PLAIN_WORD = /^[A-Za-z][\w:-]*$/;
const SHELLS = new Set(["bash", "sh", "zsh", "dash"]);
const INTERPRETERS = new Set(["node", "bun", "deno", "python", "python3", "ruby", "perl", "php", "tsx", ...SHELLS]);
/** Tools named with their subcommand: how many words to keep. */
const SUBCOMMANDS = new Map(Object.entries({
  gh: 2, npm: 2, pnpm: 2, yarn: 2, bun: 2, cargo: 1, go: 1, docker: 2, kubectl: 1, systemctl: 1, uv: 1, ppm: 2, brew: 1, pip: 1, make: 1,
}));
const GIT = new Map(Object.entries({
  status: "Check git status", diff: "Read the diff", show: "Read a commit", log: "Read the commit history",
  grep: "Search files", add: "Stage files", commit: "Commit changes", push: "Push commits", fetch: "Fetch from git", pull: "Pull from git",
}));
/** The flags with which these still do what their title says; `--dry-run`, `--delete`, `--prune` and the rest do not. */
const GIT_FLAGS = new Map<string, RegExp>([
  ["push", /^(?:-[ufqv]+|--(?:set-upstream|force|force-with-lease|force-if-includes|tags|follow-tags|no-verify|quiet|verbose|progress)|--force-with-lease=.*)$/],
  ["commit", /^(?:-[amqsnFCSv]+|--(?:all|message|amend|no-edit|no-verify|quiet|signoff|allow-empty|file|author|date|fixup|no-gpg-sign)|--(?:message|author|date|file|fixup)=.*)$/],
  ["add", /^(?:-[AufvN]+|--(?:all|update|force|verbose|intent-to-add)?)$/],
  ["fetch", /^(?:-[qvtf]+|--(?:all|tags|no-tags|quiet|verbose|force|depth|unshallow)|--depth=.*)$/],
  ["pull", /^(?:-[qvr]+|--(?:rebase|no-rebase|ff-only|no-ff|autostash|no-edit|quiet|verbose|tags)|--rebase=.*)$/],
]);
const SIMPLE = new Map(Object.entries({
  find: "Find files", fd: "Find files", tree: "List files", cp: "Copy files", mv: "Move files", rm: "Delete files", rmdir: "Delete folders", unlink: "Delete files", mkdir: "Create folders", wc: "Count lines",
  vitest: "Run tests", jest: "Run tests", pytest: "Run tests",
  "get-childitem": "List files", gci: "List files", dir: "List files", "select-string": "Search files", "get-content": "Read files",
  "remove-item": "Delete files", "set-content": "Write files", "add-content": "Write files", "out-file": "Write files",
}));
const TEST_RUN = /^(?:(?:npm|pnpm|yarn|bun)(?: run)? test|(?:npx|bunx) (?:vitest|jest)|(?:cargo|go) test|uv run pytest|python3? -m pytest)(?: |$)/;
/** With these a program only tells about itself, or a test runner about its tests. */
const ONLY_TELLS = /^--(?:help|version|no-run|list|collect-only|listTests)$/;
/** Titles that only read: with the output sent to a file, the step is a write instead. */
const READS = /^(?:Read|List|Search|Find|Count|Check) /;
/** Titles that must be among the ones named, most telling first, when a command has more than two. */
const CHANGES = [/^Delete /, /^(?:Write|Edit|Move|Copy|Create|Download|Stage|Commit|Push|Pull) /];
/** Output sent here is not a write. */
const NO_FILE = /^\/dev\/(?:null|stdout|stderr|tty|fd\/\d+)$/;

/** Gives up on the whole command; `commandTitle` answers "no title". */
const unsure = (): never => { throw new Error("not a command this can name"); };

/** A word as the program gets it: quotes and escapes gone. */
const dequote = (word: string): string =>
  word.replace(/'([^']*)'|"((?:\\[\s\S]|[^"\\])*)"|\\([\s\S])/g, (_, single?: string, double?: string, escaped?: string) =>
    single ?? double?.replace(/\\(["\\$`\n])/g, (_m, c: string) => (c === "\n" ? "" : c)) ?? (escaped === "\n" ? "" : escaped ?? ""));
const basename = (path: string): string => path.split(/[\\/]/).filter(Boolean).pop() ?? path;

/** Runs the shell expands inside double quotes and plain heredocs: steps this reader does not look into. */
const SUBSTITUTION = /\$\(|`/;
const PIECE = /\\[\s\S]|'[^']*'|"(?:\\[\s\S]|[^"\\])*"|<<<|<<(-?)[ \t]*('[^'\n]+'|"[^"\n]+"|\\?[\w.-]+)|\n|[^\\'"<\n#$]+|[\s\S]/y;

/** The text without comments and heredoc bodies: neither is shell steps, and a quote in them is only a letter. */
function codeOf(src: string): string {
  let code = "";
  let heredocs: { end: string; tabs: boolean; plain: boolean }[] = [];
  let i = 0;
  while (i < src.length) {
    PIECE.lastIndex = i;
    const [piece, dash, end] = PIECE.exec(src)!;
    i += piece.length;
    if (piece === "'" || piece === '"' || (piece === "$" && src[i] === "'")) unsure();
    if (piece[0] === '"' && SUBSTITUTION.test(piece)) unsure();
    if (piece === "#" && (code === "" || (/[\s;&|()]/.test(code.at(-1)!) && code.at(-2) !== "\\"))) {
      while (i < src.length && src[i] !== "\n") i += 1;
      continue;
    }
    if (end) heredocs.push({ end: dequote(end), tabs: dash === "-", plain: /^[\w.-]/.test(end) });
    code += piece;
    if (piece !== "\n") continue;
    for (const doc of heredocs) {
      for (let closed = false; !closed && i < src.length;) {
        const stop = src.indexOf("\n", i);
        const line = src.slice(i, stop < 0 ? src.length : stop);
        i = stop < 0 ? src.length : stop + 1;
        closed = (doc.tabs ? line.replace(/^\t+/, "") : line) === doc.end;
        if (!closed && doc.plain && SUBSTITUTION.test(line)) unsure();
      }
    }
    heredocs = [];
  }
  return code;
}

interface Step {
  words: string[];
  piped: boolean;
  /** The files its output goes to. */
  outs: string[];
}

function stepsOf(src: string): Step[] {
  const steps: Step[] = [];
  /** The commands a `(`, `$(` or backtick stands inside of; `array` for `A=(…)`, whose words are data. */
  const outer: { step: Step; open: string; glued: boolean; array: boolean; before: number }[] = [];
  let step: Step = { words: [], piped: false, outs: [] };
  let sink: string[] = step.words;
  /** The last token was part of a word, so the next one goes on with it (`"a"b`). */
  let glued = false;
  let redirect: string[] | null = null;
  let inTest = false;
  let last = "";
  /** Right after `>&`, where a number is a stream. */
  let toStream = false;
  const start = (piped: boolean) => { step = { words: [], piped, outs: [] }; sink = step.words; redirect = null; glued = false; };
  const end = (piped: boolean) => {
    if (redirect) unsure();
    if ((step.words.length > 0 || step.outs.length > 0) && !outer.at(-1)?.array) steps.push(step);
    start(piped);
  };
  const word = (text: string) => {
    if (glued) sink[sink.length - 1] += text;
    // `>&2`, `>&-`: another stream, not a file.
    else if (redirect && toStream && /^(?:\d+|-)$/.test(text)) { sink = [text]; redirect = null; }
    else { sink = redirect ?? step.words; sink.push(text); redirect = null; }
    glued = true;
    if (text === "[[" && sink === step.words) inTest = true;
    if (text === "]]") inTest = false;
  };
  const open = (text: string, array: boolean) => {
    outer.push({ step, open: text, glued, array, before: steps.length });
    start(false);
  };

  for (const { text, kind } of tokenizeShell(src)) {
    const previous = last;
    last = text;
    if (text === "\\\n") continue;
    if (kind === "space") {
      glued = false;
      if (text === "\n" && !inTest) end(false);
    } else if (kind !== "operator") word(text);
    else if (text === "(" && (previous === "(" || previous === "$(" )) unsure();
    else if (text === "$(" || (text === "(" && !(inTest && !/\$$/.test(previous)))) open(text, glued && /=$/.test(previous));
    else if (text === "`" && outer.at(-1)?.open !== "`") open(text, false);
    else if ((text === ")" && !inTest) || text === "`") {
      const frame = outer.at(-1);
      if (!frame || (frame.open === "`") !== (text === "`")) return unsure();
      const empty = steps.length === frame.before && step.words.length === 0;
      end(false);
      outer.pop();
      step = frame.step;
      sink = step.words;
      // `name() { … }` only names what the body does.
      if (empty && frame.open === "(" && frame.glued && step.words.length === 1) start(step.piped);
      // A subshell of its own leaves nothing; a substitution is a word whose text is unknown.
      else if (frame.glued || step.words.length > 0 || frame.open !== "(") { glued = frame.glued; word("$()"); }
    } else if (inTest) word(text);
    else if (text === "{" && step.words[0] === "function") start(false);
    else if (text === "{" || text === "}") { if (step.words.length > 0 || redirect) word(text); }
    else if (/^(?:\d*|&)[<>]/.test(text)) { glued = false; toStream = false; redirect = !/&\d+$/.test(text) ? (text.includes(">") ? step.outs : []) : null; }
    // `>&2`, `>& file`, `>| file`
    else if (redirect && (text === "&" || text === "|") && previous.endsWith(">")) toStream = text === "&";
    else end(text === "|" || text === "|&");
  }
  if (inTest || outer.length > 0) unsure();
  end(false);
  return steps;
}

/** The index of the first word at or after `i` that is neither a flag nor a flag's value; -1 past a flag not known. */
function skipFlags(words: string[], i: number, [takesValue, alone]: [RegExp, RegExp]): number {
  while (words[i]?.startsWith("-")) {
    if (takesValue.test(words[i]!)) i += 2;
    else if (alone.test(words[i]!)) i += 1;
    else return -1;
  }
  return i;
}

/** A step's words from its program on: assignments and `sudo`, `env -u X`, `timeout 60`… dropped. */
function unwrap(words: string[]): string[] {
  let i = 0;
  while (i < words.length) {
    if (ASSIGNMENT.test(words[i]!)) { i += 1; continue; }
    const wrapper = basename(words[i]!);
    const flags = WRAPPERS.get(wrapper);
    if (!flags) break;
    // `command -v rm` only looks it up.
    if (wrapper === "command" && /^-[vV]$/.test(words[i + 1] ?? "")) return [];
    i = skipFlags(words, i + 1, flags);
    if (i < 0) return unsure();
    if (wrapper === "timeout") i += 1;
  }
  return words.slice(i);
}

/** "Read a.ts" when one file is named, "Read files" otherwise. */
function onFile(verb: string, files: string[]): string {
  const [file] = files;
  return files.length === 1 && /^[\w./~@+-]*\w$/.test(file!) && /[A-Za-z]/.test(file!) ? `${verb} ${basename(file!)}` : `${verb} files`;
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

/** What `sed` does: edits files, only reads them (the names after its script), or something this cannot tell. */
function sedOf(args: string[]): { edits: boolean; reads: boolean; files: string[] } {
  const scripts: string[] = [];
  const operands: string[] = [];
  let known = true;
  for (let i = 0; i < args.length; i += 1) {
    if (args[i] === "-e") scripts.push(args[i += 1] ?? "");
    else if (!args[i]!.startsWith("-")) operands.push(args[i]!);
    else if (!/^-[nErsuz]+$/.test(args[i]!)) known = false;
  }
  if (scripts.length === 0) scripts.push(operands.shift() ?? "");
  return { edits: args.some((a) => WRITES.get("sed")!.test(a)), reads: known && scripts.every((s) => s.split(/[;\n]/).every((c) => SED_READS.test(c))), files: operands };
}

/** Whether `curl` or `wget` saves what it gets; `out` and `named` are its flags for a given file and for the URL's own name. */
function savesFile(args: string[], out: RegExp, named: RegExp | null): boolean {
  return args.some((a, i) => {
    const given = out.exec(a);
    const file = given && (given[1] || args[i + 1] || "-");
    return file ? file !== "-" && !NO_FILE.test(file) : !!named?.test(a);
  });
}

/** What the step's program does; nothing when that is not worth naming. */
function titlesOfProgram(step: Step, depth: number): string[] {
  const words = unwrap(step.words.map(dequote));
  if (words.length === 0) return [];
  const program = basename(words[0]!);
  const args = words.slice(1);
  const operands = args.filter((a) => !a.startsWith("-"));
  if (SILENT.has(program)) return [];
  if (program === "source" || program === ".") return /(?:^|\/)activate$/.test(args[0] ?? "") ? [] : [`Run ${basename(args[0] ?? "a script")}`];
  if (!/^\w[\w.+-]*$/.test(program) || /^(?:case|eval|trap)$/.test(program)) return unsure();
  const tells = args.some((a) => ONLY_TELLS.test(a));
  // After `--` a word with a dash is a file or a pattern; the programs read by their operands below would take it for a flag.
  const byOperands = FILTERS.has(program) || SIMPLE.has(program) || /^(?:tee|sponge|ls|bat|ag)$/.test(program);
  if (byOperands && args.includes("--") && args.slice(args.indexOf("--") + 1).some((a) => a.startsWith("-"))) return unsure();
  if (program === "tee" || program === "sponge") {
    if (args.includes("-")) return unsure();
    const files = operands.filter((a) => !NO_FILE.test(a));
    return files.length > 0 ? [onFile("Write", files)] : [];
  }
  const sed = program === "sed" ? sedOf(args) : null;
  if (sed?.edits) return [onFile("Edit", sed.files)];
  // It writes or runs something in a way this does not read: not "Read", and not a bare "Run sort" either.
  if (sed ? !sed.reads : args.some((a) => WRITES.get(program)?.test(a)) || (program === "uniq" && args.filter((a) => a === "-" || !/^(?:-|\d+$)/.test(a)).length > 1)) return unsure();
  // `| grep` only filters; `| xargs grep` searches.
  if (step.piped && words.length === step.words.length && FILTERS.has(program)) return [];
  if (byOperands && tells) return [`Run ${program}`];
  if (!tells && TEST_RUN.test([program, ...args].join(" "))) return ["Run tests"];

  if (program === "git") {
    let i = 0;
    while (args[i]?.startsWith("-")) i += /^(?:-[Cc]|--git-dir|--work-tree|--namespace)$/.test(args[i]!) ? 2 : 1;
    const sub = args[i];
    if (!sub || !PLAIN_WORD.test(sub)) return ["Run git"];
    const rest = args.slice(i + 1);
    const known = GIT_FLAGS.get(sub);
    const plain = !rest.includes("--help") && (!known || rest.every((a) => !a.startsWith("-") || known.test(a)));
    // `git push origin :old` deletes too.
    if (sub === "push" && (!plain || rest.some((a) => /^\+?:/.test(a)))) return unsure();
    return [(plain && GIT.get(sub)) || `Run git ${sub}`];
  }
  if (/^(?:grep|egrep|fgrep|rg|ag)$/.test(program)) {
    const pattern = operands[0] ?? "";
    return [/^[\w.-]{2,40}$/.test(pattern) ? `Search for ${pattern}` : "Search files"];
  }
  if (/^(?:cat|less|bat|head|tail|sed)$/.test(program)) {
    const files = sed?.files ?? (program === "head" || program === "tail" ? operands.filter((a) => !/^\+?\d+$/.test(a)) : operands);
    return files.length > 0 ? [onFile("Read", files)] : [];
  }
  if (program === "ls") return [operands.length === 0 ? "List files" : onFile("List", operands)];
  if (program === "find" && args.includes("-delete")) return ["Delete files"];
  if (program === "curl" && savesFile(args, /^(?:-[fsSLkgiv#]*o|--output=?)(.*)$/, /^(?:-[fsSLkgiv#]*O[a-zA-Z]*|--remote-name(?:-all)?)$/)) return ["Download files"];
  if (program === "wget" && !tells && !args.includes("--spider")) {
    const out = /^(?:-[qcnv]*O|--output-document=?)(.*)$/;
    if (!args.some((a) => out.test(a)) || savesFile(args, out, null)) return ["Download files"];
  }
  const simple = SIMPLE.get(program.toLowerCase());
  if (simple) return [simple];
  if ((program === "uv" && args[0] === "run") || program === "npx" || program === "bunx") {
    const at = skipFlags(args, program === "uv" ? 1 : 0, RUNNER_FLAGS);
    if (at >= 0 && at < args.length) return titlesOfProgram({ words: args.slice(at), piped: false, outs: [] }, depth);
  }

  if (SHELLS.has(program)) {
    // `bash -lc "…"` is how Codex sends every command: name what is inside.
    const c = args.findIndex((a) => /^-[a-z]*c$/.test(a));
    if (c >= 0 && depth > 0) return unsure();
    if (c >= 0 && args[c + 1] && args.slice(0, c).every((a, i) => a.startsWith("-") || args[i - 1] === "-o")) return titlesOf(args[c + 1]!, depth + 1);
  }
  if (INTERPRETERS.has(program)) {
    const at = args.findIndex((a) => !a.startsWith("-"));
    const script = args[at] ?? "";
    const inline = args.length === 0 || /^-(?:e|c|p|-eval|-print)?$/.test(args[0]!);
    if (!inline && /^[\w./~@+-]+\.\w+$/.test(script)) return [`Run ${scriptName(script, args.slice(at + 1))}`];
    if (inline) return [`Run a ${program} script`];
  }
  return [["Run", program, ...subcommand(args, SUBCOMMANDS.get(program) ?? 0)].join(" ")];
}

function titlesOf(command: string, depth: number): string[] {
  return stepsOf(codeOf(command)).flatMap((step) => {
    const titles = titlesOfProgram(step, depth);
    const outs = step.outs.map(dequote).filter((f) => !NO_FILE.test(f));
    return outs.length > 0 ? [...titles.filter((t) => !READS.test(t)), onFile("Write", outs)] : titles;
  });
}

const lowerFirst = (s: string): string => s.charAt(0).toLowerCase() + s.slice(1);

/** What to call `command` when the AI gave it no description; nothing when no step is worth naming (`cd src`). */
export function commandTitle(command: string): string | undefined {
  if (command.length > MAX_COMMAND) return undefined;
  let titles: string[];
  try {
    titles = [...new Set(titlesOf(command, 0))];
  } catch {
    // `unsure`, or text this reader trips over: the card is drawn without a title either way.
    return undefined;
  }
  if (titles.length > 2) {
    // "… and 2 more" must not be where the delete is.
    const rank = (t: string) => { const at = CHANGES.findIndex((c) => c.test(t)); return at < 0 ? CHANGES.length : at; };
    titles.sort((x, y) => rank(x) - rank(y));
  }
  const [first, second] = titles;
  if (!first || !second) return first;
  return titles.length === 2 ? `${first} and ${lowerFirst(second)}` : `${first}, ${lowerFirst(second)} and ${titles.length - 2} more`;
}
