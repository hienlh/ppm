use super::*;
use axum::{
    http::{header, HeaderValue},
    response::{IntoResponse, Response},
};
use serde::ser::{SerializeMap, Serializer};
use serde::Serialize;

// JSON.stringify keeps the driver's property order, including numeric keys first.
struct Object(Vec<(String, Cell)>);
/// A value as JSON.stringify would write it: numbers keep JavaScript's spelling.
enum Cell {
    Json(Value),
    Number(String),
}
impl Serialize for Cell {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Cell::Json(v) => v.serialize(s),
            Cell::Number(n) => serde_json::value::RawValue::from_string(n.clone()).map_err(serde::ser::Error::custom)?.serialize(s),
        }
    }
}
impl Serialize for Object {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut map = s.serialize_map(Some(self.0.len()))?;
        let mut properties: Vec<_> = self.0.iter().collect();
        properties.sort_by_key(|(key, _)| super::ovalue::property_rank(key));
        for (key, value) in properties {
            if let Cell::Json(Value::Object(bytes)) = value {
                let ordered = Object(
                    (0..bytes.len())
                        .map(|i| {
                            let index = i.to_string();
                            (index.clone(), Cell::Json(bytes[&index].clone()))
                        })
                        .collect(),
                );
                map.serialize_entry(key, &ordered)?;
            } else {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}
fn csv(s: &str) -> String {
    if s.contains([',', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_owned()
    }
}

pub(super) async fn download(t: super::sqlite_target::Target, q: Params) -> Result<Response, Failure> {
    super::sqlite_target::with_file(t, true, move |db, _| {
        let q = &q;
        let table = q
            .get("table")
            .filter(|s| !s.is_empty())
            .ok_or_else(|| bad("table query param required"))?;
        let requested = q
            .get("limit")
            .map_or(Ok(10000), |s| s.parse::<i64>())
            .map_err(|_| bad("Invalid limit"))?;
        let limit = if requested < 0 {
            10000
        } else {
            requested.min(10000)
        };
        let as_json = q.get("format").is_some_and(|f| f == "json");
        let mut stmt = db.prepare(&format!("SELECT rowid,* FROM {} LIMIT ?", quote(table)))?;
        let names: Vec<_> = stmt.column_names().map(str::to_owned).collect();
        let mut columns = vec!["rowid".to_owned()];
        columns.extend(
            db.prepare("SELECT name FROM pragma_table_info(?) ORDER BY cid")?
                .query_map([table], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?,
        );
        let mut output = if as_json {
            String::from("[")
        } else {
            columns.iter().map(|n| csv(n)).collect::<Vec<_>>().join(",")
        };
        let mut rows = stmt.query([limit])?;
        let mut first = true;
        while let Some(row) = rows.next()? {
            let mut object = Vec::new();
            let mut fields = HashMap::new();
            for (i, name) in names.iter().enumerate() {
                let (value, text) = match row.get_ref(i)? {
                    ValueRef::Null => (Cell::Json(Value::Null), String::new()),
                    // The adapter reads numbers as JavaScript doubles here, so a whole number past 2^53 is rounded.
                    ValueRef::Integer(n) if n.unsigned_abs() > 9_007_199_254_740_991 => {
                        let text = super::grid::js_f64(n as f64);
                        (Cell::Number(text.clone()), text)
                    }
                    ValueRef::Integer(n) => (Cell::Json(json!(n)), n.to_string()),
                    ValueRef::Real(n) => {
                        let text = super::grid::js_f64(n);
                        (Cell::Number(text.clone()), text)
                    }
                    ValueRef::Text(t) => {
                        let t = String::from_utf8_lossy(t);
                        (Cell::Json(json!(t)), t.into_owned())
                    }
                    ValueRef::Blob(b) => (
                        Cell::Json(Value::Object(
                            b.iter()
                                .enumerate()
                                .map(|(i, v)| (i.to_string(), json!(v)))
                                .collect(),
                        )),
                        b.iter().map(u8::to_string).collect::<Vec<_>>().join(","),
                    ),
                };
                fields.insert(name, text);
                if let Some((_, old)) = object.iter_mut().find(|(key, _)| key == name) {
                    *old = value;
                } else {
                    object.push((name.clone(), value));
                }
            }
            if as_json {
                if !first {
                    output.push(',');
                }
                output.push('\n');
                for (i, line) in serde_json::to_string_pretty(&Object(object))?
                    .lines()
                    .enumerate()
                {
                    if i > 0 {
                        output.push('\n');
                    }
                    output.push_str("  ");
                    output.push_str(line);
                }
            } else {
                output.push('\n');
                output.push_str(
                    &columns
                        .iter()
                        .map(|c| csv(fields.get(c).map(String::as_str).unwrap_or("")))
                        .collect::<Vec<_>>()
                        .join(","),
                );
            }
            first = false;
        }
        let (ext, mime) = if as_json {
            if !first {
                output.push('\n');
            }
            output.push(']');
            ("json", "application/json")
        } else {
            ("csv", "text/csv")
        };
        let attachment = HeaderValue::from_str(&format!("attachment; filename=\"{table}.{ext}\""))
            .map_err(|_| bad("Invalid attachment name"))?;
        Ok((
            [
                (header::CONTENT_TYPE, HeaderValue::from_static(mime)),
                (header::CONTENT_DISPOSITION, attachment),
            ],
            output,
        )
            .into_response())
    })
    .await
}
