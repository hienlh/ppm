//! Reading names, whole-row reads and operator uses out of SQL for the catalog check (`assistant-sql-reach-names.ts`).
//! Everything here over-approximates: a word inside a string or a comment counts as a name too. A name read that names
//! nothing only costs a catalog row; a name missed would let a view through unseen.
use super::safety::WS;
use regex::Regex;
use std::{
    collections::{HashMap, HashSet},
    sync::OnceLock,
};

/// More distinct names than this and the query is not checked at all: it is asked about instead.
pub(crate) const MAX_NAME_CANDIDATES: usize = 4_000;

/// Postgres cuts a name to NAMEDATALEN - 1 bytes, at a character boundary, before looking it up.
const PG_NAME_BYTES: usize = 63;
/// How far a quoted name is read (UTF-16 units): past the longest name either server keeps, with room for doubled quotes.
const QUOTED_SCAN_CHARS: usize = 4 * 64 * 2;

fn word_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"[\p{L}\p{N}_$]+").unwrap())
}

pub(crate) fn clip_utf8(name: &str, max_bytes: usize) -> String {
    if name.len() <= max_bytes {
        return name.to_owned();
    }
    let mut out = String::new();
    for ch in name.chars() {
        if out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
    }
    out
}

fn ascii_lower(s: &str) -> String {
    s.to_ascii_lowercase()
}

/// What each `quote` character could be quoting, read from every one of them rather than in pairs. A doubled quote inside
/// stands for one. Read in UTF-16 units, as the pinned scan is.
fn quoted_names(sql: &[u16], quote: u16) -> Vec<String> {
    let mut found = Vec::new();
    for i in 0..sql.len() {
        if sql[i] != quote {
            continue;
        }
        let mut name: Vec<u16> = Vec::new();
        let mut j = i + 1;
        while j < sql.len() && j <= i + QUOTED_SCAN_CHARS {
            if sql[j] != quote {
                name.push(sql[j]);
                j += 1;
                continue;
            }
            if sql.get(j + 1) != Some(&quote) {
                break;
            }
            name.push(quote);
            j += 2;
        }
        if !name.is_empty() {
            found.push(String::from_utf16_lossy(&name));
        }
    }
    found
}

/// Every name `sql` could be referring to, for a lookup in the catalog: each word as written and folded to lower case the
/// way the server folds a bare name, and whatever each quote character could be quoting. Postgres names are cut to the
/// length Postgres keeps. `None` when there are more than [`MAX_NAME_CANDIDATES`]. In first-seen order.
pub(crate) fn name_candidates(sql: &str, postgres: bool) -> Option<Vec<String>> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut names: Vec<String> = Vec::new();
    let mut add = |name: &str| {
        let kept = if postgres { clip_utf8(name, PG_NAME_BYTES) } else { name.to_owned() };
        if !kept.is_empty() && seen.insert(kept.clone()) {
            names.push(kept);
        }
    };
    for m in word_re().find_iter(sql) {
        let word = m.as_str();
        add(word);
        add(&ascii_lower(word));
        if !postgres {
            add(&word.to_lowercase());
        }
    }
    let units: Vec<u16> = sql.encode_utf16().collect();
    let quotes: &[u16] = if postgres { &[b'"' as u16] } else { &[b'`' as u16, b'"' as u16] };
    for quote in quotes {
        for name in quoted_names(&units, *quote) {
            add(&name);
        }
    }
    (names.len() <= MAX_NAME_CANDIDATES).then_some(names)
}

/// Whether `name` occurs in any of `texts` as a whole word, ignoring case: the over-approximation of "this text may name
/// it". Doubled quotes are read as one, as inside a quoted name. (`(?<![\w$])name(?![\w$])` with flags `iu`.)
pub(crate) fn mentions_name(texts: &[&str], name: &str) -> bool {
    let Ok(re) = Regex::new(&format!("(?i){}", regex::escape(name))) else { return false };
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
    let found = |text: &str| {
        let mut at = 0;
        while at <= text.len() {
            let Some(m) = re.find_at(text, at) else { return false };
            let before_ok = !text[..m.start()].chars().next_back().is_some_and(word);
            let after_ok = !text[m.end()..].chars().next().is_some_and(word);
            if before_ok && after_ok {
                return true;
            }
            at = m.start() + text[m.start()..].chars().next().map_or(1, char::len_utf8);
        }
        false
    };
    texts.iter().any(|text| found(text) || found(&text.replace("\"\"", "\"")))
}

fn token_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(&r#"""|''|::|[\p{L}_][\p{L}\p{N}_$]*|\p{N}[\p{L}\p{N}_.]*|[+\-*/<>=~!@#%^&|`?]+|[^@@WS@@]"#.replace("@@WS@@", WS)).unwrap())
}

/// The tokens of Postgres `code` from `sql_code`: a blanked string (`''`) or quoted name (`""`), `::`, a word (lower case,
/// as the server folds it), a number, a run of operator characters, or one punctuation character.
pub(crate) fn code_tokens(code: &str) -> Vec<String> {
    token_re().find_iter(code).map(|m| ascii_lower(m.as_str())).collect()
}

const NOT_AN_ALIAS: &str = "where join inner left right full cross natural on using group order limit offset fetch for window union intersect
except having tablesample returning select values into lateral with as";
const ENDS_FROM: &str = "where group having order limit offset fetch for window union intersect except returning select values";

fn in_words(list: &str, word: &str) -> bool {
    list.split_whitespace().any(|w| w == word)
}

/// `/^[\p{L}_"]/u`
fn starts_name(tok: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#"^[\p{L}_"]"#).unwrap()).is_match(tok)
}

fn tok(t: &[String], i: isize) -> &str {
    if i < 0 {
        ""
    } else {
        t.get(i as usize).map_or("", String::as_str)
    }
}
fn has(t: &[String], i: isize) -> bool {
    i >= 0 && (i as usize) < t.len()
}

#[derive(Default, Debug, PartialEq)]
pub(crate) struct RowUse {
    /// Every column of every relation the query reaches may be read: `*`, `t.*`, `TABLE t`, NATURAL JOIN, a quoted name read whole.
    pub all: bool,
    /// Relations (by name) a row of which the query reads whole, or whose columns it renames (`FROM t AS x(a, b)`).
    pub whole: HashSet<String>,
}

/// The word before the parenthesis that the `)` at `close` closes.
fn closes_after(t: &[String], close: usize) -> String {
    let mut depth = 0i32;
    let mut i = close as isize;
    while i >= 0 {
        match t[i as usize].as_str() {
            ")" => depth += 1,
            "(" => {
                depth -= 1;
                if depth == 0 {
                    return tok(t, i - 1).to_owned();
                }
            }
            _ => {}
        }
        i -= 1;
    }
    String::new()
}

/// Where `code` (one statement from `sql_code`) may read columns it never names: `*` and `t.*`, a `TABLE` command, a
/// NATURAL JOIN, a relation whose columns an alias list renames, and a whole-row reference. `relations` are the names
/// whose whole-row reads matter. Over-approximates.
pub(crate) fn row_use(code: &str, relations: &HashSet<String>) -> RowUse {
    let t = code_tokens(code);
    let mut used = RowUse::default();
    let mut declared: HashSet<usize> = HashSet::new();
    let mut aliases: HashMap<String, String> = HashMap::new();
    let mut opener: Vec<String> = Vec::new();
    let mut in_from: Vec<bool> = vec![false];
    let mut expect = false;
    let mut quoted_relation = false;
    let mut i = 0usize;
    while i < t.len() {
        let token = t[i].as_str();
        let depth = opener.len();
        if token == "table" || token == "natural" {
            used.all = true;
        }
        if token == "*" && ["select", "distinct", "all", ",", ".", ")"].contains(&tok(&t, i as isize - 1)) {
            // `count(*) * 2` is not a star; `DISTINCT ON (a) *` is.
            if tok(&t, i as isize - 1) != ")" || closes_after(&t, i - 1) == "on" {
                used.all = true;
            }
        }
        if token == "(" || token == "[" {
            opener.push(tok(&t, i as isize - 1).to_owned());
            in_from.push(false);
            i += 1;
            continue;
        }
        if token == ")" || token == "]" {
            opener.pop();
            in_from.pop();
            if in_from.is_empty() {
                in_from.push(false);
            }
            expect = false;
            i += 1;
            continue;
        }
        if token == "from" || token == "join" {
            in_from[depth] = true;
            expect = true;
            i += 1;
            continue;
        }
        if in_words(ENDS_FROM, token) {
            in_from[depth] = false;
            expect = false;
            i += 1;
            continue;
        }
        if token == "on" || token == "using" {
            expect = false;
            i += 1;
            continue;
        }
        if token == "," && in_from.get(depth).copied().unwrap_or(false) {
            expect = true;
            i += 1;
            continue;
        }
        if !expect || token == "only" || token == "lateral" {
            i += 1;
            continue;
        }
        if !starts_name(token) {
            expect = false;
            i += 1;
            continue;
        }
        // A relation, possibly schema-qualified: the last part names it.
        let mut at = i;
        while tok(&t, at as isize + 1) == "." && has(&t, at as isize + 2) && starts_name(&t[at + 2]) {
            declared.insert(at);
            at += 2;
        }
        declared.insert(at);
        let relation = t[at].clone();
        let watched = relation == "\"\"" || relations.contains(&relation);
        if relation == "\"\"" {
            quoted_relation = true;
        }
        let mut next = at + 1;
        if tok(&t, next as isize) == "as" {
            next += 1;
        }
        let alias = tok(&t, next as isize);
        if has(&t, next as isize) && starts_name(alias) && !in_words(NOT_AN_ALIAS, alias) {
            declared.insert(next);
            if watched {
                aliases.insert(alias.to_owned(), relation.clone());
            }
            if alias == "\"\"" {
                quoted_relation = watched || quoted_relation;
            }
            if tok(&t, next as isize + 1) == "(" && watched {
                if relation == "\"\"" {
                    used.all = true;
                } else {
                    used.whole.insert(relation.clone());
                }
            }
            i = next;
        } else {
            i = at;
        }
        expect = false;
        i += 1;
    }
    for i in 0..t.len() {
        let token = t[i].as_str();
        if declared.contains(&i) || tok(&t, i as isize + 1) == "." || tok(&t, i as isize + 1) == "(" || [".", "::", "as"].contains(&tok(&t, i as isize - 1)) {
            continue;
        }
        if token == "\"\"" {
            if quoted_relation {
                used.all = true;
            }
            continue;
        }
        let relation = if relations.contains(token) { Some(token.to_owned()) } else { aliases.get(token).cloned() };
        match relation {
            Some(r) if r == "\"\"" => used.all = true,
            Some(r) => {
                used.whole.insert(r);
            }
            None => {}
        }
    }
    used
}

/// One place a statement may resolve an operator by name, and whether an untyped literal may stand on each side.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OperatorUse {
    /// The operator characters as written, or the operator a keyword stands for.
    pub symbol: String,
    /// Written as operator characters, a run of which may hold several operators.
    pub written: bool,
    pub left_literal: bool,
    pub right_literal: bool,
}

/// Operators Postgres looks up by name for a keyword rather than a symbol in the text.
fn keyword_operators(word: &str) -> Option<&'static [&'static str]> {
    Some(match word {
        "in" => &["=", "<>"],
        "between" => &["<", "<=", ">", ">="],
        "like" => &["~~", "!~~"],
        "ilike" => &["~~*", "!~~*"],
        "similar" => &["~", "!~"],
        "distinct" | "nullif" | "case" | "using" | "natural" => &["="],
        _ => return None,
    })
}

/// Words before a parenthesis that only groups, so what it closes may be a bare literal: `x = ('a')`.
const GROUPING_AFTER: &str = "select where and or not on when then else in by having distinct is like ilike similar to between case from using as values return";

/// Whether the operand ending at token `i` may be an untyped literal: a string, NULL, or a parenthesis that is not a call.
fn literal_ends_at(t: &[String], i: isize) -> bool {
    let token = tok(t, i);
    if token == "''" || token == "null" {
        return true;
    }
    if token != ")" {
        return false;
    }
    let before = closes_after(t, i as usize);
    !starts_name(&before) || in_words(GROUPING_AFTER, &before)
}

/// Whether the operand starting at token `i` may be an untyped literal (or a list or array of them).
fn literal_starts_at(t: &[String], i: isize) -> bool {
    let token = tok(t, i);
    if ["''", "null", "(", "any", "some", "all"].contains(&token) {
        return true;
    }
    ["e", "b", "x", "n", "u"].contains(&token) && ["''", "&"].contains(&tok(t, i + 1))
}

/// The operator uses the keyword at token `i` stands for, with where its operands are.
fn keyword_uses(t: &[String], i: usize, any_literal: bool) -> Vec<OperatorUse> {
    let word = t[i].as_str();
    let Some(symbols) = keyword_operators(word) else { return vec![] };
    let i = i as isize;
    let before = if tok(t, i - 1) == "not" { i - 2 } else { i - 1 };
    let (mut left, mut right) = (any_literal, any_literal);
    if ["in", "between", "like", "ilike", "similar"].contains(&word) {
        left = literal_ends_at(t, before);
        let after = if tok(t, i + 1) == "symmetric" || tok(t, i + 1) == "to" { i + 2 } else { i + 1 };
        right = if word == "in" || word == "between" { true } else { literal_starts_at(t, after) };
    } else if word == "distinct" {
        // `IS [NOT] DISTINCT FROM`; a SELECT's DISTINCT sorts with the type's operator class instead.
        if tok(t, before) != "is" {
            return vec![];
        }
        left = literal_ends_at(t, before - 1);
        right = literal_starts_at(t, i + 2);
    } else if word == "using" || word == "natural" {
        left = false;
        right = false;
    }
    symbols.iter().map(|s| OperatorUse { symbol: (*s).to_owned(), written: false, left_literal: left, right_literal: right }).collect()
}

fn operator_run(token: &str) -> bool {
    !token.is_empty() && token.chars().all(|c| "+-*/<>=~!@#%^&|`?".contains(c))
}

/// Every place Postgres `code` (one statement from `sql_code`) may resolve an operator by name.
pub(crate) fn operator_uses(code: &str) -> Vec<OperatorUse> {
    let t = code_tokens(code);
    let any_literal = t.iter().any(|x| x == "''" || x == "null");
    let mut uses = Vec::new();
    for i in 0..t.len() {
        uses.extend(keyword_uses(&t, i, any_literal));
        if !operator_run(&t[i]) {
            continue;
        }
        uses.push(OperatorUse { symbol: t[i].clone(), written: true, left_literal: literal_ends_at(&t, i as isize - 1), right_literal: literal_starts_at(&t, i as isize + 1) });
    }
    uses
}

/// Whether `use_` may name the operator `name`. A run of operator characters may hold several (`=-` is `=` then `-`), so
/// any operator inside it counts, and `!=` is `<>`.
pub(crate) fn uses_operator(use_: &OperatorUse, name: &str) -> bool {
    if !use_.written {
        return use_.symbol == name;
    }
    use_.symbol.contains(name) || (name == "<>" && use_.symbol.contains("!="))
}

/// `value` as a hex-encoded JSON array, which reaches the server intact whatever it treats as an escape.
pub(crate) fn hex_json(value: &[String]) -> String {
    let json = serde_json::to_string(value).expect("strings serialise");
    json.bytes().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(words: &[&str]) -> HashSet<String> {
        words.iter().map(|w| (*w).to_owned()).collect()
    }

    #[test]
    fn candidates_hold_each_word_as_written_folded_and_quoted_and_postgres_cuts_long_names() {
        assert_eq!(name_candidates(r#"SELECT * FROM "Pub"."Books""#, true).unwrap(), ["SELECT", "select", "FROM", "from", "Pub", "pub", "Books", "books", "."].map(String::from));
        // The closing quote of one name opens the next "name" (here the dot, there the rest of the text).
        assert_eq!(name_candidates("select `Ab` from T", false).unwrap(), ["select", "Ab", "ab", "from", "T", "t", " from T"].map(String::from));
        let long = "é".repeat(40);
        assert_eq!(name_candidates(&long, true).unwrap()[0].len(), 62);
        let many: String = (0..4_001).map(|i| format!("w{i} ")).collect();
        assert!(name_candidates(&many, true).is_none());
    }

    #[test]
    fn a_quote_inside_a_string_does_not_hide_a_name() {
        let names = name_candidates(r#"select 'a"b' , "view_x" from t"#, true).unwrap();
        assert!(names.contains(&"view_x".to_string()) && names.contains(&"b' , ".to_string()));
    }

    #[test]
    fn whole_words_only_and_doubled_quotes_read_as_one() {
        assert!(mentions_name(&["select * from Foo"], "foo"));
        assert!(!mentions_name(&["select * from foobar"], "foo"));
        assert!(!mentions_name(&["select * from foo_bar, a$foo"], "foo"));
        assert!(mentions_name(&["select \"a\"\"b\" from t"], "a\"b"));
        assert!(mentions_name(&["x a-a y"], "a-a"));
        assert!(!mentions_name(&["x-aa-a y"], "a-a"));
    }

    #[test]
    fn tokens_fold_words_and_split_operators() {
        assert_eq!(code_tokens(r#"SELECT x::Int, '' <> "" FROM t1.c"#), ["select", "x", "::", "int", ",", "''", "<>", "\"\"", "from", "t1", ".", "c"].map(String::from));
    }

    #[test]
    fn rows_are_read_whole_by_star_whole_row_reference_alias_list_and_natural_join() {
        let r = set(&["t", "u"]);
        assert!(row_use("select * from t", &r).all);
        assert!(row_use("select t.* from t", &r).all);
        assert!(row_use("table t", &r).all);
        assert!(row_use("select a from t natural join u", &r).all);
        assert!(!row_use("select count(*) * 2 from t", &r).all);
        assert!(row_use("select count(*) from t", &r).whole.is_empty());
        assert_eq!(row_use("select t from t", &r).whole, set(&["t"]));
        assert_eq!(row_use("select to_json(x) from t x", &r).whole, set(&["t"]));
        assert_eq!(row_use("select a from t as x(a, b)", &r).whole, set(&["t"]));
        assert!(row_use(r#"select "" from "" "#, &r).all);
        assert!(row_use("select a from t where a in (select distinct on (a) * from u)", &r).all);
    }

    #[test]
    fn operators_are_found_where_the_text_may_resolve_them_by_name() {
        let uses = operator_uses("select * from t where a = '' and b like '' and c in (1, 2)");
        let names: Vec<&str> = uses.iter().map(|u| u.symbol.as_str()).collect();
        assert_eq!(names, ["*", "=", "~~", "!~~", "=", "<>"]);
        let eq = &uses[1];
        assert!(eq.written && !eq.left_literal && eq.right_literal);
        assert!(uses_operator(&OperatorUse { symbol: "=-".into(), written: true, left_literal: false, right_literal: false }, "-"));
        assert!(uses_operator(&OperatorUse { symbol: "!=".into(), written: true, left_literal: false, right_literal: false }, "<>"));
        assert!(!uses_operator(&uses[2], "="));
        assert!(operator_uses("select distinct a from t").is_empty());
        assert_eq!(operator_uses("select a is not distinct from b").len(), 1);
    }

    #[test]
    fn names_travel_as_hex_encoded_json() {
        assert_eq!(hex_json(&["a\"b".to_string(), "é".to_string()]), "5b22615c2262222c22c3a9225d");
    }
}
