//! One design page as a single self-contained HTML file (TS `css-url-inline.ts` and
//! `design-standalone-html.ts`): local stylesheets, scripts, images and media become inline
//! `<style>`/`<script>` or `data:` URIs, spliced at source offsets so everything else stays byte for
//! byte the source.
use super::{
    export_assets::{Asset, Reader},
    inline_style::{attr_span, js_space, tag_name_end},
    style_sources::{attr, decode_uri_component, is_local_href, posix_dirname, posix_normalize, style_text_end, systems_alias_tail, tag_name, trim},
};
use crate::design_comments::{
    html_source::{self, HtmlSource},
    model::{refuse, Refusal},
};
use base64::Engine;
use markup5ever_rcdom::{Handle, NodeData};
use regex::Regex;
use std::sync::OnceLock;

pub(super) const ASSET_LIMIT: u64 = 10 * 1024 * 1024;
pub(super) const TOTAL_LIMIT: u64 = 30 * 1024 * 1024;
const MAX_IMPORT_DEPTH: usize = 4;
const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;

pub(super) struct Ctx<'a> {
    pub reader: &'a Reader<'a>,
    pub per_asset: u64,
    pub remaining: u64,
    pub warnings: Vec<String>,
}

fn mime_for(rel: &str) -> &'static str {
    let base = rel.rsplit('/').next().unwrap_or("");
    let ext = match base.rfind('.') {
        Some(i) if i > 0 => base[i..].to_ascii_lowercase(),
        _ => String::new(),
    };
    match ext.as_str() {
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".gif" => "image/gif",
        ".webp" => "image/webp",
        ".avif" => "image/avif",
        ".svg" => "image/svg+xml",
        ".ico" => "image/x-icon",
        ".mp4" => "video/mp4",
        ".webm" => "video/webm",
        ".mov" => "video/quicktime",
        ".mp3" => "audio/mpeg",
        ".wav" => "audio/wav",
        ".ogg" => "audio/ogg",
        ".m4a" => "audio/mp4",
        ".woff" => "font/woff",
        ".woff2" => "font/woff2",
        ".ttf" => "font/ttf",
        ".otf" => "font/otf",
        ".css" => "text/css",
        ".js" | ".mjs" => "text/javascript",
        ".json" => "application/json",
        ".vtt" => "text/vtt",
        _ => "application/octet-stream",
    }
}

fn to_data_uri(rel: &str, bytes: &[u8]) -> String {
    format!("data:{};base64,{}", mime_for(rel), base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// `TextDecoder().decode`: lossy UTF-8 with a leading BOM dropped.
fn decode(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned()
}

enum Ref {
    NotLocal,
    Outside,
    Local { rel: String, suffix: String },
}

/// A reference written in a file under `base_dir`, as a design-relative path plus its `#fragment`.
fn resolve_design_ref(reference: &str, base_dir: &str) -> Ref {
    if !is_local_href(reference) {
        return Ref::NotLocal;
    }
    let hash = reference.find('#');
    let suffix = hash.map_or("", |h| &reference[h..]).to_owned();
    let before = hash.map_or(reference, |h| &reference[..h]);
    let path = trim(before.split('?').next().unwrap_or("")).to_owned();
    let Some(path) = decode_uri_component(&path) else { return Ref::Outside };
    if path.is_empty() || path.contains(['\\', '\0']) {
        return Ref::Outside;
    }
    let rel = posix_normalize(&format!("{base_dir}/{path}"));
    let system = (rel == "../systems" || rel.starts_with("../systems/")) && systems_alias_tail(rel.get("../systems/".len()..).unwrap_or("")).is_some();
    if rel == "../tokens.css" || system {
        return Ref::Local { rel, suffix };
    }
    if rel == ".." || rel.starts_with("../") || rel.starts_with('/') || rel.split('/').any(|seg| seg.starts_with('.')) {
        return Ref::Outside;
    }
    Ref::Local { rel, suffix }
}

fn size_label(bytes: u64) -> String {
    if bytes >= 1_048_576 {
        format!("{} MB", (bytes as f64 / 1_048_576.0 + 0.5).floor())
    } else {
        format!("{} KB", ((bytes as f64 / 1024.0 + 0.5).floor()).max(1.0))
    }
}

/// Reads one asset for inlining, charging the budget; `None` (with a warning) when it cannot be.
fn load_inline_asset(rel: &str, ctx: &mut Ctx) -> Result<Option<Vec<u8>>, Refusal> {
    match ctx.reader.read(rel, ctx.per_asset)? {
        Asset::Bytes(bytes) => {
            if bytes.len() as u64 > ctx.remaining {
                ctx.warnings.push(format!("{rel}: the export's size limit is used up, left linked"));
                return Ok(None);
            }
            ctx.remaining -= bytes.len() as u64;
            Ok(Some(bytes))
        }
        Asset::Missing => {
            ctx.warnings.push(format!("{rel}: not found, left linked"));
            Ok(None)
        }
        Asset::TooLarge => {
            ctx.warnings.push(format!("{rel}: larger than {}, left linked", size_label(ctx.per_asset)));
            Ok(None)
        }
        Asset::Refused => {
            ctx.warnings.push(format!("{rel}: not readable from the design folder, left linked"));
            Ok(None)
        }
    }
}

fn starts_ci(text: &str, at: usize, word: &str) -> bool {
    text.as_bytes().get(at..at + word.len()).is_some_and(|b| b.eq_ignore_ascii_case(word.as_bytes()))
}
fn skip_space(text: &str, mut at: usize) -> usize {
    while let Some(c) = text[at..].chars().next().filter(|c| js_space(*c)) {
        at += c.len_utf8();
    }
    at
}

struct RefMatch {
    end: usize,
    import: bool,
    reference: String,
}

/// `url(`'s argument from `at` (just after `url(`): the regex `\s*(["']?)(value)\1\s*\)` with the
/// value lazy (`lazy`) or greedy.
fn url_argument(text: &str, at: usize, lazy: bool) -> Option<(usize, String)> {
    let start = skip_space(text, at);
    let quote = text[start..].chars().next().filter(|c| matches!(c, '"' | '\''));
    let value_start = start + quote.map_or(0, |q| q.len_utf8());
    let run_end = text[value_start..].find(['"', '\'', ')']).map_or(text.len(), |n| value_start + n);
    let mut value_end = run_end;
    let mut after = run_end;
    match quote {
        Some(q) => {
            if text[run_end..].chars().next() != Some(q) {
                return None;
            }
            after += 1;
        }
        None => {
            if lazy {
                // The shortest value that leaves only whitespace before the `)`.
                while value_end > value_start && text[..value_end].chars().next_back().is_some_and(js_space) {
                    value_end -= text[..value_end].chars().next_back().unwrap().len_utf8();
                }
            }
        }
    }
    let close = skip_space(text, after);
    if text[close..].chars().next() != Some(')') {
        return None;
    }
    Some((close + 1, text[value_start..value_end].to_owned()))
}

/// The `@import …` / `url(…)` reference starting at `at`, as the TS `REF_RE` matches it.
fn match_ref(text: &str, at: usize) -> Option<RefMatch> {
    if starts_ci(text, at, "@import") {
        let after = at + 7;
        let body = skip_space(text, after);
        if body == after {
            return None;
        }
        if starts_ci(text, body, "url(") {
            if let Some((end, reference)) = url_argument(text, body + 4, false) {
                return Some(RefMatch { end, import: true, reference });
            }
        }
        let quote = text[body..].chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let from = body + 1;
        let stop = text[from..].find(['"', '\''])? + from;
        if text[stop..].chars().next() != Some(quote) {
            return None;
        }
        return Some(RefMatch { end: stop + 1, import: true, reference: text[from..stop].to_owned() });
    }
    if starts_ci(text, at, "url(") {
        let (end, reference) = url_argument(text, at + 4, true)?;
        return Some(RefMatch { end, import: false, reference });
    }
    None
}

/// `css` with every local `url()` turned into a data URI and every local `@import` replaced by a
/// data URI of the imported sheet, itself inlined against its own folder.
fn inline_css_urls(css: &str, css_dir: &str, ctx: &mut Ctx, depth: usize) -> Result<String, Refusal> {
    let mut out = String::new();
    let mut cursor = 0;
    let mut at = 0;
    while at < css.len() {
        let Some(m) = (matches!(css.as_bytes()[at], b'@' | b'u' | b'U')).then(|| match_ref(css, at)).flatten() else {
            at += css[at..].chars().next().map_or(1, char::len_utf8);
            continue;
        };
        let (start, end) = (at, m.end);
        at = end;
        let resolved = match resolve_design_ref(&m.reference, css_dir) {
            Ref::NotLocal => continue,
            Ref::Outside => {
                ctx.warnings.push(format!("{}: outside the design folder, left linked", m.reference));
                continue;
            }
            Ref::Local { rel, suffix } => (rel, suffix),
        };
        if m.import && depth >= MAX_IMPORT_DEPTH {
            ctx.warnings.push(format!("{}: @import nested too deeply, left linked", resolved.0));
            continue;
        }
        let Some(bytes) = load_inline_asset(&resolved.0, ctx)? else { continue };
        let replacement = if m.import {
            let inner = inline_css_urls(&decode(&bytes), &posix_dirname(&resolved.0), ctx, depth + 1)?;
            format!("@import url(\"{}\")", to_data_uri(&resolved.0, inner.as_bytes()))
        } else {
            format!("url(\"{}{}\")", to_data_uri(&resolved.0, &bytes), resolved.1)
        };
        out.push_str(&css[cursor..start]);
        out.push_str(&replacement);
        cursor = end;
    }
    out.push_str(&css[cursor..]);
    Ok(out)
}

fn escape_attr(v: &str) -> String {
    v.replace('&', "&amp;").replace('"', "&quot;")
}

/// `.replace(/<\/tag/gi, "<\\/tag")`
fn escape_close(text: &str, tag: &str) -> String {
    let pattern = format!("</{tag}");
    let mut out = String::new();
    let mut at = 0;
    while at < text.len() {
        if starts_ci(text, at, &pattern) {
            // The replacement is the lowercase literal, whatever case the source had.
            out.push_str("<\\/");
            out.push_str(tag);
            at += pattern.len();
        } else {
            let c = text[at..].chars().next().unwrap();
            out.push(c);
            at += c.len_utf8();
        }
    }
    out
}

fn local_import_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        let ws = r"\t\n\x0B\x0C\r \x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}\x{feff}";
        Regex::new(&format!(r#"(?-u:\b)import[{ws}]*(?:[A-Za-z0-9_$*{{}}{ws},]+[{ws}]*from[{ws}]*)?\(?[{ws}]*["'](\.{{1,2}}/[^"']*)["']"#)).unwrap()
    })
}

struct Edit {
    start: usize,
    end: usize,
    text: String,
}

fn children_of(node: &Handle, tag: &str) -> Vec<Handle> {
    if tag == "template" {
        if let NodeData::Element { template_contents, .. } = &node.data {
            return template_contents.borrow().as_ref().map(|c| c.children.borrow().clone()).unwrap_or_default();
        }
    }
    node.children.borrow().clone()
}

fn text_of(node: &Handle) -> Option<String> {
    match &node.data {
        NodeData::Text { contents } => Some(contents.borrow().to_string()),
        _ => None,
    }
}

fn attrs_of(node: &Handle) -> Vec<(String, String)> {
    match &node.data {
        NodeData::Element { attrs, .. } => attrs.borrow().iter().map(|a| (a.name.local.to_string(), a.value.to_string())).collect(),
        _ => Vec::new(),
    }
}

fn has_charset_meta(text: &str) -> bool {
    let mut at = 0;
    while let Some(i) = text[at..].to_ascii_lowercase().find("<meta") {
        let from = at + i + 5;
        if text[from..].chars().next().is_some_and(js_space) {
            let tag_rest = &text[from..];
            let until = tag_rest.find('>').unwrap_or(tag_rest.len());
            if tag_rest[..until].to_ascii_lowercase().contains("charset") {
                return true;
            }
        }
        at = from;
    }
    false
}

/// Where a script must go to run before any of the page's own: the first `<head>` start tag's end,
/// else `<html>`'s, else the end of the doctype.
fn head_insert_offset(text: &str, html: &HtmlSource) -> usize {
    let (mut head, mut root): (Option<usize>, Option<usize>) = (None, None);
    let mut stack: Vec<Handle> = html.dom.document.children.borrow().iter().rev().cloned().collect();
    while let Some(node) = stack.pop() {
        let Some(tag) = tag_name(&node) else { continue };
        if let Some(loc) = html.loc_of(&node).filter(|l| text.as_bytes().get(l.start_byte) == Some(&b'<')) {
            if tag == "html" && root.is_none() {
                root = Some(loc.tag_end);
            }
            if tag == "head" && head.is_none() {
                head = Some(loc.tag_end);
            }
        }
        for child in children_of(&node, &tag).iter().rev() {
            stack.push(child.clone());
        }
    }
    head.or(root).unwrap_or_else(|| doctype_end(text))
}

/// The end of a leading `<!doctype …>` (after whitespace and comments), 0 when there is none.
fn doctype_end(text: &str) -> usize {
    let mut at = 0;
    loop {
        at = skip_space(text, at);
        if text[at..].starts_with("<!--") {
            match text[at + 4..].find("-->") {
                Some(n) => at = at + 4 + n + 3,
                None => return 0,
            }
        } else {
            break;
        }
    }
    if starts_ci(text, at, "<!doctype") {
        return text[at..].find('>').map_or(0, |n| at + n + 1);
    }
    0
}

pub(super) fn build_standalone(entry_rel: &str, reader: &Reader, per_asset: u64, total: u64) -> Result<(String, Vec<String>), Refusal> {
    let bytes = match reader.read(entry_rel, MAX_SOURCE_BYTES)? {
        Asset::Bytes(b) => b,
        Asset::Missing => return Err(refuse(404, "ENOENT", format!("Page not found: {entry_rel}"))),
        Asset::TooLarge => return Err(refuse(413, "ETOOBIG", "Page too large to export")),
        Asset::Refused => return Err(refuse(403, "EDESIGNPATH", "Page is not readable from the design folder")),
    };
    let text = decode(&bytes);
    let mut ctx = Ctx { reader, per_asset, remaining: total, warnings: Vec::new() };
    let base_dir = posix_dirname(entry_rel);
    let html = html_source::parse(&text);
    let mut edits: Vec<Edit> = Vec::new();

    fn report_imports(code: &str, whence: &str, ctx: &mut Ctx) {
        for m in local_import_re().captures_iter(code) {
            ctx.warnings.push(format!("{whence}: imports {}, which is not bundled", &m[1]));
        }
    }
    fn local_ref(reference: Option<&str>, base_dir: &str, ctx: &mut Ctx) -> Option<(String, String)> {
        match resolve_design_ref(reference?, base_dir) {
            Ref::Outside => {
                ctx.warnings.push(format!("{}: outside the design folder, left linked", reference.unwrap()));
                None
            }
            Ref::NotLocal => None,
            Ref::Local { rel, suffix } => Some((rel, suffix)),
        }
    }

    let mut stack: Vec<Handle> = html.dom.document.children.borrow().iter().rev().cloned().collect();
    while let Some(node) = stack.pop() {
        let Some(tag) = tag_name(&node) else { continue };
        for child in children_of(&node, &tag).iter().rev() {
            stack.push(child.clone());
        }
        let Some(loc) = html.loc_of(&node) else { continue };
        let span = |name: &str| attr_span(&text, tag_name_end(&text, loc.start_byte), loc.tag_end, name);
        let attr_of = |name: &str| attr(&node, name);
        let end_tag_end = loc.end_tag_start.and(loc.end);

        if tag == "link" && attr_of("rel").unwrap_or_default().to_lowercase().split(js_space).any(|w| w == "stylesheet") {
            let Some((rel, _)) = local_ref(attr_of("href").as_deref(), &base_dir, &mut ctx) else { continue };
            let Some(bytes) = load_inline_asset(&rel, &mut ctx)? else { continue };
            let css = inline_css_urls(&decode(&bytes), &posix_dirname(&rel), &mut ctx, 0)?;
            let media = attr_of("media").filter(|m| !m.is_empty());
            edits.push(Edit {
                start: loc.start_byte,
                end: end_tag_end.unwrap_or(loc.tag_end),
                text: format!("<style{}>{}</style>", media.map_or(String::new(), |m| format!(" media=\"{}\"", escape_attr(&m))), escape_close(&css, "style")),
            });
            continue;
        }
        if tag == "script" {
            let module = trim(&attr_of("type").unwrap_or_default()).to_lowercase() == "module";
            let Some(src) = attr_of("src") else {
                if module {
                    let code: String = node.children.borrow().iter().filter_map(text_of).collect();
                    report_imports(&code, "inline module script", &mut ctx);
                }
                continue;
            };
            let Some((rel, _)) = local_ref(Some(&src), &base_dir, &mut ctx) else { continue };
            let Some(bytes) = load_inline_asset(&rel, &mut ctx)? else { continue };
            let code = decode(&bytes);
            if module {
                report_imports(&code, &rel, &mut ctx);
            }
            let timed = !module && (attr_of("defer").is_some() || attr_of("async").is_some());
            let src_span = span("src");
            if timed && src_span.is_some() {
                let (start, end) = src_span.unwrap();
                edits.push(Edit { start, end, text: format!("src=\"{}\"", to_data_uri(&rel, &bytes)) });
            } else if let Some(close_end) = end_tag_end {
                let kept: String = attrs_of(&node)
                    .iter()
                    .filter(|(n, _)| !["src", "integrity", "crossorigin", "charset", "defer", "async"].contains(&n.as_str()))
                    .map(|(n, v)| format!(" {n}=\"{}\"", escape_attr(v)))
                    .collect();
                edits.push(Edit { start: loc.start_byte, end: close_end, text: format!("<script{kept}>{}</script>", escape_close(&code, "script")) });
            }
            continue;
        }
        if tag == "style" {
            if let Some(first) = node.children.borrow().first().cloned() {
                if let Some(value) = text_of(&first) {
                    let css = inline_css_urls(&value, &base_dir, &mut ctx, 0)?;
                    if css != value {
                        edits.push(Edit { start: loc.tag_end, end: style_text_end(&text, loc.tag_end), text: css });
                    }
                }
            }
            continue;
        }
        let style = attr_of("style");
        if let (Some(style), Some((start, end))) = (style.as_deref(), span("style")) {
            if style.to_ascii_lowercase().contains("url(") {
                let css = inline_css_urls(style, &base_dir, &mut ctx, 0)?;
                if css != style {
                    edits.push(Edit { start, end, text: format!("style=\"{}\"", escape_attr(&css)) });
                }
            }
        }
        let inline_attr = |name: &str, edits: &mut Vec<Edit>, ctx: &mut Ctx| -> Result<(), Refusal> {
            let at = span(name);
            let Some((rel, suffix)) = local_ref(attr_of(name).as_deref(), &base_dir, ctx) else { return Ok(()) };
            let Some((start, end)) = at else { return Ok(()) };
            if let Some(bytes) = load_inline_asset(&rel, ctx)? {
                edits.push(Edit { start, end, text: format!("{name}=\"{}{suffix}\"", to_data_uri(&rel, &bytes)) });
            }
            Ok(())
        };
        if matches!(tag.as_str(), "img" | "source" | "video" | "audio" | "track") {
            inline_attr("src", &mut edits, &mut ctx)?;
        }
        if tag == "video" {
            inline_attr("poster", &mut edits, &mut ctx)?;
        }
        if let (true, Some(srcset), Some((start, end))) = (tag == "img" || tag == "source", attr_of("srcset"), span("srcset")) {
            if !skip_space_str(&srcset).to_ascii_lowercase().starts_with("data:") {
                let candidates: Vec<String> = split_candidates(&srcset);
                let first = candidates.first().cloned().unwrap_or_default();
                let mut parts = first.split(js_space).filter(|p| !p.is_empty());
                let url = parts.next().unwrap_or("").to_owned();
                let descriptor: Vec<&str> = parts.collect();
                if let Some((rel, _)) = local_ref(Some(&url), &base_dir, &mut ctx) {
                    if let Some(bytes) = load_inline_asset(&rel, &mut ctx)? {
                        let mut items = vec![to_data_uri(&rel, &bytes)];
                        items.extend(descriptor.iter().map(|s| (*s).to_owned()));
                        edits.push(Edit { start, end, text: format!("srcset=\"{}\"", items.join(" ")) });
                        if candidates.len() > 1 {
                            ctx.warnings.push(format!("{rel}: srcset keeps only its first image"));
                        }
                    }
                }
            }
        }
    }

    // Without a declared charset a file opened from disk may be read as Windows-1252.
    if !has_charset_meta(&text) {
        let at = head_insert_offset(&text, &html);
        edits.push(Edit { start: at, end: at, text: "<meta charset=\"utf-8\">".into() });
    }
    edits.sort_by(|a, b| a.start.cmp(&b.start).then(a.end.cmp(&b.end)));
    let mut out = String::new();
    let mut cursor = 0;
    for edit in edits {
        if edit.start < cursor {
            continue;
        }
        out.push_str(&text[cursor..edit.start]);
        out.push_str(&edit.text);
        cursor = edit.end;
    }
    out.push_str(&text[cursor..]);
    Ok((out, ctx.warnings))
}

fn skip_space_str(s: &str) -> &str {
    s.trim_start_matches(js_space)
}

/// `srcset.split(/,\s+/).map(trim).filter(Boolean)`
fn split_candidates(srcset: &str) -> Vec<String> {
    let mut parts: Vec<&str> = Vec::new();
    let mut start = 0;
    let mut at = 0;
    while at < srcset.len() {
        let c = srcset[at..].chars().next().unwrap();
        if c == ',' && srcset[at + 1..].chars().next().is_some_and(js_space) {
            parts.push(&srcset[start..at]);
            at = skip_space(srcset, at + 1);
            start = at;
        } else {
            at += c.len_utf8();
        }
    }
    parts.push(&srcset[start..]);
    parts.iter().map(|p| trim(p).to_owned()).filter(|p| !p.is_empty()).collect()
}
