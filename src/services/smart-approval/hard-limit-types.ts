/** The categories live in shared code, which the remembered-rule patterns read too. */
export {
  HARD_LIMIT_LABELS, isWaivableHardLimit, type HardLimitCategory, type HardLimitHit,
} from "../../shared/hard-limit-category.ts";

/**
 * File names and folders that hold credentials. A sample (`.env.example`) is not one, and the bare
 * word "credentials" counts only as a path's last part, so a commit message naming it does not.
 */
export const SECRET_PATH = /(^|[\s/\\'"=])(\.env(?!\.(example|sample|template|dist)\b)(\.[\w-]+)?|\.ssh[/\\]|\.aws[/\\]|\.gnupg[/\\]|\.kube[/\\]config|\.docker[/\\]config\.json|\.npmrc|\.netrc|\.pgpass|\.git-credentials|id_rsa|id_ed25519|id_ecdsa|(?<=[/\\])\.?credentials(\.json)?|secrets?\.(json|ya?ml|toml|env)|[\w-]+\.(pem|p12|pfx|kdbx)|\.ppm[/\\]|ppm(\.dev)?\.db|\.credentials\.json|\.codex[/\\]auth\.json|\.cloudflared[/\\])($|[\s/\\'"])/i;

/** `$GITHUB_TOKEN`, `${API_KEY}`, `$env:AWS_SECRET_ACCESS_KEY`. */
export const SECRET_ENV_REF = /\$(env:)?\{?[A-Za-z_]*(TOKEN|SECRET|PASSWORD|PASSWD|API_?KEY|PRIVATE_KEY|ACCESS_KEY|CREDENTIALS?)[A-Za-z_]*\}?/i;
