//! Element quotes and anchor matching, ported from `bridge-element-info.ts`,
//! `bridge-anchor-resolve.ts` and `element-source-range.ts`.
//!
//! JS measures text in UTF-16 code units, so lengths and cuts here do too. A cut that lands
//! inside a surrogate pair cannot be written as a Rust string; the half pair is dropped
//! (TS keeps a lone surrogate there; recorded as a deviation).
use super::html_source::{addr, HtmlSource};
use markup5ever_rcdom::{Handle, NodeData};
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct Quote {
    pub exact: String,
    pub prefix: String,
    pub suffix: String,
}

impl Quote {
    pub fn json(&self) -> Value {
        json!({"exact":self.exact,"prefix":self.prefix,"suffix":self.suffix})
    }
}

pub fn units(s: &str) -> usize {
    s.encode_utf16().count()
}
fn from_units(u: &[u16]) -> String {
    char::decode_utf16(u.iter().copied())
        .filter_map(Result::ok)
        .collect()
}
/// `s.slice(0, n)`.
pub fn head(s: &str, n: usize) -> String {
    let u: Vec<u16> = s.encode_utf16().collect();
    from_units(&u[..n.min(u.len())])
}
/// `s.slice(-n)`.
pub fn tail(s: &str, n: usize) -> String {
    let u: Vec<u16> = s.encode_utf16().collect();
    from_units(&u[u.len().saturating_sub(n)..])
}

/// JS `\s` (also what `trim` removes).
pub fn js_space(c: char) -> bool {
    matches!(c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
        | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}
/// `s.replace(/\s+/g, " ").trim()`.
pub fn norm(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut gap = false;
    for c in s.chars() {
        if js_space(c) {
            gap = true;
        } else {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.push(c);
        }
    }
    out
}

/// Bigram Dice coefficient over lowercased, whitespace-collapsed text.
pub fn dice(a: &str, b: &str) -> f64 {
    let x: Vec<u16> = norm(a).to_lowercase().encode_utf16().collect();
    let y: Vec<u16> = norm(b).to_lowercase().encode_utf16().collect();
    if x == y {
        return 1.0;
    }
    if x.len() < 2 || y.len() < 2 {
        return 0.0;
    }
    let mut counts: HashMap<(u16, u16), i64> = HashMap::new();
    for w in x.windows(2) {
        *counts.entry((w[0], w[1])).or_default() += 1;
    }
    let mut shared = 0;
    for w in y.windows(2) {
        if let Some(n) = counts.get_mut(&(w[0], w[1])) {
            if *n > 0 {
                shared += 1;
                *n -= 1;
            }
        }
    }
    2.0 * f64::from(shared) / ((x.len() - 1 + y.len() - 1) as f64)
}

#[derive(Clone)]
pub struct Candidate {
    pub ppm_id: Option<i64>,
    pub tag: String,
    pub css_path: String,
    pub quote: Quote,
}

pub struct AnchorLike<'a> {
    pub ppm_id: Option<i64>,
    pub gen: Option<&'a str>,
    pub tag: &'a str,
    pub css_path: &'a str,
    pub quote: &'a Quote,
}

#[derive(PartialEq, Debug)]
pub enum Resolution {
    Exact(usize),
    Reanchored(usize),
    Orphaned,
}

pub fn resolve_anchor(a: &AnchorLike, candidates: &[Candidate], current_gen: Option<&str>) -> Resolution {
    if let (Some(id), Some(gen)) = (a.ppm_id, current_gen) {
        if a.gen == Some(gen) {
            if let Some(i) = candidates
                .iter()
                .position(|c| c.ppm_id == Some(id) && c.tag == a.tag)
            {
                return Resolution::Exact(i);
            }
        }
    }
    let q = a.quote;
    let textless = q.exact.is_empty();
    let (mut best, mut best_score) = (None, 0.0);
    for (i, c) in candidates.iter().enumerate() {
        if c.tag != a.tag || (textless && !c.quote.exact.is_empty()) {
            continue;
        }
        let mut score = if textless {
            0.5 * dice(&q.prefix, &c.quote.prefix) + 0.5 * dice(&q.suffix, &c.quote.suffix)
        } else {
            0.7 * dice(&q.exact, &c.quote.exact)
                + 0.15 * dice(&q.prefix, &c.quote.prefix)
                + 0.15 * dice(&q.suffix, &c.quote.suffix)
        };
        if !a.css_path.is_empty() && c.css_path == a.css_path {
            score += 0.05;
        }
        if score > best_score {
            best = Some(i);
            best_score = score;
        }
    }
    match best {
        Some(i) if best_score >= 0.55 => Resolution::Reanchored(i),
        _ => Resolution::Orphaned,
    }
}

fn parent(n: &Handle) -> Option<Handle> {
    let p = n.parent.take();
    n.parent.set(p.clone());
    p.and_then(|w| w.upgrade())
}
fn children(n: &Handle) -> Vec<Handle> {
    n.children.borrow().clone()
}
fn text_of(n: &Handle) -> Option<String> {
    match &n.data {
        NodeData::Text { contents } => Some(contents.borrow().to_string()),
        _ => None,
    }
}
pub(crate) fn tag_of(n: &Handle) -> Option<String> {
    match &n.data {
        NodeData::Element { name, .. } => Some(name.local.to_ascii_lowercase().to_string()),
        _ => None,
    }
}

fn collect(node: &Handle, want: usize, from_end: bool) -> String {
    if let Some(t) = text_of(node) {
        let cap = want * 2 + 64;
        return if units(&t) <= cap {
            t
        } else if from_end {
            tail(&t, cap)
        } else {
            head(&t, cap)
        };
    }
    match tag_of(node) {
        None => return String::new(),
        Some(t) if matches!(t.as_str(), "script" | "style" | "template" | "noscript") => {
            return String::new()
        }
        _ => {}
    }
    let mut kids = children(node);
    if from_end {
        kids.reverse();
    }
    let mut out = String::new();
    for k in &kids {
        let part = collect(k, want, from_end);
        out = if from_end { part + &out } else { out + &part };
        if units(&norm(&out)) >= want {
            break;
        }
    }
    format!(" {out} ")
}

fn side(el: &Handle, before: bool) -> String {
    const SIDE: usize = 32;
    let mut out = String::new();
    let mut cur = el.clone();
    for _ in 0..6 {
        let Some(p) = parent(&cur) else { break };
        let kids = children(&p);
        let Some(at) = kids.iter().position(|k| std::rc::Rc::ptr_eq(k, &cur)) else { break };
        let order: Vec<usize> = if before {
            (0..at).rev().collect()
        } else {
            (at + 1..kids.len()).collect()
        };
        for i in order {
            let part = collect(&kids[i], SIDE, before);
            out = if before { part + &out } else { out + &part };
            if units(&norm(&out)) >= SIDE {
                break;
            }
        }
        let tag = tag_of(&p);
        if units(&norm(&out)) >= SIDE || matches!(tag.as_deref(), None | Some("body" | "head" | "html")) {
            break;
        }
        cur = p;
    }
    let n = norm(&out);
    if before {
        tail(&n, SIDE)
    } else {
        head(&n, SIDE)
    }
}

/// The element's own text plus the text before and after it, whitespace-collapsed.
pub fn element_quote(el: &Handle) -> Quote {
    Quote {
        exact: head(&norm(&collect(el, 160, false)), 160),
        prefix: side(el, true),
        suffix: side(el, false),
    }
}

pub struct SourceRange {
    pub start: usize,
    pub end: usize,
    pub tag: String,
    pub quote: Quote,
}

/// The element whose start tag is at UTF-16 offset `ppm_id`, read from the file's own text.
/// The offset must hold `<` and the located tag must be spelled there, so an id can never
/// name a different node than the one the source shows.
pub fn element_source_range(html: &HtmlSource, text: &str, ppm_id: i64) -> Option<SourceRange> {
    let unit = usize::try_from(ppm_id).ok()?;
    let (el, loc) = html.element_at(unit)?;
    let tag = tag_of(el)?;
    let bytes = text.as_bytes();
    let spelled = bytes.get(loc.start_byte) == Some(&b'<')
        && bytes
            .get(loc.start_byte + 1..loc.start_byte + 1 + tag.len())
            .is_some_and(|b| b.eq_ignore_ascii_case(tag.as_bytes()));
    if !spelled || addr(el) == 0 {
        return None;
    }
    Some(SourceRange {
        start: loc.start_byte,
        end: loc.end.unwrap_or(loc.tag_end).max(loc.tag_end),
        quote: element_quote(el),
        tag,
    })
}

#[cfg(test)]
mod source_tests {
    use super::*;
    use crate::design_comments::html_source::parse;

    /// Source text of the element whose start tag begins at `needle`, as the TS oracle
    /// (parse5 at the pinned commit) answered for the same markup in the paired fixture.
    fn snippet(text: &str, needle: &str) -> String {
        let at = text.find(needle).unwrap();
        let html = parse(text);
        assert_eq!(html.broken, None);
        let r = element_source_range(&html, text, units(&text[..at]) as i64).unwrap_or_else(|| panic!("no element at {needle}"));
        text[r.start..r.end].to_owned()
    }

    const INDEX: &str = "<!doctype html><html><head><title>Sample</title></head><body>\n<h1 id=\"t\">Hello <b>world</b></h1>\n<p class=\"lead\">Intro paragraph with some text.</p>\n<img src=\"x.png\" alt=\"pic\"><br>\n<script>var secret=\"</p>\"</script>\n</body></html>\n";
    const QUIRKS: &str = "<!doctype html>\n<html><head><title>Q</title></head><body>\n<p id=a>one<p id=b>two\n<ul><li>x<li>y</ul>\n<table><div id=foster>fost<b>er</b></div><tr><td id=cell>c1<td>c2</table>\n<p><b id=ad>bold<i id=it>it</b>after</i> tail</p>\n<a href=1 id=a1>first<a href=2 id=a2>second</a></a>\n<svg><circle id=c></circle></svg><textarea><p id=notp></textarea>\n</body></html>\n";

    #[test]
    fn ordinary_and_void_elements() {
        assert_eq!(snippet(INDEX, "<h1"), "<h1 id=\"t\">Hello <b>world</b></h1>");
        assert_eq!(snippet(INDEX, "<p "), "<p class=\"lead\">Intro paragraph with some text.</p>");
        assert_eq!(snippet(INDEX, "<img"), "<img src=\"x.png\" alt=\"pic\">");
        assert_eq!(snippet(INDEX, "<br"), "<br>");
        assert_eq!(snippet(INDEX, "<script"), "<script>var secret=\"</p>\"</script>");
    }

    #[test]
    fn offsets_count_utf16_units_after_non_bmp_text() {
        let text = "<!doctype html><html><body><p>😀 pad 😀</p><h1 id=h>Ünï 😀 title</h1><span>𝒳</span></body></html>";
        assert_eq!(snippet(text, "<h1"), "<h1 id=h>Ünï 😀 title</h1>");
        assert_eq!(snippet(text, "<span"), "<span>𝒳</span>");
    }

    #[test]
    fn implied_elements_end_where_the_next_token_closes_them() {
        assert_eq!(snippet(QUIRKS, "<p id=a"), "<p id=a>one");
        assert_eq!(snippet(QUIRKS, "<li>x"), "<li>x");
        assert_eq!(snippet(QUIRKS, "<td id=cell"), "<td id=cell>c1");
        assert_eq!(snippet(QUIRKS, "<svg"), "<svg><circle id=c></circle></svg>");
        assert_eq!(snippet(QUIRKS, "<circle"), "<circle id=c></circle>");
    }

    #[test]
    fn foster_parented_and_markup_in_raw_text() {
        assert_eq!(snippet(QUIRKS, "<div id=foster"), "<div id=foster>fost<b>er</b></div>");
        assert_eq!(snippet(QUIRKS, "<b>er"), "<b>er</b>");
        // Text, not a tag: a `<p>` inside a textarea is never an element.
        let text = QUIRKS;
        let html = parse(text);
        let at = text.find("<p id=notp").unwrap();
        assert!(element_source_range(&html, text, units(&text[..at]) as i64).is_none());
    }

    #[test]
    fn adoption_agency_clones_have_no_tag_of_their_own() {
        let html = parse(QUIRKS);
        assert_eq!(html.broken, None);
        // The clone of <b> the adoption agency makes for "after" is not at any source offset.
        let text = QUIRKS;
        let b = text.find("<b id=ad").unwrap();
        let r = element_source_range(&html, text, units(&text[..b]) as i64).unwrap();
        assert_eq!(&text[r.start..r.end], "<b id=ad>bold<i id=it>it</b>");
        let after = text.find("after</i>").unwrap();
        assert!(element_source_range(&html, text, units(&text[..after]) as i64).is_none());
    }
}
