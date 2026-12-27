//! `designs/<slug>/design.json` (TS `design-manifest.ts`, `design-manifest-system.ts`,
//! `shared/design-variants.ts`): tolerant parsing, every field the file does not own carried
//! through in its original order.
use super::{
    json::{self, ordered, J},
    jsdate,
};
use crate::design_comments::quote::js_space;
use crate::design_preview::slug_ok;

pub const FILE: &str = "design.json";
pub const DEFAULT_ENTRY: &str = "index.html";
const MAX_TITLE: usize = 120;
pub const MAX_VARIANTS: usize = 5;
const MAX_VARIANT_LABEL: usize = 40;
const OWN: [&str; 5] = ["title", "kind", "entry", "createdAt", "updatedAt"];

pub struct Manifest {
    pub title: String,
    pub kind: &'static str,
    pub entry: String,
    pub created_at: String,
    pub updated_at: String,
    pub extra: Vec<(String, J)>,
}

fn flatten(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut gap = false;
    for c in value.chars().map(|c| if (c as u32) < 0x20 || c == '\u{7f}' { ' ' } else { c }) {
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
/// Trimmed, control characters removed, at most 120 characters; `None` when empty.
pub fn normalize_title(value: &J) -> Option<String> {
    let flat = flatten(value.str()?);
    (!flat.is_empty()).then(|| flat.chars().take(MAX_TITLE).collect())
}
pub fn normalize_label(value: &str, max: usize) -> Option<String> {
    let flat = flatten(value);
    (!flat.is_empty()).then(|| flat.chars().take(max).collect())
}
/// A relative `.html`/`.htm` path of plain segments: no `..`, no leading dot.
pub fn safe_entry(v: &str) -> bool {
    let lower = v.to_ascii_lowercase();
    v.len() <= 200
        && (lower.ends_with(".html") || lower.ends_with(".htm"))
        && v.split('/').all(|seg| {
            let mut c = seg.bytes();
            c.next().is_some_and(|f| f.is_ascii_alphanumeric() || f == b'_' || f == b'-') && c.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}
fn iso_date(v: Option<&J>) -> Option<&str> {
    v.and_then(J::str).filter(|s| s.chars().count() <= 40 && jsdate::parse_ms(s).is_some())
}

/// `(manifest, valid)`; `valid` is false when the file was missing, not JSON or not an object.
pub fn parse(raw: Option<&str>, slug: &str, now: &str) -> (Manifest, bool) {
    let data = raw.and_then(json::parse);
    let valid = matches!(data, Some(J::Obj(_)));
    let pairs = match data {
        Some(J::Obj(p)) => p,
        _ => Vec::new(),
    };
    let obj = J::Obj(pairs.clone());
    let extra = pairs.into_iter().filter(|(k, _)| !OWN.contains(&k.as_str())).collect();
    let created = iso_date(obj.get("createdAt")).unwrap_or(now).to_owned();
    let updated = iso_date(obj.get("updatedAt")).map_or_else(|| created.clone(), str::to_owned);
    let kind = match obj.get("kind").and_then(J::str) {
        Some("slides") => "slides",
        _ => "page",
    };
    let entry = obj.get("entry").and_then(J::str).filter(|e| safe_entry(e)).unwrap_or(DEFAULT_ENTRY).to_owned();
    let title = obj.get("title").and_then(normalize_title).unwrap_or_else(|| slug.to_owned());
    (Manifest { title, kind, entry, created_at: created, updated_at: updated, extra }, valid)
}
pub fn serialize(m: &Manifest) -> String {
    let mut pairs = vec![
        ("title".to_owned(), J::Str(m.title.clone())),
        ("kind".to_owned(), J::Str(m.kind.into())),
        ("entry".to_owned(), J::Str(m.entry.clone())),
        ("createdAt".to_owned(), J::Str(m.created_at.clone())),
        ("updatedAt".to_owned(), J::Str(m.updated_at.clone())),
    ];
    pairs.extend(m.extra.iter().filter(|(k, _)| !OWN.contains(&k.as_str())).cloned());
    format!("{}\n", json::stringify(&ordered(pairs)))
}

fn extra_get<'a>(m: &'a Manifest, key: &str) -> Option<&'a J> {
    m.extra.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}
/// Which app a design belongs to: `system` when it is a valid app id, else `default`.
pub fn system_id(m: &Manifest) -> String {
    extra_get(m, "system").and_then(J::str).filter(|s| slug_ok(s)).unwrap_or("default").to_owned()
}
pub fn showcase_for(m: &Manifest) -> Option<String> {
    extra_get(m, "showcaseFor").and_then(J::str).filter(|s| slug_ok(s)).map(str::to_owned)
}

fn variant_file_ok(v: &str) -> bool {
    let lower = v.to_ascii_lowercase();
    let ext = if lower.ends_with(".html") {
        5
    } else if lower.ends_with(".htm") {
        4
    } else {
        return false;
    };
    let stem = &v[..v.len() - ext];
    let mut c = stem.bytes();
    c.next().is_some_and(|f| f.is_ascii_alphanumeric() || f == b'_' || f == b'-') && stem.len() <= 100 && c.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}
/// A file name as a warning may show it: written by the agent, so cut short.
fn shown(v: &str) -> String {
    let mut out = String::new();
    let mut units = 0;
    for c in v.chars().filter(|c| (*c as u32) >= 0x20 && *c != '\u{7f}') {
        units += c.len_utf16();
        if units > 60 {
            break;
        }
        out.push(c);
    }
    out
}
pub type Variants = (Vec<(String, String)>, Vec<String>);
/// `parseDesignVariants`: every bad entry is dropped with a warning; entry 1 is always the entry
/// page, and the canvas shows at most `MAX_VARIANTS`.
pub fn parse_variants(value: Option<&J>, entry: &str) -> Variants {
    let (mut list, mut warnings) = parse_variants_uncapped(value, entry);
    if list.len() > MAX_VARIANTS {
        warnings.push(format!("design.json lists {} variants; only the first {MAX_VARIANTS} are shown.", list.len()));
        list.truncate(MAX_VARIANTS);
    }
    (list, warnings)
}
/// Every well-formed variant design.json lists, past the canvas's cap too: `design_screenshot`
/// and `design_check` may name a page the canvas does not show.
pub fn parse_variants_uncapped(value: Option<&J>, entry: &str) -> Variants {
    let entry_item = |label: String| (entry.to_owned(), label);
    let mut warnings = Vec::new();
    let list_in = match value {
        None | Some(J::Null) => return (vec![entry_item(String::new())], warnings),
        Some(J::Arr(a)) => a,
        Some(_) => return (vec![entry_item(String::new())], vec!["`variants` in design.json is not a list, so only the entry page is shown.".into()]),
    };
    if entry.contains('/') {
        return (vec![entry_item(String::new())], vec!["Variants need the entry page at the top of the design folder, so only the entry page is shown.".into()]);
    }
    let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
    let mut list: Vec<(String, String)> = Vec::new();
    for (i, raw) in list_in.iter().enumerate() {
        let file = raw.get("file").and_then(J::str).filter(|f| !f.is_empty());
        match file {
            None => warnings.push(format!("Variant {} in design.json has no file name and was skipped.", i + 1)),
            Some(f) if !variant_file_ok(f) => warnings.push(format!("\"{}\" is not an HTML file at the top of the design folder and was skipped.", shown(f))),
            Some(f) if list.iter().any(|(x, _)| same(x, f)) => warnings.push(format!("{} is listed twice in design.json; the second entry was skipped.", shown(f))),
            Some(f) => {
                let label = raw.get("label").and_then(J::str).map(|l| flatten(l).chars().take(MAX_VARIANT_LABEL).collect()).unwrap_or_default();
                list.push((f.to_owned(), label));
            }
        }
    }
    match list.iter().position(|(f, _)| same(f, entry)) {
        None => {
            if !list.is_empty() {
                warnings.push(format!("Variant 1 must be the entry page {}; it was added in front.", shown(entry)));
            }
            list.insert(0, entry_item(String::new()));
        }
        Some(at) if at > 0 => {
            warnings.push(format!("Variant 1 must be the entry page {}; it was moved in front.", shown(entry)));
            let moved = list.remove(at);
            list.insert(0, moved);
        }
        _ => {}
    }
    list[0].0 = entry.to_owned();
    (list, warnings)
}
