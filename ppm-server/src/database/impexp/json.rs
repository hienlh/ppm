use super::{Preview, Rows};
use serde::{
    de::{MapAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::{value::RawValue, Value};
use std::collections::{HashMap, HashSet};
use std::fmt;

struct Fields<'a>(Vec<(String, &'a RawValue)>);
impl<'de> Deserialize<'de> for Fields<'de> {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct Ordered;
        impl<'de> Visitor<'de> for Ordered {
            type Value = Fields<'de>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("JSON object")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut fields = Vec::new();
                while let Some(item) = map.next_entry()? {
                    fields.push(item);
                }
                Ok(Fields(fields))
            }
        }
        de.deserialize_map(Ordered)
    }
}

pub(super) fn preview(input: &str, opt: &Preview) -> Result<Rows, String> {
    let mut out = Rows::default();
    let mut sample = Vec::new();
    let mut keys = HashSet::new();
    let mut skipped = Vec::new();
    let mut count = 0;
    let mut add = |place: usize, key: Option<String>, raw: &str| -> Result<(), String> {
        let obj = serde_json::from_str::<&RawValue>(raw)
            .map_err(|e| format!("Item {place} is not JSON: {e}"))?;
        if !obj.get().starts_with('{') {
            count += 1;
            if skipped.len() < 10 {
                skipped.push(place.to_string());
            }
            return Ok(());
        }
        let Fields(fields) = serde_json::from_str(obj.get()).map_err(|e| e.to_string())?;
        let mut row = HashMap::new();
        for (name, r) in fields {
            if keys.insert(name.clone()) {
                out.columns.push(name.clone());
            }
            let value = match r.get().as_bytes()[0] {
                b'"' | b'n' | b'f' | b't' => {
                    serde_json::from_str(r.get()).map_err(|e| e.to_string())?
                }
                _ => Value::String(r.get().to_string()),
            };
            row.insert(name, value);
        }
        if let Some(k) = key {
            let field = if opt.key_field.is_empty() {
                "_key"
            } else {
                opt.key_field
            }
            .to_string();
            if keys.insert(field.clone()) {
                out.columns.push(field.clone());
            }
            row.insert(field, Value::String(k));
        }
        if sample.len() < 100 {
            sample.push(row);
        }
        Ok(())
    };
    if opt.format == "jsonl" {
        let mut objects = 0;
        for (i, line) in input.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            add(i + 1, None, line)?;
            if line.starts_with('{') {
                objects += 1;
                if objects == 1000 {
                    break;
                }
            }
        }
    } else {
        let mut source = input.trim();
        if source.is_empty() {
            return Err("The file is empty".into());
        }
        let label = if opt.root_field.is_empty() {
            "The file".to_owned()
        } else {
            let root = opt.root_field;
            if !source.starts_with('{') {
                return Err(format!("The file is not a JSON object, so it has no \"{root}\" key: leave Root field empty"));
            }
            let Fields(fields) = serde_json::from_str(source).map_err(|e| e.to_string())?;
            source = fields
                .into_iter()
                .find(|(k, _)| k == root)
                .map(|(_, v)| v.get())
                .ok_or_else(|| format!("The file has no \"{root}\" key at its top level"))?;
            format!("\"{root}\"")
        };
        if opt.object {
            if source.starts_with('[') {
                return Err(format!(
                    "{label} is a JSON array, not an object: choose Array style"
                ));
            }
            if !source.starts_with('{') {
                return Err(format!("{label} is not a JSON object"));
            }
            let Fields(fields) = serde_json::from_str(source).map_err(|e| e.to_string())?;
            let mut objects = 0;
            for (i, (k, r)) in fields.into_iter().enumerate() {
                add(i + 1, Some(k), r.get())?;
                if r.get().starts_with('{') {
                    objects += 1;
                    if objects == 1000 {
                        break;
                    }
                }
            }
        } else {
            if source.starts_with('{') {
                return Err(format!(
                    "{label} is a JSON object, not an array: choose Object style{}",
                    if opt.root_field.is_empty() {
                        ", or name the Root field the rows are under"
                    } else {
                        ""
                    }
                ));
            }
            if !source.starts_with('[') {
                return Err(format!("{label} is not a JSON array"));
            }
            let mut text = source[1..].trim_start();
            let mut objects = 0;
            for i in 1.. {
                if let Some(tail) = text.strip_prefix(']') {
                    if i > 1 {
                        return Err("Expected a value, found \"]\"".into());
                    }
                    if opt.root_field.is_empty() && !tail.trim().is_empty() {
                        return Err(
                            "The file goes on after its JSON array ends: is it JSON Lines?".into(),
                        );
                    }
                    break;
                }
                let mut stream = serde_json::Deserializer::from_str(text).into_iter::<&RawValue>();
                let raw = stream
                    .next()
                    .ok_or("The file ends in the middle of a value: is it cut short?")?
                    .map_err(|e| e.to_string())?;
                add(i, None, raw.get())?;
                if raw.get().starts_with('{') {
                    objects += 1;
                    if objects == 1000 {
                        break;
                    }
                }
                text = text[stream.byte_offset()..].trim_start();
                if let Some(tail) = text.strip_prefix(']') {
                    if opt.root_field.is_empty() && !tail.trim().is_empty() {
                        return Err(
                            "The file goes on after its JSON array ends: is it JSON Lines?".into(),
                        );
                    }
                    break;
                }
                text = text
                    .strip_prefix(',')
                    .ok_or_else(|| format!("Expected comma after item {i}"))?
                    .trim_start();
            }
        }
    }
    for mut row in sample {
        out.rows.push(
            out.columns
                .iter()
                .map(|c| row.remove(c).unwrap_or(Value::Null))
                .collect(),
        );
    }
    if count > 0 {
        let unit = if opt.format == "jsonl" {
            "line"
        } else {
            "item"
        };
        let s = if count == 1 { "" } else { "s" };
        let mut places = skipped.join(", ");
        if count > 10 {
            places.push_str(&format!(" and {} more", count - 10));
        }
        out.warnings.push(format!(
            "Skipped {count} {unit}{s} that are not JSON objects: {unit}{s} {places}"
        ));
    }
    Ok(out)
}
