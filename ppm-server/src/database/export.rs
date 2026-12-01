use super::*;
use axum::{
    http::{header, HeaderValue},
    response::{IntoResponse, Response},
};
use serde::ser::{SerializeMap, Serializer};
use serde::Serialize;

// JSON.stringify keeps the driver's property order, including numeric keys first.
struct Object(Vec<(String, Value)>);
impl Serialize for Object {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut map = s.serialize_map(Some(self.0.len()))?;
        let mut properties: Vec<_> = self.0.iter().collect();
        properties.sort_by_key(|(key, _)| {
            key.parse::<u32>()
                .ok()
                .filter(|n| n.to_string() == *key)
                .unwrap_or(u32::MAX)
        });
        for (key, value) in properties {
            if let Value::Object(bytes) = value {
                let ordered = Object(
                    (0..bytes.len())
                        .map(|i| {
                            let index = i.to_string();
                            (index.clone(), bytes[&index].clone())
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

pub(super) async fn download(
    State(s): State<Server>,
    Query(q): Query<Params>,
) -> Result<Response, Failure> {
    with_connection(s, q, OpenFlags::SQLITE_OPEN_READ_ONLY, |db, q| {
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
                    ValueRef::Null => (Value::Null, String::new()),
                    ValueRef::Integer(n) => (json!(n), n.to_string()),
                    ValueRef::Real(n) => (json!(n), n.to_string()),
                    ValueRef::Text(t) => {
                        let t = String::from_utf8_lossy(t);
                        (json!(t), t.into_owned())
                    }
                    ValueRef::Blob(b) => (
                        Value::Object(
                            b.iter()
                                .enumerate()
                                .map(|(i, v)| (i.to_string(), json!(v)))
                                .collect(),
                        ),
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
