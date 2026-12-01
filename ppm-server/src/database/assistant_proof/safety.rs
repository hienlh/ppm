//! Whether a query the PPM Assistant wants to run is *proven* to only read (`assistant-sql-safety.ts`), as far as its text
//! shows. Running on a read-only transaction is not proof on its own: a read-only transaction still lets a function
//! terminate a backend, reload the config, take an advisory lock, write through `dblink_exec`, sleep for an hour or set a
//! variable, and a PRAGMA can set what it names.
//!
//! Proven means: `is_read_only_query` holds, every PRAGMA only reads, there is no locking clause, and every function called
//! is on the list below, called by its own name or through `pg_catalog`. Anything else is not proven and the caller asks
//! the user. What the text names can still call something it does not show (a view, a policy, a user function that shadows
//! a listed name), so on Postgres and MySQL a text that passes here is proven only once `reach` has asked the catalog.
//!
//! Known difference: for a bare call named like a property every JS object has (`constructor(`, `toString(`, …) the pinned
//! `SYNTAX_AFTER[name]?.includes` throws; here such a name is just an unlisted function and is not proven. The Assistant's
//! table-open proof only ever feeds this `SELECT * FROM "schema"."table"`, which holds no call.
use super::super::{
    readonly::is_read_only_query,
    sqlsplit::{js_ws, split_sql_statements, sql_code, Dialect, LexOptions},
};
use regex::Regex;
use std::{collections::HashSet, sync::OnceLock};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Safety {
    Proven,
    Unproven(String),
}
impl Safety {
    pub(crate) fn is_proven(&self) -> bool {
        matches!(self, Self::Proven)
    }
    fn no(reason: impl Into<String>) -> Self {
        Self::Unproven(reason.into())
    }
}

/// JavaScript's `\s` as a character class body.
pub(super) const WS: &str = r"\t\n\x0b\x0c\r \x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}\x{feff}";

/// A pattern with `@` standing for one JS whitespace class body.
pub(super) fn pattern(text: &str) -> String {
    text.replace('@', WS)
}

/// Names the check lets a query call.
const SAFE_FUNCTIONS: &str = "
count sum avg min max total string_agg array_agg group_concat bool_and bool_or every stddev stddev_pop stddev_samp
variance var_pop var_samp json_agg jsonb_agg json_object_agg jsonb_object_agg json_arrayagg json_objectagg
percentile_cont percentile_disc mode bit_and bit_or bit_xor grouping
row_number rank dense_rank percent_rank cume_dist ntile lag lead first_value last_value nth_value
lower upper lcase ucase length char_length character_length octet_length bit_length substr substring mid trim ltrim
rtrim btrim replace concat concat_ws left right lpad rpad position strpos instr locate reverse repeat split_part overlay normalize
initcap format regexp_replace regexp_matches regexp_match regexp_like regexp_substr regexp_instr regexp_count ascii
chr char md5 translate starts_with to_hex hex unhex printf unicode field find_in_set soundex space string_to_array
array_to_string array_length cardinality unnest array_position quote_ident quote_literal
json_extract json_unquote json_object json_array json_build_object json_build_array jsonb_build_object
jsonb_build_array to_json to_jsonb row_to_json json_typeof jsonb_typeof json_array_length jsonb_array_length
json_extract_path jsonb_extract_path json_extract_path_text jsonb_extract_path_text json_each jsonb_each json_each_text
jsonb_each_text json_array_elements jsonb_array_elements json_array_elements_text jsonb_array_elements_text
json_object_keys jsonb_object_keys jsonb_pretty json_valid json_length json_keys json_contains json_type
now date time datetime julianday strftime unixepoch date_trunc date_part extract age to_char to_date to_timestamp
to_number make_date make_time make_timestamp make_interval date_add date_sub datediff timestampdiff timestampadd
date_format str_to_date year month day dayofmonth dayofweek dayofyear hour minute second week weekday quarter last_day
from_unixtime unix_timestamp curdate curtime utc_timestamp utc_date clock_timestamp statement_timestamp
transaction_timestamp current_timestamp current_date current_time localtime localtimestamp timezone convert_tz
isfinite justify_days justify_hours justify_interval generate_series overlaps
abs ceil ceiling floor round trunc truncate mod power pow sqrt cbrt exp ln log log10 log2 sign pi degrees radians sin
cos tan asin acos atan atan2 cot greatest least div random width_bucket
coalesce nullif ifnull nvl if iif cast convert try_cast typeof pg_typeof encode decode to_base64 from_base64
version current_database current_schema current_schemas database schema current_user session_user user
pg_size_pretty pg_total_relation_size pg_relation_size pg_table_size pg_indexes_size pg_database_size
";

fn safe_functions() -> &'static HashSet<&'static str> {
    static S: OnceLock<HashSet<&'static str>> = OnceLock::new();
    S.get_or_init(|| SAFE_FUNCTIONS.split_whitespace().collect())
}

/// Words that may stand bare before a parenthesis without calling anything, per dialect: only those the dialect's grammar
/// never reads as a function name.
fn never_a_function(dialect: Dialect) -> &'static HashSet<&'static str> {
    static POSTGRES: OnceLock<HashSet<&'static str>> = OnceLock::new();
    static MYSQL: OnceLock<HashSet<&'static str>> = OnceLock::new();
    static SQLITE: OnceLock<HashSet<&'static str>> = OnceLock::new();
    match dialect {
        Dialect::Postgres => POSTGRES.get_or_init(|| {
            "select from where in exists as values on and or not when then else case between distinct all any some using lateral
union intersect except having limit offset with row array group order window table fetch analyze
varchar char character nchar numeric decimal dec float real timestamp time bit interval"
                .split_whitespace()
                .collect()
        }),
        Dialect::Mysql => MYSQL.get_or_init(|| {
            "select from where in exists as values on and or not when then else case between distinct all using union having limit
with group order table fetch analyze like regexp rlike xor match binary join is partition by range
varchar char character varying numeric decimal dec float real interval"
                .split_whitespace()
                .collect()
        }),
        Dialect::Sqlite => SQLITE.get_or_init(|| {
            "select from where in exists as values join on and or not when then else case is between like ilike similar escape
distinct all any some using lateral union intersect except having limit offset with recursive materialized row array
over filter within by group order partition window rows range groups explain analyze table first next fetch cube
rollup sets xor regexp rlike match against binary
varchar char character varying nchar nvarchar numeric decimal dec float real timestamp timestamptz time timetz bit
varbit interval"
                .split_whitespace()
                .collect()
        }),
    }
}

/// Syntax words that sit before a parenthesis without calling anything, but only straight after the token listed.
fn syntax_after(name: &str) -> &'static [&'static str] {
    match name {
        "over" | "filter" | "against" => &[")"],
        "first" | "next" => &["fetch"],
        "sets" => &["grouping"],
        "varying" => &["character", "bit"],
        "materialized" => &["as", "not"],
        "by" => &["order", "group", "partition"],
        _ => &[],
    }
}

fn word_at_end() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"[A-Za-z_][A-Za-z0-9_$]*$").unwrap())
}

/// The token before position `at` of `code`: `::`, a single punctuation character, or the last word (lower case); empty
/// at the start of the statement.
fn previous_token(code: &str, at: usize) -> String {
    let before = code[..at].trim_end_matches(js_ws);
    if before.is_empty() {
        return String::new();
    }
    if before.ends_with("::") {
        return "::".into();
    }
    match word_at_end().find(before) {
        Some(word) => word.as_str().to_ascii_lowercase(),
        None => before.chars().last().map(String::from).unwrap_or_default(),
    }
}

/// Whether a bare name before `(` after `previous` can be a function call at all.
fn is_call_position(previous: &str) -> bool {
    !previous.is_empty() && previous != "::" && previous != "as"
}

const READ_PRAGMAS: &str = "
table_info table_xinfo table_list index_list index_info index_xinfo foreign_key_list database_list collation_list
function_list module_list pragma_list compile_options user_version application_id schema_version data_version
page_count page_size freelist_count encoding journal_mode foreign_keys integrity_check quick_check
";
/// Read-only PRAGMAs whose argument names what to read rather than a value to set.
const PRAGMAS_WITH_ARGUMENT: &str = "table_info table_xinfo table_list index_list index_info index_xinfo foreign_key_list integrity_check quick_check";

fn pragma_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(&pattern(r"^[@]*(?i-u:PRAGMA)[@]+(?:[A-Za-z0-9_]+[@]*\.[@]*)?([A-Za-z0-9_]+)[@]*((?s:.*))$")).unwrap())
}
fn locking_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(&pattern(r"(?-u:\b)(?i-u:FOR)[@]+(?:(?i-u:NO)[@]+(?i-u:KEY)[@]+)?(?:(?i-u:UPDATE)|(?i-u:SHARE)|(?i-u:KEY)[@]+(?i-u:SHARE))(?-u:\b)|(?-u:\b)(?i-u:LOCK)[@]+(?i-u:IN)[@]+(?i-u:SHARE)[@]+(?i-u:MODE)(?-u:\b)")).unwrap()
    })
}
/// `U&"…"`: a Postgres name spelled in Unicode escapes.
fn unicode_escaped_name_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(&pattern(r#"(?-u:\b)(?i-u:U)&[@]*"""#)).unwrap())
}
/// A name (optionally qualified) or a blanked quoted name or string, then an opening parenthesis.
fn call_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(&pattern(r#"((?:[A-Za-z_][A-Za-z0-9_$]*[@]*\.[@]*)*)([A-Za-z_][A-Za-z0-9_$]*)[@]*\(|(""|'')[@]*\("#)).unwrap())
}

fn readings(dialect: Dialect) -> Vec<LexOptions> {
    if dialect == Dialect::Mysql {
        vec![LexOptions { backslash_escapes: Some(true) }, LexOptions { backslash_escapes: Some(false) }]
    } else {
        vec![LexOptions::default()]
    }
}

fn pragma_safety(name: &str, rest: &str) -> Safety {
    let pragma = name.to_ascii_lowercase();
    if !READ_PRAGMAS.split_whitespace().any(|p| p == pragma) {
        return Safety::no(format!("PRAGMA {pragma} is not one PPM knows to only read"));
    }
    // `rest.replace(/;\s*$/, "").trim()`
    let trimmed_end = rest.trim_end_matches(js_ws);
    let argument = crate::database::js_trim(trimmed_end.strip_suffix(';').unwrap_or(rest));
    if argument.contains('=') {
        return Safety::no(format!("PRAGMA {pragma} = … sets a value"));
    }
    if !argument.is_empty() && !PRAGMAS_WITH_ARGUMENT.split_whitespace().any(|p| p == pragma) {
        return Safety::no(format!("PRAGMA {pragma}(…) sets a value"));
    }
    Safety::Proven
}

/// Whether the statement `code` (strings, quoted names and comments blanked by `sql_code`) is proven to only read. Each
/// function on the safe list it calls by a bare name is added to `called`.
pub(super) fn statement_safety(code: &str, dialect: Dialect, mut called: Option<&mut HashSet<String>>) -> Safety {
    if let Some(m) = pragma_re().captures(code) {
        return pragma_safety(&m[1], m.get(2).map_or("", |g| g.as_str()));
    }
    if locking_re().is_match(code) {
        return Safety::no("it takes row locks (FOR UPDATE / FOR SHARE)");
    }
    // MySQL's `SELECT @v := …` sets a variable on a pooled session that later queries share.
    if code.contains(":=") {
        return Safety::no("it assigns a variable (:=)");
    }
    if unicode_escaped_name_re().is_match(code) {
        return Safety::no("it names something in Unicode escapes (U&\"…\")");
    }
    for m in call_re().captures_iter(code) {
        if m.get(3).is_some() {
            return Safety::no("it calls a function named in quotes");
        }
        let qualifier: String = m.get(1).map_or("", |g| g.as_str()).chars().filter(|c| !js_ws(*c)).collect::<String>().to_lowercase();
        let name = m[2].to_lowercase();
        let start = m.get(0).unwrap().start();
        // `"other_schema".lower(…)`: the quoted qualifier was blanked, the dot before the name is left.
        if qualifier.is_empty() && code[..start].trim_end_matches(js_ws).ends_with('.') {
            return Safety::no(format!("it calls {name}() in a schema named in quotes"));
        }
        if qualifier.is_empty() {
            let previous = previous_token(code, start);
            if never_a_function(dialect).contains(name.as_str()) || !is_call_position(&previous) || syntax_after(&name).contains(&previous.as_str()) {
                continue;
            }
        }
        if !qualifier.is_empty() && qualifier != "pg_catalog." {
            return Safety::no(format!("it calls {qualifier}{name}(), a function outside the known-safe list"));
        }
        if !safe_functions().contains(name.as_str()) {
            return Safety::no(format!("it calls {name}(), which is not on PPM's list of functions known to only read"));
        }
        // Only a bare name is looked up on the search path, where something else could answer to it.
        if qualifier.is_empty() {
            if let Some(called) = called.as_deref_mut() {
                called.insert(name);
            }
        }
    }
    Safety::Proven
}

/// Whether `sql` is proven to only read on a `dialect` database, as far as its text shows; when not, why. Each listed
/// function the text calls by a bare name is added to `called`, for the catalog check.
pub(crate) fn assistant_sql_safety(sql: &str, dialect: Dialect, mut called: Option<&mut HashSet<String>>) -> Safety {
    if !is_read_only_query(sql, dialect) {
        return Safety::no("it is not a plain read (SELECT, WITH, SHOW, EXPLAIN, VALUES)");
    }
    for opts in readings(dialect) {
        for statement in split_sql_statements(sql, dialect, opts) {
            let verdict = statement_safety(&sql_code(&statement, dialect, opts), dialect, called.as_deref_mut());
            if !verdict.is_proven() {
                return verdict;
            }
        }
    }
    Safety::Proven
}

/// A quoted name in Postgres's own deparsed SQL that is all lower case means the same as the bare name: `pg_get_viewdef`
/// quotes keywords (`"left"(…)`, `"substring"(…)`) whatever they name. Not when the quote touches another one: `"low""er"`
/// is the name `low"er`. (`(?<!")"([a-z_][a-z0-9_$]*)"(?!")`)
fn unquote_lower_case_names(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '"' && (i == 0 || chars[i - 1] != '"') {
            let mut j = i + 1;
            if j < chars.len() && (chars[j].is_ascii_lowercase() || chars[j] == '_') {
                j += 1;
                while j < chars.len() && (chars[j].is_ascii_lowercase() || chars[j].is_ascii_digit() || chars[j] == '_' || chars[j] == '$') {
                    j += 1;
                }
                if j < chars.len() && chars[j] == '"' && chars.get(j + 1) != Some(&'"') {
                    out.extend(&chars[i + 1..j]);
                    i = j + 1;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// The same check over SQL that Postgres deparsed from its catalog (a view's definition, a policy's condition, a generated
/// column's or a domain's expression) rather than SQL a person wrote.
pub(crate) fn deparsed_postgres_safety(text: &str, called: Option<&mut HashSet<String>>) -> Safety {
    let code = sql_code(&unquote_lower_case_names(text), Dialect::Postgres, LexOptions::default());
    let trimmed = code.trim_end_matches(js_ws);
    // `code.replace(/;\s*$/, "")`
    let without = match trimmed.strip_suffix(';') {
        Some(head) => head,
        None => code.as_str(),
    };
    statement_safety(without, Dialect::Postgres, called)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn safe(sql: &str, d: Dialect) -> Safety {
        assistant_sql_safety(sql, d, None)
    }
    fn reason(s: Safety) -> String {
        match s {
            Safety::Unproven(r) => r,
            Safety::Proven => "proven".into(),
        }
    }

    #[test]
    fn plain_reads_and_listed_functions_are_proven() {
        let mut called = HashSet::new();
        assert!(assistant_sql_safety("SELECT lower(name), count(*) FROM t GROUP BY 1", Dialect::Postgres, Some(&mut called)).is_proven());
        assert!(assistant_sql_safety("select pg_catalog.lower(x) from t", Dialect::Postgres, Some(&mut called)).is_proven());
        assert_eq!(called.iter().cloned().collect::<std::collections::BTreeSet<_>>(), ["count".to_string(), "lower".to_string()].into());
        assert!(safe(r#"SELECT * FROM "public"."books""#, Dialect::Postgres).is_proven());
    }

    #[test]
    fn what_the_text_cannot_prove_says_why() {
        let p = Dialect::Postgres;
        assert_eq!(reason(safe("select pg_terminate_backend(1)", p)), "it calls pg_terminate_backend(), which is not on PPM's list of functions known to only read");
        assert_eq!(reason(safe("select other.lower(x) from t", p)), "it calls other.lower(), a function outside the known-safe list");
        assert_eq!(reason(safe("select \"s\".lower(x) from t", p)), "it calls lower() in a schema named in quotes");
        assert_eq!(reason(safe("select \"f\"(x) from t", p)), "it calls a function named in quotes");
        assert_eq!(reason(safe("select * from t for key share", p)), "it takes row locks (FOR UPDATE / FOR SHARE)");
        assert_eq!(reason(safe("select @v := 1", Dialect::Mysql)), "it assigns a variable (:=)");
        assert_eq!(reason(safe("select * from U&\"d\\0061t\"", p)), "it names something in Unicode escapes (U&\"…\")");
        assert_eq!(reason(safe("delete from t", p)), "it is not a plain read (SELECT, WITH, SHOW, EXPLAIN, VALUES)");
    }

    #[test]
    fn pragmas_prove_only_when_they_read() {
        let s = Dialect::Sqlite;
        assert!(safe("PRAGMA table_info(t)", s).is_proven());
        assert!(safe("pragma main.user_version", s).is_proven());
        assert_eq!(reason(safe("PRAGMA journal_mode = wal", s)), "PRAGMA journal_mode = … sets a value");
        assert_eq!(reason(safe("PRAGMA user_version(5)", s)), "PRAGMA user_version(…) sets a value");
        assert_eq!(reason(safe("PRAGMA writable_schema", s)), "PRAGMA writable_schema is not one PPM knows to only read");
    }

    #[test]
    fn syntax_words_before_a_parenthesis_are_not_calls_but_the_same_word_elsewhere_is() {
        let p = Dialect::Postgres;
        assert!(safe("select count(*) filter (where x) over (partition by y) from t", p).is_proven());
        assert!(safe("select x::timestamptz(3), cast(y as varchar(10)) from t", p).is_proven());
        assert_eq!(reason(safe("select first(x) from t", p)), "it calls first(), which is not on PPM's list of functions known to only read");
        assert_eq!(reason(safe("select cube(x) from t", p)), "it calls cube(), which is not on PPM's list of functions known to only read");
    }

    #[test]
    fn mysql_is_read_both_ways() {
        let m = Dialect::Mysql;
        assert_eq!(reason(safe("select 'x\\' , sleep(5) -- '", m)), "it calls sleep(), which is not on PPM's list of functions known to only read");
    }

    #[test]
    fn deparsed_text_reads_a_lower_case_quoted_name_as_the_bare_one() {
        assert!(deparsed_postgres_safety("SELECT \"left\"(name, 3) FROM t;", None).is_proven());
        assert_eq!(reason(deparsed_postgres_safety("SELECT \"Left\"(name, 3)", None)), "it calls a function named in quotes");
        assert_eq!(unquote_lower_case_names(r#"x "low""er" "ok" "a""#), r#"x "low""er" ok a"#);
        assert_eq!(reason(deparsed_postgres_safety("SELECT public.helper(x)", None)), "it calls public.helper(), a function outside the known-safe list");
    }
}
