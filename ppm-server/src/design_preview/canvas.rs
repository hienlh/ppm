use super::*;
use lol_html::{element, HtmlRewriter, Settings};
use std::cell::RefCell;

fn attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
fn tag(nonce: &str, gen: &str, file: &str, css: &str, instrumented: bool, bridge: &str) -> String {
    format!(
        r#"<script data-ppm-bridge="1" data-nonce="{}" data-gen="{gen}" data-css-gens="{}" data-file="{}" data-instrumented="{}">{}</script><style data-ppm-scroll="1">body{{overscroll-behavior:auto!important}}</style>"#,
        attr(nonce),
        attr(css),
        attr(file),
        u8::from(instrumented),
        bridge
    )
}
pub(crate) fn render(
    html: &str,
    valid: bool,
    nonce: &str,
    gen: &str,
    file: &str,
    root: Option<&Project>,
) -> (String, bool) {
    let offsets = RefCell::new(Vec::new());
    let styles = RefCell::new(Vec::new());
    let parsed = valid && html.len() <= 5 * 1024 * 1024 && {
        let mut parser = HtmlRewriter::new(
            Settings::default().append_element_content_handler(element!("*", |el| {
                let range = el.source_location().bytes();
                offsets
                    .borrow_mut()
                    .push((range.start, range.end, el.tag_name()));
                if el.tag_name() == "link"
                    && el.get_attribute("rel").is_some_and(|r| {
                        r.split_whitespace()
                            .any(|s| s.eq_ignore_ascii_case("stylesheet"))
                    })
                {
                    if let Some(href) = el.get_attribute("href") {
                        styles.borrow_mut().push(href);
                    }
                }
                Ok(())
            })),
            |_: &[u8]| {},
        );
        parser.write(html.as_bytes()).is_ok() && parser.end().is_ok()
    };
    let mut css = Vec::new();
    for href in styles.into_inner().into_iter().take(32) {
        let Some(root) = root else { break };
        let raw = href.trim().split(['?', '#']).next().unwrap_or("");
        let Ok(path) = percent_encoding::percent_decode_str(raw).decode_utf8() else {
            continue;
        };
        if path.starts_with(['/', '\\']) || path.contains(':') {
            continue;
        }
        let mut resolved = FsPath::new(file)
            .parent()
            .unwrap_or(FsPath::new(""))
            .to_owned();
        let mut outside = false;
        for part in FsPath::new(&*path).components() {
            match part {
                std::path::Component::ParentDir => {
                    if !resolved.pop() {
                        outside = true;
                        break;
                    }
                }
                std::path::Component::Normal(v) => resolved.push(v),
                _ => {}
            }
        }
        let Some(path) = resolved.to_str() else {
            continue;
        };
        if outside
            || css.iter().any(|(n, _): &(String, String)| n == path)
            || !files::preview::allowed(&resolved)
        {
            continue;
        }
        let Ok(f) = root.file(path) else { continue };
        let mut b = vec![];
        if f.take(5 * 1024 * 1024 + 1).read_to_end(&mut b).is_err() || b.len() > 5 * 1024 * 1024 {
            continue;
        }
        let text = String::from_utf8_lossy(b.strip_prefix(&[239, 187, 191]).unwrap_or(&b));
        let hash = format!("{:x}", Sha256::digest(text.as_bytes()));
        css.push((path.to_owned(), hash[..16].to_owned()));
    }
    let json = format!(
        "{{{}}}",
        css.iter()
            .map(|(k, v)| format!("{}:{}", json!(k), json!(v)))
            .collect::<Vec<_>>()
            .join(",")
    );
    let mut edits = Vec::new();
    let mut previous = 0;
    let mut units = 0;
    let mut head = None;
    let mut html_tag = None;
    if parsed {
        for (start, end, name) in offsets.into_inner() {
            units += html[previous..start].encode_utf16().count();
            previous = start;
            let stop = html[start + 1..end]
                .find([' ', '\t', '\n', '\r', '\x0c', '/', '>'])
                .unwrap_or(end - start - 1);
            edits.push((start + 1 + stop, format!(" data-ppm-id=\"{units}\"")));
            if name == "head" {
                head.get_or_insert(end);
            } else if name == "html" {
                html_tag.get_or_insert(end);
            }
        }
    }
    let at = head.or(html_tag).unwrap_or_else(|| {
        regex::Regex::new(r"(?i)^\s*<!doctype[^>]*>")
            .unwrap()
            .find(html)
            .map_or(0, |m| m.end())
    });
    edits.push((
        at,
        tag(
            nonce,
            gen,
            file,
            &json,
            parsed,
            if root.is_some() {
                include_str!("../../assets/design-canvas-bridge.js")
            } else {
                include_str!("../../assets/design-guest-bridge.js")
            },
        ),
    ));
    edits.sort_by_key(|e| e.0);
    let mut body = String::new();
    let mut cursor = 0;
    for (at, s) in edits {
        body.push_str(&html[cursor..at]);
        body.push_str(&s);
        cursor = at;
    }
    body.push_str(&html[cursor..]);
    (body, parsed)
}
