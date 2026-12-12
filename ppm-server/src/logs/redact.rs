//! What is taken out of log text before the AI is shown it or it goes into a report (`log-redact.ts`), with the default options
//! (home paths, emails and chat ids on; no project names). Secrets go whatever the options say.
//!
//! The reference's patterns are JavaScript regular expressions: `\w`, `\d` and `\b` are ASCII there, and `\s` is its own set, so
//! each is spelled out here. Its lookaheads are done by hand (the cookie rule) or by keeping the character that follows (the URL
//! password rule), which gives the same text.
use regex::{Captures, Regex};
use std::sync::LazyLock;

/// JavaScript's `\s`.
pub const WS: &str = r"\t\n\x{0b}\x{0c}\r \x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}\x{feff}";
const W: &str = "A-Za-z0-9_";
const B: &str = r"(?-u:\b)";

fn re(pattern: String) -> Regex {
    Regex::new(&pattern).unwrap_or_else(|e| panic!("{pattern}: {e}"))
}

static TUNNEL_HOST: LazyLock<Regex> = LazyLock::new(|| re(format!(r"(?i){B}[a-z0-9]+(?:-[a-z0-9]+)+\.trycloudflare\.com{B}")));
/// Rules that keep their first group and replace the rest; they know a secret by its own shape.
static SHAPED: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        re(format!(r"(){B}(?:sk-[{W}-]{{20,}}|gh[pousr]_[A-Za-z0-9]{{30,}}|github_pat_[{W}]{{30,}}|eyJ[{W}-]{{8,}}\.eyJ[{W}-]{{8,}}\.[{W}-]*)")),
        re(format!(r"([0-9]{{6,}}:)[{W}-]{{30,}}")),
        re(format!(r"(://[^/{WS}:@]*:)[^@{WS}/\x{{1}}]+(@)")),
    ]
});
/// Rules that know a secret only by the name in front of it.
static NAMED: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        re(format!(r#"(?i)([?&#][{W}.-]*(?:token|key|secret|passw|auth|code|state|ticket|sig|credential)[{W}.-]*=)[^&#{WS}"'<>\[\]\x{{1}}]+"#)),
        re(format!(r#"(?i)({B}(?:proxy-)?authorization["']?[{WS}]*[:=][{WS}]*["']?)(?:(?:basic|bearer|digest|token)[{WS}]+)?[^{WS}"',;\x{{1}}]+"#)),
        re(format!(r#"(?i)({B}(?:set-)?cookie["']?[{WS}]*[:=][{WS}]*["']?)([^\r\n"'\x{{1}}]+)"#)),
        re(format!(r#"(?i)({B}bearer[{WS}]+)[^{WS}"',;\[\]\x{{1}}]+"#)),
        re(format!(r#"(?i)((?:token|secret|passw(?:or)?d|api[_-]?key|access[_-]?key|private[_-]?key)["']?[{WS}]*[:=][{WS}]*["']?)[^{WS}"'&,;)}}\[\]\x{{1}}]+"#)),
    ]
});
/// A cookie rule's lookahead: the value must hold a `name=` before any space, `;` or quote.
static COOKIE_LOOK: LazyLock<Regex> = LazyLock::new(|| re(format!(r#"^[^{WS}=;"']+="#)));
static HOME: LazyLock<Regex> = LazyLock::new(|| re(format!(r#"(?i)(?:/home/|/Users/)[^/{WS}"'`]+|[A-Za-z]:(?:\\{{1,2}}|/)Users(?:\\{{1,2}}|/)[^\\/{WS}"'`]+"#)));
static EMAIL: LazyLock<Regex> = LazyLock::new(|| re(format!(r"[{W}.+-]+@[{W}-]+(?:\.[{W}-]+)+")));
static UUID: LazyLock<Regex> = LazyLock::new(|| re(format!(r"(?i){B}([0-9a-f]{{8}})-[0-9a-f]{{4}}-[0-9a-f]{{4}}-[0-9a-f]{{4}}-[0-9a-f]{{12}}{B}")));

pub(crate) fn redact_secrets_only(text: &str) -> String {
    let mut out = TUNNEL_HOST.replace_all(text, "<tunnel>.trycloudflare.com").into_owned();
    for rule in SHAPED.iter().chain(NAMED.iter()) {
        out = rule
            .replace_all(&out, |c: &Captures| {
                let whole = c.get(0).unwrap().as_str();
                // The cookie rule only applies where its lookahead holds.
                if rule.as_str().contains("cookie") && !COOKIE_LOOK.is_match(c.get(2).map(|m| m.as_str()).unwrap_or("")) {
                    return whole.to_string();
                }
                let keep = c.get(1).map(|m| m.as_str()).unwrap_or("");
                // The URL password rule keeps the `@` it looked ahead to.
                let tail = if rule.as_str().starts_with("(://") { c.get(2).map(|m| m.as_str()).unwrap_or("") } else { "" };
                format!("{keep}[REDACTED]{tail}")
            })
            .into_owned();
    }
    out
}

/// Whether any secret rule (`SECRET_RULES.shaped` + `.named`) matches `text`, the cookie rule only where its lookahead
/// holds: a check that tells text holding a key from text that holds none.
pub(crate) fn has_secret(text: &str) -> bool {
    SHAPED.iter().chain(NAMED.iter()).any(|rule| {
        rule.captures_iter(text).any(|c| {
            !rule.as_str().contains("cookie") || COOKIE_LOOK.is_match(c.get(2).map(|m| m.as_str()).unwrap_or(""))
        })
    })
}

/// Secrets, home paths and emails taken out, chat ids left as they are (TS `redactLogText(text, { home: true, email: true,
/// chats: false, projects: [] })`).
pub(crate) fn redact_log_text_keep_chats(text: &str) -> String {
    let out = redact_secrets_only(text);
    let out = HOME.replace_all(&out, "~").into_owned();
    EMAIL.replace_all(&out, "<email>").into_owned()
}

pub fn redact_log_text(text: &str) -> String {
    let mut out = redact_secrets_only(text);
    out = HOME.replace_all(&out, "~").into_owned();
    out = EMAIL.replace_all(&out, "<email>").into_owned();
    UUID.replace_all(&out, |c: &Captures| c[1].to_string()).into_owned()
}

fn escape_js_regex(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '.' | '*' | '+' | '?' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '[' | ']' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Redacts secrets, home paths, emails, chat UUIDs, AND registered project names (`>= 3` trimmed
/// UTF-16 chars, longest-first, ASCII word/hyphen boundaries, case-insensitive) — exact match to
/// TS `redactLogText(text, { home: true, email: true, chats: true, projects })`.
pub(crate) fn redact_log_text_with_projects(text: &str, projects: &[String]) -> String {
    let out = redact_log_text(text);
    let mut escaped: Vec<String> = projects
        .iter()
        .filter(|n| n.trim().encode_utf16().count() >= 3)
        .map(|n| escape_js_regex(n))
        .collect();
    if escaped.is_empty() {
        return out;
    }
    escaped.sort_by(|a, b| b.encode_utf16().count().cmp(&a.encode_utf16().count()));
    let pattern = format!(r"(?<![\w-])(?:{})(?![\w-])", escaped.join("|"));
    let flags = regress::Flags { icase: true, ..Default::default() };
    let Ok(re) = regress::Regex::with_flags(&pattern, flags) else {
        return out;
    };
    let mut replaced = String::with_capacity(out.len());
    let mut last = 0usize;
    for m in re.find_iter(&out) {
        replaced.push_str(&out[last..m.start()]);
        replaced.push_str("<project>");
        last = m.end();
    }
    if last == 0 {
        return out;
    }
    replaced.push_str(&out[last..]);
    replaced
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_by_shape_and_by_name_go_and_identifying_text_is_shortened() {
        assert_eq!(redact_log_text("key sk-abcdefghijklmnopqrstuvwxyz1 end"), "key [REDACTED] end");
        assert_eq!(redact_log_text("GET /x?access_token=abc&y=1"), "GET /x?access_token=[REDACTED]&y=1");
        assert_eq!(redact_log_text("Authorization: Bearer abc.def"), "Authorization: [REDACTED]");
        assert_eq!(redact_log_text("Cookie: sid=abc; other=1"), "Cookie: [REDACTED]");
        assert_eq!(redact_log_text("Cookie: nothing here"), "Cookie: nothing here");
        assert_eq!(redact_log_text("postgres://user:hunter2@host/db"), "postgres://user:[REDACTED]@host/db");
        assert_eq!(redact_log_text("password: hunter2"), "password: [REDACTED]");
        assert_eq!(redact_log_text("opened /home/dev/x and C:\\Users\\dev\\y by a@b.co"), "opened ~/x and ~\\y by <email>");
        assert_eq!(redact_log_text("chat 53952680-0b07-4a1c-8d3e-111111111111"), "chat 53952680");
        assert_eq!(redact_log_text("https://ab-cd.trycloudflare.com/x"), "https://<tunnel>.trycloudflare.com/x");
    }

    #[test]
    fn project_names_redacted_longest_first_with_word_and_hyphen_boundaries() {
        let projects = vec!["ab".into(), "app".into(), "my-app".into(), "foo.bar".into()];
        assert_eq!(
            redact_log_text_with_projects("opened /home/dev/my-app and app and ab and xapp and my-app-2 and FOO.BAR", &projects),
            "opened ~/<project> and <project> and ab and xapp and my-app-2 and <project>"
        );
    }
}
