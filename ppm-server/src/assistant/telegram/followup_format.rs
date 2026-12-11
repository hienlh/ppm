//! What the manager's answer to a card reply says on Telegram (TS `assistant-telegram-followup-format.ts`), and where a link
//! back into PPM goes (`assistant-telegram-links.ts` `placeLink`). It is manager-written text going to a phone, so it gets
//! everything a card's own text gets: hidden characters shown, secrets redacted (and counted), the project's detail level
//! obeyed, escaped for Telegram's HTML through the Markdown formatter the Assistant's answers use. Redaction runs before the
//! cut, so a secret straddling the cut cannot leave half of itself behind.
//!
//! - `full`: the user's reply as a quote (cut to `FOLLOWUP_REPLY_QUOTE_CHARS`), then the answer, cut to
//!   `CARD_FOLLOWUP_MAX_CHARS` with "see the chat" and a link. The reply is redacted the same way: the card's copy is already
//!   vault-scrubbed, but a token the user pasted is not a vault value.
//! - `title`: no answer text at all — only that the manager answered, and the link.
//! - a stopped or failed turn: only that it stopped before answering, and the link.
use super::{
    card_format::{clean, escape_hidden_characters, one_line, Detail},
    markdown::markdown_to_telegram_html,
    redact::redact_secrets,
};
use crate::{
    assistant::card_followup_tracker::{cut_followup_text, CARD_FOLLOWUP_MAX_CHARS},
    notifications::format::escape_html,
};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;

pub const OPEN_IN_PPM: &str = "Open in PPM";
pub const FOLLOWUP_LABEL: &str = "💬 <b>The manager's answer to your reply</b>";
pub const FOLLOWUP_CUT_NOTE: &str = "… see the chat for the rest.";
pub const FOLLOWUP_TITLE_ONLY_NOTE: &str = "The manager answered your reply; the details stay in PPM for this project.";
/// Most of the user's reply quoted above the answer; the whole of what the card keeps is in PPM.
pub const FOLLOWUP_REPLY_QUOTE_CHARS: usize = 400;
pub const FOLLOWUP_STOPPED_NOTE: &str = "The manager's turn was stopped before it answered; see the chat.";
pub const NEW_CARD_POINTER_LABEL: &str = "↩ The manager answered with a new card:";

static PRIVATE_HOST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:localhost|.*\.localhost|.*\.local|127\.\d+\.\d+\.\d+|10\.\d+\.\d+\.\d+|192\.168\.\d+\.\d+|172\.(?:1[6-9]|2\d|3[01])\.\d+\.\d+|169\.254\.\d+\.\d+|0\.0\.0\.0|\[.*\])$")
        .unwrap()
});
static BARE_IPV4: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]+(?:\.[0-9]+){3}$").unwrap());

/// True for an https URL on a public host name — the only kind Telegram takes on a button.
pub fn is_public_https_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else { return false };
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some_and(|p| !p.is_empty()) {
        return false;
    }
    let Some(host) = parsed.host_str() else { return false };
    // A bare IP or a single-label name is not something Telegram resolves for a button.
    !(PRIVATE_HOST.is_match(host) || !host.contains('.') || BARE_IPV4.is_match(host))
}

/// A link to place under a message, or in its text when it cannot be a button.
#[derive(Clone, Debug, PartialEq)]
pub struct PlacedLink {
    /// A URL button's text and address, when the link is public https.
    pub button: Option<(String, String)>,
    /// HTML to append to the message text when it is not.
    pub inline: Option<String>,
}

#[cfg(test)]
impl PlacedLink {
    pub fn to_value(&self) -> Value {
        match (&self.button, &self.inline) {
            (Some((text, url)), _) => json!({"button": {"text": text, "url": url}}),
            (None, Some(inline)) => json!({"inline": inline}),
            (None, None) => json!({}),
        }
    }
}

pub fn place_link(url: &str, label: &str) -> PlacedLink {
    if is_public_https_url(url) {
        return PlacedLink { button: Some((label.to_owned(), url.to_owned())), inline: None };
    }
    PlacedLink { button: None, inline: Some(format!("{}: {}", escape_html(label), escape_html(url))) }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FormattedFollowup {
    pub html: String,
    pub markup: Option<Value>,
    /// The text with the link in it, for when Telegram refuses the link as a button.
    pub fallback_html: Option<String>,
}

#[cfg(test)]
impl FormattedFollowup {
    pub fn to_value(&self) -> Value {
        let mut v = json!({"html": self.html});
        if let Some(m) = &self.markup {
            v["markup"] = m.clone();
        }
        if let Some(f) = &self.fallback_html {
            v["fallbackHtml"] = json!(f);
        }
        v
    }
}

pub struct FollowupFormatInput<'a> {
    pub text: &'a str,
    /// The turn said more than was kept.
    pub overflow: bool,
    pub detail: Detail,
    pub project_name: Option<&'a str>,
    /// Opens the manager chat in PPM; none when no link could be made.
    pub url: Option<&'a str>,
    /// The manager's turn was stopped or failed before it answered: only that is said.
    pub stopped: bool,
    /// The first line, already HTML, in place of the manager's.
    pub label_html: Option<&'a str>,
    /// What a title-only project says in place of the answer.
    pub title_only_note: Option<&'a str>,
    /// The user's reply this answers, as the card keeps it (vault-scrubbed, cut): quoted above the answer at the `full`
    /// detail level only, since a title-only project keeps its words in PPM.
    pub reply: Option<&'a str>,
}

impl<'a> FollowupFormatInput<'a> {
    pub fn new(text: &'a str, detail: Detail) -> Self {
        FollowupFormatInput { text, overflow: false, detail, project_name: None, url: None, stopped: false, label_html: None, title_only_note: None, reply: None }
    }
}

pub fn format_card_followup(input: &FollowupFormatInput) -> FormattedFollowup {
    let mut hidden = 0;
    let project = input.project_name.map(|n| format!(" · {}", clean(&one_line(n), &mut hidden))).unwrap_or_default();
    // A stopped turn's partial text is never shown: one line, whatever the project's detail level.
    if input.stopped {
        return with_link(&format!("⏹ <i>{}</i>{project}", escape_html(FOLLOWUP_STOPPED_NOTE)), input.url);
    }
    let mut lines = vec![input.label_html.map_or_else(|| format!("{FOLLOWUP_LABEL}{project}"), str::to_owned)];
    if input.detail == Detail::Full {
        if let Some(quote) = reply_quote(input.reply, &mut hidden) {
            lines.push(quote);
        }
        let (text, n) = redact_secrets(&escape_hidden_characters(input.text));
        hidden += n;
        let (cut, truncated) = cut_followup_text(&text, CARD_FOLLOWUP_MAX_CHARS, input.overflow);
        lines.push(markdown_to_telegram_html(&cut));
        if truncated {
            lines.push(format!("<i>{}</i>", escape_html(FOLLOWUP_CUT_NOTE)));
        }
    } else {
        lines.push(format!("<i>{}</i>", escape_html(input.title_only_note.unwrap_or(FOLLOWUP_TITLE_ONLY_NOTE))));
    }
    if hidden > 0 {
        lines.push(format!("<i>🔒 {hidden} secret-looking value{} hidden.</i>", if hidden == 1 { "" } else { "s" }));
    }
    with_link(&lines.join("\n"), input.url)
}

/// The user's reply as a Telegram quote: hidden characters shown, secrets redacted, then cut.
fn reply_quote(reply: Option<&str>, hidden: &mut usize) -> Option<String> {
    let words = reply?.trim_matches(crate::assistant::telegram::card_format::js_space);
    if words.is_empty() {
        return None;
    }
    let (redacted, n) = redact_secrets(&escape_hidden_characters(words));
    *hidden += n;
    let (cut, truncated) = cut_followup_text(&redacted, FOLLOWUP_REPLY_QUOTE_CHARS, false);
    if cut.is_empty() {
        return None;
    }
    let text = if truncated && !cut.ends_with('…') { format!("{cut}…") } else { cut };
    Some(format!("<blockquote>{}</blockquote>", escape_html(&text)))
}

/// The one line for a manager that answered with a card which did not go under the user's message (held for quiet hours,
/// refused by Telegram, or an approval relayed on its own): the card's title only — never its text, which the card carries.
pub fn format_new_card_pointer(project_name: Option<&str>, new_cards: &[String], url: Option<&str>) -> FormattedFollowup {
    let mut hidden = 0;
    let project = project_name.map(|n| format!(" · {}", clean(&one_line(n), &mut hidden))).unwrap_or_default();
    let titles: Vec<String> = new_cards.iter().take(3).map(|t| format!("<b>{}</b>", clean(&one_line(t), &mut hidden))).collect();
    let more = if new_cards.len() > 3 { format!(" <i>and {} more</i>", new_cards.len() - 3) } else { String::new() };
    with_link(&format!("<i>{}</i> {}{more}{project}", escape_html(NEW_CARD_POINTER_LABEL), titles.join(", ")), url)
}

/// The Open in PPM link: a button where Telegram takes one, else written into the text.
pub fn with_link(html: &str, url: Option<&str>) -> FormattedFollowup {
    let Some(url) = url.filter(|u| !u.is_empty()) else { return FormattedFollowup { html: html.to_owned(), ..Default::default() } };
    let link = place_link(url, OPEN_IN_PPM);
    if let Some(inline) = link.inline {
        return FormattedFollowup { html: format!("{html}\n\n{inline}"), ..Default::default() };
    }
    let (text, address) = link.button.expect("a button when not inline");
    FormattedFollowup {
        html: html.to_owned(),
        markup: Some(json!({"inline_keyboard": [[{"text": text, "url": address}]]})),
        fallback_html: Some(format!("{html}\n\n{}: {}", escape_html(&text), escape_html(&address))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input<'a>(text: &'a str, reply: Option<&'a str>) -> FollowupFormatInput<'a> {
        let mut f = FollowupFormatInput::new(text, Detail::Full);
        f.project_name = Some("ppm");
        f.reply = reply;
        f
    }

    #[test]
    fn the_user_s_reply_is_quoted_above_the_answer_escaped_redacted_and_cut() {
        let html = format_card_followup(&input("Em đã chuyển **Done**.", Some("Chuyển <b>Done</b> nhé & comment"))).html;
        assert_eq!(
            html.split('\n').take(3).collect::<Vec<_>>(),
            vec![
                "💬 <b>The manager's answer to your reply</b> · ppm",
                "<blockquote>Chuyển &lt;b&gt;Done&lt;/b&gt; nhé &amp; comment</blockquote>",
                "Em đã chuyển <b>Done</b>.",
            ]
        );
        let long_reply = "chữ ".repeat(FOLLOWUP_REPLY_QUOTE_CHARS);
        let long = format_card_followup(&input("ok", Some(&long_reply))).html;
        let quoted = long.split("<blockquote>").nth(1).unwrap().split("</blockquote>").next().unwrap();
        assert!(quoted.ends_with('…'));
        assert!(quoted.encode_utf16().count() <= FOLLOWUP_REPLY_QUOTE_CHARS + 1);
        // No reply, no quote; a stopped turn says only that it stopped; a title-only project keeps the words in PPM.
        assert!(!format_card_followup(&input("ok", None)).html.contains("<blockquote>"));
        let mut stopped = input("", Some("why?"));
        stopped.stopped = true;
        assert!(!format_card_followup(&stopped).html.contains("why?"));
        let mut title = input("ok", Some("why?"));
        title.detail = Detail::Title;
        assert!(!format_card_followup(&title).html.contains("why?"));
    }
}
