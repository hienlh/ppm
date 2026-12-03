//! The statement splitter and code reader of the pinned `shared/split-sql-statements.ts`, ported piece for piece: the
//! same lexer (nested comments in PostgreSQL, `#` / `DELIMITER` / executable comments in MySQL, dollar quotes), the same
//! pieces. Offsets are bytes here and UTF-16 units there; every boundary falls on an ASCII character, so the answers
//! agree. Line numbers count `\n`.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Dialect {
    Postgres,
    Mysql,
    Sqlite,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct LexOptions {
    pub backslash_escapes: Option<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Code,
    Literal,
    Comment,
    End,
    Directive,
}

#[derive(Clone, Copy)]
struct Piece {
    kind: Kind,
    start: usize,
    end: usize,
}

/// JavaScript's `\s` / `trim()` whitespace.
pub(crate) fn js_ws(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}
pub(crate) fn js_trim(s: &str) -> &str {
    s.trim_matches(js_ws)
}
fn lead_ws(s: &str) -> usize {
    s.len() - s.trim_start_matches(js_ws).len()
}

fn ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80
}

/// `$tag$` at the start of `s`: `$`, an identifier not starting with a digit, `$` — or `$$`. Returns its length.
fn dollar_tag(s: &[u8]) -> Option<usize> {
    if s.first() != Some(&b'$') {
        return None;
    }
    let mut j = 1;
    if let Some(&b) = s.get(j) {
        if b.is_ascii_alphabetic() || b == b'_' || b >= 0x80 {
            j += 1;
            while let Some(&b) = s.get(j) {
                if b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80 {
                    j += 1;
                } else {
                    break;
                }
            }
        }
    }
    (s.get(j) == Some(&b'$')).then_some(j + 1)
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from > hay.len() {
        return None;
    }
    hay[from..].windows(needle.len()).position(|w| w == needle).map(|p| p + from)
}

fn end_of_quoted(s: &[u8], start: usize, closer: u8, backslash: bool) -> usize {
    let mut j = start + 1;
    while j < s.len() {
        let c = s[j];
        if backslash && c == b'\\' {
            j += 2;
            continue;
        }
        if c == closer {
            if closer != b']' && s.get(j + 1) == Some(&closer) {
                j += 2;
                continue;
            }
            return j + 1;
        }
        j += 1;
    }
    s.len()
}

fn end_of_block_comment(s: &[u8], start: usize, nested: bool) -> usize {
    let mut depth = 0;
    let mut j = start;
    while j < s.len() {
        if s[j] == b'/' && s.get(j + 1) == Some(&b'*') {
            depth += 1;
            j += 2;
            if !nested && depth > 1 {
                depth = 1;
            }
        } else if s[j] == b'*' && s.get(j + 1) == Some(&b'/') {
            depth -= 1;
            j += 2;
            if depth == 0 {
                return j;
            }
        } else {
            j += 1;
        }
    }
    s.len()
}

fn line_end(s: &[u8], from: usize) -> usize {
    s[from.min(s.len())..].iter().position(|&b| b == b'\n').map_or(s.len(), |p| p + from)
}

fn mysql_dash_comment(s: &[u8], i: usize) -> bool {
    s.get(i + 2).map_or(true, |&b| b <= b' ')
}

/// `delimiter[ \t]+(\S+)` over one line: the new terminator.
fn delimiter_line(line: &str) -> Option<&str> {
    let b = line.as_bytes();
    if b.len() < 9 || !b[..9].eq_ignore_ascii_case(b"delimiter") {
        return None;
    }
    let mut j = 9;
    while j < b.len() && (b[j] == b' ' || b[j] == b'\t') {
        j += 1;
    }
    if j == 9 {
        return None;
    }
    let rest = &line[j..];
    let len = rest.find(js_ws).unwrap_or(rest.len());
    (len > 0).then(|| &rest[..len])
}

/// Every byte of `sql` lands in exactly one piece, in order.
fn lex(sql: &str, dialect: Dialect, opts: LexOptions) -> Vec<Piece> {
    let s = sql.as_bytes();
    let pg = dialect == Dialect::Postgres;
    let my = dialect == Dialect::Mysql;
    let backslash = opts.backslash_escapes.unwrap_or(my);
    let mut delimiter: Vec<u8> = b";".to_vec();
    let mut out = Vec::new();
    let mut i = 0;
    let mut code_start: Option<usize> = None;
    let mut has_code = false;
    let mut line_start = true;
    macro_rules! flush {
        () => {
            if let Some(cs) = code_start.take() {
                out.push(Piece { kind: Kind::Code, start: cs, end: i });
            }
        };
    }
    while i < s.len() {
        let c = s[i];
        if my && line_start && !has_code && (c == b'd' || c == b'D') {
            let eol = line_end(s, i);
            if let Some(d) = delimiter_line(&sql[i..eol]) {
                if !d.contains('\\') {
                    flush!();
                    out.push(Piece { kind: Kind::Directive, start: i, end: eol });
                    delimiter = d.as_bytes().to_vec();
                    i = eol;
                    continue;
                }
            }
        }
        if s[i..].starts_with(&delimiter) {
            flush!();
            out.push(Piece { kind: Kind::End, start: i, end: i + delimiter.len() });
            i += delimiter.len();
            has_code = false;
            line_start = false;
            continue;
        }
        let prev = if i > 0 { s[i - 1] } else { 0 };
        let mut end: Option<usize> = None;
        let mut kind = Kind::Literal;
        if c == b'-' && s.get(i + 1) == Some(&b'-') && (!my || mysql_dash_comment(s, i)) {
            end = Some(line_end(s, i));
            kind = Kind::Comment;
        } else if my && c == b'#' {
            end = Some(line_end(s, i));
            kind = Kind::Comment;
        } else if c == b'/' && s.get(i + 1) == Some(&b'*') {
            end = Some(end_of_block_comment(s, i, pg));
            kind = if my && (s.get(i + 2) == Some(&b'!') || (s.get(i + 2) == Some(&b'M') && s.get(i + 3) == Some(&b'!'))) {
                Kind::Code
            } else {
                Kind::Comment
            };
        } else if c == b'\'' {
            let before = if i >= 2 { s[i - 2] } else { 0 };
            let escape_string = pg && (prev == b'E' || prev == b'e') && !(i >= 2 && ident_byte(before));
            end = Some(end_of_quoted(s, i, b'\'', escape_string || (!pg && backslash)));
        } else if c == b'"' {
            end = Some(end_of_quoted(s, i, b'"', my && backslash));
        } else if !pg && c == b'`' {
            end = Some(end_of_quoted(s, i, b'`', false));
        } else if dialect == Dialect::Sqlite && c == b'[' {
            end = Some(end_of_quoted(s, i, b']', false));
        } else if pg && c == b'$' && !(i > 0 && ident_byte(prev)) {
            if let Some(n) = dollar_tag(&s[i..]) {
                let tag = &s[i..i + n];
                end = Some(find(s, tag, i + n).map_or(s.len(), |close| close + n));
            }
        }
        if let Some(end) = end {
            flush!();
            out.push(Piece { kind, start: i, end });
            if kind != Kind::Comment {
                has_code = true;
            }
            line_start = false;
            i = end;
            continue;
        }
        if code_start.is_none() {
            code_start = Some(i);
        }
        if c == b'\n' {
            line_start = true;
        } else if c != b' ' && c != b'\t' && c != b'\r' {
            line_start = false;
            has_code = true;
        }
        i += 1;
    }
    flush!();
    out
}

fn has_code_in(sql: &str, p: &Piece) -> bool {
    p.kind == Kind::Literal || (p.kind == Kind::Code && !js_trim(&sql[p.start..p.end]).is_empty())
}

/// Non-empty statements, trimmed, without their terminator.
pub(crate) fn split_sql_statements(script: &str, dialect: Dialect, opts: LexOptions) -> Vec<String> {
    let mut statements = Vec::new();
    let mut from = 0;
    let mut has_code = false;
    let mut push = |to: usize, has_code: &mut bool, from: usize| {
        let text = js_trim(&script[from..to.max(from)]);
        if *has_code && !text.is_empty() {
            statements.push(text.to_string());
        }
        *has_code = false;
    };
    for p in lex(script, dialect, opts) {
        if p.kind == Kind::End || p.kind == Kind::Directive {
            push(p.start, &mut has_code, from);
            from = p.end;
        } else if has_code_in(script, &p) {
            has_code = true;
        }
    }
    push(script.len(), &mut has_code, from);
    statements
}

/// One statement's code, comments removed and every string or quoted name replaced by an empty one.
pub(crate) fn sql_code(statement: &str, dialect: Dialect, opts: LexOptions) -> String {
    let mut out = String::new();
    for p in lex(statement, dialect, opts) {
        let text = &statement[p.start..p.end];
        match p.kind {
            Kind::Code => out.push_str(text),
            Kind::Literal => out.push_str(if matches!(text.as_bytes()[0], b'"' | b'`' | b'[') { " \"\" " } else { " '' " }),
            Kind::Comment | Kind::Directive => out.push(' '),
            Kind::End => out.push(';'),
        }
    }
    out
}

/// One statement's code at its own byte positions: every byte of a comment becomes a blank, every byte of a string literal
/// `\u{0001}` and of a quoted name `\u{0002}`, and the rest is kept, so a token found in the result sits at the exact same
/// UTF-8 byte offset in `statement` (`sqlCodeInPlace` of `split-sql-statements.ts`).
pub(crate) fn sql_code_in_place(statement: &str, dialect: Dialect, opts: LexOptions) -> String {
    let mut out = String::with_capacity(statement.len());
    for p in lex(statement, dialect, opts) {
        let text = &statement[p.start..p.end];
        match p.kind {
            Kind::Code | Kind::End => out.push_str(text),
            Kind::Literal => {
                let fill = if matches!(text.as_bytes()[0], b'"' | b'`' | b'[') { '\u{0002}' } else { '\u{0001}' };
                for _ in 0..text.len() {
                    out.push(fill);
                }
            }
            Kind::Comment | Kind::Directive => {
                for _ in 0..text.len() {
                    out.push(' ');
                }
            }
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Statement {
    pub sql: String,
    pub first_line: usize,
    pub start_line: usize,
    pub end_line: usize,
}

fn line_at(newlines: &[usize], offset: usize) -> usize {
    newlines.partition_point(|&n| n < offset) + 1
}

/// A script's statements as the server runs them, each with the lines it sits on.
pub(crate) fn split_sql_script(script: &str, dialect: Dialect, opts: LexOptions) -> Vec<Statement> {
    let newlines: Vec<usize> = script.bytes().enumerate().filter(|(_, b)| *b == b'\n').map(|(i, _)| i).collect();
    let mut statements = Vec::new();
    let mut from = 0;
    let mut code_start: Option<usize> = None;
    let mut push = |to: usize, terminator: Option<usize>, from: usize, code_start: &mut Option<usize>| {
        let raw = &script[from..to.max(from)];
        let sql = js_trim(raw);
        if let (Some(cs), false) = (*code_start, sql.is_empty()) {
            let first = from + lead_ws(raw);
            let last = terminator.unwrap_or(first + sql.len().saturating_sub(1));
            statements.push(Statement { sql: sql.to_string(), first_line: line_at(&newlines, first), start_line: line_at(&newlines, cs), end_line: line_at(&newlines, last) });
        }
        *code_start = None;
    };
    for p in lex(script, dialect, opts) {
        if p.kind == Kind::End || p.kind == Kind::Directive {
            push(p.start, (p.kind == Kind::End).then_some(p.start), from, &mut code_start);
            from = p.end;
        } else if code_start.is_none() && has_code_in(script, &p) {
            code_start = Some(p.start + lead_ws(&script[p.start..p.end]));
        }
    }
    push(script.len(), None, from, &mut code_start);
    statements
}

/// The script line an error points at, from the 1-based character `position` in the statement's text.
pub(crate) fn line_of_position(statement: &Statement, position: usize) -> usize {
    let breaks = statement.sql.chars().take(position.saturating_sub(1)).filter(|&c| c == '\n').count();
    statement.first_line + breaks
}

#[cfg(test)]
mod tests {
    use super::*;
    const PG: Dialect = Dialect::Postgres;
    const MY: Dialect = Dialect::Mysql;
    fn split(s: &str, d: Dialect) -> Vec<String> {
        split_sql_statements(s, d, LexOptions::default())
    }

    #[test]
    fn splits_on_semicolons_and_drops_comment_only_statements() {
        assert_eq!(split("select 1; -- c\n select 2;;/* x */", PG), vec!["select 1", "-- c\n select 2"]);
    }

    #[test]
    fn dollar_quotes_and_nested_comments_in_postgres() {
        assert_eq!(split("do $$ begin x; end $$; select /* a /* b */ ; */ 1", PG), vec!["do $$ begin x; end $$", "select /* a /* b */ ; */ 1"]);
    }

    #[test]
    fn escape_strings_only_after_a_token_boundary() {
        assert_eq!(split("select E'\\'; x'; select 2", PG).len(), 2);
        assert_eq!(split("select aE'\\'; select 2", PG).len(), 2);
    }

    #[test]
    fn mysql_delimiter_hash_and_executable_comments() {
        let s = "DELIMITER //\ncreate procedure p() begin select 1; end//\nDELIMITER ;\nselect 2 # x;\n; /*!50001 select 3 */";
        assert_eq!(split(s, MY), vec!["create procedure p() begin select 1; end", "select 2 # x;", "/*!50001 select 3 */"]);
        assert_eq!(split("select 1--1; select 2", MY).len(), 2);
        assert_eq!(split("select 1-- 1; select 2", MY).len(), 1);
    }

    #[test]
    fn sql_code_blanks_literals_and_comments() {
        assert_eq!(sql_code("select 'a;b', \"c\" -- x\n from t", PG, LexOptions::default()), "select  '' ,  \"\"   \n from t");
    }

    #[test]
    fn script_statements_carry_their_lines() {
        let st = split_sql_script("-- lead\nselect 1;\n\n  select\n 2", PG, LexOptions::default());
        assert_eq!(st.len(), 2);
        assert_eq!((st[0].first_line, st[0].start_line, st[0].end_line), (1, 2, 2));
        assert_eq!((st[1].first_line, st[1].start_line, st[1].end_line), (4, 4, 5));
        assert_eq!(line_of_position(&st[1], 10), 5);
    }

    /// The corpus is recorded from the pinned TypeScript (`splitSqlStatements`, `sqlCode`, `splitSqlScript`, `isReadOnlyQuery`).
    #[test]
    fn agrees_with_the_pinned_splitter_on_the_recorded_corpus() {
        let corpus: Vec<serde_json::Value> = serde_json::from_str(include_str!("sqlsplit_corpus.json")).unwrap();
        for case in &corpus {
            let sql = case["sql"].as_str().unwrap();
            let d = if case["dialect"] == "mysql" { MY } else { PG };
            for r in case["readings"].as_array().unwrap() {
                let opts = LexOptions { backslash_escapes: r["backslash"].as_bool() };
                let split: Vec<String> = r["split"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
                assert_eq!(split_sql_statements(sql, d, opts), split, "split {sql:?} {d:?} {opts:?}", opts = opts.backslash_escapes);
                assert_eq!(sql_code(sql, d, opts), r["code"].as_str().unwrap(), "code {sql:?} {d:?}");
                let script: Vec<(String, u64, u64, u64)> = r["script"].as_array().unwrap().iter().map(|v| (v["sql"].as_str().unwrap().to_string(), v["firstLine"].as_u64().unwrap(), v["startLine"].as_u64().unwrap(), v["endLine"].as_u64().unwrap())).collect();
                let mine: Vec<(String, u64, u64, u64)> = split_sql_script(sql, d, opts).into_iter().map(|s| (s.sql, s.first_line as u64, s.start_line as u64, s.end_line as u64)).collect();
                assert_eq!(mine, script, "script {sql:?} {d:?}");
            }
            assert_eq!(super::super::readonly::is_read_only_query(sql, d), case["readonly"].as_bool().unwrap(), "readonly {sql:?} {d:?}");
        }
    }
}
