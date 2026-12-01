//! Reverses one journaled canvas write (TS `undoEdit`).
use super::{conflict, journal, source, with_design, Fail, Res};
use crate::{design_comments::model::refuse, design_crud::json::J, Server};
use serde_json::{json, Value};
use std::collections::HashMap;

fn not_found() -> Fail {
    refuse(404, "ENOENT", "Nothing to undo: that edit is unknown or too old").into()
}
fn cannot_undo(file: &str) -> Fail {
    conflict(
        "cannot-undo",
        format!("Cannot undo: {file} changed since. Version history still has the state before the edit."),
        json!({"reason": "cannot-undo"}),
    )
}

pub(super) async fn undo(s: &Server, name: &str, slug: &str, id: Option<J>) -> Res<Value> {
    let id = match id {
        Some(J::Str(id)) if journal::valid_id(&id) => id,
        _ => return Err(not_found()),
    };
    let (name, slug) = (name.to_owned(), slug.to_owned());
    with_design(s, &name.clone(), &slug.clone(), move |s, db, path| {
        let dir = super::open_design(s, path, &slug)?;
        let entry = journal::find(path, &slug, &id).ok_or_else(not_found)?;
        let mut files: Vec<&str> = Vec::new();
        for span in &entry.spans {
            if !files.contains(&span.file.as_str()) {
                files.push(&span.file);
            }
        }
        struct Loaded {
            file: String,
            abs: std::path::PathBuf,
            text: String,
            bom: bool,
        }
        let mut loaded = Vec::new();
        for file in files {
            let read = source::scoped_file(&dir, file).and_then(|abs| source::read_source(&abs, None).map(|src| (abs, src)));
            let (abs, src) = match read {
                Ok(v) => v,
                // Deleted or renamed since the edit: that is a change like any other.
                Err(r) if r.code == "ENOENT" => {
                    journal::remove(path, &slug, &id);
                    return Err(cannot_undo(file));
                }
                Err(r) => return Err(r.into()),
            };
            // Last span first, so an earlier one's start is still valid when it is reverted.
            let mut spans: Vec<&journal::Span> = entry.spans.iter().filter(|s| s.file == file).collect();
            spans.sort_by(|a, b| b.start.cmp(&a.start));
            let units: Vec<u16> = src.text.encode_utf16().collect();
            // An empty span cannot be checked against the text, so only an unchanged file will do.
            let intact = entry.gen_after.get(file) == Some(&src.gen)
                || spans.iter().all(|s| !s.new_text.is_empty() && units.get(s.start..s.start + s.new_text.len()).is_some_and(|w| w == s.new_text.as_slice()));
            if !intact {
                journal::remove(path, &slug, &id);
                return Err(cannot_undo(file));
            }
            let mut text = units;
            for s in spans {
                let end = (s.start + s.new_text.len()).min(text.len());
                text.splice(s.start.min(text.len())..end, s.old_text.iter().copied());
            }
            loaded.push(Loaded { file: file.to_owned(), abs, text: String::from_utf16_lossy(&text), bom: src.bom });
        }
        super::snapshot_before_edit(s, db, path, &name, &slug)?;
        let mut gens: HashMap<String, String> = HashMap::new();
        for f in &loaded {
            gens.insert(f.file.clone(), source::write_source(&f.abs, &f.text, f.bom)?);
        }
        journal::remove(path, &slug, &id);
        let first = gens[&entry.spans[0].file].clone();
        Ok(json!({"gen": first, "gens": gens}))
    })
    .await
    .map_err(|f| Fail::from(super::refusal_of(f)))?
}
