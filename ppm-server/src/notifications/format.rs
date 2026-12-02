//! What a notification says, for each channel. Pure functions.
use super::dispatcher::{DetailStyle, Payload};
use base64::Engine;
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};

/// JavaScript's `encodeURIComponent`: everything but letters, digits and `-_.!~*'()`.
const COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

pub fn encode_component(text: &str) -> String {
    utf8_percent_encode(text, COMPONENT).to_string()
}

const DETAIL_MAX: usize = 300;

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

pub fn truncate_text(text: &str, max: usize) -> String {
    let mut clean = String::new();
    let mut newlines = 0;
    for c in text.trim().chars() {
        if c == '\n' {
            newlines += 1;
            if newlines > 2 {
                continue;
            }
        } else {
            newlines = 0;
        }
        clean.push(c);
    }
    if units(&clean) <= max {
        return clean;
    }
    let mut cut = String::new();
    for c in clean.chars() {
        if units(&cut) + c.len_utf16() > max - 1 {
            break;
        }
        cut.push(c);
    }
    format!("{}…", cut.trim_end())
}

pub fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Where a notification opens PPM: the event's own in-app path when it names one, else the session's chat.
pub fn notification_path(project: &str, session_id: &str, provider_id: Option<&str>, path: Option<&str>) -> String {
    if let Some(path) = path {
        if path.starts_with('/') && !path.starts_with("//") && !path.starts_with("/\\") {
            return path.to_owned();
        }
    }
    if project.is_empty() {
        return "/".into();
    }
    let chat = |id: &str| match provider_id.filter(|p| !p.is_empty()) {
        Some(p) => format!("{p}/{id}"),
        None => id.to_owned(),
    };
    if project == "__assistant__" {
        if session_id.is_empty() {
            return "/assistant".into();
        }
        return format!("/assistant?session={}", encode_component(&chat(session_id)));
    }
    let base = format!("/project/{}", encode_component(project));
    if session_id.is_empty() {
        return base;
    }
    format!("{base}?openChat={}", encode_component(&chat(session_id)))
}

pub(super) fn payload_path(p: &Payload) -> String {
    notification_path(&p.project, &p.session_id, p.provider_id.as_deref(), p.path.as_deref())
}

/// The link back into PPM: public tunnel or Tailscale Service URL when active, else localhost.
pub fn link_with_base(p: &Payload, base_url: Option<&str>) -> String {
    let base = match base_url.map(str::trim).filter(|b| !b.is_empty()) {
        Some(b) => b.trim_end_matches('/').to_owned(),
        None => format!("http://localhost:{}", super::port()),
    };
    format!("{base}{}", payload_path(p))
}

#[allow(dead_code)]
pub fn link(p: &Payload) -> String {
    link_with_base(p, None)
}


pub fn telegram(p: &Payload, device: &str, link: Option<&str>) -> String {
    let mut text = format!("<b>{} — {}</b>\n{}", escape_html(device), escape_html(&p.title), escape_html(&p.body));
    if let Some(detail) = p.detail.as_deref().filter(|d| !d.trim().is_empty()) {
        let detail = escape_html(&truncate_text(detail, DETAIL_MAX));
        text.push_str(&match p.detail_style {
            Some(DetailStyle::Code) => format!("\n<pre>{detail}</pre>"),
            _ => format!("\n<blockquote>{detail}</blockquote>"),
        });
    }
    if let Some(link) = link {
        text.push_str(&format!("\n\n<a href=\"{}\">Open in PPM</a>", escape_html(link)));
    }
    text
}

/// A chat's notification is titled by the chat; any other has the event as its title.
pub fn push(p: &Payload, device: &str) -> (String, String) {
    let detail = match p.detail.as_deref().filter(|d| !d.trim().is_empty()) {
        Some(d) => format!("\n{}", truncate_text(d, 200)),
        None => String::new(),
    };
    let Some(chat) = p.session_title.as_deref().map(str::trim).filter(|t| !t.is_empty()) else {
        return (format!("{} · {device}", p.title), format!("{}{detail}", p.body));
    };
    let lead = format!("{} — ", if p.project.is_empty() { "Project" } else { &p.project });
    let said = p.body.strip_prefix(&lead).unwrap_or(&p.body).trim();
    let context = [p.title.as_str(), p.project.as_str(), device]
        .into_iter()
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    let extra = if !said.is_empty() && said != chat { format!("\n{said}") } else { String::new() };
    (chat.to_owned(), format!("{context}{extra}{detail}"))
}

/// An extension's link: `/project/<name>?extCommand=…&extArgs=…` or `/?extView=…`.
/// The caller has already checked ids and argument limits.
pub fn extension_deep_link(project: Option<&str>, open: &serde_json::Value) -> String {
    let query = if let Some(view) = open["view"].as_str() {
        format!("extView={view}")
    } else {
        let mut q = format!("extCommand={}", open["command"].as_str().unwrap_or(""));
        if let Some(args) = open["args"].as_array().filter(|a| !a.is_empty()) {
            let json = serde_json::Value::Array(args.clone()).to_string();
            q.push_str(&format!("&extArgs={}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json)));
        }
        q
    };
    let base = match project.filter(|p| !p.is_empty()) {
        Some(p) => format!("/project/{}", encode_component(p)),
        None => "/".into(),
    };
    format!("{base}?{query}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn payload() -> Payload {
        Payload { title: "Chat completed".into(), body: "proj — Fix it".into(), project: "proj".into(), ..Default::default() }
    }
    #[test]
    fn paths_encode_like_encode_uri_component() {
        assert_eq!(notification_path("a b/é", "", None, None), "/project/a%20b%2F%C3%A9");
        assert_eq!(notification_path("p", "s1", Some("codex"), None), "/project/p?openChat=codex%2Fs1");
        assert_eq!(notification_path("__assistant__", "", None, None), "/assistant");
        assert_eq!(notification_path("p", "s", None, Some("//evil")), "/project/p?openChat=s");
        assert_eq!(notification_path("", "s", None, Some("/x?y")), "/x?y");
    }
    #[test]
    fn a_chat_titled_push_moves_the_event_to_the_context_line() {
        let mut p = payload();
        p.session_title = Some("Fix it".into());
        p.detail = Some("the answer".into());
        assert_eq!(push(&p, "Box"), ("Fix it".into(), "Chat completed · proj · Box\nthe answer".into()));
        p.session_title = None;
        assert_eq!(push(&p, "Box").0, "Chat completed · Box");
    }
    #[test]
    fn telegram_text_is_escaped_before_it_is_formatted() {
        let mut p = payload();
        p.title = "a<b&c".into();
        p.detail = Some("x \"y\"".into());
        p.detail_style = Some(DetailStyle::Code);
        let text = telegram(&p, "Box", Some("http://localhost:1/?a=1&b=2"));
        assert!(text.starts_with("<b>Box — a&lt;b&amp;c</b>"));
        assert!(text.contains("<pre>x &quot;y&quot;</pre>"));
        assert!(text.ends_with("<a href=\"http://localhost:1/?a=1&amp;b=2\">Open in PPM</a>"));
    }
    #[test]
    fn truncation_counts_utf16_and_collapses_blank_runs() {
        assert_eq!(truncate_text("a\n\n\n\nb", 10), "a\n\nb");
        assert_eq!(truncate_text("abcdef", 4), "abc…");
        assert_eq!(truncate_text("ab😀cd", 4), "ab…");
    }
    #[test]
    fn deep_links_carry_base64url_arguments() {
        assert_eq!(extension_deep_link(Some("p q"), &json!({"command":"show","args":["a",1]})), "/project/p%20q?extCommand=show&extArgs=WyJhIiwxXQ");
        assert_eq!(extension_deep_link(None, &json!({"view":"v.w"})), "/?extView=v.w");
        assert_eq!(extension_deep_link(None, &json!({"command":"c","args":[]})), "/?extCommand=c");
    }
    #[test]
    fn link_uses_public_base_when_available() {
        let mut p = payload();
        p.session_id = "s1".into();
        p.provider_id = Some("claude".into());
        assert_eq!(
            link_with_base(&p, Some("https://box.tail.ts.net/")),
            "https://box.tail.ts.net/project/proj?openChat=claude%2Fs1"
        );
        assert!(link_with_base(&p, None).starts_with("http://localhost:"));
    }
}
