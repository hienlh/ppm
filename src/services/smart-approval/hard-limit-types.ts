/**
 * The four kinds of call that always ask, in every mode including Bypass (decisions.md, round 1):
 * messages to other people, production (deploy, prod database writes, releases), deleting data that
 * is hard to recover, and spending money or reading secrets. Every one except messages to people
 * may be waived for one project by an "Allow & remember" rule; a message always shows its card.
 */
export type HardLimitCategory = "message" | "production" | "destructive" | "money" | "secrets";

export interface HardLimitHit {
  category: HardLimitCategory;
  /** A short English reason, for the card and the log. */
  reason: string;
}

export const HARD_LIMIT_LABELS: Record<HardLimitCategory, string> = {
  message: "Message to other people",
  production: "Production",
  destructive: "Deletes data that is hard to get back",
  money: "Spends money",
  secrets: "Reads secrets",
};

/** Whether an "Allow & remember" rule may waive this kind for one project. */
export const isWaivableHardLimit = (category: HardLimitCategory): boolean => category !== "message";

/**
 * File names and folders that hold credentials. A sample (`.env.example`) is not one, and the bare
 * word "credentials" counts only as a path's last part, so a commit message naming it does not.
 */
export const SECRET_PATH = /(^|[\s/\\'"=])(\.env(?!\.(example|sample|template|dist)\b)(\.[\w-]+)?|\.ssh[/\\]|\.aws[/\\]|\.gnupg[/\\]|\.kube[/\\]config|\.docker[/\\]config\.json|\.npmrc|\.netrc|\.pgpass|\.git-credentials|id_rsa|id_ed25519|id_ecdsa|(?<=[/\\])\.?credentials(\.json)?|secrets?\.(json|ya?ml|toml|env)|[\w-]+\.(pem|p12|pfx|kdbx)|\.ppm[/\\]|ppm(\.dev)?\.db|\.credentials\.json|\.codex[/\\]auth\.json|\.cloudflared[/\\])($|[\s/\\'"])/i;

/** `$GITHUB_TOKEN`, `${API_KEY}`, `$env:AWS_SECRET_ACCESS_KEY`. */
export const SECRET_ENV_REF = /\$(env:)?\{?[A-Za-z_]*(TOKEN|SECRET|PASSWORD|PASSWD|API_?KEY|PRIVATE_KEY|ACCESS_KEY|CREDENTIALS?)[A-Za-z_]*\}?/i;
