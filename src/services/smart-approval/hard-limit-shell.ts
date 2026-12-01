import { isAbsolute, relative, resolve } from "node:path";
import { baseName, simpleCommands } from "./shell-words.ts";
import type { HardLimitHit } from "./hard-limit-types.ts";
import { SECRET_PATH, SECRET_ENV_REF } from "./hard-limit-types.ts";
import { expandWord, insideTemp, shellVariables, type ShellVar } from "./shell-temp-paths.ts";
import {
  CLOUD, CLOUD_DELETE, CLOUD_SPEND, DELETE_PROGRAMS, DEPLOY, ENV_FLAG, MAIL_PROGRAMS, MESSAGE_HOSTS, MESSAGE_WORDS,
  NESTED_FLAG, NESTED_SHELLS, PPM_DB_FILE, PPM_PERMISSION_ROUTES, PRODUCTION_ARG, PROTECTED_BRANCH, PUBLISHERS,
  RELEASE_SCRIPT, SCRIPT_RUNNERS, SECRET_STORES, SEND_API, SEND_WORDS, SQL_DESTRUCTIVE, TEST_RUNNERS, INLINE_CODE_FLAG,
} from "./hard-limit-shell-tables.ts";

/**
 * The hard limits a shell command can hit, from its words and its raw text. Lean towards matching:
 * a false match costs one card, a missed one runs something the user always wanted to see first.
 * `projectRoot` and `cwd` decide whether a delete reaches outside the project; a `cd` earlier in the
 * same command moves that folder, and one PPM cannot follow makes every relative path count as
 * outside. A shell started with `-c` is read as a command of its own.
 */

const MAX_NESTING = 3;
/** Programs that run the script named after them, so the script is what the command is. */
const INTERPRETERS = /^(python3?|py|node|bun|deno|ruby|php|perl|pwsh|powershell|bash|sh|zsh)$/;
const GLOB = /[*?[{]/;
const has = (words: string[], re: RegExp): boolean => words.some((w) => re.test(w));

/** Commands that only list a folder or test that a path exists: naming a secret file there reads none of it. */
const LIST_ONLY = new Set(["ls", "dir", "test-path", "get-childitem", "gci", "stat", "test", "[", "tree", "which", "where"]);
/** Searches whose first plain argument (or `-e`/`-Pattern` value) is a pattern, not a file to read. */
const SEARCHES = new Set(["grep", "egrep", "fgrep", "rg", "findstr", "select-string", "sls"]);

/** The words of a command that may name a file it reads: a search's pattern and a listing's paths are not. */
function readWords(prog: string, args: string[]): string[] {
  if (LIST_ONLY.has(prog)) return [];
  if (!SEARCHES.has(prog)) return args;
  const out: string[] = [];
  let patternSeen = false;
  for (let i = 0; i < args.length; i++) {
    const a = args[i]!;
    if (/^(-e|--regexp|-pattern)$/i.test(a)) { i++; patternSeen = true; continue; }
    if (a.startsWith("-")) { out.push(a); continue; }
    if (!patternSeen) { patternSeen = true; continue; }
    out.push(a);
  }
  return out;
}

/** Whether a word, with the command's own variables filled in, points into a temporary folder. */
function pointsToTemp(word: string, vars: Map<string, ShellVar>): boolean {
  const expanded = expandWord(word, vars);
  if (!expanded) return false;
  return "temp" in expanded || insideTemp(expanded.text);
}

/** Whether `PPM_HOME` is, for this command, a fresh temporary folder: an isolated test, never the live one. */
function isolatedPpmHome(vars: Map<string, ShellVar>): boolean {
  const home = vars.get("PPM_HOME") ?? vars.get("ppm_home");
  if (!home) return false;
  return home.kind === "temp" || (home.kind === "path" && insideTemp(home.value));
}

/**
 * Whether `target`, from `base`, is scratch: strictly inside a temporary folder, and neither the
 * project nor anything holding it or inside it (a project can itself live under temp: a test
 * checkout, a throwaway worktree, whose `.git` is still its history). `~` is never relative.
 */
function scratchPath(target: string, base: string | null, projectRoot: string | undefined): boolean {
  if (/^~([/\\]|$)/.test(target)) return false;
  const abs = isAbsolute(target) || /^\/[a-zA-Z]\//.test(target) ? target : base === null ? null : resolve(base, target);
  if (!abs || !insideTemp(abs)) return false;
  if (!projectRoot) return true;
  const fold = (p: string) => (process.platform === "win32" ? resolve(p).toLowerCase() : resolve(p));
  const down = relative(fold(projectRoot), fold(abs));
  const up = relative(fold(abs), fold(projectRoot));
  const inside = down === "" || (!down.startsWith("..") && !isAbsolute(down));
  const holds = !up.startsWith("..") && !isAbsolute(up);
  return !inside && !holds;
}

/** Whether deleting `target` from `base` (null: a folder PPM lost track of) could reach outside the project. */
function deletesOutside(target: string, base: string | null, projectRoot: string | undefined): boolean {
  if (!projectRoot || /[$`%]/.test(target) || target === "~" || /^~[/\\]/.test(target)) return true;
  let path = target;
  const glob = path.search(GLOB);
  if (glob >= 0) {
    // `dist/*` deletes inside `dist`; `*` alone deletes the whole folder it runs in.
    const head = path.slice(0, glob);
    const cut = Math.max(head.lastIndexOf("/"), head.lastIndexOf("\\"));
    path = cut >= 0 ? head.slice(0, cut + 1) : ".";
  }
  if (!isAbsolute(path) && base === null) return true;
  const abs = isAbsolute(path) ? path : resolve(base!, path);
  const rel = relative(resolve(projectRoot), abs);
  if (rel === "" || rel.startsWith("..") || isAbsolute(rel)) return true;
  // The repository's history is not a file the project can get back.
  return /^\.git([/\\]|$)/i.test(rel);
}

/** `git -C dir -c k=v push …` → `["push", …]`: git's own options come before its subcommand. */
function gitArgs(words: string[]): string[] {
  let i = 1;
  while (i < words.length && words[i]!.startsWith("-")) {
    i += /^(-C|-c|--git-dir|--work-tree|--namespace|--exec-path|--config-env)$/.test(words[i]!) ? 2 : 1;
  }
  return words.slice(i);
}

export function shellHardLimits(command: string, ctx: { projectRoot?: string; cwd?: string; powershell?: boolean }, depth = 0): HardLimitHit[] {
  const hits: HardLimitHit[] = [];
  const add = (category: HardLimitHit["category"], reason: string) => {
    if (!hits.some((h) => h.category === category)) hits.push({ category, reason });
  };
  if (MESSAGE_HOSTS.test(command)) add("message", "it calls a messaging service");
  if (SQL_DESTRUCTIVE.test(command)) add("destructive", "it drops, truncates or deletes from a table");
  const vars = shellVariables(command);
  if (SECRET_ENV_REF.test(command)) add("secrets", "it reads a secret from the environment");
  if (PPM_PERMISSION_ROUTES.test(command)) add("permissions", "it calls PPM's own approval or permission settings");
  let base: string | null = ctx.cwd ?? ctx.projectRoot ?? process.cwd();

  for (const words of simpleCommands(command, { powershell: ctx.powershell })) {
    const [prog = "", sub = "", ...rest] = words;
    const args = words.slice(1);
    const joined = words.join(" ");
    // A file that holds secrets, named where the command reads or copies it; not in a listing, an
    // existence test or a search pattern, and not a copy under a temporary folder of this command's.
    const named = [prog, ...readWords(prog, args)].filter((w) => !pointsToTemp(w, vars));
    if (named.some((w) => SECRET_PATH.test(` ${w} `))) add("secrets", "it names a file that holds secrets");

    if (/^(cd|pushd|chdir|set-location|sl)$/.test(prog)) {
      const to = args.find((a) => !a.startsWith("-"));
      base = !to || /[$`~%]/.test(to) ? null : isAbsolute(to) ? to : base === null ? null : resolve(base, to);
      continue;
    }
    if (depth < MAX_NESTING && NESTED_SHELLS.test(prog)) {
      const flag = args.findIndex((a) => NESTED_FLAG.test(a));
      const script = flag >= 0 ? args.slice(flag + 1).join(" ") : "";
      if (script) for (const h of shellHardLimits(script, { projectRoot: ctx.projectRoot, cwd: base ?? undefined }, depth + 1)) add(h.category, h.reason);
    }
    if (depth < MAX_NESTING && prog === "eval" && args.length) {
      for (const h of shellHardLimits(args.join(" "), { projectRoot: ctx.projectRoot, cwd: base ?? undefined }, depth + 1)) add(h.category, h.reason);
    }

    // Messages to people.
    if (MAIL_PROGRAMS.has(prog)) add("message", `${prog} sends mail`);
    // A script or HTTP client whose words say it sends a message (`python slack.py send …`); never
    // a program like git, whose message text (`-m "send email"`) is not a message to anyone, and
    // never a test run, whose file names say nothing about sending. Inline code is read for a call
    // that sends (`SEND_API`), because its words name data too (`reply_count`, `auto_send_count`).
    const testRun = TEST_RUNNERS.test(sub) || args.some((a) => TEST_RUNNERS.test(a) || a === "--test");
    if (SCRIPT_RUNNERS.test(prog) && !testRun) {
      const codeAt = args.findIndex((a) => INLINE_CODE_FLAG.test(a));
      const inline = codeAt >= 0 ? (args[codeAt + 1] ?? "") : "";
      const argv = [prog, ...args.filter((_, i) => i !== codeAt + 1 || codeAt < 0)].join(" ");
      if ((MESSAGE_WORDS.test(argv) && SEND_WORDS.test(argv)) || (MESSAGE_WORDS.test(inline) && SEND_API.test(inline))) {
        add("message", "it looks like it sends a message");
      }
    }
    if (prog === "gh") {
      // Opening a pull request and commenting on one or on an issue are the project's own work, which
      // the user chose not to be asked about (decisions.md, after build): `pr-discussion.ts` lets
      // them run. Opening an issue is still a message to other people.
      if (sub === "issue" && rest[0] === "create") add("message", "gh issue create writes where other people read it");
      const writes = (has(args, /^(-X|--method)$/) && has(args, /^(POST|PATCH|PUT|DELETE)$/i)) || has(args, /^(-f|-F|--field|--raw-field|--input)$|^--(raw-)?field=/);
      // A GraphQL query sends its fields with -f/-F and changes nothing; a mutation does.
      const graphqlRead = rest[0] === "graphql" && !/\bmutation\b/i.test(joined);
      // A comment or a reply on a pull request or an issue: the user chose not to be asked about those,
      // and through the API it is the same comment `gh issue comment` posts. Opening an issue asks.
      const prComment = rest.some((a) => /(^|\/)(pulls|issues)\/\d+\/comments(\/\d+\/replies)?$|(^|\/)pulls\/comments\/\d+\/replies$/.test(a));
      if (sub === "api" && writes && !graphqlRead && !prComment) add("message", "gh api writes to GitHub");
      if (sub === "release" && rest[0] === "create") add("production", "gh release create publishes a release");
      if ((sub === "repo" || sub === "release") && rest[0] === "delete") add("destructive", `gh ${sub} delete cannot be undone`);
      if (sub === "auth" && rest[0] === "token") add("secrets", "gh auth token prints a GitHub token");
    }

    // Production.
    for (const [name, verbs] of DEPLOY) {
      if (prog === name && args.some((w) => verbs.test(w))) add("production", `${prog} ${args.find((w) => verbs.test(w))} changes a deployment or publishes`);
    }
    if (PUBLISHERS.has(prog) && args.includes("publish")) add("production", `${prog} publish releases a package`);
    if ((prog === "vercel" || prog === "netlify") && args.some((a) => /^--prod/.test(a))) add("production", `${prog} deploys to production`);
    if (prog === "gcloud" && args.includes("deploy")) add("production", "gcloud deploy");
    // `--env production` anywhere, or a release script (`./deploy.sh prod`) given production.
    const envProduction = args.some((a, i) => (ENV_FLAG.test(args[i - 1] ?? "") && PRODUCTION_ARG.test(a)) || /^--(env|environment|stage)=(prod|production|live)$/i.test(a));
    const script = INTERPRETERS.test(prog) ? sub : prog;
    if (envProduction || (RELEASE_SCRIPT.test(script) && args.some((a) => PRODUCTION_ARG.test(a)))) {
      add("production", "it runs against production");
    }

    // Deletes that are hard to get back.
    if (prog === "git") {
      const [gsub = "", ...grest] = gitArgs(words);
      if (gsub === "push") {
        const refs = grest.filter((a) => !a.startsWith("-"));
        if (has(grest, /^(-f|--force|--force-with-lease.*|--force-if-includes|--mirror|--delete|-d|--prune)$/) || refs.some((r) => r.startsWith("+") || r.startsWith(":"))) {
          add("destructive", "a forced or deleting push rewrites what others have");
        }
        if (refs.slice(1).some((r) => PROTECTED_BRANCH.test(r.replace(/^.*:/, ""))) || grest.includes("--tags") || grest.includes("--all")) {
          add("production", "it pushes to a release branch");
        }
      }
      if (gsub === "reset" && grest.includes("--hard")) add("destructive", "git reset --hard throws away uncommitted work");
      if (gsub === "clean" && grest.some((a) => /^-[a-z]*f/i.test(a) || a === "--force")) add("destructive", "git clean -f deletes untracked files for good");
      if (gsub === "credential" && grest[0] === "fill") add("secrets", "git credential fill prints a stored password");
    }
    if (DELETE_PROGRAMS.has(prog)) {
      // cmd's own switches (`del /q`, `rd /s`) are not paths. A target the command made with
      // `mktemp -d`, or one inside a temporary folder (a chat's scratchpad, the OS temp folder), is
      // scratch; a variable it cannot pin down still counts as outside.
      const targets = args.filter((a) => !a.startsWith("-") && !/^\/[a-z]$/i.test(a));
      const outside = targets.filter((t) => {
        const expanded = expandWord(t, vars);
        if (!expanded) return true;
        if ("temp" in expanded) return false;
        if (scratchPath(expanded.text, base, ctx.projectRoot)) return false;
        return deletesOutside(expanded.text, base, ctx.projectRoot);
      });
      if (targets.length === 0 || outside.length > 0) add("destructive", `${prog} deletes outside the project or its history`);
    }
    if (prog === "find" && (args.includes("-delete") || args.some((a, i) => /^-(exec|execdir|ok)$/.test(a) && DELETE_PROGRAMS.has(baseName(args[i + 1] ?? ""))))) {
      const starts = args.slice(0, Math.max(0, args.findIndex((a) => /^[-(!]/.test(a))));
      if ((starts.length ? starts : ["."]).some((t) => deletesOutside(t, base, ctx.projectRoot))) add("destructive", "find deletes outside the project");
    }
    if (prog === "xargs" && args.some((a) => DELETE_PROGRAMS.has(baseName(a)))) add("destructive", "xargs deletes whatever it is handed");
    if ((prog === "docker" || prog === "podman") && (sub === "volume" && /^(rm|prune)$/.test(rest[0] ?? "") || sub === "system" && rest[0] === "prune")) {
      add("destructive", `${prog} ${sub} ${rest[0]} deletes data`);
    }
    if (prog === "dropdb" || (prog === "redis-cli" && has(args, /^flush(all|db)$/i))) add("destructive", `${prog} deletes a database`);
    if ((prog === "aws" && sub === "s3" && /^(rm|rb)$/.test(rest[0] ?? "")) || (prog === "gsutil" && /^(rm|rb)$/.test(sub))) add("destructive", "it deletes cloud storage");
    if (CLOUD.has(prog) && args.some((a) => CLOUD_DELETE.test(a))) add("destructive", `${prog} deletes cloud resources`);
    if ((prog === "prisma" && ((sub === "migrate" && rest[0] === "reset") || (sub === "db" && has(rest, /^--(force-reset|accept-data-loss)$/))))
      || has(args, /^db:(drop|reset|purge|schema:load)$/) || (args.includes("flush") && words.some((w) => /manage\.py$/.test(w)))) {
      add("destructive", "it wipes a database");
    }

    // Money and secrets.
    if (prog === "printenv" || (prog === "env" && words.length === 1)) add("secrets", `${prog} prints the environment`);
    for (const [name, verbs] of SECRET_STORES) if (prog === name && verbs.test(sub)) add("secrets", `${prog} ${sub} reads a secret store`);
    if ((prog === "aws" && sub === "secretsmanager") || (prog === "gcloud" && args.includes("secrets") && args.includes("access"))
      || (prog === "kubectl" && sub === "get" && /^secrets?$/.test(rest[0] ?? ""))) add("secrets", "it reads a cloud secret");
    if (CLOUD.has(prog) && args.some((a) => CLOUD_SPEND.test(a))) add("money", `${prog} creates resources that cost money`);
    if (prog === "stripe" && args.some((a) => /^(charges|payment_intents|invoices|refunds|payouts|transfers)$/.test(a))) add("money", "stripe moves money");

    // What an AI may do: PPM's own CLI and database.
    // An isolated test (`PPM_HOME=$(mktemp -d)`) changes a scratch PPM, never what an AI may do.
    if (prog === "ppm" && !isolatedPpmHome(vars) && ((sub === "chat" && rest[0] === "mode") || (sub === "config" && /^(set|unset|reset|import|edit)$/.test(rest[0] ?? ""))
      || (/^projects?$/.test(sub) && rest.includes("settings") && rest.some((a) => /^(set|unset|patch|reset)$/.test(a)))
      || has(args, /approval|permission/i))) {
      add("permissions", `ppm ${sub} changes what an AI may do`);
    }
    if (/^sqlite3?$/.test(prog) && args.some((a) => PPM_DB_FILE.test(a) && !pointsToTemp(a, vars))) add("permissions", "it opens PPM's own database");
  }
  return hits;
}
