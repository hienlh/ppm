//! Secrets taken out of text bound for Telegram (`redactForTelegram`, `log-redact.ts` rules). Telegram keeps every
//! message on its servers, so a title or a line the bridge relays goes through this first.
//! Approximation of the TS rules: the Rust `regex` crate has no look-ahead, so the two rules that use one (URL
//! password, cookie) are written to consume what they keep. Every rule keeps the same leading group as TS.
use regex::{Captures, Regex};
use std::sync::LazyLock;

struct Rule {
    re: Regex,
    keep: bool,
    /// Text after the replacement that the rule consumed only to look ahead.
    tail: &'static str,
    /// True when the rule identifies a secret only by a preceding name (`password:`, `Bearer`, `pwd=`, `?token=`),
    /// matching TS `TELEGRAM_NAMED_SECRETS` + `SECRET_RULES.named`.
    named: bool,
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    let r = |pattern: &str, keep: bool, tail: &'static str, named: bool| Rule {
        re: Regex::new(pattern).unwrap(),
        keep,
        tail,
        named,
    };
    vec![
        // A PEM private key keeps its BEGIN line and hides the key material up to the END line, or, for a key cut off
        // before it, the base64 lines that follow. TS caps the lines at 512 of 16384 characters; the `regex` crate's size
        // limit refuses counted repeats that large, so they are unbounded here.
        r(r"(-----BEGIN [A-Z0-9 ]{0,40}PRIVATE KEY-----)(?:(?:(?:\s|\\[rn])+(?:[A-Za-z0-9+/=]+|(?:Proc-Type|DEK-Info):[^\r\n\\]{0,200}))*(?:\s|\\[rn])+-----END [A-Z0-9 ]{0,40}PRIVATE KEY-----|(?:(?:\r?\n|\\r?\\n)(?:[A-Za-z0-9+/=]+|(?:Proc-Type|DEK-Info):[^\r\n\\]{0,200}))+)", true, "", false),
        r(r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b", false, "", false),
        r(r"\b(?:sk|rk|pk)_(?:live|test)_[A-Za-z0-9]{10,}", false, "", false),
        r(r"\bxox[abprs]-[A-Za-z0-9-]{10,}", false, "", false),
        r(r"\bAIza[0-9A-Za-z_-]{35}", false, "", false),
        r(r"(?i)(\bpwd\s*=\s*)[^;\s\x22\x27]+", true, "", true),
        r(r"\b(?:sk-[\w-]{20,}|gh[pousr]_[A-Za-z0-9]{30,}|github_pat_\w{30,}|eyJ[\w-]{8,}\.eyJ[\w-]{8,}\.[\w-]*)", false, "", false),
        r(r"(\d{6,}:)[\w-]{30,}", true, "", false),
        r(r"(://[^/\s:@]*:)[^@\s/]+@", true, "@", false),
        r(r"(?i)([?&#][\w.-]*(?:token|key|secret|passw|auth|code|state|ticket|sig|credential)[\w.-]*=)[^&#\s\x22\x27<>\[\]]+", true, "", true),
        r(r#"(?i)(\b(?:proxy-)?authorization["']?\s*[:=]\s*["']?)(?:(?:basic|bearer|digest|token)\s+)?[^\s"',;]+"#, true, "", true),
        r(r#"(?i)(\b(?:set-)?cookie["']?\s*[:=]\s*["']?)(?:[^\s=;"']+=[^\r\n"']*)"#, true, "", true),
        r(r#"(?i)(\bbearer\s+)[^\s"',;\[\]]+"#, true, "", true),
        r(r#"(?i)((?:token|secret|passw(?:or)?d|api[_-]?key|access[_-]?key|private[_-]?key)["']?\s*[:=]\s*["']?)[^\s"'&,;)}\[\]]+"#, true, "", true),
    ]
});

/// One stretch of text matched by a secret rule (`telegram-html-format.ts::SecretMatch`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretMatch {
    pub text: String,
    pub named: bool,
}

/// Every stretch of `text` that one of `redact_secrets`'s rules matches, each rule run independently over
/// the whole text (`telegram-html-format.ts::secretMatches`).
pub fn secret_matches(text: &str) -> Vec<SecretMatch> {
    let mut out = Vec::new();
    for rule in RULES.iter() {
        for m in rule.re.find_iter(text) {
            let matched = m.as_str().strip_suffix(rule.tail).unwrap_or(m.as_str());
            if !matched.is_empty() {
                out.push(SecretMatch {
                    text: matched.to_owned(),
                    named: rule.named,
                });
            }
        }
    }
    out
}

/// A `*.trycloudflare.com` host is PPM's own link back to the person; the Logs rules would rename it, Telegram keeps it.
static TUNNEL_HOST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b[a-z0-9]+(?:-[a-z0-9]+)+\.trycloudflare\.com\b").unwrap());
static HELD: LazyLock<Regex> = LazyLock::new(|| Regex::new("\u{3}(\\d+)\u{3}").unwrap());

/// Secrets taken out of `text`, and how many stretches were hidden (what a card says as "N secret-looking values hidden").
pub fn redact_secrets(text: &str) -> (String, usize) {
    let mut held: Vec<String> = Vec::new();
    let stripped: String = text.chars().filter(|c| !matches!(c, '\u{1}'..='\u{3}')).collect();
    let mut out = TUNNEL_HOST
        .replace_all(&stripped, |c: &Captures| {
            held.push(c[0].to_owned());
            format!("\u{3}{}\u{3}", held.len() - 1)
        })
        .into_owned();
    let mut hidden = 0;
    for rule in RULES.iter() {
        out = rule
            .re
            .replace_all(&out, |c: &Captures| {
                let keep = if rule.keep { c.get(1).map_or("", |m| m.as_str()) } else { "" };
                if keep.ends_with("[REDACTED]") {
                    return c[0].to_owned();
                }
                hidden += 1;
                format!("{keep}[REDACTED]{}", rule.tail)
            })
            .into_owned();
    }
    let out = HELD.replace_all(&out, |c: &Captures| held.get(c[1].parse::<usize>().unwrap_or(usize::MAX)).cloned().unwrap_or_default()).into_owned();
    (out, hidden)
}

pub fn redact_for_telegram(text: &str) -> String {
    redact_secrets(text).0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_tokens_and_named_secrets_are_hidden_and_words_are_not() {
        for (said, hidden) in [
            ("key sk-ant-api03-abcdefghijklmnopqrstuvwx here", "sk-ant-api03"),
            ("bot 123456789:AAFabcdefghijklmnopqrstuvwxyz0123456 end", "AAFabcdef"),
            ("postgres://me:hunter2@db/x", "hunter2"),
            ("Authorization: Bearer abc.def.ghi", "abc.def.ghi"),
            ("open https://x/y?token=s3cret&b=1", "s3cret"),
            ("api_key = abc123", "abc123"),
            ("AKIAABCDEFGHIJKLMNOP", "AKIAABCDEFGHIJKLMNOP"),
        ] {
            let out = redact_for_telegram(said);
            assert!(!out.contains(hidden) && out.contains("[REDACTED]"), "{said} -> {out}");
        }
        assert_eq!(redact_for_telegram("Reset the build link"), "Reset the build link");
        assert!(redact_for_telegram("bot 123456789:AAFabcdefghijklmnopqrstuvwxyz0123456").contains("123456789:[REDACTED]"));
        assert!(redact_for_telegram("postgres://me:hunter2@db/x").ends_with("@db/x"));
    }
}
