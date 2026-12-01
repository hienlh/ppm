//! The design's tweak controls (TS `design-tweaks.ts` and `design-tweaks-commit.service.ts`): `GET`
//! lists what `design.json` declares, `POST` writes chosen values into the stylesheets.
use super::{
    conflict, field, journal, source, style::gen_ok,
    style_sources::style_sources,
    tweak_model::{parse_tweaks, sanitize, var_ok, MAX_TWEAKS, Parsed},
    tweak_plan::{plan_tweak_patches, Planned},
    take_write, with_design, Fail, Res,
};
use crate::{
    design_comments::model::refuse,
    design_crud::{
        json::{ordered, J},
        manifest::{self, safe_entry},
    },
    Server,
};
use serde_json::{json, Map, Value};
use std::{collections::HashMap, fs, path::Path};

const MAX_MANIFEST_BYTES: u64 = 256 * 1024;

fn bad(message: impl Into<String>) -> Fail {
    refuse(400, "EBADTWEAK", message).into()
}

pub(super) struct TweaksInfo {
    /// False when `design.json` is missing or not a JSON object; the panel is then hidden.
    pub manifest_valid: bool,
    pub parsed: Parsed,
}

fn read_tweaks_in(dir: &Path, slug: &str) -> Res<TweaksInfo> {
    let invalid = || Ok(TweaksInfo { manifest_valid: false, parsed: Parsed { tweaks: Vec::new(), errors: Vec::new() } });
    let path = dir.join("design.json");
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => Some(m),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(20) => None,
        Err(e) => return Err(source::io_refusal(&e, "lstat", &path).into()),
    };
    let Some(meta) = meta.filter(|m| m.is_file() && m.len() <= MAX_MANIFEST_BYTES) else { return invalid() };
    let _ = meta;
    let text = match source::read_source(&path, Some(MAX_MANIFEST_BYTES)) {
        Ok(s) => s.text,
        Err(r) if r.status == 422 => return invalid(),
        Err(r) => return Err(r.into()),
    };
    let (m, valid) = manifest::parse(Some(&text), slug, "1970-01-01T00:00:00.000Z");
    let tweaks = m.extra.iter().find(|(k, _)| k == "tweaks").map(|(_, v)| v);
    Ok(TweaksInfo { manifest_valid: valid, parsed: parse_tweaks(tweaks) })
}

fn info_json(info: &TweaksInfo) -> Value {
    json!({
        "manifestValid": info.manifest_valid,
        "tweaks": info.parsed.tweaks.iter().map(|t| t.to_json()).collect::<Vec<_>>(),
        "errors": info.parsed.errors,
    })
}

pub(super) async fn read(s: &Server, name: &str, slug: &str) -> Res<Value> {
    let (state, slug) = (s.clone(), slug.to_owned());
    let path = super::project(s, name.to_owned()).await.map_err(|f| Fail::from(super::refusal_of(f)))?;
    let done = crate::api::db(s.clone(), move |_| {
        Ok((|| -> Res<Value> {
            let dir = crate::design_comments::resolve_design_dir(&state, &path, &slug)?;
            Ok(info_json(&read_tweaks_in(&dir, &slug)?))
        })())
    })
    .await
    .map_err(|f| Fail::from(super::refusal_of(f)))?;
    done
}

struct Input {
    entry: String,
    gens: HashMap<String, String>,
    values: Vec<(String, String)>,
}

fn slice_units(s: &str, units: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        used += c.len_utf16();
        if used > units {
            break;
        }
        out.push(c);
    }
    out
}

fn parse_input(raw: &[(String, J)]) -> Res<Input> {
    let entry = match field(raw, "entry") {
        Some(J::Str(e)) if safe_entry(e) => e.clone(),
        _ => return Err(bad("entry must be an HTML file of the design")),
    };
    let gens_err = || bad("gens must map files to gens");
    let Some(J::Obj(pairs)) = field(raw, "gens") else { return Err(gens_err()) };
    if pairs.len() > 64 {
        return Err(gens_err());
    }
    let mut gens = HashMap::new();
    for (file, gen) in pairs {
        match gen {
            J::Str(g) if file.encode_utf16().count() <= 512 && gen_ok(g) => {
                gens.insert(file.clone(), g.clone());
            }
            _ => return Err(gens_err()),
        }
    }
    let Some(J::Obj(values)) = field(raw, "values") else { return Err(bad("values must map variables to values")) };
    let J::Obj(entries) = ordered(values.clone()) else { unreachable!() };
    if entries.is_empty() {
        return Err(bad("Nothing to apply"));
    }
    if entries.len() > MAX_TWEAKS {
        return Err(bad(format!("At most {MAX_TWEAKS} values per commit")));
    }
    let mut out = Vec::new();
    for (name, value) in entries {
        match value {
            J::Str(v) if var_ok(&name) => out.push((name, v)),
            _ => return Err(bad(format!("Invalid value for {}", slice_units(&name, 60)))),
        }
    }
    Ok(Input { entry, gens, values: out })
}

pub(super) async fn commit(s: &Server, name: &str, slug: &str, raw: Vec<(String, J)>) -> Res<Value> {
    let input = parse_input(&raw)?;
    let (project, design) = (name.to_owned(), slug.to_owned());
    let (name, slug) = (name.to_owned(), slug.to_owned());
    with_design(s, &project, &design, move |s, db, path| {
        let dir = super::open_design(s, path, &slug)?;
        let info = read_tweaks_in(&dir, &slug)?;
        let mut planned: Vec<Planned> = Vec::new();
        for (var, value) in &input.values {
            let Some(def) = info.parsed.tweaks.iter().find(|t| t.var == *var) else { return Err(bad(format!("{var} is not a tweak of this design"))) };
            let Some(safe) = sanitize(def, value) else { return Err(bad(format!("\"{}\" cannot be set to that value", def.label))) };
            planned.push(Planned { def: def.clone(), value: safe });
        }
        let loaded = style_sources(s, path, &dir, &input.entry)?;
        for (file, f) in &loaded.files {
            // The shared tokens.css and systems/<id>/** are never written and the canvas holds no gen for them.
            if !f.outside && input.gens.get(file) != Some(&f.source.gen) {
                return Err(conflict(
                    "ESTALE",
                    format!("{file} changed since the canvas loaded it"),
                    json!({"file": file, "currentGen": f.source.gen}),
                ));
            }
        }
        let texts: Vec<(String, String)> = loaded.files.iter().map(|(k, f)| (k.clone(), f.source.text.clone())).collect();
        let patches = plan_tweak_patches(&input.entry, &loaded.sources, &texts, &planned)?;
        let mut gens: Vec<(String, String)> = loaded.files.iter().filter(|(_, f)| !f.outside).map(|(k, f)| (k.clone(), f.source.gen.clone())).collect();
        let answer = |gens: &[(String, String)], undo: Option<String>| -> Value {
            let map: Map<String, Value> = gens.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
            json!({"gens": map, "undoId": undo})
        };
        if patches.is_empty() {
            return Ok(answer(&gens, None));
        }
        take_write(path, &slug)?;
        super::snapshot_before_edit(s, db, path, &name, &slug)?;
        let mut spans = Vec::new();
        let mut written: HashMap<String, String> = HashMap::new();
        for (file, text) in &patches {
            let f = &loaded.files.iter().find(|(k, _)| k == file).unwrap().1;
            let gen = source::write_source(&f.abs, text, f.source.bom)?;
            match gens.iter_mut().find(|(k, _)| k == file) {
                Some(slot) => slot.1 = gen.clone(),
                None => gens.push((file.clone(), gen.clone())),
            }
            written.insert(file.clone(), gen);
            if let Some(span) = journal::changed_span(file, &f.source.text, text) {
                spans.push(span);
            }
        }
        let undo = journal::record(path, &slug, spans, written);
        Ok(answer(&gens, undo))
    })
    .await
    .map_err(|f| Fail::from(super::refusal_of(f)))?
}
