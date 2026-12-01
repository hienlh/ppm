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
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    let r = |pattern: &str, keep: bool, tail: &'static str| Rule { re: Regex::new(pattern).unwrap(), keep, tail };
    vec![
        r(r"-----BEGIN [A-Z0-9 ]{0,40}PRIVATE KEY-----(?:[\s\\rn]*[A-Za-z0-9+/=]{1,16384}|[\s\\rn]*(?:Proc-Type|DEK-Info):[^\r\n\\]{0,200})*(?:[\s\\rn]*-----END [A-Z0-9 ]{0,40}PRIVATE KEY-----)?", false, ""),
        r(r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b", false, ""),
        r(r"\b(?:sk|rk|pk)_(?:live|test)_[A-Za-z0-9]{10,}", false, ""),
        r(r"\bxox[abprs]-[A-Za-z0-9-]{10,}", false, ""),
        r(r"\bAIza[0-9A-Za-z_-]{35}", false, ""),
        r(r"(?i)(\bpwd\s*=\s*)[^;\s\x22\x27]+", true, ""),
        r(r"\b(?:sk-[\w-]{20,}|gh[pousr]_[A-Za-z0-9]{30,}|github_pat_\w{30,}|eyJ[\w-]{8,}\.eyJ[\w-]{8,}\.[\w-]*)", false, ""),
        r(r"(\d{6,}:)[\w-]{30,}", true, ""),
        r(r"(://[^/\s:@]*:)[^@\s/]+@", true, "@"),
        r(r"(?i)([?&#][\w.-]*(?:token|key|secret|passw|auth|code|state|ticket|sig|credential)[\w.-]*=)[^&#\s\x22\x27<>\[\]]+", true, ""),
        r(r#"(?i)(\b(?:proxy-)?authorization["']?\s*[:=]\s*["']?)(?:(?:basic|bearer|digest|token)\s+)?[^\s"',;]+"#, true, ""),
        r(r#"(?i)(\b(?:set-)?cookie["']?\s*[:=]\s*["']?)(?:[^\s=;"']+=[^\r\n"']*)"#, true, ""),
        r(r#"(?i)(\bbearer\s+)[^\s"',;\[\]]+"#, true, ""),
        r(r#"(?i)((?:token|secret|passw(?:or)?d|api[_-]?key|access[_-]?key|private[_-]?key)["']?\s*[:=]\s*["']?)[^\s"'&,;)}\[\]]+"#, true, ""),
    ]
});

pub fn redact_for_telegram(text: &str) -> String {
    let mut out = text.to_owned();
    for rule in RULES.iter() {
        out = rule
            .re
            .replace_all(&out, |c: &Captures| {
                let keep = if rule.keep { c.get(1).map_or("", |m| m.as_str()) } else { "" };
                if keep.ends_with("[REDACTED]") {
                    return c[0].to_owned();
                }
                format!("{keep}[REDACTED]{}", rule.tail)
            })
            .into_owned();
    }
    out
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
