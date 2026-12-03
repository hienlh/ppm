//! Which rows an approved UPDATE or DELETE is about to change, as a SELECT of the same table under
//! the same WHERE (`assistant-sql-write-target.ts`, pin `b22b8718`).
//!
//! Only the plain shape is accepted, and anything else answers "not identifiable" rather than a guess:
//!   UPDATE <table> [[AS] <alias>] SET … [WHERE …]
//!   DELETE FROM <table> [[AS] <alias>] [WHERE …]
//! with `<table>` a name of up to three parts. Read on its code only (`sql_code_in_place`) and, on
//! MySQL, both ways a backslash may read.
use crate::database::sqlsplit::{split_sql_statements, sql_code_in_place, Dialect, LexOptions};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WriteTarget {
    Ok { kind: &'static str, select_sql: String },
    NotIdentifiable(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Word,
    Quoted,
    Other,
}

struct Token {
    value: String,
    kind: TokenKind,
    start: usize,
    end: usize,
    depth: usize,
}

const NEVER: &[&str] = &[
    "WITH", "RETURNING", "OUTPUT", "LIMIT", "OFFSET", "FETCH", "TOP", "TABLESAMPLE", "INSERT", "MERGE", "UPSERT",
    "INTO", "CALL", "EXEC", "EXECUTE", "DO", "LOCK", "FOR",
];

const NOT_AN_ALIAS: &[&str] = &[
    "SET", "WHERE", "AS", "FROM", "USING", "JOIN", "INNER", "LEFT", "RIGHT", "FULL", "CROSS", "NATURAL",
    "STRAIGHT_JOIN", "ON", "PARTITION", "INDEXED", "NOT", "USE", "FORCE", "IGNORE", "ONLY", "ORDER", "LIMIT", "OR",
    "LOW_PRIORITY", "QUICK",
];

fn is_word_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || (c as u32 >= 0x80 && !c.is_whitespace())
}

fn is_word_cont(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$' || (c as u32 >= 0x80 && !c.is_whitespace())
}

fn tokenize(code: &str) -> Option<Vec<Token>> {
    let mut out = Vec::new();
    let mut depth: isize = 0;
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let ch = code[i..].chars().next()?;
        if ch.is_whitespace() {
            i += ch.len_utf8();
            continue;
        }
        if ch == '\u{0001}' || ch == '\u{0002}' {
            let start = i;
            let b = ch as u8;
            while i < bytes.len() && bytes[i] == b {
                i += 1;
            }
            out.push(Token {
                value: code[start..i].to_owned(),
                kind: if ch == '\u{0002}' { TokenKind::Quoted } else { TokenKind::Other },
                start,
                end: i,
                depth: depth as usize,
            });
            continue;
        }
        if is_word_start(ch) {
            let start = i;
            i += ch.len_utf8();
            while i < bytes.len() {
                let next = code[i..].chars().next()?;
                if is_word_cont(next) {
                    i += next.len_utf8();
                } else {
                    break;
                }
            }
            out.push(Token {
                value: code[start..i].to_uppercase(),
                kind: TokenKind::Word,
                start,
                end: i,
                depth: depth as usize,
            });
            continue;
        }
        let start = i;
        i += ch.len_utf8();
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
        }
        if depth < 0 {
            return None;
        }
        out.push(Token {
            value: ch.to_string(),
            kind: TokenKind::Other,
            start,
            end: i,
            depth: if ch == '(' { (depth - 1) as usize } else { depth as usize },
        });
    }
    (depth == 0).then_some(out)
}

fn is_ident(tok: &Token) -> bool {
    tok.kind == TokenKind::Quoted || (tok.kind == TokenKind::Word && !NOT_AN_ALIAS.contains(&tok.value.as_str()))
}

/// A name of up to three parts from `at`: the index past it, or `None`.
fn table_name(t: &[Token], at: usize) -> Option<usize> {
    let mut i = at;
    for part in 0..3 {
        let tok = t.get(i)?;
        if tok.depth != 0 || !is_ident(tok) {
            return None;
        }
        i += 1;
        if t.get(i).map(|x| x.value.as_str()) != Some(".") || part == 2 {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// The target and its optional alias from `at`: the index past them, or `None`.
fn table_with_alias(t: &[Token], at: usize) -> Option<usize> {
    let mut i = table_name(t, at)?;
    let Some(next) = t.get(i) else { return Some(i) };
    if next.kind == TokenKind::Word && next.value == "AS" {
        let alias = t.get(i + 1)?;
        if !is_ident(alias) {
            return None;
        }
        return Some(i + 2);
    }
    if is_ident(next) {
        i += 1;
    }
    Some(i)
}

fn not_id(why: impl Into<String>) -> WriteTarget {
    WriteTarget::NotIdentifiable(why.into())
}

fn read_target(statement: &str, dialect: Dialect, opts: LexOptions) -> WriteTarget {
    let masked = sql_code_in_place(statement, dialect, opts);
    let Some(t) = tokenize(&masked).filter(|v| !v.is_empty()) else {
        return not_id("PPM could not read the statement's shape");
    };
    let first = &t[0];
    let kind = if first.kind == TokenKind::Word && first.value == "UPDATE" {
        "update"
    } else if first.kind == TokenKind::Word && first.value == "DELETE" {
        "delete"
    } else {
        return not_id("it is not an UPDATE or DELETE");
    };
    for tok in &t[1..] {
        if tok.kind != TokenKind::Word {
            continue;
        }
        if NEVER.contains(&tok.value.as_str()) || tok.value == "UPDATE" || tok.value == "DELETE" {
            return not_id(format!("it uses {}, which a plain SELECT of the same WHERE might not match", tok.value));
        }
    }
    if t.iter().any(|tok| tok.value == ";") {
        return not_id("it is more than one statement");
    }

    let mut at = 1;
    if kind == "delete" {
        if t.get(1).map(|x| x.value.as_str()) != Some("FROM") {
            return not_id("it is not the plain DELETE FROM <table> form");
        }
        at = 2;
    }
    let Some(after_target) = table_with_alias(&t, at) else {
        return not_id("its target is not one plainly named table");
    };
    let mut where_at: Option<usize> = None;
    if kind == "update" {
        let Some(set_tok) = t.get(after_target).filter(|x| x.kind == TokenKind::Word && x.value == "SET") else {
            return not_id("its target is not one plainly named table");
        };
        let _ = set_tok;
        for (i, tok) in t.iter().enumerate().skip(after_target + 1) {
            if tok.depth != 0 || tok.kind != TokenKind::Word {
                continue;
            }
            if tok.value == "WHERE" {
                where_at = Some(i);
                break;
            }
            if matches!(tok.value.as_str(), "FROM" | "JOIN" | "ORDER") {
                return not_id(format!(
                    "it uses {} after SET, so it may change rows a plain SELECT would not name",
                    tok.value
                ));
            }
        }
    } else if after_target < t.len() {
        if t[after_target].value != "WHERE" {
            return not_id("its target is not one plainly named table");
        }
        where_at = Some(after_target);
    }

    if let Some(w) = where_at {
        for (i, tok) in t.iter().enumerate().skip(w + 1) {
            if tok.depth == 0
                && tok.kind == TokenKind::Word
                && (tok.value == "ORDER" || (tok.value == "CURRENT" && t.get(i + 1).map(|x| x.value.as_str()) == Some("OF")))
            {
                return not_id(format!(
                    "its WHERE ends in {}",
                    if tok.value == "ORDER" { "ORDER BY" } else { "CURRENT OF" }
                ));
            }
        }
        if w + 1 >= t.len() {
            return not_id("its WHERE is empty");
        }
    }

    let target = &statement[t[at].start..t[after_target - 1].end];
    let where_clause = match where_at {
        Some(w) => format!(" WHERE {}", &statement[t[w + 1].start..t[t.len() - 1].end]),
        None => String::new(),
    };
    WriteTarget::Ok { kind, select_sql: format!("SELECT * FROM {target}{where_clause}") }
}

/// The SELECT naming the rows `sql` would change, when `sql` is one UPDATE or DELETE of the plain shape.
pub(crate) fn write_target_select(sql: &str, dialect: Dialect) -> WriteTarget {
    let statements = split_sql_statements(sql, dialect, LexOptions::default());
    if statements.len() != 1 {
        return not_id("it is not exactly one statement");
    }
    let statement = &statements[0];
    if dialect != Dialect::Mysql {
        return read_target(statement, dialect, LexOptions::default());
    }
    let escaping = read_target(statement, dialect, LexOptions { backslash_escapes: Some(true) });
    let plain = read_target(statement, dialect, LexOptions { backslash_escapes: Some(false) });
    match (&escaping, &plain) {
        (WriteTarget::Ok { select_sql: a, .. }, WriteTarget::Ok { select_sql: b, .. }) => {
            if a == b {
                escaping
            } else {
                not_id("it reads differently depending on the server's backslash setting")
            }
        }
        (WriteTarget::Ok { .. }, WriteTarget::NotIdentifiable(_)) => plain,
        _ => escaping,
    }
}

/// Whether the statement is a single UPDATE or DELETE at all, read on its code.
pub(crate) fn is_update_or_delete(sql: &str, dialect: Dialect) -> bool {
    let statements = split_sql_statements(sql, dialect, LexOptions::default());
    if statements.len() != 1 {
        return false;
    }
    let code = sql_code_in_place(&statements[0], dialect, LexOptions::default());
    let first: String = code
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .to_ascii_uppercase();
    first == "UPDATE" || first == "DELETE"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_updates_and_deletes_produce_exact_selects() {
        assert_eq!(
            write_target_select("UPDATE items SET price = 5 WHERE id = 1", Dialect::Sqlite),
            WriteTarget::Ok { kind: "update", select_sql: "SELECT * FROM items WHERE id = 1".into() }
        );
        assert_eq!(
            write_target_select("UPDATE public.\"my items\" AS i SET a = 'café — ok' WHERE i.id = 2", Dialect::Postgres),
            WriteTarget::Ok { kind: "update", select_sql: "SELECT * FROM public.\"my items\" AS i WHERE i.id = 2".into() }
        );
        assert_eq!(
            write_target_select("/* lead — note */ DELETE FROM items", Dialect::Sqlite),
            WriteTarget::Ok { kind: "delete", select_sql: "SELECT * FROM items".into() }
        );
        assert_eq!(
            write_target_select("DELETE FROM db.items i WHERE i.name = 'a'", Dialect::Mysql),
            WriteTarget::Ok { kind: "delete", select_sql: "SELECT * FROM db.items i WHERE i.name = 'a'".into() }
        );
        assert!(is_update_or_delete("-- c\nUPDATE items SET x=1", Dialect::Sqlite));
        assert!(is_update_or_delete("DELETE FROM items WHERE id=1", Dialect::Sqlite));
        assert!(!is_update_or_delete("INSERT INTO items VALUES (1)", Dialect::Sqlite));
        assert!(!is_update_or_delete("UPDATE a SET x=1; UPDATE b SET x=2", Dialect::Sqlite));
    }

    #[test]
    fn complex_forms_are_not_identifiable() {
        for (sql, d) in [
            ("WITH c AS (SELECT 1) UPDATE items SET x=1", Dialect::Postgres),
            ("UPDATE items SET x=1 RETURNING *", Dialect::Sqlite),
            ("UPDATE items SET x=1 LIMIT 5", Dialect::Mysql),
            ("UPDATE items SET x=1 FROM other WHERE items.id=other.id", Dialect::Postgres),
            ("UPDATE items JOIN other ON items.id=other.id SET x=1", Dialect::Mysql),
            ("DELETE FROM items USING other WHERE items.id=other.id", Dialect::Postgres),
            ("UPDATE ONLY items SET x=1", Dialect::Postgres),
            ("UPDATE OR REPLACE items SET x=1", Dialect::Sqlite),
            ("DELETE FROM items WHERE CURRENT OF cur", Dialect::Postgres),
            ("DELETE FROM items WHERE id > 1 ORDER BY id", Dialect::Mysql),
            ("UPDATE items SET x=1; DELETE FROM items", Dialect::Sqlite),
        ] {
            assert!(matches!(write_target_select(sql, d), WriteTarget::NotIdentifiable(_)), "expected refusal for: {sql}");
        }
    }
}
