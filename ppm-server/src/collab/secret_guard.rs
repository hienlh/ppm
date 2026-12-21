//! The secret check for the PPM Assistant's messages to a manager chat (`assistant_guards::secret_findings`): it
//! looks for VALUES that are secrets, never for the words that name them.
//!
//! The Telegram redactor (`assistant::telegram::redact`) hides whatever follows a name such as `Bearer`, `token:`
//! or `secret=`, which is right for text bound for Telegram but refused a message that only said "Bearer token",
//! "cookie", "hash mật khẩu" and "JWT secret". This check reuses the redactor's rules that recognise a value by its
//! shape (key prefixes, PEM blocks, bot tokens, a password in a URL) and judges the named forms by the value:
//!
//! - `name=value` (no spaces) for a password, secret, token or credential name: a value of 8 or more characters
//!   (12 or more when it is only letters, so a plain word such as `disabled` is not one);
//! - `name: value` with spaces, `key=value`, `Authorization: Bearer value`, `cookie: sid=value`: only a long (16 or
//!   more) token-like value, one with a digit or an inner capital and enough entropy;
//! - a standalone run with all three of lower case, upper case and a digit, enough entropy, and not a hash (pure
//!   hex): 40 or more letters, digits, `-` and `_`, or 24 to 39 plain letters and digits that are more varied. This
//!   is what catches "the Bearer token is <value>", where nothing but the value's own shape says it is one.
//!
//! A refusal names the kind, where the value starts and a masked excerpt: a fixed known prefix or the name, then
//! the length. No character of a value is ever shown beyond such a prefix.
use crate::assistant::telegram::redact::secret_matches;
use regex::Regex;
use std::{collections::HashMap, sync::LazyLock};

/// Key prefixes the masked excerpt may show (they are not secret), longest first where one starts another.
const PREFIXES: &[(&str, &str)] = &[
    ("sk-ant-", "Anthropic API key"),
    ("sk-", "API key"),
    ("sk_live_", "Stripe key"),
    ("sk_test_", "Stripe key"),
    ("rk_live_", "Stripe key"),
    ("rk_test_", "Stripe key"),
    ("pk_live_", "Stripe key"),
    ("pk_test_", "Stripe key"),
    ("github_pat_", "GitHub token"),
    ("ghp_", "GitHub token"),
    ("gho_", "GitHub token"),
    ("ghu_", "GitHub token"),
    ("ghs_", "GitHub token"),
    ("ghr_", "GitHub token"),
    ("xoxb-", "Slack token"),
    ("xoxp-", "Slack token"),
    ("xoxa-", "Slack token"),
    ("xoxr-", "Slack token"),
    ("xoxs-", "Slack token"),
    ("AKIA", "AWS access key"),
    ("ASIA", "AWS access key"),
    ("AIza", "Google API key"),
    ("eyJ", "JWT"),
];

/// A header and payload and signature, each a run of base64url; the redactor's own JWT rule wants a second `eyJ`.
static JWT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\beyJ[\w-]{8,}\.[\w-]{8,}\.[\w-]{8,}").unwrap());
/// `name`, what sits before the separator, `:` or `=`, what sits after it, and the value.
static ASSIGN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b([\w.-]*(?:token|secret|passw(?:or)?d|pwd|credential|key)[\w.-]*)(["']?\s*)([:=])(["']?\s*)([^\s"'&,;)}\]\[<>]+)"#).unwrap()
});
/// The same shape as `ASSIGN` for the Vietnamese names of a password, a key and a secret code, which hold spaces and
/// so cannot be part of an English name's word.
static VI_ASSIGN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(mật khẩu|mat khau|khoá|khóa|mã bí mật)(["']?\s*)([:=])(["']?\s*)([^\s"'&,;)}\]\[<>]+)"#).unwrap()
});
static BEARER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:\bauthorization["']?\s*[:=]\s*["']?(?:(?:basic|bearer|digest|token)\s+)?|\bbearer\s+)([^\s"',;\[\]]+)"#).unwrap()
});
static COOKIE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)\b(?:set-)?cookie["']?\s*[:=]\s*["']?[^\s=;"']+=([^\s;"']+)"#).unwrap());
static LONG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z0-9_-]{24,}").unwrap());

/// One value that looks like a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SecretFinding {
    /// What was suspected: "GitHub token", "password assignment", "JWT".
    pub(crate) kind: &'static str,
    /// Where it starts, in characters of the text that was checked.
    pub(crate) at: usize,
    /// A masked excerpt: a fixed known prefix or the name, then the length. Never a character of the value.
    pub(crate) excerpt: String,
    /// The stretch of text matched, used only to compare it with what PPM itself wrote. Never shown.
    pub(crate) raw: String,
    /// Found through a name (`password=…`, `Bearer …`, `cookie: …`) rather than by the shape of the value.
    pub(crate) named: bool,
}

struct Hit {
    start: usize,
    end: usize,
    kind: &'static str,
    excerpt: String,
    named: bool,
}

fn entropy(v: &str) -> f64 {
    let n = v.chars().count() as f64;
    if n == 0.0 {
        return 0.0;
    }
    let mut counts: HashMap<char, usize> = HashMap::new();
    for c in v.chars() {
        *counts.entry(c).or_default() += 1;
    }
    counts
        .values()
        .map(|&k| {
            let p = k as f64 / n;
            -p * p.log2()
        })
        .sum()
}

/// A value that looks generated: long enough, with a digit or a capital inside it, and varied.
fn token_like(v: &str, min_len: usize) -> bool {
    if v.chars().count() < min_len || !v.chars().any(char::is_alphabetic) {
        return false;
    }
    let has_digit = v.chars().any(|c| c.is_ascii_digit());
    let has_lower = v.chars().any(char::is_lowercase);
    let inner_upper = v.chars().skip(1).any(char::is_uppercase);
    (has_digit || (inner_upper && has_lower)) && entropy(v) >= 3.0
}

/// A value that stands for no secret: a variable reference, a mask, a path or a link, a number.
fn placeholder(v: &str) -> bool {
    v.starts_with(['$', '%', '{', '/', '.'])
        || v.starts_with("http")
        || v.chars().all(|c| matches!(c, '*' | 'x' | 'X' | '.' | '-' | '_' | '#') || c.is_ascii_digit())
}

/// Whether the value after a name is a secret: for a `strong` name written tight (`name=value`) 8 or more characters
/// (12 or more when only letters), otherwise a long token-like value.
fn assigned_value(strong: bool, gap_before: &str, gap_after: &str, value: &str) -> bool {
    let tight = !gap_before.chars().any(char::is_whitespace) && !gap_after.chars().any(char::is_whitespace);
    let n = value.chars().count();
    if strong && tight {
        n >= 8 && (n >= 12 || !value.chars().all(char::is_alphabetic))
    } else {
        token_like(value, 16)
    }
}

fn describe_shaped(t: &str) -> (&'static str, String) {
    let n = t.chars().count();
    if t.starts_with("-----BEGIN") {
        return ("private key", format!("-----BEGIN … PRIVATE KEY-----…({n} chars)"));
    }
    if t.starts_with("://") {
        return ("password in a URL", format!("://…:…@…({n} chars)"));
    }
    for &(prefix, kind) in PREFIXES {
        if t.starts_with(prefix) {
            return (kind, format!("{prefix}…({n} chars)"));
        }
    }
    if t.chars().next().is_some_and(|c| c.is_ascii_digit()) && t.contains(':') {
        return ("Telegram bot token", format!("…({n} chars)"));
    }
    ("secret", format!("…({n} chars)"))
}

/// The word the name was recognised by, whether that makes it a name that is a secret on its own, and its kind.
fn name_kind(lname: &str) -> (&'static str, bool, &'static str) {
    for (word, label, kind) in [
        ("passw", "password", "password assignment"),
        ("pwd", "password", "password assignment"),
        ("secret", "secret", "secret assignment"),
        ("token", "token", "token assignment"),
        ("credential", "credential", "credential assignment"),
    ] {
        if lname.contains(word) {
            return (label, true, kind);
        }
    }
    let key_strong = ["api", "access", "private", "signing", "encryption", "auth"].iter().any(|k| lname.contains(k));
    ("key", key_strong, "key assignment")
}

/// Every value in `text` that looks like a secret, in order of position, none inside another.
pub(crate) fn find_secrets(text: &str) -> Vec<SecretFinding> {
    let mut hits: Vec<Hit> = Vec::new();
    // The redactor's rules that recognise a value by its shape.
    for m in secret_matches(text).into_iter().filter(|m| !m.named) {
        if let Some(start) = text.find(&m.text) {
            let (kind, excerpt) = describe_shaped(&m.text);
            hits.push(Hit { start, end: start + m.text.len(), kind, excerpt, named: false });
        }
    }
    for m in JWT.find_iter(text) {
        let (kind, excerpt) = describe_shaped(m.as_str());
        hits.push(Hit { start: m.start(), end: m.end(), kind, excerpt, named: false });
    }
    for c in ASSIGN.captures_iter(text) {
        let (whole, name, gap_before, gap_after, value) = (c.get(0).unwrap(), &c[1], &c[2], &c[4], &c[5]);
        if placeholder(value) {
            continue;
        }
        let (label, strong, kind) = name_kind(&name.to_lowercase());
        if assigned_value(strong, gap_before, gap_after, value) {
            let excerpt = format!("{label}=…({} chars)", value.chars().count());
            hits.push(Hit { start: whole.start(), end: whole.end(), kind, excerpt, named: true });
        }
    }
    for c in VI_ASSIGN.captures_iter(text) {
        let (whole, name, gap_before, gap_after, value) = (c.get(0).unwrap(), c[1].to_lowercase(), &c[2], &c[4], &c[5]);
        if placeholder(value) {
            continue;
        }
        let kind = match name.as_str() {
            "mật khẩu" | "mat khau" => "password assignment",
            "mã bí mật" => "secret assignment",
            _ => "key assignment",
        };
        // All five names are treated like `password` and `secret`: a name with only a word after it passes.
        if assigned_value(true, gap_before, gap_after, value) {
            let excerpt = format!("{name}=…({} chars)", value.chars().count());
            hits.push(Hit { start: whole.start(), end: whole.end(), kind, excerpt, named: true });
        }
    }
    for c in BEARER.captures_iter(text) {
        let (whole, value) = (c.get(0).unwrap(), &c[1]);
        if !placeholder(value) && token_like(value, 16) {
            let label = if whole.as_str().to_lowercase().contains("bearer") { "Bearer" } else { "Authorization" };
            hits.push(Hit {
                start: whole.start(),
                end: whole.end(),
                kind: "authorization token",
                excerpt: format!("{label} …({} chars)", value.chars().count()),
                named: true,
            });
        }
    }
    for c in COOKIE.captures_iter(text) {
        let (whole, value) = (c.get(0).unwrap(), &c[1]);
        if !placeholder(value) && token_like(value, 16) {
            hits.push(Hit {
                start: whole.start(),
                end: whole.end(),
                kind: "cookie value",
                excerpt: format!("cookie …({} chars)", value.chars().count()),
                named: true,
            });
        }
    }
    for m in LONG.find_iter(text) {
        let (before, after) = (text[..m.start()].chars().next_back(), text[m.end()..].chars().next());
        if matches!(before, Some('/' | '.' | '\\')) || matches!(after, Some('/' | '.' | '\\')) {
            continue;
        }
        // A click-tracking value in a link's query (`fbclid=…`, `utm_*=…`) is long and random but identifies no one.
        if super::secret_guard_tracking::is_tracking_value(text, m.start(), m.end()) {
            continue;
        }
        let v = m.as_str();
        let all_classes = v.chars().any(|c| c.is_ascii_lowercase()) && v.chars().any(|c| c.is_ascii_uppercase()) && v.chars().any(|c| c.is_ascii_digit());
        // From 40 characters a `-` or `_` may sit inside; a shorter run counts only when it is plain letters and
        // digits (a slug, an identifier or a UUID is not) and more varied.
        let long_enough = if v.len() >= 40 { entropy(v) >= 4.2 } else { v.chars().all(|c| c.is_ascii_alphanumeric()) && entropy(v) >= 4.3 };
        if all_classes && !v.chars().all(|c| c.is_ascii_hexdigit()) && long_enough {
            hits.push(Hit {
                start: m.start(),
                end: m.end(),
                kind: "high-entropy token",
                excerpt: format!("…({} chars)", v.chars().count()),
                named: false,
            });
        }
    }
    hits.sort_by_key(|h| (h.start, std::cmp::Reverse(h.end)));
    let mut out = Vec::new();
    let mut last_end = 0usize;
    for h in hits {
        if h.start < last_end {
            continue;
        }
        last_end = h.end;
        out.push(SecretFinding {
            kind: h.kind,
            at: text[..h.start].chars().count(),
            excerpt: h.excerpt,
            raw: text[h.start..h.end].to_owned(),
            named: h.named,
        });
    }
    out
}

/// The refusal an unattended send gets: what was suspected, where, and a masked excerpt of up to three findings.
pub(crate) fn refusal(findings: &[SecretFinding]) -> String {
    let article = |kind: &str| if kind.starts_with(['A', 'E', 'I', 'O', 'U']) { "an" } else { "a" };
    let shown: Vec<String> = findings
        .iter()
        .take(3)
        .map(|f| format!("{} {} `{}` at character {}", article(f.kind), f.kind, f.excerpt, f.at))
        .collect();
    let more = if findings.len() > 3 { format!(" and {} more", findings.len() - 3) } else { String::new() };
    format!(
        "Refused: the message looks like it holds a secret ({}{more}), and nobody is here to approve it. Tell the user instead, without the secret; if it is not a real secret, reword it without a value of that shape.",
        shown.join("; ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Strings that look like secrets are built here, never written out whole, so nothing in the source is one.
    fn repeat(c: char, n: usize) -> String {
        c.to_string().repeat(n)
    }
    const MIXED_36: &str = "Zq8KfT3vLmX9pRb2YhNc7WdJ4sGa6EuV1oPi";
    const MIXED_44: &str = "Zq8KfT3vLmX9pRb2YhNc7WdJ4sGa6EuV1oPiAxCyQtBz";

    fn kinds(text: &str) -> Vec<&'static str> {
        find_secrets(text).iter().map(|f| f.kind).collect()
    }

    #[test]
    fn the_wording_that_was_refused_passes() {
        for said in [
            "Cho em hỏi về dọn dữ liệu Mixpanel (NX-5290): các property như Bearer token, cookie, hash mật khẩu và JWT secret có bị lưu trong event không?",
            "Mixpanel cleanup NX-5290: events may carry a Bearer token, a cookie, a password hash and the JWT secret.",
            "Which fields hold the Bearer token: cookie, hash mật khẩu, JWT secret: yes or no?",
            "NX-5290 — xoá Bearer token, cookie, hash mật khẩu và JWT secret khỏi event Mixpanel, anh xác nhận giúp em.",
        ] {
            assert!(find_secrets(said).is_empty(), "{said} -> {:?}", find_secrets(said));
        }
    }

    #[test]
    fn names_alone_pass_in_english_and_vietnamese() {
        for said in [
            "Rotate the API key and the token, then check the password and the secret.",
            "The Authorization header carries a Bearer token; the cookie holds the session.",
            "Authorization: Bearer token",
            "cookie: session",
            "token: cookie",
            "password: required",
            "JWT secret: không có trong event",
            "secret = null, token = none, api_key = unset",
            "Có lưu mật khẩu, token, cookie, JWT secret hay API key nào không?",
            "hash mật khẩu và khoá bí mật không được ghi vào event",
            "mật khẩu: không có trong event, mat khau: required, khoá: không, khóa = none, mã bí mật: rỗng",
            "Mật khẩu = null, MÃ BÍ MẬT: chưa đặt",
            "Set password=disabled and token=true for the demo, max_tokens=4096, tokens=1000000000.",
            "Use --token=$GITHUB_TOKEN and password=${DB_PASSWORD} and secret=<redacted> and key=[REDACTED].",
            "The PEM private key block starts with -----BEGIN PRIVATE KEY----- and ends with the matching END line.",
        ] {
            assert!(find_secrets(said).is_empty(), "{said} -> {:?}", find_secrets(said));
        }
    }

    #[test]
    fn ordinary_text_with_hashes_paths_and_slugs_passes() {
        for said in [
            "tip 21de19dc91a1c622dc8157f27ffeefb89917d6d0 on fix/ppm366-secret-guard-names",
            "sha256 ad76c5bc3395de75cf07b8bef612745a0bb6d5c1afd7834c0a3ee5ca7c0a8fa5 matches",
            "see D:\\ppm-wt\\ppm366-secret-guard\\ppm-server\\src\\collab\\secret_guard_with_a_long_file_name.rs",
            "mixpanel-cleanup-for-the-nx-5290-ticket-with-a-very-long-descriptive-slug-name",
            "https://example.com/some/very/long/path/with-a-token-in-the-name?page=2",
            "Please check the build status for alpha.",
        ] {
            assert!(find_secrets(said).is_empty(), "{said} -> {:?}", find_secrets(said));
        }
    }

    #[test]
    fn every_real_value_pattern_is_refused_with_a_masked_excerpt() {
        let gh36 = format!("ghp_{}", repeat('a', 36));
        let cases: Vec<(String, &str, String)> = vec![
            (format!("use sk-ant-api03-{} please", repeat('b', 30)), "Anthropic API key", "sk-ant-…(".into()),
            (format!("key sk-{}", repeat('c', 28)), "API key", "sk-…(".into()),
            (format!("stripe sk_live_{}", repeat('d', 24)), "Stripe key", "sk_live_…(".into()),
            (format!("token {gh36}"), "GitHub token", "ghp_…(40 chars)".into()),
            (format!("token gho_{}", repeat('e', 36)), "GitHub token", "gho_…(40 chars)".into()),
            (format!("pat github_pat_{}", repeat('f', 40)), "GitHub token", "github_pat_…(".into()),
            (format!("slack xoxb-{}", repeat('1', 20)), "Slack token", "xoxb-…(".into()),
            (format!("slack xoxp-{}-abc", repeat('2', 20)), "Slack token", "xoxp-…(".into()),
            (format!("aws AKIA{}", repeat('A', 16)), "AWS access key", "AKIA…(20 chars)".into()),
            (format!("aws ASIA{}", repeat('B', 16)), "AWS access key", "ASIA…(20 chars)".into()),
            (format!("google AIza{}", repeat('g', 35)), "Google API key", "AIza…(39 chars)".into()),
            (format!("jwt eyJ{}.eyJ{}.{}", repeat('h', 12), repeat('p', 12), repeat('s', 20)), "JWT", "eyJ…(".into()),
            (format!("jwt eyJ{}.{}.{}", repeat('h', 12), repeat('p', 12), repeat('s', 20)), "JWT", "eyJ…(".into()),
            (format!("-----BEGIN RSA PRIVATE KEY-----\n{}\n-----END RSA PRIVATE KEY-----", repeat('Q', 64)), "private key", "-----BEGIN … PRIVATE KEY-----…(".into()),
            (format!("bot 123456789:{}", repeat('t', 35)), "Telegram bot token", "…(".into()),
            ("postgres://me:hunter2pw@db/x".to_owned(), "password in a URL", "://…:…@…(".into()),
            ("password=fixture_value_123".to_owned(), "password assignment", "password=…(17 chars)".into()),
            ("DB_PASSWORD=real_secret".to_owned(), "password assignment", "password=…(11 chars)".into()),
            ("client_secret=correcthorsebatterystaple".to_owned(), "secret assignment", "secret=…(25 chars)".into()),
            ("api_key=a1B2c3D4e5F6g7H8".to_owned(), "key assignment", "key=…(16 chars)".into()),
            (format!("key={MIXED_36}"), "key assignment", "key=…(36 chars)".into()),
            (format!("token: {MIXED_36}"), "token assignment", "token=…(36 chars)".into()),
            (format!("Authorization: Bearer {MIXED_36}"), "authorization token", "Bearer …(36 chars)".into()),
            (format!("send Bearer {MIXED_36} to it"), "authorization token", "Bearer …(36 chars)".into()),
            ("Authorization: Basic dXNlcjpwYXNzd29yZDEyMw1234".to_owned(), "authorization token", "Authorization …(26 chars)".into()),
            (format!("Cookie: sid={MIXED_36}; theme=dark"), "cookie value", "cookie …(36 chars)".into()),
            (format!("random {MIXED_44} here"), "high-entropy token", "…(44 chars)".into()),
        ];
        for (said, kind, excerpt) in cases {
            let found = find_secrets(&said);
            assert!(found.iter().any(|f| f.kind == kind && f.excerpt.starts_with(&excerpt)), "{kind}: {said} -> {found:?}");
        }
    }

    #[test]
    fn a_refusal_names_kind_and_place_and_never_echoes_a_value() {
        let gh = format!("ghp_{}", "Xk9Lm2Qr7Tv4Wz1Bn6Hc3Jd8Fs5Gp0AyEuIo");
        let said = format!("Hi, please try {gh} and also token: {MIXED_36} now.");
        let found = find_secrets(&said);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!((found[0].kind, found[0].excerpt.as_str()), ("GitHub token", "ghp_…(40 chars)"));
        assert_eq!(found[0].at, 15);
        assert_eq!((found[1].kind, found[1].excerpt.as_str()), ("token assignment", "token=…(36 chars)"));
        let msg = refusal(&found);
        assert!(msg.contains("a GitHub token `ghp_…(40 chars)` at character 15"), "{msg}");
        assert!(msg.contains("a token assignment `token=…(36 chars)`"), "{msg}");
        for value in [&gh[4..], MIXED_36, &MIXED_36[6..]] {
            assert!(!msg.contains(value), "the refusal echoed a value: {msg}");
        }
        let four = format!("AKIA{} ASIA{} ghp_{} AIza{}", repeat('A', 16), repeat('B', 16), repeat('c', 36), repeat('d', 35));
        let many = refusal(&find_secrets(&four));
        assert!(many.contains("and 1 more"), "{many}");
        assert!(many.contains("an AWS access key `AKIA…(20 chars)` at character 0"), "{many}");
    }

    #[test]
    fn vietnamese_names_are_assignment_names_with_the_value_rules_of_password_and_secret() {
        let cases = [
            ("mật khẩu=Abc12345xyz".to_owned(), "password assignment", "mật khẩu=…(11 chars)"),
            (format!("mat khau: {MIXED_36}"), "password assignment", "mat khau=…(36 chars)"),
            ("MẬT KHẨU=Abc12345xyz".to_owned(), "password assignment", "mật khẩu=…(11 chars)"),
            ("khoá=correcthorsebatterystaple".to_owned(), "key assignment", "khoá=…(25 chars)"),
            (format!("khóa: {MIXED_36}"), "key assignment", "khóa=…(36 chars)"),
            ("mã bí mật=real_secret_9".to_owned(), "secret assignment", "mã bí mật=…(13 chars)"),
        ];
        for (said, kind, excerpt) in cases {
            let found = find_secrets(&said);
            assert_eq!(found.len(), 1, "{said} -> {found:?}");
            assert_eq!((found[0].kind, found[0].excerpt.as_str()), (kind, excerpt), "{said}");
        }
        // The same names with only a word, a mask or a placeholder after them pass.
        for said in ["mật khẩu: không", "mat khau=required", "khoá=${KHOA}", "khóa: chưa có", "mã bí mật = rỗng", "mật khẩu=********"] {
            assert!(find_secrets(said).is_empty(), "{said} -> {:?}", find_secrets(said));
        }
    }

    #[test]
    fn a_real_value_in_a_sentence_that_also_uses_the_names_is_still_refused() {
        for said in [
            format!("the Bearer token is {MIXED_36}"),
            format!("Mixpanel NX-5290: the cookie, the JWT secret and the Bearer token are all fine, and the token is {MIXED_44}"),
            format!("mật khẩu là {MIXED_36}, còn hash mật khẩu thì không"),
            format!("The JWT secret is {MIXED_44} and the API key is not stored."),
            format!("Bearer token: {MIXED_36}"),
            format!("cookie: session={MIXED_36}"),
            format!("hash mật khẩu và token: {MIXED_36}"),
        ] {
            let found = find_secrets(&said);
            assert!(!found.is_empty(), "a value hidden next to names was not found: {said}");
            let msg = refusal(&found);
            assert!(!msg.contains(&MIXED_36[6..]) && !msg.contains(&MIXED_44[6..]), "the refusal echoed the value: {msg}");
        }
    }

    #[test]
    fn findings_do_not_overlap_and_report_character_positions() {
        // A Bearer value that is also a JWT: one finding, the longer one that starts first, at the character (not
        // byte) position.
        let said = format!("Chào Authorization: Bearer eyJ{MIXED_36}.eyJ{MIXED_36}.{MIXED_36}");
        let found = find_secrets(&said);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].kind, found[0].at), ("authorization token", 5));
        // A JWT of repeated letters is not a token-like Bearer value, so only its own shape is found, where it starts.
        let flat = format!("Chào Authorization: Bearer eyJ{}.{}.{}", repeat('h', 12), repeat('p', 12), repeat('s', 20));
        let found = find_secrets(&flat);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].kind, found[0].at), ("JWT", 27));
        assert_eq!(kinds("password=fixture_value_123 and again password=another_secret_9"), ["password assignment", "password assignment"]);
    }
}
