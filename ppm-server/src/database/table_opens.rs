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
    // Called by the Assistant when its device-backed open_tab accepts a database target (`assistant::ui_env`).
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

    #[test]
    fn two_opens_of_one_table_are_two_audits_and_the_hundredth_open_keeps_the_oldest_out() {
        let marks = TableOpens::default();
        marks.note(1, None, None, "t".into());
        marks.note(1, None, None, "t".into());
        assert!(marks.take(1, None, None, "t"));
        assert!(marks.take(1, None, None, "t"));
        assert!(!marks.take(1, None, None, "t"));
        // At most 100 are kept: the 101st open pushes the oldest out.
        for n in 0..101 {
            marks.note(2, None, None, format!("t{n}"));
        }
        assert!(!marks.take(2, None, None, "t0"));
        assert!(marks.take(2, None, None, "t1"));
        assert!(marks.take(2, None, None, "t100"));
    }
}
