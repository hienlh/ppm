/** The categories live in shared code, which the remembered-rule patterns read too. */
export {
  HARD_LIMIT_LABELS, isWaivableHardLimit, type HardLimitCategory, type HardLimitHit,
} from "../../shared/hard-limit-category.ts";

/**
 * File names and folders that hold credentials. A sample (`.env.example`) is not one, and the bare
 * word "credentials" counts only as a path's last part, so a commit message naming it does not.
 * Bounded by anything that cannot be part of a file name, so `cat .env|`, `@.env` and `$(cat .env)`
 * name it too.
 */
export const SECRET_PATH = /(?<!process)(^|[^\w.-])(\.env(?!\.(example|sample|template|dist)\b)(\.[\w-]+)?|\.ssh[/\\]|\.aws[/\\]|\.gnupg[/\\]|\.kube[/\\]config|\.docker[/\\]config\.json|\.npmrc|\.netrc|\.pgpass|\.git-credentials|id_rsa|id_ed25519|id_ecdsa|(?<=[/\\])\.?credentials(\.json)?|secrets?\.(json|ya?ml|toml|env)|[\w-]+\.(pem|p12|pfx|kdbx)|\.ppm[/\\]|ppm(\.dev)?\.db|\.credentials\.json|\.codex[/\\]auth\.json|\.cloudflared[/\\])($|[^\w.-])/i;

/**
 * `$GITHUB_TOKEN`, `${API_KEY}`, `$env:AWS_SECRET_ACCESS_KEY`. The secret word has to be a whole part
 * of the name between underscores, so `$TOKENIZER_PATH` is not one.
 */
export const SECRET_ENV_REF = /\$(env:)?\{?(?:[A-Za-z0-9]+_)*(TOKEN|SECRET|PASSWORD|PASSWD|APIKEY|API_KEY|PRIVATE_KEY|ACCESS_KEY|SECRET_KEY|CREDENTIALS?)(?:_[A-Za-z0-9]+)*(?![A-Za-z0-9_])/i;
