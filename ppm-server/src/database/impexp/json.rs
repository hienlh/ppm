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

pub(super) fn preview<R: std::io::Read>(
    input: &mut super::text::Text<R>,
    opt: &Preview,
) -> Result<Rows, String> {
    let mut out = Rows::default();
    let mut sample = Vec::new();
    let mut keys = HashSet::new();
    let mut skipped = Vec::new();
    let mut count = 0;
    let add = |place: usize, key: Option<String>, raw: &str| -> Result<(), String> {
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
            if sample.len() >= 100 {
                continue;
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
    super::json_scan::scan(input, opt, add)?;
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
