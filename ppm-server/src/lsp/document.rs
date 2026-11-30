use serde_json::{json, Map, Value};
use std::collections::HashMap;

/// Versions belong to the browser buffer. A full snapshot is authoritative after a gap.
pub struct Document {
    pub file_uri: String,
    pub model_uri: String,
    pub version: i64,
}
pub enum Change {
    Resync,
    Notify(Value),
    Empty,
}
impl Document {
    pub fn change(&mut self, msg: &Value) -> Change {
        let version = msg["version"].as_i64().unwrap_or(0);
        let changes = if let Some(text) = msg["text"].as_str() {
            json!([{"text":text}])
        } else if self.version.checked_add(1) != Some(version) {
            return Change::Resync;
        } else {
            msg["changes"].clone()
        };
        if changes.as_array().is_none_or(Vec::is_empty) {
            return Change::Empty;
        }
        self.version = version;
        Change::Notify(
            json!({"textDocument":{"uri":self.file_uri,"version":version},"contentChanges":changes}),
        )
    }
}

/// LSP resolve requests must receive the original opaque data, including any nested URI.
pub fn rewrite(value: Value, uris: &HashMap<&str, &str>) -> Value {
    match value {
        Value::Array(values) => {
            Value::Array(values.into_iter().map(|v| rewrite(v, uris)).collect())
        }
        Value::Object(values) => Value::Object(
            values
                .into_iter()
                .map(|(key, v)| {
                    let result = match key.as_str() {
                        "data" => v,
                        "uri" | "targetUri" => v
                            .as_str()
                            .and_then(|u| uris.get(u))
                            .map(|u| json!(u))
                            .unwrap_or(v),
                        "changes" if v.is_object() => Value::Object(
                            v.as_object()
                                .unwrap()
                                .iter()
                                .map(|(uri, edits)| {
                                    (
                                        uris.get(uri.as_str()).copied().unwrap_or(uri).to_owned(),
                                        rewrite(edits.clone(), uris),
                                    )
                                })
                                .collect::<Map<_, _>>(),
                        ),
                        _ => rewrite(v, uris),
                    };
                    (key, result)
                })
                .collect(),
        ),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gap_drops_incremental_change_until_full_document() {
        let mut doc = Document {
            file_uri: "file:///a".into(),
            model_uri: "inmemory://model/1".into(),
            version: 1,
        };
        assert!(matches!(
            doc.change(&json!({"version":3,"changes":[{"text":"x"}]})),
            Change::Resync
        ));
        assert_eq!(doc.version, 1);
        let Change::Notify(params) = doc.change(&json!({"version":4,"text":"hello"})) else {
            panic!()
        };
        assert_eq!(
            params,
            json!({"textDocument":{"uri":"file:///a","version":4},"contentChanges":[{"text":"hello"}]})
        );
    }
    #[test]
    fn locations_and_workspace_edits_round_trip_while_resolve_data_is_opaque() {
        let file = "file:///project/a";
        let model = "inmemory://model/1";
        let original = json!({"items":[{"targetUri":file,"data":{"uri":file}}],"changes":{(file):[{"uri":file}]}});
        let translated = rewrite(original.clone(), &HashMap::from([(file, model)]));
        assert_eq!(
            translated,
            json!({"items":[{"targetUri":model,"data":{"uri":file}}],"changes":{(model):[{"uri":model}]}})
        );
        assert_eq!(
            rewrite(translated, &HashMap::from([(model, file)])),
            original
        );
    }
}
