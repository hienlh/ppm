//! The stylesheets one design page is styled by, in cascade order, read from disk (TS
//! `design-style-sources.ts` and `html-style-blocks.ts`).
use super::{
    inline_style::js_space,
    source::{self, Source},
};
use crate::{
    design_comments::{
        html_source::{HtmlSource, Loc},
        model::Refusal,
    },
    design_crud::store::designs_root,
    Server,
};
use markup5ever_rcdom::{Handle, NodeData};
use std::path::{Path, PathBuf};

/// Local stylesheets considered per page.
const MAX_LINKED_STYLE_SOURCES: usize = 32;

pub(super) struct StyleSource {
    /// Design-relative path of the file holding the CSS; `../tokens.css` for the shared one.
    pub file: String,
    /// Byte offsets of the CSS text inside the file's (BOM-less) text; the whole file when linked.
    pub start: usize,
    pub end: usize,
    pub conditional: bool,
    pub outside: bool,
}

pub(super) struct StyleFile {
    pub abs: PathBuf,
    pub source: Source,
    pub outside: bool,
}

pub(super) struct DesignStyleSources {
    pub sources: Vec<StyleSource>,
    /// Every file read, in the order it was first read; the entry HTML first.
    pub files: Vec<(String, StyleFile)>,
}

pub(super) enum HtmlStyleNode {
    Inline { start: usize, end: usize, conditional: bool },
    Linked { href: String, conditional: bool },
}

pub(super) fn attr(el: &Handle, name: &str) -> Option<String> {
    let NodeData::Element { attrs, .. } = &el.data else { return None };
    attrs.borrow().iter().find(|a| &*a.name.local == name).map(|a| a.value.to_string())
}
pub(super) fn tag_name(el: &Handle) -> Option<String> {
    match &el.data {
        NodeData::Element { name, .. } => Some(name.local.to_string()),
        _ => None,
    }
}
pub(super) fn trim(s: &str) -> &str {
    s.trim_matches(js_space)
}
fn conditional_media(el: &Handle) -> bool {
    let media = trim(&attr(el, "media").unwrap_or_default()).to_lowercase();
    !media.is_empty() && media != "all"
}

/// Every element in document order, except the ones inside a `<template>`.
fn walk(html: &HtmlSource, mut visit: impl FnMut(&Handle)) {
    let mut stack: Vec<Handle> = html.dom.document.children.borrow().iter().rev().cloned().collect();
    while let Some(node) = stack.pop() {
        let Some(name) = tag_name(&node) else { continue };
        if name == "template" {
            continue;
        }
        visit(&node);
        for child in node.children.borrow().iter().rev() {
            stack.push(child.clone());
        }
    }
}

/// The end of a `<style>` text: the first `</style` followed by a tag delimiter, else the end of the text.
pub(super) fn style_text_end(text: &str, from: usize) -> usize {
    let bytes = text.as_bytes();
    let mut i = from;
    while i + 7 <= bytes.len() {
        if bytes[i] == b'<' && bytes[i + 1] == b'/' && bytes[i + 2..i + 7].eq_ignore_ascii_case(b"style") {
            if matches!(bytes.get(i + 7), Some(b'\t' | b'\n' | 0x0c | b'\r' | b' ' | b'/' | b'>')) {
                return i;
            }
        }
        i += 1;
    }
    text.len()
}

/// Relative URLs only: no scheme, no protocol-relative or root-relative path, no fragment.
pub(super) fn is_local_href(href: &str) -> bool {
    let h = trim(href);
    let scheme = h.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && h.chars().skip(1).skip_while(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')).next() == Some(':');
    !h.is_empty() && !scheme && !h.starts_with('/') && !h.starts_with('\\') && !h.starts_with('#')
}

pub(super) fn html_style_nodes(text: &str, html: &HtmlSource) -> Vec<HtmlStyleNode> {
    let mut out = Vec::new();
    walk(html, |el| {
        let name = tag_name(el).unwrap_or_default();
        if name == "style" {
            let Some(loc) = html.loc_of(el) else { return };
            let kind = trim(&attr(el, "type").unwrap_or_default()).to_lowercase();
            if !kind.is_empty() && kind != "text/css" {
                return;
            }
            out.push(HtmlStyleNode::Inline { start: loc.tag_end, end: style_text_end(text, loc.tag_end), conditional: conditional_media(el) });
        } else if name == "link" {
            let rel = attr(el, "rel").unwrap_or_default().to_lowercase();
            let words: Vec<&str> = rel.split(js_space).collect();
            let href = attr(el, "href");
            if !words.contains(&"stylesheet") || words.contains(&"alternate") || attr(el, "disabled").is_some() {
                return;
            }
            if let Some(href) = href.filter(|h| is_local_href(h)) {
                out.push(HtmlStyleNode::Linked { href: trim(&href).to_owned(), conditional: conditional_media(el) });
            }
        }
    });
    out
}

/// Where a new `<style>` element goes so it lands last in `<head>`.
pub(super) fn head_end_offset(text: &str, html: &HtmlSource) -> usize {
    let (mut head, mut body, mut root): (Option<Handle>, Option<Handle>, Option<Handle>) = (None, None, None);
    walk(html, |el| match tag_name(el).as_deref() {
        Some("head") if head.is_none() => head = Some(el.clone()),
        Some("body") if body.is_none() => body = Some(el.clone()),
        Some("html") if root.is_none() => root = Some(el.clone()),
        _ => {}
    });
    let loc = |h: &Option<Handle>| -> Option<Loc> { h.as_ref().and_then(|h| html.loc_of(h)) };
    if let Some(l) = loc(&head) {
        return l.end_tag_start.unwrap_or(l.tag_end);
    }
    if let Some(l) = loc(&body) {
        return l.start_byte;
    }
    if let Some(l) = loc(&root) {
        return l.tag_end;
    }
    // /^\s*<!doctype[^>]*>/i
    let lead = text.len() - text.trim_start_matches(js_space).len();
    let rest = &text[lead..];
    if rest.len() >= 9 && rest.as_bytes()[..9].eq_ignore_ascii_case(b"<!doctype") {
        if let Some(close) = rest[9..].find('>') {
            return lead + 9 + close + 1;
        }
    }
    0
}

/// `decodeURIComponent`, `None` where it would throw.
pub(super) fn decode_uri_component(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok().filter(|_| hex.bytes().all(|b| b.is_ascii_hexdigit()))?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `path.posix.normalize`.
pub(super) fn posix_normalize(path: &str) -> String {
    if path.is_empty() {
        return ".".into();
    }
    let absolute = path.starts_with('/');
    let trailing = path.ends_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if stack.last().is_some_and(|l| *l != "..") {
                    stack.pop();
                } else if !absolute {
                    stack.push("..");
                }
            }
            s => stack.push(s),
        }
    }
    let mut out = stack.join("/");
    if out.is_empty() {
        return if absolute { "/".into() } else if trailing { "./".into() } else { ".".into() };
    }
    if trailing {
        out.push('/');
    }
    if absolute {
        format!("/{out}")
    } else {
        out
    }
}
pub(super) fn posix_dirname(p: &str) -> String {
    match p.rfind('/') {
        None => ".".into(),
        Some(0) => "/".into(),
        Some(i) => p[..i].to_owned(),
    }
}

pub(super) fn valid_system_id(id: &str) -> bool {
    crate::design_preview::slug_ok(id)
}
/// `parseSystemsAliasTail`: the app id and what follows it.
pub(super) fn systems_alias_tail(tail: &str) -> Option<(&str, &str)> {
    let (id, rest) = tail.split_once('/').unwrap_or((tail, ""));
    valid_system_id(id).then_some((id, rest))
}

fn is_shared_alias_ref(rel: &str) -> bool {
    rel == "../tokens.css" || rel.strip_prefix("../systems/").is_some_and(|tail| systems_alias_tail(tail).is_some())
}

/// The design-relative path an href names, or `None` when it cannot be one of the design's files.
pub(super) fn linked_style_path(entry_rel: &str, href: &str) -> Option<String> {
    let path = href.split(['?', '#']).next().unwrap_or("");
    let decoded = decode_uri_component(path)?;
    let dir = posix_dirname(entry_rel);
    let joined = if decoded.is_empty() { dir } else { format!("{dir}/{decoded}") };
    let rel = posix_normalize(&joined);
    if !rel.to_ascii_lowercase().ends_with(".css") {
        return None;
    }
    if is_shared_alias_ref(&rel) {
        return Some(rel);
    }
    if rel == ".." || rel.starts_with("../") || rel.starts_with('/') {
        return None;
    }
    Some(rel)
}

/// `path` as its real path, refused unless both spellings stay inside `root` and pass the asset guard.
fn contained(root: &Path, candidate: &Path) -> Result<PathBuf, Refusal> {
    source::contained_file(root, candidate)
}

/// A shared alias (`tokens.css`, `systems/<id>/…`) or the design's own file, as the preview scope resolves it.
fn resolve_linked(s: &Server, project: &str, dir: &Path, rel: &str) -> Result<(PathBuf, String), Refusal> {
    let denied = source::denied;
    if let Some(alias) = rel.strip_prefix("../") {
        let root = designs_root(s, project, false)?.ok_or_else(denied)?;
        if alias == "tokens.css" {
            return Ok((contained(&root, &root.join("tokens.css"))?, rel.to_owned()));
        }
        let tail = alias.strip_prefix("systems/").ok_or_else(denied)?;
        let (id, rest) = systems_alias_tail(tail).ok_or_else(denied)?;
        if rest.is_empty() {
            return Err(denied());
        }
        let segments: Vec<&str> = rest.split('/').collect();
        if segments.iter().any(|seg| seg.is_empty() || *seg == ".." || seg.starts_with('.')) {
            return Err(denied());
        }
        let base = if id == "default" { root.clone() } else { root.join("systems").join(id) };
        let mut candidate = base.clone();
        candidate.extend(&segments);
        return Ok((contained(&base, &candidate)?, rel.to_owned()));
    }
    let abs = source::scoped_file(dir, rel)?;
    Ok((abs, rel.to_owned()))
}

pub(super) fn style_sources(s: &Server, project: &str, dir: &Path, entry_rel: &str) -> Result<DesignStyleSources, Refusal> {
    let entry_abs = source::scoped_file(dir, entry_rel)?;
    let entry = StyleFile { source: source::read_source(&entry_abs, None)?, abs: entry_abs, outside: false };
    let mut files: Vec<(String, StyleFile)> = Vec::new();
    let mut sources: Vec<StyleSource> = Vec::new();
    let text = entry.source.text.clone();
    let html = crate::design_comments::html_source::parse(&text);
    let nodes = html_style_nodes(&text, &html);
    files.push((entry_rel.to_owned(), entry));
    let mut linked = 0;
    for node in nodes {
        match node {
            HtmlStyleNode::Inline { start, end, conditional } => {
                sources.push(StyleSource { file: entry_rel.to_owned(), start, end, conditional, outside: false });
            }
            HtmlStyleNode::Linked { href, conditional } => {
                if linked >= MAX_LINKED_STYLE_SOURCES {
                    continue;
                }
                let Some(path) = linked_style_path(entry_rel, &href) else { continue };
                linked += 1;
                let outside = path.starts_with("../");
                // Missing, or refused by the preview's own guard: the canvas does not load it either.
                let Ok((abs, rel)) = resolve_linked(s, project, dir, &path) else { continue };
                let read = source::read_source(&abs, None)?;
                if rel == entry_rel {
                    continue;
                }
                if !files.iter().any(|(k, _)| *k == rel) {
                    files.push((rel.clone(), StyleFile { abs, source: read, outside }));
                }
                let file = &files.iter().find(|(k, _)| *k == rel).unwrap().1;
                sources.push(StyleSource { file: rel, start: 0, end: file.source.text.len(), conditional, outside: file.outside });
            }
        }
    }
    Ok(DesignStyleSources { sources, files })
}
