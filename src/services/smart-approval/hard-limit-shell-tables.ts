/**
 * The fixed tables the shell hard-limit rules (`hard-limit-shell.ts`) read: which hosts, programs
 * and verbs send messages, deploy, delete, spend or read secrets. Kept apart so the rules read as
 * logic and the lists can grow without touching it.
 */

export const MESSAGE_HOSTS = /hooks\.slack\.com|slack\.com\/api|api\.telegram\.org|discord(app)?\.com\/api|api\.twilio\.com|graph\.microsoft\.com|gmail\.googleapis\.com|api\.sendgrid\.com|api\.mailgun\.net|outlook\.office(365)?\.com|api\.zalo|graph\.facebook\.com/i;
export const MAIL_PROGRAMS = new Set(["sendmail", "mail", "mailx", "mutt", "msmtp", "swaks"]);
// Bounded by letters only: `slack_api.py` and `send-message` still name them.
export const MESSAGE_WORDS = /(?<![a-z])(slack|telegram|discord|whatsapp|zalo|teams|gmail|email|e-mail|sms|messenger)(?![a-z])/i;
export const SEND_WORDS = /(?<![a-z])(send|post|reply|message|comment|chat|notify|dm)(?![a-z])/i;
/**
 * Inline code (`python -c "…"`, `node -e "…"`) names its data as well as its actions, so words like
 * `reply_count` or `auto_send_count` say nothing; there a message needs a call that sends one.
 */
export const SEND_API = /postMessage|sendMessage|send_message|post_message|chat\.post|chat_post|\.send\(|smtplib|sendmail|requests\.post|httpx\.post|urlopen\([^)]*data=|method\s*[:=]\s*["']POST/i;
/** The flag after which an interpreter takes code rather than a script file. */
export const INLINE_CODE_FLAG = /^(-c|-e|--eval|-p|--print|-r)$/;
export const SCRIPT_RUNNERS = /^(python3?|py|node|bun|deno|ruby|php|perl|curl|wget|https?|xh|pwsh|powershell|bash|sh|.+\.(py|js|ts|sh|rb|ps1))$/;
/** A test run names its test files (`telegram-send.test.ts`), which says nothing about sending. */
export const TEST_RUNNERS = /^(test|jest|vitest|pytest|mocha|ava|tap|playwright)$/;

export const DEPLOY: Array<[string, RegExp]> = [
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
export const PUBLISHERS = new Set(["npm", "pnpm", "yarn", "bun"]);
export const PROTECTED_BRANCH = /^(main|master|prod|production|release|live)$/;
/** A script named for a release, run against production (`./deploy.sh production`). */
export const RELEASE_SCRIPT = /deploy|release|publish|ship|rollout/i;
export const PRODUCTION_ARG = /^(prod|production|live)$/i;
export const ENV_FLAG = /^(--env|--environment|--stage)$/;

/** Statements that remove rows, tables or databases, in any SQL a command or tool carries. */
export const SQL_DESTRUCTIVE = /\b(drop\s+(table|database|schema|index|view|collection)|truncate\s+(table\s+)?["`\w]|delete\s+from\s+["`\w.[]|alter\s+table\s+\S+\s+drop\b)/i;

export const SECRET_STORES: Array<[string, RegExp]> = [
  ["security", /^(find-generic-password|find-internet-password|dump-keychain)$/],
  ["pass", /^(show)$/],
  ["op", /^(read|item|document)$/],
  ["bw", /^(get|list)$/],
  ["vault", /^(read|kv)$/],
  ["gpg", /^(-d|--decrypt)$/],
];
export const CLOUD = new Set(["aws", "gcloud", "az", "doctl", "hcloud", "linode-cli", "vultr-cli"]);
export const CLOUD_SPEND = /^(create|run-instances|launch|provision|deploy|scale|purchase|buy|start-instances|request-spot-instances)$/;
export const CLOUD_DELETE = /^(delete|delete-[\w-]+|destroy|remove|rm|rb|purge|terminate-instances|terminate)$/;
/** Shells whose `-c` (PowerShell's `-Command`) carries a whole command of its own. */
export const NESTED_SHELLS = /^(bash|sh|zsh|dash|ksh|fish|pwsh|powershell|cmd)$/;
export const NESTED_FLAG = /^(-c|-lc|-ic|-command|-c:|\/c|\/k)$/i;
export const DELETE_PROGRAMS = new Set(["rm", "rmdir", "del", "erase", "rd", "remove-item", "shred", "unlink", "srm"]);

/**
 * PPM's own routes and files that decide what an AI may do: a chat's mode, the approval cards and
 * rules, the AI and project settings, and the database holding them all.
 */
export const PPM_PERMISSION_ROUTES = /\/permission-mode\b|sessions-collab\/approvals|approval-rules|ai-approvals|\/api\/settings\/ai\b|\/api\/projects\/[^\s/'"]+\/settings|\/api\/assistant\/settings|\/api\/feature-intros/i;
export const PPM_DB_FILE = /ppm(\.dev)?\.db\b/i;
