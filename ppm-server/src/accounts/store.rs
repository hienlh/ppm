use crate::{api, schedules::secrets};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::path::Path;

pub(super) fn all(db: &Connection, provider: &str) -> Result<Vec<Value>, api::Failure> {
    let mut statement =
        db.prepare("SELECT metadata FROM managed_accounts WHERE provider=? ORDER BY rowid")?;
    let rows = statement.query_map([provider], |r| r.get::<_, String>(0))?;
    rows.map(|r| Ok(serde_json::from_str(&r?)?)).collect()
}

pub(super) fn account(
    db: &Connection,
    provider: &str,
    id: &str,
) -> Result<Option<Value>, api::Failure> {
    let raw: Option<String> = db
        .query_row(
            "SELECT metadata FROM managed_accounts WHERE provider=? AND id=?",
            [provider, id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw.map(|v| serde_json::from_str(&v)).transpose()?)
}

pub(super) fn save(
    db: &Connection,
    home: &Path,
    provider: &str,
    record: &Value,
    credentials: &Value,
) -> Result<(), api::Failure> {
    let sealed = secrets::encrypt(home, &credentials.to_string()).map_err(api::bad)?;
    db.execute("INSERT INTO managed_accounts(provider,id,metadata,credentials) VALUES(?,?,?,?) ON CONFLICT(provider,id) DO UPDATE SET metadata=excluded.metadata,credentials=excluded.credentials",
        params![provider,record["id"].as_str(),record.to_string(),sealed])?;
    Ok(())
}

pub(super) fn update(db: &Connection, provider: &str, record: &Value) -> Result<(), api::Failure> {
    db.execute(
        "UPDATE managed_accounts SET metadata=? WHERE provider=? AND id=?",
        params![record.to_string(), provider, record["id"].as_str()],
    )?;
    Ok(())
}

pub(super) fn tokens(
    db: &Connection,
    home: &Path,
    provider: &str,
    id: &str,
) -> Result<Option<Value>, api::Failure> {
    let raw: Option<String> = db
        .query_row(
            "SELECT credentials FROM managed_accounts WHERE provider=? AND id=?",
            [provider, id],
            |r| r.get(0),
        )
        .optional()?;
    raw.map(|cipher| {
        let plain = secrets::decrypt(home, &cipher).map_err(api::bad)?;
        Ok(serde_json::from_str(&plain)?)
    })
    .transpose()
}
