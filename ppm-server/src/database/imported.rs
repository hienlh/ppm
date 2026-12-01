//! Import accepts any JSON value written by an older client. Keep its export separate
//! from the object projection used by the connection form and sidebar.
use super::{
    config::{self, Cfg, J},
    *,
};
use rusqlite::OptionalExtension;

pub(super) fn properties(raw: &J) -> Cfg {
    Cfg(match raw {
        J::Obj(fields) => fields.clone(),
        J::Arr(values) => values
            .iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v.clone()))
            .collect(),
        J::Str(text) => text
            .encode_utf16()
            .enumerate()
            .map(|(i, c)| (i.to_string(), J::Str(String::from_utf16_lossy(&[c]))))
            .collect(),
        _ => Vec::new(),
    })
}

pub(super) fn editable(raw: &J) -> Result<Value, Failure> {
    if matches!(raw, J::Null) {
        return Err(Failure(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "null is not an object (evaluating 'config.type')".into(),
        ));
    }
    let cfg = properties(raw);
    let mut v = if cfg.kind() == "sqlite" {
        json!({"type":"sqlite"})
    } else {
        config::editable(&cfg)
    };
    if cfg.kind() == "sqlite" {
        if let Some(path) = cfg.get("path") {
            v["path"] = path.to_value();
        }
    } else if cfg.get("type").is_none() {
        v.as_object_mut().unwrap().remove("type");
    }
    Ok(v)
}

pub(super) fn listing(v: &mut Value, raw: &J) {
    if matches!(raw, J::Null) {
        return;
    }
    let cfg = properties(raw);
    if cfg.kind() == "sqlite" {
        if let Some(path) = cfg.get("path") {
            v["server"] = path.to_value();
        } else {
            v.as_object_mut().unwrap().remove("server");
        }
        return;
    }
    let l = config::listing(&cfg);
    v["password_mode"] = json!(l.password_mode);
    v["allowed_databases"] = json!(l.allowed_databases);
    v["allowed_databases_regex"] = json!(l.allowed_regex);
    v["default_database"] = json!(l.default_database);
    v["single_database"] = json!(l.single_database);
    v["server"] = json!(l.server);
    v["user"] = json!(l.user);
}

pub(super) fn file_config(s: &Server, db: &Connection, id: i64) -> Result<Option<J>, Failure> {
    let sealed: Option<String> = db
        .query_row(
            "SELECT config FROM saved_sqlite_imports WHERE connection_id=?",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    sealed
        .map(|cipher| servers::raw(&servers::key(s)?, &cipher))
        .transpose()
}

pub(super) fn file_listing(s: &Server, db: &Connection, mut v: Value) -> Result<Value, Failure> {
    if let Some(raw) = file_config(s, db, v["id"].as_i64().unwrap())? {
        v["server"] = Value::Null;
        listing(&mut v, &raw);
    }
    Ok(v)
}
