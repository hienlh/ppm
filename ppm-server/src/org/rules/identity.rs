//! A provider's thread id is a delivery address, not a new rules owner.
use super::*;

/// Keep an existing layer's key: held hashes include it, as do cards and history.
/// New session layers use the oldest PPM id. Both aliases always select the same row.
pub(super) fn layer_id(db: &Connection, kind: &str, id: &str) -> Result<String, Failure> {
    if !matches!(kind, "self" | "reports") {
        return Ok(id.to_owned());
    }
    let ids = crate::basic::sessions::identity_ids(db, id)?;
    let mut stored = None;
    for alias in &ids {
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM org_rules WHERE scope_kind=?1 AND scope_id=?2)",
            params![kind, alias], |r| r.get(0),
        )?;
        if exists {
            if stored.is_some() {
                return Err(conflict("This chat has rules under more than one session id; reconcile the layers before changing them"));
            }
            stored = Some(alias.clone());
        }
    }
    Ok(stored.unwrap_or_else(|| ids[0].clone()))
}

pub(super) fn same_scope(db: &Connection, kind: &str, left: &str, right: &str) -> Result<bool, Failure> {
    Ok(layer_id(db, kind, left)? == layer_id(db, kind, right)?)
}
