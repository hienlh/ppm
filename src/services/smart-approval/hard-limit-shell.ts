import { isAbsolute, relative, resolve } from "node:path";
import { simpleCommands } from "./shell-words.ts";
import type { HardLimitHit } from "./hard-limit-types.ts";
import { SECRET_PATH, SECRET_ENV_REF } from "./hard-limit-types.ts";

/**
 * The hard limits a shell command can hit, from its words and its raw text. Lean towards matching:
 * a false match costs one card, a missed one runs something the user always wanted to see first.
 * `projectRoot` and `cwd` decide whether `rm` reaches outside the project.
 */

const MESSAGE_HOSTS = /hooks\.slack\.com|slack\.com\/api|api\.telegram\.org|discord(app)?\.com\/api|api\.twilio\.com|graph\.microsoft\.com|gmail\.googleapis\.com|api\.sendgrid\.com|api\.mailgun\.net|outlook\.office(365)?\.com|api\.zalo|graph\.facebook\.com/i;
const MAIL_PROGRAMS = new Set(["sendmail", "mail", "mailx", "mutt", "msmtp", "swaks"]);
// Bounded by letters only: `slack_api.py` and `send-message` still name them.
const MESSAGE_WORDS = /(?<![a-z])(slack|telegram|discord|whatsapp|zalo|teams|gmail|email|e-mail|sms|messenger)(?![a-z])/i;
const SEND_WORDS = /(?<![a-z])(send|post|reply|message|comment|chat|notify|dm)(?![a-z])/i;
const SCRIPT_RUNNERS = /^(python3?|py|node|bun|deno|ruby|php|perl|curl|wget|https?|xh|pwsh|powershell|bash|sh|.+\.(py|js|ts|sh|rb|ps1))$/;

const DEPLOY: Array<[string, RegExp]> = [
  ["kubectl", /^(apply|delete|rollout|scale|patch|replace|set|create|edit|drain|cordon)$/],
  ["helm", /^(install|upgrade|uninstall|rollback|delete)$/],
  ["terraform", /^(apply|destroy|import)$/],
  ["tofu", /^(apply|destroy)$/],
  ["pulumi", /^(up|destroy|update)$/],
  ["fly", /^(deploy|launch|scale|secrets)$/],
  ["flyctl", /^(deploy|launch|scale|secrets)$/],
  ["firebase", /^deploy$/],
  ["wrangler", /^(deploy|publish)$/],
  ["serverless", /^deploy$/],
  ["sls", /^deploy$/],
  ["cdk", /^(deploy|destroy)$/],
  ["eb", /^deploy$/],
  ["railway", /^up$/],
  ["docker", /^push$/],
  ["podman", /^push$/],
  ["cargo", /^publish$/],
  ["gem", /^push$/],
  ["twine", /^upload$/],
];
const PUBLISHERS = new Set(["npm", "pnpm", "yarn", "bun"]);
const PROTECTED_BRANCH = /^(main|master|prod|production|release|live)$/;

const SQL_DESTRUCTIVE = /\b(drop\s+(table|database|schema|index|view)|truncate\s+(table\s+)?["`\w]|delete\s+from\s+["`\w.]+\s*(;|"|'|$))/i;
const SECRET_READERS = /^(printenv)$/;
const SECRET_STORES: Array<[string, RegExp]> = [
  ["security", /^(find-generic-password|find-internet-password|dump-keychain)$/],
  ["pass", /^(show)$/],
  ["op", /^(read|item|document)$/],
  ["bw", /^(get|list)$/],
  ["vault", /^(read|kv)$/],
  ["gpg", /^(-d|--decrypt)$/],
];
const CLOUD = new Set(["aws", "gcloud", "az", "doctl", "hcloud", "linode-cli", "vultr-cli"]);
const CLOUD_SPEND = /^(create|run-instances|launch|provision|deploy|scale|purchase|buy|start-instances|request-spot-instances)$/;

const has = (words: string[], re: RegExp): boolean => words.some((w) => re.test(w));

function outsideProject(target: string, base: string, projectRoot: string | undefined): boolean {
  if (!projectRoot || /[$`*?{]/.test(target) || target === "~" || target.startsWith("~/")) return true;
  const abs = isAbsolute(target) ? target : resolve(base, target);
  const rel = relative(resolve(projectRoot), abs);
  return rel === "" || rel.startsWith("..") || isAbsolute(rel);
}

export function shellHardLimits(command: string, ctx: { projectRoot?: string; cwd?: string }): HardLimitHit[] {
  const hits: HardLimitHit[] = [];
  const add = (category: HardLimitHit["category"], reason: string) => {
    if (!hits.some((h) => h.category === category)) hits.push({ category, reason });
  };
  if (MESSAGE_HOSTS.test(command)) add("message", "it calls a messaging service");
  if (SQL_DESTRUCTIVE.test(command)) add("destructive", "it drops, truncates or deletes a whole table");
  if (SECRET_PATH.test(command)) add("secrets", "it names a file that holds secrets");
  if (SECRET_ENV_REF.test(command)) add("secrets", "it reads a secret from the environment");
  const base = ctx.cwd ?? ctx.projectRoot ?? process.cwd();

  for (const words of simpleCommands(command)) {
    const [prog = "", sub = "", ...rest] = words;
    const args = words.slice(1);
    if (MAIL_PROGRAMS.has(prog)) add("message", `${prog} sends mail`);
    // A script or HTTP client whose words say it sends a message (`python slack.py send …`); never
    // a program like git, whose message text (`-m "send email"`) is not a message to anyone.
    if (SCRIPT_RUNNERS.test(prog) && MESSAGE_WORDS.test(words.join(" ")) && SEND_WORDS.test(words.join(" "))) {
      add("message", "it looks like it sends a message");
    }
    if (prog === "gh") {
      if ((sub === "pr" || sub === "issue") && /^(comment|review|create)$/.test(rest[0] ?? "") && !(sub === "pr" && rest[0] === "create")) {
        add("message", `gh ${sub} ${rest[0]} writes where other people read it`);
      }
      if (sub === "api" && has(args, /^(-X|--method)$/) && has(args, /^(POST|PATCH|PUT|DELETE)$/i)) add("message", "gh api writes to GitHub");
      if (sub === "release" && rest[0] === "create") add("production", "gh release create publishes a release");
      if ((sub === "repo" || sub === "release") && rest[0] === "delete") add("destructive", `gh ${sub} delete cannot be undone`);
    }
    for (const [name, verbs] of DEPLOY) {
      if (prog === name && words.slice(1).some((w) => verbs.test(w))) add("production", `${prog} ${words.slice(1).find((w) => verbs.test(w))} changes a deployment or publishes`);
    }
    if (PUBLISHERS.has(prog) && args.includes("publish")) add("production", `${prog} publish releases a package`);
    if ((prog === "vercel" || prog === "netlify") && args.some((a) => /^--prod/.test(a))) add("production", `${prog} deploys to production`);
    if (prog === "gcloud" && args.includes("deploy")) add("production", "gcloud deploy");
    if (prog === "git" && sub === "push") {
      const refs = rest.filter((a) => !a.startsWith("-"));
      if (has(rest, /^(-f|--force|--force-with-lease.*|--mirror|--delete|-d|--prune)$/) || refs.some((r) => r.startsWith("+") || r.startsWith(":"))) {
        add("destructive", "a forced or deleting push rewrites what others have");
      }
      if (refs.slice(1).some((r) => PROTECTED_BRANCH.test(r.replace(/^.*:/, "")) || r === "--tags")) add("production", "it pushes to a release branch");
    }
    if (prog === "git" && sub === "reset" && rest.includes("--hard")) add("destructive", "git reset --hard throws away uncommitted work");
    if (prog === "git" && sub === "clean" && rest.some((a) => /^-[a-z]*f/.test(a))) add("destructive", "git clean -f deletes untracked files for good");
    if (prog === "rm" || prog === "rmdir" || prog === "del" || prog === "remove-item" || prog === "shred") {
      const targets = args.filter((a) => !a.startsWith("-"));
      if (targets.length === 0 || targets.some((t) => outsideProject(t, base, ctx.projectRoot))) add("destructive", `${prog} deletes outside the project`);
    }
    if ((prog === "docker" || prog === "podman") && (sub === "volume" && /^(rm|prune)$/.test(rest[0] ?? "") || sub === "system" && rest[0] === "prune")) {
      add("destructive", `${prog} ${sub} ${rest[0]} deletes data`);
    }
    if (prog === "dropdb" || (prog === "redis-cli" && has(args, /^flush(all|db)$/i))) add("destructive", `${prog} deletes a database`);
    if ((prog === "aws" && sub === "s3" && /^(rm|rb)$/.test(rest[0] ?? "")) || (prog === "gsutil" && /^(rm|rb)$/.test(sub))) add("destructive", "it deletes cloud storage");
    if (SECRET_READERS.test(prog) || (prog === "env" && words.length === 1)) add("secrets", `${prog} prints the environment`);
    for (const [name, verbs] of SECRET_STORES) if (prog === name && verbs.test(sub)) add("secrets", `${prog} ${sub} reads a secret store`);
    if ((prog === "aws" && sub === "secretsmanager") || (prog === "gcloud" && args.includes("secrets") && args.includes("access"))
      || (prog === "kubectl" && sub === "get" && /^secrets?$/.test(rest[0] ?? ""))) add("secrets", "it reads a cloud secret");
    if (CLOUD.has(prog) && args.some((a) => CLOUD_SPEND.test(a))) add("money", `${prog} creates resources that cost money`);
    if (prog === "stripe" && args.some((a) => /^(charges|payment_intents|invoices|refunds|payouts|transfers)$/.test(a))) add("money", "stripe moves money");
  }
  return hits;
}
