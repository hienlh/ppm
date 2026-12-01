//! A JSON value that keeps the order of an object's keys, which a JavaScript object does and `serde_json::Value` (a sorted map
//! here) does not. A changeset writes its columns in the order the request names them, so the order is part of the SQL.
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Number, Value};
use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum OValue {
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Array(Vec<OValue>),
    Object(OMap),
}

/// Object.entries order: array indices first, followed by the remaining names in insertion order.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct OMap(pub Vec<(String, OValue)>);

/// Non-index keys share the maximum rank and retain their insertion order.
pub(super) fn property_rank(key: &str) -> u32 {
    key.parse::<u32>().ok().filter(|n| n.to_string() == key).unwrap_or(u32::MAX)
}

impl OMap {
    pub(crate) fn get(&self, key: &str) -> Option<&OValue> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    pub(crate) fn contains(&self, key: &str) -> bool {
        self.get(key).is_some()
    }
    /// `obj[key] = value`: replaces in place, or appends.
    pub(crate) fn set(&mut self, key: &str, value: OValue) {
        match self.0.iter_mut().find(|(k, _)| k == key) {
            Some(slot) => slot.1 = value,
            None => {
                let rank = property_rank(key);
                let position = if rank == u32::MAX { self.0.len() } else {
                    self.0.partition_point(|(k, _)| property_rank(k) < rank)
                };
                self.0.insert(position, (key.to_string(), value));
            }
        }
    }
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl OValue {
    pub(crate) fn object(&self) -> Option<&OMap> {
        if let OValue::Object(m) = self { Some(m) } else { None }
    }
    pub(crate) fn str(&self) -> Option<&str> {
        if let OValue::String(s) = self { Some(s) } else { None }
    }
    pub(crate) fn is_null(&self) -> bool {
        matches!(self, OValue::Null)
    }
    /// `JSON.stringify`.
    pub(crate) fn stringify(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }
    fn write(&self, out: &mut String) {
        match self {
            OValue::Null => out.push_str("null"),
            OValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            OValue::Number(n) => out.push_str(&if n.as_f64().is_some_and(|f| !f.is_finite()) { "null".to_string() } else { super::grid::js_number(n) }),
            OValue::String(s) => out.push_str(&Value::String(s.clone()).to_string()),
            OValue::Array(a) => {
                out.push('[');
                for (i, v) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    v.write(out);
                }
                out.push(']');
            }
            OValue::Object(m) => {
                out.push('{');
                for (i, (k, v)) in m.0.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&Value::String(k.clone()).to_string());
                    out.push(':');
                    v.write(out);
                }
                out.push('}');
            }
        }
    }
    /// A sorted-key `serde_json::Value`, for places that only store or compare.
    pub(crate) fn to_value(&self) -> Value {
        match self {
            OValue::Null => Value::Null,
            OValue::Bool(b) => Value::Bool(*b),
            OValue::Number(n) => Value::Number(n.clone()),
            OValue::String(s) => Value::String(s.clone()),
            OValue::Array(a) => Value::Array(a.iter().map(OValue::to_value).collect()),
            OValue::Object(m) => Value::Object(m.0.iter().map(|(k, v)| (k.clone(), v.to_value())).collect()),
        }
    }
    /// `String(value)` for a scalar and `JSON.stringify` for a container, which is how a changeset writes a value as text.
    pub(crate) fn js_text(&self) -> String {
        match self {
            OValue::String(s) => s.clone(),
            OValue::Number(n) => super::grid::js_number(n),
            OValue::Bool(b) => b.to_string(),
            OValue::Null => "null".into(),
            other => other.stringify(),
        }
    }
}

impl From<&Value> for OValue {
    fn from(v: &Value) -> Self {
        match v {
            Value::Null => OValue::Null,
            Value::Bool(b) => OValue::Bool(*b),
            Value::Number(n) => OValue::Number(n.clone()),
            Value::String(s) => OValue::String(s.clone()),
            Value::Array(a) => OValue::Array(a.iter().map(OValue::from).collect()),
            Value::Object(m) => {
                let mut entries: Vec<_> = m.iter().map(|(k,v)| (k.clone(), OValue::from(v))).collect();
                entries.sort_by_key(|(k,_)| property_rank(k));
                OValue::Object(OMap(entries))
            }
        }
    }
}

struct V;
impl<'de> Visitor<'de> for V {
    type Value = OValue;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_unit<E>(self) -> Result<OValue, E> {
        Ok(OValue::Null)
    }
    fn visit_none<E>(self) -> Result<OValue, E> {
        Ok(OValue::Null)
    }
    fn visit_bool<E>(self, b: bool) -> Result<OValue, E> {
        Ok(OValue::Bool(b))
    }
    fn visit_i64<E>(self, n: i64) -> Result<OValue, E> {
        Ok(OValue::Number(n.into()))
    }
    fn visit_u64<E>(self, n: u64) -> Result<OValue, E> {
        Ok(OValue::Number(n.into()))
    }
    fn visit_f64<E>(self, n: f64) -> Result<OValue, E> {
        Ok(Number::from_f64(n).map(OValue::Number).unwrap_or(OValue::Null))
    }
    fn visit_str<E>(self, s: &str) -> Result<OValue, E> {
        Ok(OValue::String(s.to_string()))
    }
    fn visit_string<E>(self, s: String) -> Result<OValue, E> {
        Ok(OValue::String(s))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<OValue, A::Error> {
        let mut out = Vec::new();
        while let Some(v) = seq.next_element()? {
            out.push(v);
        }
        Ok(OValue::Array(out))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<OValue, A::Error> {
        let mut out = OMap::default();
        while let Some((k, v)) = map.next_entry::<String, OValue>()? {
            out.set(&k, v);
        }
        Ok(OValue::Object(out))
    }
}

impl<'de> Deserialize<'de> for OValue {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(V)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn array_indices_precede_other_column_names() {
        let raw = r#"{"b":0,"4294967295":1,"10":2,"01":3,"2":4,"4294967294":5,"+1":6,"0":7,"2":8}"#;
        let value: OValue = serde_json::from_str(raw).unwrap();
        assert_eq!(value.stringify(), r#"{"0":7,"2":8,"10":2,"4294967294":5,"b":0,"4294967295":1,"01":3,"+1":6}"#);
    }

    #[test]
    fn keys_keep_their_order_and_stringify_like_javascript() {
        let v: OValue = serde_json::from_str(r#"{"b":1,"a":[1,"x\ny",null,{"z":true,"y":1.5}],"b":2}"#).unwrap();
        assert_eq!(v.stringify(), r#"{"b":2,"a":[1,"x\ny",null,{"z":true,"y":1.5}]}"#);
        assert_eq!(OValue::Number(100.0f64.to_string().parse().unwrap()).js_text(), "100");
    }
}
