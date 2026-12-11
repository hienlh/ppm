//! Provider-guess lint (ppm/74), a test that scans `src/` and fails when code guesses which provider a chat runs on
//! without going through `basic::sessions::row_provider`.
//!
//! Why: a chat's provider lives in four places (`codex_sessions`, `antigravity_sessions`, `cursor_sessions`,
//! `other_chat_providers`). ppm/67 opened agy/cursor chats as Claude because one door read only `codex_sessions`;
//! `row_provider` is now the single place allowed to infer it. Every other door that asks "is this Codex?" with a
//! two-way answer (codex | claude) silently turns a third provider into Claude. ppm/70 removes the existing ones;
//! this lint stops new ones.
//!
//! What it catches (pattern id: what, why it is a guess):
//! - `sql-marker-exists`: `EXISTS(SELECT <col> FROM codex_sessions|antigravity_sessions|cursor_sessions|other_chat_providers …)`.
//!   An existence test on a provider table is "is it provider X", i.e. the guess itself. A plain `SELECT thread_id
//!   FROM codex_sessions` (Codex-only data) is not flagged.
//! - `sql-marker-in-subselect`: `id [NOT] IN (SELECT id FROM <marker table>)`, same reason, except when the subselect
//!   compares a provider's own id (`thread_id|acp_id|cli_id =`), which is alias resolution.
//! - `sql-marker-left-join-null-test`: `LEFT JOIN <marker table> x` plus `x.<col> IS [NOT] NULL` in the same SQL string.
//!   The join only exists to test membership.
//! - `sql-other-chat-providers-read`: any `FROM|JOIN other_chat_providers` that is not a `DELETE FROM`. That table has
//!   one column worth reading, the provider name, so a read is always a provider decision.
//! - `sql-claude-default`: `THEN|ELSE 'codex'|'claude'` or `coalesce(…, 'claude')` in SQL, the two-way answer in SQL form.
//! - `bool-to-provider`: `{ "codex" } else { "claude" }` (either order). A bool becoming a provider name has no room
//!   for a third.
//! - `claude-default-fallback`: a `_ => "claude"` match arm, "any provider I did not list is Claude", unless the
//!   block holding it (the match) names both antigravity and cursor: a match that lists every provider. A match
//!   listing codex and antigravity but not cursor still sends a Cursor chat to Claude, so it stays flagged. Not flagged:
//!   `.unwrap_or("claude")` on a request field, which is the default for a chat the caller did not give a provider
//!   (an input, not a guess about an existing chat); the SQL readers that would feed one are caught above.
//! - `provider-two-way-compare`: `== / != "codex"|"claude"` on a line that mentions `provider`/`prov`, or
//!   `== / != Some("codex"|"claude")` on any line (an `Option<&str>` equal to a provider name is a provider whatever
//!   it is called: `recipient != Some("claude")`), in a function that never names antigravity, cursor, mock,
//!   `row_provider` or `other_provider`.
//! - `provider-matches-two-way`: `matches!(…, "claude" | "codex")` (or `Some("claude" | "codex")`, or one of the two)
//!   on a line that mentions `provider`/`prov` or with an `Option` pattern, whose pattern names no other provider.
//!   No function-level exemption: the pattern itself is the whole list of providers it accepts.
//! - `provider-match-fallthrough`: `match <provider expr> { "codex"|"claude" … _ => … }` with no other provider arm.
//!
//! What it does not see (blind spots, on purpose or for lack of a parser):
//! - a lookup spelled another way: `SELECT thread_id FROM codex_sessions WHERE id=?` read for its `.is_some()`;
//! - an inner `JOIN codex_sessions c ON …` (not `LEFT`) used as a filter, "only Codex chats": it reads like Codex data;
//! - a provider passed as a bool through several functions;
//! - a `== "codex"` through a variable whose name has no `provider`/`prov` in it (`id == "codex"`);
//! - `provider-two-way-compare` exempts the whole function once it names antigravity, cursor or mock anywhere,
//!   so a function that handles a third provider in one branch and falls back to Claude in another passes.
//! The test code and the bodies of `row_provider` and `recorded_provider` (the tables it reads) are exempt.
//!
//! Allowing one site: `// provider-lint: allow(<reason>)` at the end of the line the site starts on, or alone on
//! the line just above it (for a site inside a multi-line SQL string). The reason must not be empty. Use it for a
//! deliberate two-way branch (accounts are Claude/Codex only, a manager chat must be Claude), so the baseline holds
//! only ppm/70's debt. The marker is read from the original source, since the lexer blanks comments.
//!
//! Baseline: `provider_lint_baseline.txt` (`file|pattern|function|count|reason`) lists today's sites. A site beyond
//! the baseline fails; a baseline entry that no longer matches also fails ("remove from baseline"), so the list only
//! shrinks. A function renamed shows as a STALE and a NEW entry with the same file, pattern and count; the message
//! says so. To regenerate a draft after a refactor: `PPM_PROVIDER_LINT_PRINT=1 cargo test -p ppm-server
//! provider_lint::tests::repo_scan -- --nocapture`. It keeps the reason of every key already listed and writes
//! "ppm/70" for a new one, so it blesses everything it prints: read the diff.

use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

const MARKERS: &str = "codex_sessions|antigravity_sessions|cursor_sessions|other_chat_providers";
/// The one function that may infer a provider from the tables.
/// `recorded_provider` reads the tables; `row_provider` is that answer as a name this build knows.
const SANCTIONED: (&str, &[&str]) = ("basic/sessions.rs", &["row_provider", "recorded_provider"]);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Hit {
    file: String,
    pattern: &'static str,
    func: String,
    line: usize,
}

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).unwrap())
}

/// `(raw, shape)`: the source with comments blanked, and the same with string and char contents blanked too, so
/// braces inside literals never count. Both keep every byte offset and newline.
fn lex(src: &str) -> (String, String) {
    let b = src.as_bytes();
    let n = b.len();
    let mut raw = b.to_vec();
    let mut shape = b.to_vec();
    let blank = |v: &mut Vec<u8>, a: usize, z: usize| {
        for byte in &mut v[a..z] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };
    let mut i = 0;
    while i < n {
        let ident_start = i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_');
        if b[i] == b'/' && i + 1 < n && b[i + 1] == b'/' {
            let s = i;
            while i < n && b[i] != b'\n' {
                i += 1;
            }
            blank(&mut raw, s, i);
            blank(&mut shape, s, i);
        } else if b[i] == b'/' && i + 1 < n && b[i + 1] == b'*' {
            let s = i;
            let mut depth = 0;
            while i < n {
                if b[i] == b'/' && i + 1 < n && b[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if b[i] == b'*' && i + 1 < n && b[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            blank(&mut raw, s, i);
            blank(&mut shape, s, i);
        } else if b[i] == b'"' {
            let s = i + 1;
            i += 1;
            while i < n && b[i] != b'"' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            let e = i.min(n);
            blank(&mut shape, s.min(e), e);
            i = e + 1;
        } else if ident_start && (b[i] == b'r' || (b[i] == b'b' && i + 1 < n && b[i + 1] == b'r')) {
            let mut j = if b[i] == b'b' { i + 2 } else { i + 1 };
            let mut hashes = 0;
            while j < n && b[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j < n && b[j] == b'"' {
                let s = j + 1;
                let mut k = s;
                loop {
                    if k >= n {
                        break;
                    }
                    if b[k] == b'"' && b[k + 1..].iter().take(hashes).filter(|c| **c == b'#').count() == hashes && k + hashes < n {
                        break;
                    }
                    k += 1;
                }
                blank(&mut shape, s, k.min(n));
                i = (k + 1 + hashes).min(n);
            } else {
                i += 1;
            }
        } else if b[i] == b'\'' {
            if i + 1 < n && b[i + 1] == b'\\' {
                let mut j = i + 3;
                while j < n && b[j] != b'\'' {
                    j += 1;
                }
                blank(&mut shape, i + 1, j.min(n));
                i = j + 1;
            } else if i + 1 < n {
                let l = match b[i + 1] {
                    0xF0..=0xFF => 4,
                    0xE0..=0xEF => 3,
                    0xC0..=0xDF => 2,
                    _ => 1,
                };
                if i + 1 + l < n && b[i + 1 + l] == b'\'' {
                    blank(&mut shape, i + 1, i + 1 + l);
                    i += 2 + l;
                } else {
                    i += 1;
                }
            } else {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    (String::from_utf8(raw).expect("raw stays utf-8"), String::from_utf8(shape).expect("shape stays utf-8"))
}

/// Index just past the `}` that closes the `{` at `open`.
fn close_brace(shape: &str, open: usize) -> usize {
    let b = shape.as_bytes();
    let mut depth = 0usize;
    for (k, c) in b.iter().enumerate().skip(open) {
        match c {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return k + 1;
                }
            }
            _ => {}
        }
    }
    b.len()
}

/// Start of the first `{` at paren/bracket depth 0 from `from`, unless a `;` (or the end) comes first.
fn next_open_brace(shape: &str, from: usize) -> Option<usize> {
    let mut depth = 0i32;
    for (k, c) in shape.as_bytes().iter().enumerate().skip(from) {
        match c {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            b'{' if depth <= 0 => return Some(k),
            b';' if depth <= 0 => return None,
            _ => {}
        }
    }
    None
}

/// Index just past the `)` that closes the `(` at `open`.
fn close_paren(shape: &str, open: usize) -> usize {
    let mut depth = 0usize;
    for (k, c) in shape.as_bytes().iter().enumerate().skip(open) {
        match c {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return k;
                }
            }
            _ => {}
        }
    }
    shape.len()
}

/// The first `,` between `from` and `to` outside any nested `()`, `[]` or `{}`.
fn top_level_comma(shape: &str, from: usize, to: usize) -> Option<usize> {
    let mut depth = 0i32;
    for (k, c) in shape.as_bytes()[..to].iter().enumerate().skip(from) {
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => return Some(k),
            _ => {}
        }
    }
    None
}

/// The innermost `{ … }` holding `off` (the whole file when none does).
fn enclosing_block(shape: &str, off: usize) -> (usize, usize) {
    let b = shape.as_bytes();
    let mut depth = 0usize;
    for k in (0..off).rev() {
        match b[k] {
            b'}' => depth += 1,
            b'{' if depth == 0 => return (k, close_brace(shape, k)),
            b'{' => depth -= 1,
            _ => {}
        }
    }
    (0, shape.len())
}

/// `// provider-lint: allow(<reason>)` with a reason, at the end of 1-based `line` or alone on the line above it.
fn allowed_by_marker(lines: &[&str], line: usize) -> bool {
    static MARK: OnceLock<Regex> = OnceLock::new();
    let mark = re(&MARK, r"//\s*provider-lint:\s*allow\(\s*[^)\s][^)]*\)");
    let here = lines.get(line - 1).is_some_and(|l| mark.is_match(l));
    let above = line >= 2 && lines.get(line - 2).is_some_and(|l| l.trim_start().starts_with("//") && mark.is_match(l));
    here || above
}

fn blank_range(v: &mut String, a: usize, z: usize) {
    let mut bytes = std::mem::take(v).into_bytes();
    for byte in &mut bytes[a..z] {
        if *byte != b'\n' {
            *byte = b' ';
        }
    }
    *v = String::from_utf8(bytes).expect("blanking keeps utf-8");
}

/// Blank test code (`#[cfg(test)]`, `#[test]`, `#[tokio::test]` items) and the sanctioned function's body.
fn strip_exempt(rel: &str, raw: &mut String, shape: &mut String) {
    static ATTR: OnceLock<Regex> = OnceLock::new();
    let attr = re(&ATTR, r"#\[\s*(?:cfg\s*\(\s*test\s*\)|test|tokio::test(?:\([^\]]*\))?)\s*\]");
    let mut pos = 0;
    while let Some(end) = attr.find_at(shape, pos).map(|m| m.end()) {
        let z = match next_open_brace(shape, end) {
            Some(open) => close_brace(shape, open),
            None => shape[end..].find(';').map_or(end, |p| p + end + 1),
        };
        blank_range(raw, end, z);
        blank_range(shape, end, z);
        pos = z.max(end);
    }
    if rel == SANCTIONED.0 {
        for f in functions(shape).into_iter().filter(|f| SANCTIONED.1.contains(&f.name.as_str())) {
            blank_range(raw, f.start, f.end);
            blank_range(shape, f.start, f.end);
        }
    }
}

struct Func {
    name: String,
    start: usize,
    end: usize,
}

fn functions(shape: &str) -> Vec<Func> {
    static FN: OnceLock<Regex> = OnceLock::new();
    let mut out = Vec::new();
    for c in re(&FN, r"\bfn\s+([A-Za-z_]\w*)").captures_iter(shape) {
        let whole = c.get(0).unwrap();
        if let Some(open) = next_open_brace(shape, whole.end()) {
            out.push(Func { name: c[1].to_string(), start: whole.start(), end: close_brace(shape, open) });
        }
    }
    out
}

fn line_of(src: &str, off: usize) -> usize {
    src.as_bytes()[..off].iter().filter(|c| **c == b'\n').count() + 1
}

fn line_text(src: &str, off: usize) -> &str {
    let s = src[..off].rfind('\n').map_or(0, |p| p + 1);
    let e = src[off..].find('\n').map_or(src.len(), |p| p + off);
    &src[s..e]
}

/// Every provider-guess site in one file's source. `rel` is its path under `src/`.
fn scan(rel: &str, src: &str) -> Vec<Hit> {
    let (mut raw, mut shape) = lex(src);
    strip_exempt(rel, &mut raw, &mut shape);
    let funcs = functions(&shape);
    let func_at = |off: usize| funcs.iter().filter(|f| f.start <= off && off < f.end).max_by_key(|f| f.start);
    let name_at = |off: usize| func_at(off).map_or("<top>".to_string(), |f| f.name.clone());
    let lines: Vec<&str> = src.lines().collect();
    let mut hits = Vec::new();
    let mut add = |pattern: &'static str, off: usize| {
        let line = line_of(src, off);
        if !allowed_by_marker(&lines, line) {
            hits.push(Hit { file: rel.to_string(), pattern, func: name_at(off), line });
        }
    };

    static EXISTS: OnceLock<Regex> = OnceLock::new();
    for m in re(&EXISTS, &format!(r"(?i)\bexists\s*\(\s*select\s+[\w\*\.]+\s+from\s+(?:{MARKERS})\b")).find_iter(&raw) {
        add("sql-marker-exists", m.start());
    }

    static IN_SUB: OnceLock<Regex> = OnceLock::new();
    for m in re(&IN_SUB, &format!(r"(?i)\bin\s*\(\s*select\s+\w+\s+from\s+(?:{MARKERS})\b")).find_iter(&raw) {
        static ALIAS: OnceLock<Regex> = OnceLock::new();
        let tail: &str = raw[m.end()..].split([')', '"']).next().unwrap_or("");
        if !re(&ALIAS, r"(?i)\b(?:thread_id|acp_id|cli_id)\s*=").is_match(tail) {
            add("sql-marker-in-subselect", m.start());
        }
    }

    static JOIN: OnceLock<Regex> = OnceLock::new();
    for c in re(&JOIN, &format!(r"(?i)\bleft\s+join\s+(?:{MARKERS})\s+(?:as\s+)?(\w+)")).captures_iter(&raw) {
        let m = c.get(0).unwrap();
        let lit_start = raw[..m.start()].rfind('"').map_or(0, |p| p + 1);
        let lit_end = raw[m.end()..].find('"').map_or(raw.len(), |p| p + m.end());
        let alias = regex::escape(&c[1]);
        if let Ok(null_test) = Regex::new(&format!(r"(?i)\b{alias}\.\w+\s+is\s+(?:not\s+)?null")) {
            if null_test.is_match(&raw[lit_start..lit_end]) {
                add("sql-marker-left-join-null-test", m.start());
            }
        }
    }

    static OTHER: OnceLock<Regex> = OnceLock::new();
    static DELETE: OnceLock<Regex> = OnceLock::new();
    for m in re(&OTHER, r"(?i)\b(?:from|join)\s+other_chat_providers\b").find_iter(&raw) {
        let before = &raw[m.start().saturating_sub(12)..m.start()];
        if !re(&DELETE, r"(?i)delete\s*$").is_match(before) {
            add("sql-other-chat-providers-read", m.start());
        }
    }

    static SQL_DEFAULT: OnceLock<Regex> = OnceLock::new();
    for m in re(&SQL_DEFAULT, r"(?i)\b(?:then|else)\s+'(?:codex|claude)'|,\s*'claude'\s*\)").find_iter(&raw) {
        add("sql-claude-default", m.start());
    }

    static BOOL: OnceLock<Regex> = OnceLock::new();
    for m in re(&BOOL, r#"\{\s*"codex"\s*\}\s*else\s*\{\s*"claude"\s*\}|\{\s*"claude"\s*\}\s*else\s*\{\s*"codex"\s*\}"#).find_iter(&raw) {
        add("bool-to-provider", m.start());
    }

    static OTHERS: OnceLock<Regex> = OnceLock::new();
    let handles_others = |text: &str| re(&OTHERS, r#""(?:antigravity|cursor|mock)"|antigravity|row_provider|other_provider"#).is_match(text);
    static PROV: OnceLock<Regex> = OnceLock::new();
    let mentions_provider = |text: &str| re(&PROV, r"(?i)provider|\bprov\b").is_match(text);

    static FALLBACK: OnceLock<Regex> = OnceLock::new();
    for m in re(&FALLBACK, r#"_\s*=>\s*"claude""#).find_iter(&raw) {
        let (a, z) = enclosing_block(&shape, m.start());
        let block = &raw[a..z];
        if !(block.contains("antigravity") && block.contains("cursor")) {
            add("claude-default-fallback", m.start());
        }
    }

    static CMP: OnceLock<Regex> = OnceLock::new();
    let cmp = re(
        &CMP,
        r#"(?:==|!=)\s*(Some\(\s*)?"(?:codex|claude)"|(Some\(\s*)?"(?:codex|claude)"(\s*\))?\s*(?:==|!=)"#,
    );
    for c in cmp.captures_iter(&raw) {
        let m = c.get(0).unwrap();
        // `Some(` on the left needs its `)` and vice versa: `f("codex") == x` is not an Option compare.
        if c.get(2).is_some() != c.get(3).is_some() {
            continue;
        }
        let option = c.get(1).is_some() || c.get(2).is_some();
        if !option && !mentions_provider(line_text(&raw, m.start())) {
            continue;
        }
        let covered = func_at(m.start()).is_some_and(|f| handles_others(&raw[f.start..f.end]));
        if !covered {
            add("provider-two-way-compare", m.start());
        }
    }

    static MATCHES: OnceLock<Regex> = OnceLock::new();
    static NAMES: OnceLock<Regex> = OnceLock::new();
    static SOME_NAME: OnceLock<Regex> = OnceLock::new();
    for m in re(&MATCHES, r"\bmatches!\s*\(").find_iter(&shape) {
        let open = m.end() - 1;
        let close = close_paren(&shape, open);
        let Some(comma) = top_level_comma(&shape, open + 1, close) else { continue };
        let pattern = &raw[comma + 1..close];
        let names: BTreeSet<&str> = re(&NAMES, r#""(\w+)""#).captures_iter(pattern).map(|c| c.get(1).unwrap().as_str()).collect();
        let two_way = !names.is_empty() && names.iter().all(|n| *n == "codex" || *n == "claude");
        let option = re(&SOME_NAME, r#"Some\(\s*"(?:codex|claude)""#).is_match(pattern);
        if two_way && (option || mentions_provider(line_text(&raw, m.start())) || mentions_provider(&raw[open..comma])) {
            add("provider-matches-two-way", m.start());
        }
    }

    static MATCH: OnceLock<Regex> = OnceLock::new();
    static ARM: OnceLock<Regex> = OnceLock::new();
    static WILD: OnceLock<Regex> = OnceLock::new();
    for m in re(&MATCH, r"\bmatch\b").find_iter(&shape) {
        let Some(open) = next_open_brace(&shape, m.end()) else { continue };
        if !mentions_provider(&raw[m.end()..open]) {
            continue;
        }
        let body = &raw[open..close_brace(&shape, open)];
        let two_way = re(&ARM, r#""(?:codex|claude)"\s*(?:\||=>|if\b)"#).is_match(body);
        if two_way && re(&WILD, r"\b_\s*=>").is_match(body) && !handles_others(body) {
            add("provider-match-fallthrough", m.start());
        }
    }
    hits
}

/// A file under `src/` that only holds test code, named by `#[cfg(test)] mod x;` in a sibling or by its own name.
fn is_test_file(rel: &str, declared_test_mods: &BTreeSet<String>) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    name == "tests.rs"
        || name.ends_with("_tests.rs")
        || name.starts_with("test_")
        || rel.split('/').any(|d| d == "tests")
        || declared_test_mods.contains(rel)
}

fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.path());
    for e in entries {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// `(file, pattern, function)` → hits, over the whole of `src/` outside test code.
fn scan_repo() -> BTreeMap<(String, String, String), Vec<usize>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&root, &mut files);
    let sources: Vec<(String, String)> = files
        .iter()
        .map(|p| (p.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/"), std::fs::read_to_string(p).unwrap()))
        .collect();
    static DECL: OnceLock<Regex> = OnceLock::new();
    let decl = re(&DECL, r"#\[cfg\(test\)\]\s*(?:pub(?:\([a-z]+\))?\s+)?mod\s+(\w+)\s*;");
    let mut declared = BTreeSet::new();
    for (rel, src) in &sources {
        let dir = rel.rsplit_once('/').map_or("", |(d, _)| d);
        let join = |name: &str| if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") };
        for c in decl.captures_iter(src) {
            declared.insert(join(&format!("{}.rs", &c[1])));
            declared.insert(join(&format!("{}/mod.rs", &c[1])));
        }
    }
    let mut found: BTreeMap<(String, String, String), Vec<usize>> = BTreeMap::new();
    for (rel, src) in &sources {
        if is_test_file(rel, &declared) || src.contains("#![cfg(test)]") {
            continue;
        }
        for h in scan(rel, src) {
            found.entry((h.file, h.pattern.to_string(), h.func)).or_default().push(h.line);
        }
    }
    found
}

fn parse_baseline(text: &str) -> Result<BTreeMap<(String, String, String), (usize, String)>, String> {
    let mut map = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.splitn(5, '|').map(str::trim).collect();
        if f.len() != 5 || f[4].is_empty() {
            return Err(format!("baseline line {}: want `file|pattern|function|count|reason` with a reason: {line}", n + 1));
        }
        let count: usize = f[3].parse().map_err(|_| format!("baseline line {}: count is not a number: {line}", n + 1))?;
        if map.insert((f[0].to_string(), f[1].to_string(), f[2].to_string()), (count, f[4].to_string())).is_some() {
            return Err(format!("baseline line {}: duplicate entry: {line}", n + 1));
        }
    }
    Ok(map)
}

/// The lint's verdict: messages for sites beyond the baseline and for baseline entries that no longer hold.
fn judge(
    found: &BTreeMap<(String, String, String), Vec<usize>>,
    baseline: &BTreeMap<(String, String, String), (usize, String)>,
) -> Vec<String> {
    let mut problems = Vec::new();
    // A baseline entry with no match left, by (file, pattern, count): a NEW key with the same three is most likely
    // the same site in a renamed function.
    let gone: Vec<(&String, &String, &String, usize)> = baseline
        .iter()
        .filter(|(k, _)| !found.contains_key(*k))
        .map(|((f, p, func), (count, _))| (f, p, func, *count))
        .collect();
    for ((file, pattern, func), lines) in found {
        let allowed = baseline.get(&(file.clone(), pattern.clone(), func.clone())).map_or(0, |b| b.0);
        if lines.len() > allowed {
            let renamed = gone
                .iter()
                .filter(|(f, p, _, count)| *f == file && *p == pattern && *count == lines.len() && allowed == 0)
                .map(|(_, _, old, _)| format!(" Renamed? `{old}` in the baseline has the same pattern and count: change its function name to `{func}`."))
                .collect::<String>();
            problems.push(format!(
                "NEW provider guess: {file}::{func} [{pattern}] x{} (baseline {allowed}), lines {lines:?}. Ask `crate::basic::sessions::row_provider` instead; \
                 a deliberate two-way branch gets `// provider-lint: allow(<reason>)` on its line.{renamed}",
                lines.len()
            ));
        }
    }
    for ((file, pattern, func), (count, _)) in baseline {
        let actual = found.get(&(file.clone(), pattern.clone(), func.clone())).map_or(0, Vec::len);
        if actual == 0 {
            problems.push(format!("STALE baseline: {file}|{pattern}|{func} no longer matches anything: remove it from provider_lint_baseline.txt"));
        } else if actual < *count {
            problems.push(format!("STALE baseline: {file}|{pattern}|{func} lists {count} but {actual} remain: lower the count in provider_lint_baseline.txt"));
        }
    }
    problems
}

/// The baseline file's lines for `found`, keeping the reason of every key already listed.
fn print_baseline(
    found: &BTreeMap<(String, String, String), Vec<usize>>,
    baseline: &BTreeMap<(String, String, String), (usize, String)>,
) -> Vec<String> {
    found
        .iter()
        .map(|(key, lines)| {
            let reason = baseline.get(key).map_or(NEW_REASON, |b| b.1.as_str());
            format!("{}|{}|{}|{}|{reason}", key.0, key.1, key.2, lines.len())
        })
        .collect()
}

const NEW_REASON: &str = "ppm/70: route through basic::sessions::row_provider";

#[cfg(test)]
mod tests {
    use super::*;

    fn patterns(rel: &str, src: &str) -> Vec<&'static str> {
        scan(rel, src).into_iter().map(|h| h.pattern).collect()
    }

    #[test]
    fn repo_scan() {
        let found = scan_repo();
        let baseline = parse_baseline(include_str!("provider_lint_baseline.txt")).unwrap();
        if std::env::var_os("PPM_PROVIDER_LINT_PRINT").is_some() {
            println!();
            for line in print_baseline(&found, &baseline) {
                println!("{line}");
            }
            return;
        }
        let problems = judge(&found, &baseline);
        assert!(problems.is_empty(), "provider lint:\n{}", problems.join("\n"));
    }

    #[test]
    fn baseline_names_real_files() {
        let baseline = parse_baseline(include_str!("provider_lint_baseline.txt")).unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for (file, _, _) in baseline.keys() {
            assert!(root.join(file).is_file(), "baseline names a file that is gone: {file}");
        }
    }

    // --- fixtures that must be caught ---

    #[test]
    fn catches_sql_exists_on_a_marker_table() {
        let src = r#"fn f(db:&C){ db.query_row("SELECT EXISTS(SELECT 1 FROM codex_sessions WHERE id=?1 OR thread_id=?1)",[id],|r|r.get(0)); }"#;
        assert_eq!(patterns("a.rs", src), ["sql-marker-exists"]);
        let multi = "fn f(){ q(\"SELECT exists (\n select 1\n from cursor_sessions where id=?\")); }";
        assert_eq!(patterns("a.rs", multi), ["sql-marker-exists"]);
    }

    #[test]
    fn catches_not_in_subselect_but_not_alias_resolution() {
        let guess = r#"fn f(){ q("SELECT id FROM chat_sessions WHERE id NOT IN (SELECT id FROM codex_sessions)"); }"#;
        assert_eq!(patterns("a.rs", guess), ["sql-marker-in-subselect"]);
        let alias = r#"fn f(){ q("UPDATE chat_sessions SET title=?1 WHERE id IN (SELECT id FROM codex_sessions WHERE thread_id=?2)"); }"#;
        assert!(patterns("a.rs", alias).is_empty());
    }

    #[test]
    fn catches_left_join_used_as_a_null_test() {
        let src = r#"fn f(){ q("SELECT s.id, c.id IS NOT NULL FROM chat_sessions s LEFT JOIN codex_sessions c ON c.id=s.id"); }"#;
        assert_eq!(patterns("a.rs", src), ["sql-marker-left-join-null-test"]);
        let reads_a_column = r#"fn f(){ q("SELECT s.id, c.thread_id FROM chat_sessions s LEFT JOIN codex_sessions c ON c.id=s.id"); }"#;
        assert!(patterns("a.rs", reads_a_column).is_empty());
    }

    #[test]
    fn catches_reads_of_other_chat_providers_but_not_writes() {
        let read = r#"fn f(){ q("SELECT provider FROM other_chat_providers WHERE id=?"); }"#;
        assert_eq!(patterns("a.rs", read), ["sql-other-chat-providers-read"]);
        let join = r#"fn f(){ q("SELECT o.provider FROM chat_sessions s LEFT JOIN other_chat_providers o ON o.id=s.id"); }"#;
        assert_eq!(patterns("a.rs", join), ["sql-other-chat-providers-read"]);
        let writes = r#"fn f(){ x("INSERT INTO other_chat_providers(id,provider) VALUES(?,?)"); x("DELETE FROM other_chat_providers WHERE id=?"); }"#;
        assert!(patterns("a.rs", writes).is_empty());
    }

    #[test]
    fn catches_two_way_answers_in_sql() {
        let case = r#"fn f(){ q("SELECT CASE WHEN x THEN 'codex' ELSE 'claude' END"); }"#;
        assert_eq!(patterns("a.rs", case), ["sql-claude-default", "sql-claude-default"]);
        let coalesce = r#"fn f(){ q("SELECT coalesce((SELECT 1), 'claude')"); }"#;
        assert_eq!(patterns("a.rs", coalesce), ["sql-claude-default"]);
    }

    #[test]
    fn catches_bool_to_provider_in_both_orders() {
        assert_eq!(patterns("a.rs", r#"fn f(c:bool){ let p = if c { "codex" } else { "claude" }; }"#), ["bool-to-provider"]);
        assert_eq!(patterns("a.rs", r#"fn f(c:bool){ let p = if !c {"claude"} else {"codex"}; }"#), ["bool-to-provider"]);
        assert!(patterns("a.rs", r#"fn f(c:bool,db:&C){ let p = if c { "codex" } else { row_provider(db, id) }; }"#).is_empty());
    }

    #[test]
    fn catches_claude_as_the_default() {
        assert!(patterns("a.rs", r#"fn f(o:Option<&str>)->&str{ o.unwrap_or("claude") }"#).is_empty(), "a request default is not a guess");
        assert_eq!(patterns("a.rs", r#"fn f(x:u8)->&'static str{ match x { 1=>"codex", _ => "claude" } }"#), ["claude-default-fallback"]);
    }

    #[test]
    fn catches_a_two_way_compare_on_a_provider() {
        assert_eq!(patterns("a.rs", r#"fn f(provider:&str){ if provider == "codex" { a() } }"#), ["provider-two-way-compare"]);
        assert_eq!(patterns("a.rs", r#"fn f(r:&R){ let codex = r.provider_id != "claude"; }"#), ["provider-two-way-compare"]);
        assert_eq!(patterns("a.rs", r#"fn f(q:&Q){ q.get("providerId").is_some_and(|v| v == "codex"); }"#), ["provider-two-way-compare"]);
    }

    #[test]
    fn catches_a_provider_match_that_falls_through() {
        let src = r#"fn f(provider:&str){ match provider { "codex" => a(), _ => b() } }"#;
        assert_eq!(patterns("a.rs", src), ["provider-match-fallthrough"]);
        let or_pattern = r#"fn f(prov:&str){ match prov { "claude" | "codex" => a(), _ => b() } }"#;
        assert_eq!(patterns("a.rs", or_pattern), ["provider-match-fallthrough"]);
    }

    #[test]
    fn catches_option_compares_whatever_the_variable_is_called() {
        assert_eq!(patterns("a.rs", r#"fn f(provider:Option<&str>){ if provider == Some("codex") {} }"#), ["provider-two-way-compare"]);
        assert_eq!(patterns("a.rs", r#"fn f(recipient:Option<&str>){ if recipient != Some("claude") {} }"#), ["provider-two-way-compare"]);
        assert_eq!(patterns("a.rs", r#"fn f(r:Option<&str>){ if Some("codex") == r {} }"#), ["provider-two-way-compare"]);
        assert!(patterns("a.rs", r#"fn f(r:&str){ if name("codex") == r {} }"#).is_empty(), "a call, not an Option");
    }

    #[test]
    fn catches_matches_that_accept_only_claude_and_codex() {
        assert_eq!(patterns("a.rs", r#"fn f(provider:&str){ if !matches!(provider, "claude" | "codex") {} }"#), ["provider-matches-two-way"]);
        let filter = r#"fn f(o:&V){ o.get("providerId")?.as_str().filter(|p| matches!(*p, "claude" | "codex")); }"#;
        assert_eq!(patterns("a.rs", filter), ["provider-matches-two-way"]);
        assert_eq!(patterns("a.rs", r#"fn f(b:&V){ matches!(b["x"].as_str(), Some("claude" | "codex")); }"#), ["provider-matches-two-way"]);
        assert!(patterns("a.rs", r#"fn f(provider:&str){ matches!(provider, "claude" | "codex" | "antigravity"); }"#).is_empty());
        assert!(patterns("a.rs", r#"fn f(mode:&str){ matches!(mode, "claude" | "codex"); }"#).is_empty(), "not about a provider");
    }

    #[test]
    fn a_marker_with_a_reason_allows_one_site() {
        let same_line = "fn f(provider:&str){\n if provider != \"claude\" {} // provider-lint: allow(a manager chat is always Claude)\n}\n";
        assert!(patterns("a.rs", same_line).is_empty());
        let above = "fn f(){\n q(\"SELECT 1 FROM t WHERE\n // provider-lint: allow(Codex-only resume)\n EXISTS(SELECT 1 FROM codex_sessions WHERE id=?)\");\n}\n";
        assert!(patterns("a.rs", above).is_empty());
        let empty = "fn f(provider:&str){\n if provider != \"claude\" {} // provider-lint: allow()\n}\n";
        assert_eq!(patterns("a.rs", empty), ["provider-two-way-compare"], "a marker needs a reason");
        let next_site = "fn f(provider:&str){\n if provider != \"claude\" {} // provider-lint: allow(one)\n if provider == \"codex\" {}\n}\n";
        assert_eq!(patterns("a.rs", next_site), ["provider-two-way-compare"], "a marker covers its own line only");
    }

    #[test]
    fn a_fallback_inside_a_match_that_lists_every_provider_is_quiet() {
        let full = r#"fn f(p:&str)->&str{ match p { "codex" => "codex", "antigravity" => "antigravity", "cursor" => "cursor", _ => "claude" } }"#;
        assert!(patterns("a.rs", full).is_empty());
        let elsewhere = r#"fn f(p:&str)->&str{ let _ = ("antigravity", "cursor"); match p { "codex" => "codex", _ => "claude" } }"#;
        assert_eq!(patterns("a.rs", elsewhere), ["claude-default-fallback"], "only the match's own block counts");
        let partial = r#"fn f(p:&str)->&str{ match p { "codex" => "codex", "antigravity" => "antigravity", _ => "claude" } }"#;
        assert_eq!(patterns("a.rs", partial), ["claude-default-fallback"], "Cursor still falls to Claude");
    }

    #[test]
    fn subselect_alias_needs_a_comparison_on_the_alias_column() {
        let guess = r#"fn f(){ q("SELECT id FROM chat_sessions WHERE id IN (SELECT id FROM codex_sessions WHERE thread_id IS NOT NULL)"); }"#;
        assert_eq!(patterns("a.rs", guess), ["sql-marker-in-subselect"]);
    }

    // --- fixtures that must stay quiet ---

    #[test]
    fn quiet_when_the_function_handles_every_provider() {
        let src = r#"fn f(provider:&str){ if provider == "codex" { a() } else if provider == "antigravity" { b() } else if provider == "cursor" { c() } }"#;
        assert!(patterns("a.rs", src).is_empty());
        let matched = r#"fn f(provider:&str){ match provider { "codex" => a(), "antigravity" => b(), "cursor" => c(), _ => d() } }"#;
        assert!(patterns("a.rs", matched).is_empty());
    }

    #[test]
    fn quiet_for_compares_that_are_not_about_a_provider() {
        assert!(patterns("a.rs", r#"fn f(id:&str, format:&str){ if id == "codex" || format != "claude-code" {} }"#).is_empty());
        assert!(patterns("a.rs", r#"fn f(approval:&str){ if approval == "claude" {} }"#).is_empty());
        let other_match = r#"fn f(mode:&str){ match mode { "codex" => a(), _ => b() } }"#;
        assert!(patterns("a.rs", other_match).is_empty());
    }

    #[test]
    fn quiet_for_a_plain_read_of_codex_data() {
        let src = r#"fn f(){ q("SELECT thread_id FROM codex_sessions WHERE id=?1"); q("INSERT INTO codex_sessions(id) VALUES(?)"); }"#;
        assert!(patterns("a.rs", src).is_empty());
    }

    #[test]
    fn quiet_for_comments_and_strings_that_only_look_like_code() {
        let src = "fn f(){\n // if provider == \"codex\" { }\n /* x.unwrap_or(\"claude\") */\n let s = \"{ not a block\"; let c = '{';\n}\n";
        assert!(patterns("a.rs", src).is_empty());
    }

    #[test]
    fn quiet_in_test_code() {
        let src = "fn real(){}\n#[cfg(test)]\nmod tests {\n fn t(provider:&str){ if provider == \"codex\" {} }\n}\n#[test]\nfn lone(){ let _ = if true { \"codex\" } else { \"claude\" }; }\n";
        assert!(patterns("a.rs", src).is_empty());
        let declared: BTreeSet<String> = ["chat/socket_x.rs".to_string()].into();
        assert!(is_test_file("chat/socket_x.rs", &declared));
        assert!(is_test_file("chat/history_tests.rs", &declared));
        assert!(is_test_file("chat/codex_history/tests.rs", &declared));
        assert!(!is_test_file("chat/history.rs", &declared));
    }

    #[test]
    fn row_provider_is_exempt_only_in_its_own_file() {
        let body = r#"pub(crate) fn row_provider(c:&C,row:&str)->&'static str{ q("SELECT EXISTS(SELECT 1 FROM codex_sessions WHERE id=?1)"); "claude" }"#;
        assert!(patterns("basic/sessions.rs", body).is_empty());
        assert_eq!(patterns("basic/other.rs", body), ["sql-marker-exists"]);
        let recorded = r#"pub(crate) fn recorded_provider(c:&C,row:&str)->R<String>{ q("SELECT EXISTS(SELECT 1 FROM codex_sessions WHERE id=?1)"); }"#;
        assert!(patterns("basic/sessions.rs", recorded).is_empty());
        assert_eq!(patterns("basic/other.rs", recorded), ["sql-marker-exists"]);
        let sibling = format!("{body}\nfn row_id(c:&C){{ q(\"SELECT EXISTS(SELECT 1 FROM cursor_sessions WHERE id=?1)\"); }}");
        assert_eq!(patterns("basic/sessions.rs", &sibling), ["sql-marker-exists"]);
    }

    #[test]
    fn hits_name_their_function_and_line() {
        let src = "fn outer(){}\nfn inner(c:bool){\n let p = if c { \"codex\" } else { \"claude\" };\n}\n";
        let hits = scan("a.rs", src);
        assert_eq!((hits[0].func.as_str(), hits[0].line), ("inner", 3));
    }

    // --- the verdict: new sites fail, stale baseline entries fail ---

    fn key(file: &str, pattern: &str, func: &str) -> (String, String, String) {
        (file.to_string(), pattern.to_string(), func.to_string())
    }

    #[test]
    fn judge_fails_on_a_new_site_and_on_one_more_than_the_baseline() {
        let mut found = BTreeMap::new();
        found.insert(key("a.rs", "bool-to-provider", "f"), vec![3]);
        let none = BTreeMap::new();
        assert!(judge(&found, &none)[0].starts_with("NEW provider guess: a.rs::f"));
        let mut one = BTreeMap::new();
        one.insert(key("a.rs", "bool-to-provider", "f"), (1, "ppm/70".to_string()));
        assert!(judge(&found, &one).is_empty());
        found.insert(key("a.rs", "bool-to-provider", "f"), vec![3, 9]);
        assert!(judge(&found, &one)[0].contains("(baseline 1)"));
    }

    #[test]
    fn judge_fails_when_a_baseline_entry_is_fixed_and_must_be_removed() {
        let mut baseline = BTreeMap::new();
        baseline.insert(key("a.rs", "bool-to-provider", "f"), (2, "ppm/70".to_string()));
        let mut found = BTreeMap::new();
        let gone = judge(&found, &baseline);
        assert!(gone[0].starts_with("STALE baseline") && gone[0].contains("remove it"), "{gone:?}");
        found.insert(key("a.rs", "bool-to-provider", "f"), vec![3]);
        let fewer = judge(&found, &baseline);
        assert!(fewer[0].contains("lists 2 but 1 remain"), "{fewer:?}");
    }

    #[test]
    fn judge_suggests_a_rename_when_a_stale_and_a_new_entry_line_up() {
        let mut baseline = BTreeMap::new();
        baseline.insert(key("a.rs", "bool-to-provider", "old_name"), (2, "ppm/70".to_string()));
        let mut found = BTreeMap::new();
        found.insert(key("a.rs", "bool-to-provider", "new_name"), vec![3, 7]);
        let problems = judge(&found, &baseline);
        assert!(problems.iter().any(|p| p.contains("Renamed? `old_name`") && p.contains("`new_name`")), "{problems:?}");
        found.insert(key("a.rs", "bool-to-provider", "new_name"), vec![3]);
        assert!(!judge(&found, &baseline).iter().any(|p| p.contains("Renamed?")), "a different count is not a rename");
    }

    #[test]
    fn print_keeps_the_reason_of_a_listed_key() {
        let mut baseline = BTreeMap::new();
        baseline.insert(key("a.rs", "bool-to-provider", "f"), (1, "kept reason".to_string()));
        let mut found = BTreeMap::new();
        found.insert(key("a.rs", "bool-to-provider", "f"), vec![3, 4]);
        found.insert(key("b.rs", "bool-to-provider", "g"), vec![5]);
        assert_eq!(print_baseline(&found, &baseline), ["a.rs|bool-to-provider|f|2|kept reason".to_string(), format!("b.rs|bool-to-provider|g|1|{NEW_REASON}")]);
    }

    #[test]
    fn baseline_parser_wants_a_reason_and_no_duplicates() {
        assert!(parse_baseline("a.rs|p|f|1|").is_err());
        assert!(parse_baseline("a.rs|p|f|x|why").is_err());
        assert!(parse_baseline("a.rs|p|f|1|why\na.rs|p|f|1|why").is_err());
        assert_eq!(parse_baseline("# c\n\na.rs|p|f|2|ppm/70: a | b").unwrap().len(), 1);
    }
}
