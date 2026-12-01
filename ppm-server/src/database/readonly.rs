//! `isReadOnlyQuery` of the pinned `readonly-check.ts`: every statement must be a plain read, judged on its code alone
//! (no strings, quoted names or comments). A MySQL statement is read both ways, with and without backslash escapes.
use super::sqlsplit::{split_sql_statements, sql_code, Dialect, LexOptions};
use regex::Regex;
use std::sync::OnceLock;

pub(crate) const READONLY_MESSAGE: &str = "Connection is readonly — only SELECT queries allowed. Change this in PPM web UI.";

fn read_start() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?i)^\(*\s*(SELECT|WITH|VALUES|TABLE|EXPLAIN|SHOW|PRAGMA|DESCRIBE|DESC)(?-u:\b)").unwrap())
}
fn show() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?i)^\(*\s*SHOW(?-u:\b)").unwrap())
}
fn write_keyword() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?i)(?-u:\b)(INSERT|UPDATE|DELETE|MERGE|DROP|CREATE|ALTER|TRUNCATE|INTO)(?-u:\b)").unwrap())
}

pub(crate) fn is_read_only_query(sql: &str, dialect: Dialect) -> bool {
    let readings: &[LexOptions] = if dialect == Dialect::Mysql {
        &[LexOptions { backslash_escapes: Some(true) }, LexOptions { backslash_escapes: Some(false) }]
    } else {
        &[LexOptions { backslash_escapes: None }]
    };
    readings.iter().all(|opts| {
        let statements: Vec<String> = split_sql_statements(sql, dialect, *opts)
            .iter()
            .map(|s| super::sqlsplit::js_trim(&sql_code(s, dialect, *opts)).to_string())
            .filter(|s| !s.is_empty())
            .collect();
        !statements.is_empty() && statements.iter().all(|code| show().is_match(code) || (read_start().is_match(code) && !write_keyword().is_match(code)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plain_reads_pass_and_writes_hide_nowhere() {
        assert!(is_read_only_query("select 1; show tables", Dialect::Mysql));
        assert!(!is_read_only_query("select 1; set x = 1", Dialect::Postgres));
        assert!(!is_read_only_query("with x as (delete from t returning *) select * from x", Dialect::Postgres));
        assert!(!is_read_only_query("select 'x\\' into outfile '/tmp/f' -- '", Dialect::Mysql));
        assert!(is_read_only_query("select 'insert' /* delete */", Dialect::Postgres));
        assert!(!is_read_only_query("   ", Dialect::Postgres));
        assert!(is_read_only_query("(select 1) union (select 2)", Dialect::Postgres));
    }
}
