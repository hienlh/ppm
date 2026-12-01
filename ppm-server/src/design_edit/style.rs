//! A move or resize from the canvas, written into the element's inline `style` (TS
//! `design-style-patch.service.ts`).
use super::{
    conflict, field, inline_style, journal,
    source::{self, INSTRUMENT_MAX_BYTES},
    take_write, with_design, Fail, Res,
};
use crate::{
    design_comments::{html_source, model::refuse},
    design_crud::{json::J, manifest::safe_entry},
    Server,
};
use serde_json::{json, Value};
use std::collections::HashMap;

pub(super) struct Input {
    file: String,
    gen: String,
    ppm_id: u64,
    tag: String,
    props: Vec<(String, String)>,
}

pub(super) fn gen_ok(g: &str) -> bool {
    g.len() == 16 && g.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
fn element_tag(t: &str) -> bool {
    let b = t.as_bytes();
    (1..=32).contains(&b.len()) && b[0].is_ascii_lowercase() && b[1..].iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

fn bad(message: &str) -> Fail {
    refuse(400, "EBADSTYLE", message).into()
}

fn is_int_in(v: &J, max: f64) -> Option<u64> {
    match v {
        J::Num(n) if n.fract() == 0.0 && *n >= 0.0 && *n <= max => Some(*n as u64),
        _ => None,
    }
}

/// `parsePpmId`: a whole number from 0 to 2^31 - 1.
pub(super) fn parse_ppm_id(v: Option<&J>) -> Option<u64> {
    is_int_in(v?, 2_147_483_647.0)
}

/// The three properties a canvas write may set, each a plain px value (`parseTransformProps`).
pub(super) fn parse_transform_props(v: Option<&J>) -> Option<Vec<(String, String)>> {
    let J::Obj(pairs) = v? else { return None };
    if pairs.is_empty() || pairs.len() > 3 {
        return None;
    }
    let num = regex::Regex::new(r"^(-?[0-9]{1,5}(?:\.[0-9]{1,2})?)px (-?[0-9]{1,5}(?:\.[0-9]{1,2})?)px$").unwrap();
    let size = regex::Regex::new(r"^([0-9]{1,5}(?:\.[0-9]{1,2})?)px$").unwrap();
    let in_range = |s: &str| s.parse::<f64>().is_ok_and(|n| n.abs() <= 20000.0);
    let mut out = Vec::new();
    for (key, value) in pairs {
        let J::Str(value) = value else { return None };
        match key.as_str() {
            "translate" => {
                let m = num.captures(value)?;
                if !in_range(&m[1]) || !in_range(&m[2]) {
                    return None;
                }
            }
            "width" | "height" => {
                let m = size.captures(value)?;
                if !in_range(&m[1]) {
                    return None;
                }
            }
            _ => return None,
        }
        out.push((key.clone(), value.clone()));
    }
    Some(out)
}

fn parse(raw: &[(String, J)]) -> Res<Input> {
    let file = match field(raw, "file") {
        Some(J::Str(f)) if safe_entry(f) => f.clone(),
        _ => return Err(bad("file must be an HTML file of the design")),
    };
    let gen = match field(raw, "gen") {
        Some(J::Str(g)) if gen_ok(g) => g.clone(),
        _ => return Err(bad("Invalid gen")),
    };
    let Some(ppm_id) = parse_ppm_id(field(raw, "ppmId")) else { return Err(bad("Invalid element id")) };
    let tag = match field(raw, "tag") {
        Some(J::Str(t)) => t.to_lowercase(),
        _ => String::new(),
    };
    if !element_tag(&tag) {
        return Err(bad("Invalid tag"));
    }
    let Some(props) = parse_transform_props(field(raw, "props")) else {
        return Err(bad("props may only set translate, width and height to px values"));
    };
    Ok(Input { file, gen, ppm_id, tag, props })
}

pub(super) async fn commit(s: &Server, name: &str, slug: &str, raw: Vec<(String, J)>) -> Res<Value> {
    let input = parse(&raw)?;
    let (project, design) = (name.to_owned(), slug.to_owned());
    let (name, slug) = (name.to_owned(), slug.to_owned());
    with_design(s, &project, &design, move |s, db, path| {
        let dir = super::open_design(s, path, &slug)?;
        let abs = source::scoped_file(&dir, &input.file)?;
        // Files above this size are served without ids, so no canvas can address one of their elements.
        let src = source::read_source(&abs, Some(INSTRUMENT_MAX_BYTES))?;
        if src.gen != input.gen {
            return Err(conflict(
                "stale",
                format!("{} changed since the canvas loaded it", input.file),
                json!({"reason": "stale", "currentGen": src.gen}),
            ));
        }
        let html = html_source::parse(&src.text);
        let patched = inline_style::patch_start_tag_style(&src.text, &html, input.ppm_id, &input.tag, &input.props)
            .map_err(|message| conflict("element-moved", message, json!({"reason": "element-moved", "currentGen": src.gen})))?;
        take_write(path, &slug)?;
        super::snapshot_before_edit(s, db, path, &name, &slug)?;
        let gen = source::write_source(&abs, &patched.text, src.bom)?;
        let undo_id = journal::changed_span(&input.file, &src.text, &patched.text)
            .and_then(|span| journal::record(path, &slug, vec![span], HashMap::from([(input.file.clone(), gen.clone())])));
        Ok(json!({"gen": gen, "undoId": undo_id}))
    })
    .await
    .map_err(|f| Fail::from(super::refusal_of(f)))?
}
