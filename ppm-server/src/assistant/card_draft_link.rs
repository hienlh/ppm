//! The place a manager's draft replies into (a Slack thread, a PR, a GitHub issue, a Jira ticket), as a link the user
//! can open from the card's "to" line (`card-draft-link.ts`).
//!
//! Only an `https:` URL with a host is ever a link: anything else a manager writes (`javascript:`, `http:`, a bare id,
//! text) is not, so a card can never carry a link that runs script or leaves TLS. The address is the parsed URL, never
//! the manager's raw string.
//!
//! PPM does not build a Slack permalink from a channel id and a message ts: it does not know the workspace's domain, so
//! the manager passes the permalink itself (`draft_link`), and when it forgets, a URL already written in `draft_to` is
//! linked instead.
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

/// The longest `draft_link` a report takes.
pub(crate) const DRAFT_LINK_MAX: usize = 2000;

/// A URL inside running text, without the punctuation that usually follows one in a sentence.
static HTTPS_IN_TEXT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)(?-u:\b)https://[^\s<>()"'`]*[^\s<>().,;:!?'"`]"#).unwrap());

/// `raw` as a safe https link, or `None` when it is not one.
pub(crate) fn safe_https_url(raw: &Value) -> Option<String> {
    safe_https_str(raw.as_str()?)
}

fn safe_https_str(raw: &str) -> Option<String> {
    let text = raw.trim();
    if text.is_empty() || text.encode_utf16().count() > DRAFT_LINK_MAX || text.chars().any(char::is_whitespace) {
        return None;
    }
    let url = url::Url::parse(text).ok()?;
    // A user name or password in a link is a credential, or a trick to show one host and open another.
    let host = url.host_str().filter(|h| !h.is_empty());
    (url.scheme() == "https" && host.is_some() && url.username().is_empty() && url.password().is_none())
        .then(|| url.as_str().to_owned())
}

/// One stretch of the "to" line: plain text, or text that opens `href`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DraftToPart {
    pub text: String,
    pub href: Option<String>,
}

fn plain(text: &str) -> DraftToPart {
    DraftToPart { text: text.to_owned(), href: None }
}

/// The draft's "to" line in parts: the whole recipient as one link when the report gave `draft_link`, else the first
/// https URL written in the recipient as a link, else plain text.
pub(crate) fn draft_to_parts(to: &str, link: Option<&str>) -> Vec<DraftToPart> {
    if let Some(href) = link.and_then(safe_https_str) {
        return vec![DraftToPart { text: to.to_owned(), href: Some(href) }];
    }
    let Some(found) = HTTPS_IN_TEXT.find(to) else { return vec![plain(to)] };
    let Some(href) = safe_https_str(found.as_str()) else { return vec![plain(to)] };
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

    fn link(text: &str, href: &str) -> DraftToPart {
        DraftToPart { text: text.into(), href: Some(href.into()) }
    }

    /// `card-draft-link.test.ts` "safeHttpsUrl".
    #[test]
    fn takes_an_https_url_and_answers_its_parsed_form() {
        assert_eq!(safe_https_url(&json!(SLACK)).as_deref(), Some(SLACK));
        assert_eq!(
            safe_https_url(&json!("  https://github.com/hienlh/ppm/pull/301  ")).as_deref(),
            Some("https://github.com/hienlh/ppm/pull/301")
        );
        assert_eq!(safe_https_url(&json!("HTTPS://Example.COM/a")).as_deref(), Some("https://example.com/a"));
    }

    #[test]
    fn refuses_every_other_scheme_odd_input_credentials_and_spaces() {
        let long = format!("https://e.com/{}", "x".repeat(DRAFT_LINK_MAX));
        for bad in [
            "javascript:alert(1)", "JaVaScRiPt:alert(1)", "data:text/html,<b>x</b>", "http://example.com", "ftp://example.com",
            "//example.com/a", "example.com/a", "NX-7074", "#culi-devs", "", "   ", "https://", "https://user:pw@example.com",
            "https://example.com/a b", &long,
        ] {
            assert_eq!(safe_https_url(&json!(bad)), None, "{bad}");
        }
        for bad in [json!(42), Value::Null, json!({"href": SLACK})] {
            assert_eq!(safe_https_url(&bad), None, "{bad}");
        }
    }

    /// `card-draft-link.test.ts` "draftToParts".
    #[test]
    fn links_the_whole_recipient_to_draft_link() {
        assert_eq!(draft_to_parts("#culi-devs thread", Some(SLACK)), vec![link("#culi-devs thread", SLACK)]);
    }

    #[test]
    fn links_a_url_in_the_recipient_without_trailing_punctuation() {
        let pr = "https://github.com/o/r/pull/7";
        assert_eq!(draft_to_parts(&format!("PR {pr}."), None), vec![plain("PR "), link(pr, pr), plain(".")]);
        assert_eq!(draft_to_parts(SLACK, None), vec![link(SLACK, SLACK)]);
        // JS's `\b` is ASCII: a URL right after a non-ASCII letter is still found.
        assert_eq!(draft_to_parts(&format!("é{pr}"), None), vec![plain("é"), link(pr, pr)]);
    }

    #[test]
    fn falls_back_to_the_recipients_own_url_when_draft_link_is_not_safe() {
        let jira = "https://x.atlassian.net/browse/NX-1";
        assert_eq!(draft_to_parts(&format!("Jira {jira}"), Some("javascript:alert(1)")), vec![plain("Jira "), link(jira, jira)]);
    }

    #[test]
    fn keeps_plain_text_when_nothing_is_a_safe_https_link() {
        for to in ["Jim", "see http://example.com", "javascript:alert(1)", "https://u:p@example.com/x"] {
            assert_eq!(draft_to_parts(to, None), vec![plain(to)], "{to}");
        }
    }
}
