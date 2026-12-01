//! The first grid request for a table opened by the Assistant is audited as the agent's read.
use std::{collections::VecDeque, sync::Mutex, time::{Duration, Instant}};

#[derive(Default)]
pub(crate) struct TableOpens(Mutex<VecDeque<Pending>>);

struct Pending {
    connection: i64,
    database: Option<String>,
    schema: Option<String>,
    table: String,
    expires: Instant,
}

impl TableOpens {
    // Called by the Assistant when its device-backed open_tab accepts a database target.
    #[allow(dead_code)]
    pub(crate) fn note(&self, connection: i64, database: Option<String>, schema: Option<String>, table: String) {
        let mut marks = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        marks.retain(|m| m.expires > now);
        if marks.len() >= 100 {
            marks.pop_front();
        }
        marks.push_back(Pending { connection, database, schema, table, expires: now + Duration::from_secs(60) });
    }

    pub(super) fn take(&self, connection: i64, database: Option<&str>, schema: Option<&str>, table: &str) -> bool {
        let mut marks = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        marks.retain(|m| m.expires > now);
        let index = marks.iter().position(|m| m.connection == connection && m.table == table
            && (m.schema.is_none() || m.schema.as_deref() == schema)
            && (m.database.is_none() || database.is_none() || m.database.as_deref() == database));
        index.and_then(|i| marks.remove(i)).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_matching_first_load_consumes_each_open() {
        let marks = TableOpens::default();
        marks.note(17, Some("sales".into()), Some("public".into()), "books".into());
        assert!(!marks.take(18, None, Some("public"), "books"));
        assert!(!marks.take(17, Some("demo"), Some("public"), "books"));
        assert!(!marks.take(17, None, Some("other"), "books"));
        assert!(marks.take(17, None, Some("public"), "books"));
        assert!(!marks.take(17, None, Some("public"), "books"));
        marks.note(17, None, None, "authors".into());
        assert!(marks.take(17, Some("sales"), Some("public"), "authors"));
    }
}
