//! Hard-limit categories and credential/secret matchers.
//! Exact port of `src/shared/hard-limit-category.ts` and
//! `src/services/smart-approval/hard-limit-types.ts` (TS `76b70b9d1`).

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum HardLimitCategory {
    Message,
    Production,
    Destructive,
    Money,
    Secrets,
    Permissions,
}

impl HardLimitCategory {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Production => "production",
            Self::Destructive => "destructive",
            Self::Money => "money",
            Self::Secrets => "secrets",
            Self::Permissions => "permissions",
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Message => "Message to other people",
            Self::Production => "Production",
            Self::Destructive => "Deletes data that is hard to get back",
            Self::Money => "Spends money",
            Self::Secrets => "Reads secrets",
            Self::Permissions => "Changes what an AI may do",
        }
    }

    /// Stable reporting order used by `hard_limits_of` (matching TS `hard-limits.ts`).
    pub(crate) const fn report_order(self) -> usize {
        match self {
            Self::Permissions => 0,
            Self::Message => 1,
            Self::Production => 2,
            Self::Destructive => 3,
            Self::Money => 4,
            Self::Secrets => 5,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HardLimitHit {
    pub category: HardLimitCategory,
    pub reason: String,
}

/// Whether an "Allow & remember" rule may waive this kind for one project.
pub(crate) const fn is_waivable_hard_limit(category: HardLimitCategory) -> bool {
    !matches!(category, HardLimitCategory::Message | HardLimitCategory::Permissions)
}

fn is_path_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')
}

/// Port of `SECRET_PATH` in `hard-limit-types.ts` without regex lookarounds, plus config files that hold tokens
/// (`.mcp.json`, `~/.claude.json`, gh's `hosts.yml`…), so reading one always asks instead of resting on the judge.
///
/// File names and folders that hold credentials. A sample (`.env.example`) is not one, and the bare
/// word "credentials" counts only as a path's last part, so a commit message naming it does not.
/// Bounded by anything that cannot be part of a file name, so `cat .env|`, `@.env` and `$(cat .env)`
/// name it too.
pub(crate) fn is_secret_path(text: &str) -> bool {
    static CORE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i-u)(?:",
            r"\.env(?:\.[A-Za-z0-9_-]+)?|",
            r"\.ssh[/\\]|",
            r"\.aws[/\\]|",
            r"\.gnupg[/\\]|",
            r"\.kube[/\\]config|",
            r"\.docker[/\\]config\.json|",
            r"\.npmrc|",
            r"\.netrc|",
            r"\.pgpass|",
            r"\.git-credentials|",
            r"id_rsa|",
            r"id_ed25519|",
            r"id_ecdsa|",
            r"\.?credentials(?:\.json)?|",
            r"secrets?\.(?:json|ya?ml|toml|env)|",
            r"[A-Za-z0-9_-]+\.(?:pem|p12|pfx|kdbx)|",
            r"\.ppm[/\\]|",
            r"ppm(?:\.dev)?\.db|",
            r"\.codex[/\\]auth\.json|",
            r"\.cloudflared[/\\]|",
            // Config files that commonly carry an API key or OAuth token: an MCP server's `env` block, Claude's and
            // Codex's own config, the GitHub CLI's login, Python's package index login, the Windows spelling of .netrc.
            r"\.mcp\.json|",
            r"\.claude\.json|",
            r"\.codex[/\\]config\.toml|",
            r"\.config[/\\]gh[/\\]hosts\.ya?ml|",
            r"\.pypirc|",
            r"_netrc",
            r")"
        ))
        .unwrap()
    });

    let mut offset = 0usize;
    while offset < text.len() {
        let Some(m) = CORE.find_at(text, offset) else {
            break;
        };
        let start = m.start();
        let end = m.end();
        let matched = m.as_str();
        let next_step = text[start..]
            .chars()
            .next()
            .map_or(text.len(), |c| start + c.len_utf8());

        // Left boundary: (^|[^\w.-]) preceded by (?<!process)
        let prev = text[..start].chars().next_back();
        let left_ok = match prev {
            None => true,
            Some(c) if !is_path_word_char(c) => {
                let before_boundary = &text[..start - c.len_utf8()];
                !before_boundary
                    .as_bytes()
                    .len()
                    .checked_sub(7)
                    .and_then(|idx| before_boundary.as_bytes().get(idx..))
                    .is_some_and(|tail| tail.eq_ignore_ascii_case(b"process"))
            }
            Some(_) => false,
        };

        // Right boundary: ($|[^\w.-])
        let right_ok = match text[end..].chars().next() {
            None => true,
            Some(c) => !is_path_word_char(c),
        };

        if left_ok && right_ok {
            let lower = matched.to_ascii_lowercase();
            // `.env(?!\.(example|sample|template|dist)\b)(\.[\w-]+)?`
            if let Some(after_env) = lower.strip_prefix(".env") {
                let is_sample = [".example", ".sample", ".template", ".dist"]
                    .iter()
                    .any(|sfx| {
                        after_env.strip_prefix(sfx).is_some_and(|rest| {
                            rest.chars()
                                .next()
                                .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'))
                        })
                    });
                if !is_sample {
                    return true;
                }
            } else if matches!(
                lower.as_str(),
                "credentials" | ".credentials" | "credentials.json"
            ) {
                // `(?<=[/\\])\.?credentials(\.json)?` — bare word needs a path separator before it,
                // whereas `.credentials.json` is matched unconditionally in TS.
                if matches!(prev, Some('/' | '\\')) {
                    return true;
                }
            } else {
                return true;
            }
        }
        offset = next_step;
    }
    false
}

/// Exact port of `SECRET_ENV_REF` in `hard-limit-types.ts`.
///
/// `$GITHUB_TOKEN`, `${API_KEY}`, `$env:AWS_SECRET_ACCESS_KEY`. The secret word has to be a whole
/// part of the name between underscores, so `$TOKENIZER_PATH` is not one.
pub(crate) fn has_secret_env_ref(text: &str) -> bool {
    static ENV_REF: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i-u)\$(?:env:)?\{?([A-Za-z0-9_]+)").unwrap());
    static SECRET_IDENT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i-u)^(?:[A-Za-z0-9]+_)*(?:TOKEN|SECRET|PASSWORD|PASSWD|APIKEY|API_KEY|PRIVATE_KEY|ACCESS_KEY|SECRET_KEY|CREDENTIALS?)(?:_[A-Za-z0-9]+)*$",
        )
        .unwrap()
    });
    for caps in ENV_REF.captures_iter(text) {
        if let Some(ident) = caps.get(1) {
            if SECRET_IDENT.is_match(ident.as_str()) {
                return true;
            }
        }
    }
    false
}
