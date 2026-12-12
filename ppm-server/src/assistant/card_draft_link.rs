//! The place a manager's draft replies into (a Slack thread, a PR, a GitHub issue, a Jira ticket), as a link the user
//! can open from the card's "to" line (`src/shared/card-draft-link.ts`, TS 90b6a92a5).
//!
//! Only an `https:` URL with a host is ever a link: anything else a manager writes (`javascript:`, `http:`, a bare id,
//! text) is not, so a card can never carry a link that runs script or leaves TLS. The address is the parsed URL (the
//! WHATWG `href`, which the `url` crate also implements), never the manager's raw string.
//!
//! PPM does not build a Slack permalink from a channel id and a message ts: it does not know the workspace's domain,
//! so the manager passes the permalink itself (`draft_link`), and when it forgets, a URL already written in
//! `draft_to` is linked instead.
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::telegram::card_format::{js_space, units};

/// The longest `draft_link` a report takes, in UTF-16 units as TS counts them.
pub(crate) const DRAFT_LINK_MAX: usize = 2000;

/// JavaScript's `\s`, spelled out: Rust's own `\s` is Unicode White_Space, which holds U+0085 and not U+FEFF.
const JS_S: &str = r"\t\n\x0B\x0C\r \x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}\x{feff}";

/// A URL inside running text, without the punctuation that usually follows one in a sentence. JavaScript's `\b` is
/// ASCII, hence `(?-u:\b)`.
static HTTPS_IN_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&[r"(?i)(?-u:\b)https://[^", JS_S, r#"<>()"'`]*[^"#, JS_S, r#"<>().,;:!?'"`]"#].concat()).expect("valid regex")
});

/// `raw` as a safe https link, or `None` when it is not one.
pub(crate) fn safe_https_url(raw: Option<&Value>) -> Option<String> {
    let text = raw?.as_str()?.trim_matches(js_space);
    if text.is_empty() || units(text) > DRAFT_LINK_MAX || text.chars().any(js_space) {
        return None;
    }
    let url = url::Url::parse(text).ok()?;
    // A user name or password in a link is a credential, or a trick to show one host and open another.
    if url.scheme() != "https" || url.host_str().is_none_or(str::is_empty) || !url.username().is_empty() || url.password().is_some_and(|p| !p.is_empty()) {
        return None;
    }
    Some(url.as_str().to_owned())
}

/// One stretch of the "to" line: plain text, or text that opens `href`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DraftToPart {
    pub text: String,
    pub href: Option<String>,
}

/// The draft's "to" line in parts: the whole recipient as one link when the report gave `draft_link`, else the first
/// https URL written in the recipient as a link, else plain text.
pub(crate) fn draft_to_parts(to: &str, link: Option<&Value>) -> Vec<DraftToPart> {
    let plain = |t: &str| DraftToPart { text: t.to_owned(), href: None };
    if let Some(href) = safe_https_url(link) {
        return vec![DraftToPart { text: to.to_owned(), href: Some(href) }];
    }
    let Some(found) = HTTPS_IN_TEXT.find(to) else { return vec![plain(to)] };
    let Some(href) = safe_https_url(Some(&Value::String(found.as_str().to_owned()))) else { return vec![plain(to)] };
    let mut parts = Vec::new();
    if found.start() > 0 {
        parts.push(plain(&to[..found.start()]));
    }
    parts.push(DraftToPart { text: found.as_str().to_owned(), href: Some(href) });
    if found.end() < to.len() {
        parts.push(plain(&to[found.end()..]));
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SLACK: &str = "https://nxsys.slack.com/archives/C01ABCD/p1733900000123456?thread_ts=1733900000.123456";

    fn safe(v: Value) -> Option<String> {
        safe_https_url(Some(&v))
    }
    fn part(text: &str, href: Option<&str>) -> DraftToPart {
        DraftToPart { text: text.into(), href: href.map(str::to_owned) }
    }

    #[test]
    fn takes_an_https_url_and_answers_its_parsed_form() {
        assert_eq!(safe(json!(SLACK)).as_deref(), Some(SLACK));
        assert_eq!(safe(json!("  https://github.com/hienlh/ppm/pull/301  ")).as_deref(), Some("https://github.com/hienlh/ppm/pull/301"));
        assert_eq!(safe(json!("HTTPS://Example.COM/a")).as_deref(), Some("https://example.com/a"));
        assert_eq!(safe(json!("https://example.com")).as_deref(), Some("https://example.com/"));
    }

    #[test]
    fn refuses_every_other_scheme_odd_input_credentials_and_spaces() {
        let long = format!("https://e.com/{}", "x".repeat(DRAFT_LINK_MAX));
        for bad in [
            json!("javascript:alert(1)"), json!("JaVaScRiPt:alert(1)"), json!("data:text/html,<b>x</b>"), json!("http://example.com"),
            json!("ftp://example.com"), json!("//example.com/a"), json!("example.com/a"), json!("NX-7074"), json!("#culi-devs"),
            json!(""), json!("   "), json!("https://"), json!("https://user:pw@example.com"), json!("https://example.com/a b"),
            json!("https://example.com/a\u{feff}b"), json!(long), json!(42), json!(null), json!({"href": SLACK}),
        ] {
            assert_eq!(safe(bad.clone()), None, "{bad}");
        }
        assert_eq!(safe_https_url(None), None);
    }

    #[test]
    fn links_the_whole_recipient_to_draft_link() {
        assert_eq!(draft_to_parts("#culi-devs thread", Some(&json!(SLACK))), vec![part("#culi-devs thread", Some(SLACK))]);
    }

    #[test]
    fn links_a_url_written_in_the_recipient_without_the_trailing_punctuation() {
        assert_eq!(
            draft_to_parts("PR https://github.com/o/r/pull/7.", None),
            vec![part("PR ", None), part("https://github.com/o/r/pull/7", Some("https://github.com/o/r/pull/7")), part(".", None)]
        );
        assert_eq!(draft_to_parts(SLACK, None), vec![part(SLACK, Some(SLACK))]);
    }

    #[test]
    fn falls_back_to_the_recipients_own_url_when_draft_link_is_not_safe() {
        assert_eq!(
            draft_to_parts("Jira https://x.atlassian.net/browse/NX-1", Some(&json!("javascript:alert(1)"))),
            vec![part("Jira ", None), part("https://x.atlassian.net/browse/NX-1", Some("https://x.atlassian.net/browse/NX-1"))]
        );
    }

    #[test]
    fn keeps_plain_text_when_nothing_is_a_safe_https_link() {
        for to in ["Jim", "see http://example.com", "javascript:alert(1)", "https://u:p@example.com/x"] {
            assert_eq!(draft_to_parts(to, None), vec![part(to, None)], "{to}");
        }
        // JavaScript's `\b` is ASCII: a letter before "https" from another script still starts a word there.
        assert_eq!(draft_to_parts("xhttps://a.com", None), vec![part("xhttps://a.com", None)]);
        assert_eq!(draft_to_parts("ëhttps://a.com", None), vec![part("ë", None), part("https://a.com", Some("https://a.com/"))]);
    }
}
