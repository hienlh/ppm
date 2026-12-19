//! `ctx.state`: one JSON value per schedule, read when its process starts and written by `save`
//! (`ctx-state.ts`), and the copy the API shows with every secret masked.
use super::super::{definition::js_json, secrets};
use rusqlite::Connection;
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Number, Value};
use std::path::Path;

/// Ten times the largest state a bot keeps today (pr-review, ~141 KB).
pub const STATE_MAX_BYTES: usize = 2 * 1024 * 1024;

/// A JSON value that keeps its objects' key order, which `serde_json::Value` (sorted) does not.
/// `JSON.stringify(JSON.parse(text), null, 2)` is what the API shows of a state.
pub enum Ordered {
    Null,
    Bool(bool),
    Num(Number),
    Str(String),
    Arr(Vec<Ordered>),
    Obj(Vec<(String, Ordered)>),
}

impl<'de> Deserialize<'de> for Ordered {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Ordered;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_unit<E>(self) -> Result<Ordered, E> {
                Ok(Ordered::Null)
            }
            fn visit_bool<E>(self, v: bool) -> Result<Ordered, E> {
                Ok(Ordered::Bool(v))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Ordered, E> {
                Ok(Ordered::Num(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Ordered, E> {
                Ok(Ordered::Num(v.into()))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Ordered, E> {
                Ok(Ordered::Num(Number::from_f64(v).unwrap_or_else(|| 0.into())))
            }
            fn visit_str<E>(self, v: &str) -> Result<Ordered, E> {
                Ok(Ordered::Str(v.to_owned()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Ordered, A::Error> {
                let mut out = Vec::new();
                while let Some(v) = seq.next_element()? {
                    out.push(v);
                }
                Ok(Ordered::Arr(out))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Ordered, A::Error> {
                let mut out: Vec<(String, Ordered)> = Vec::new();
                while let Some((k, v)) = map.next_entry::<String, Ordered>()? {
                    // A repeated key keeps its first place and its last value, as JS objects do.
                    match out.iter_mut().find(|(have, _)| *have == k) {
                        Some(slot) => slot.1 = v,
                        None => out.push((k, v)),
                    }
                }
                Ok(Ordered::Obj(out))
            }
        }
        d.deserialize_any(V)
    }
}

impl Ordered {
    /// `JSON.stringify(value)`.
    pub fn compact(&self, out: &mut String) {
        match self {
            Ordered::Arr(a) => {
                out.push('[');
                for (i, v) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    v.compact(out);
                }
                out.push(']');
            }
            Ordered::Obj(o) => {
                out.push('{');
                for (i, (k, v)) in o.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&Value::from(k.as_str()).to_string());
                    out.push(':');
                    v.compact(out);
                }
                out.push('}');
            }
            Ordered::Null => out.push_str("null"),
            Ordered::Bool(b) => out.push_str(&b.to_string()),
            Ordered::Num(n) => out.push_str(&js_json(&Value::Number(n.clone()))),
            Ordered::Str(s) => out.push_str(&Value::from(s.as_str()).to_string()),
        }
    }

    /// `JSON.stringify(value, null, 2)`.
    pub fn pretty(&self, depth: usize, out: &mut String) {
        let pad = |out: &mut String, n: usize| out.push_str(&"  ".repeat(n));
        match self {
            Ordered::Arr(a) if !a.is_empty() => {
                out.push_str("[\n");
                for (i, v) in a.iter().enumerate() {
                    pad(out, depth + 1);
                    v.pretty(depth + 1, out);
                    out.push_str(if i + 1 < a.len() { ",\n" } else { "\n" });
                }
                pad(out, depth);
                out.push(']');
            }
            Ordered::Obj(o) if !o.is_empty() => {
                out.push_str("{\n");
                for (i, (k, v)) in o.iter().enumerate() {
                    pad(out, depth + 1);
                    out.push_str(&Value::from(k.as_str()).to_string());
                    out.push_str(": ");
                    v.pretty(depth + 1, out);
                    out.push_str(if i + 1 < o.len() { ",\n" } else { "\n" });
                }
                pad(out, depth);
                out.push('}');
            }
            Ordered::Arr(_) => out.push_str("[]"),
            Ordered::Obj(_) => out.push_str("{}"),
            Ordered::Null => out.push_str("null"),
            Ordered::Bool(b) => out.push_str(&b.to_string()),
            Ordered::Num(n) => out.push_str(&js_json(&Value::Number(n.clone()))),
            Ordered::Str(s) => out.push_str(&Value::from(s.as_str()).to_string()),
        }
    }
}

/// `maskedState`: the state as indented JSON with every secret value masked; `None` when it has none.
pub fn masked(home: &Path, row: &Value) -> Option<String> {
    let raw = row["state_json"].as_str()?;
    let text = match serde_json::from_str::<Ordered>(raw) {
        Ok(v) => {
            let mut s = String::new();
            v.pretty(0, &mut s);
            s
        }
        Err(_) => raw.to_owned(),
    };
    // Unreadable with this key: nothing it could be masked against.
    let keys = secrets::read(home, row["secrets_enc"].as_str()).unwrap_or_default();
    Some(secrets::Masker::new(keys.values().filter_map(Value::as_str)).mask(&text, false))
}

/// Replaces the schedule's state with `json`, or says why the state cannot be kept (the inner error) and leaves the one
/// it had. A database error is the outer one, so a caller can tell a busy database (try again) from a bad state.
pub fn save(db: &Connection, id: i64, json: &str) -> rusqlite::Result<Result<(), String>> {
    let bytes = json.len();
    if bytes > STATE_MAX_BYTES {
        return Ok(Err(format!("ctx.state is {:.1} MB; a schedule keeps at most 2 MB", bytes as f64 / 1024.0 / 1024.0)));
    }
    if serde_json::from_str::<Value>(json).is_err() {
        return Ok(Err("ctx.state is not valid JSON".into()));
    }
    // Not `store::update`: a state written every tick is not an edit of the schedule (updated_at).
    db.execute("UPDATE schedules SET state_json=? WHERE id=?", rusqlite::params![json, id])?;
    Ok(Ok(()))
}

/// Forgets the state: the next process starts from `{}`.
pub fn clear(db: &Connection, id: i64) -> rusqlite::Result<()> {
    db.execute("UPDATE schedules SET state_json=NULL WHERE id=?", [id]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indents_in_insertion_order() {
        let mut s = String::new();
        serde_json::from_str::<Ordered>(r#"{"z":[1,{"b":2.0,"a":"éé"}],"a":{},"e":[]}"#).unwrap().pretty(0, &mut s);
        assert_eq!(s, "{\n  \"z\": [\n    1,\n    {\n      \"b\": 2,\n      \"a\": \"éé\"\n    }\n  ],\n  \"a\": {},\n  \"e\": []\n}");
    }
}
