//! `JSON.parse` as Bun answers it: the same documents accepted, the same error text for the ones
//! that are not.
//!
//! A command that reads a JSON file the user names (`ppm mcp import <file>`) prints the parser's
//! own message (`Cannot read x.json: JSON Parse error: Expected '}'`), and JavaScriptCore words
//! those by where its tokenizer stopped. The rules below were taken from the engine's answers (a
//! probe of every ASCII character at a value position, and 40,000 mutated documents compared
//! against Bun 1.3.11 — `tests/contracts/gen-jsc-json-corpus.mjs` writes the corpus the unit test
//! replays). It works on UTF-16 units, as the engine does, so a lone surrogate prints as U+FFFD.
//!
//! Values come out with JS semantics for what a later `JSON.stringify` would send: object keys in
//! `Object.keys` order (array indices first), a duplicate key keeps its first place and its last
//! value, a number outside `f64` is `null`.

use super::settings::js_ordered;
use serde_json::{Map, Number, Value};

const PREFIX: &str = "JSON Parse error: ";
/// Nesting deeper than this is refused (the engine has no such limit; the stack here does).
const MAX_DEPTH: usize = 1000;

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    End,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    /// `( ) , . : ; =` are tokens of the engine's lexer even though JSON has no use for them.
    Punct(u16),
    True,
    False,
    Null,
    Num(f64),
    Str(Vec<u16>),
    /// A name the lexer reads (`abc`, `$x`): an error only where a value is expected.
    Ident(String),
    /// What the lexer could not read, with its message: reported wherever the parser reaches it.
    Error(String),
}

struct Parser {
    s: Vec<u16>,
    i: usize,
    cur: Tok,
    depth: usize,
    /// The first lone surrogate a string held: a Rust `String` cannot hold one, so it was
    /// replaced by U+FFFD, which two different names would then share.
    lone_surrogate: Option<u16>,
}

fn unit_text(u: u16) -> String {
    char::from_u32(u32::from(u)).map_or_else(|| "\u{fffd}".to_owned(), String::from)
}

fn err(message: &str) -> String {
    format!("{PREFIX}{message}")
}

fn is_ident_start(u: u16) -> bool {
    matches!(u, 0x41..=0x5a | 0x61..=0x7a | 0x24 | 0x5f)
}

fn is_ident_part(u: u16) -> bool {
    is_ident_start(u) || matches!(u, 0x30..=0x39)
}

fn is_digit(u: u16) -> bool {
    matches!(u, 0x30..=0x39)
}

fn hex_value(u: u16) -> Option<u16> {
    char::from_u32(u32::from(u)).and_then(|c| c.to_digit(16)).map(|d| d as u16)
}

impl Parser {
    /// A string's text; a lone surrogate unit becomes U+FFFD and is remembered.
    fn text_of(&mut self, units: &[u16]) -> String {
        for r in char::decode_utf16(units.iter().copied()) {
            if let Err(e) = r {
                self.lone_surrogate.get_or_insert(e.unpaired_surrogate());
            }
        }
        String::from_utf16_lossy(units)
    }

    fn at(&self, offset: usize) -> Option<u16> {
        self.s.get(self.i + offset).copied()
    }

    fn matches_word(&self, word: &str) -> bool {
        word.encode_utf16().enumerate().all(|(k, u)| self.at(k) == Some(u))
    }

    fn next(&mut self) {
        self.cur = self.lex();
    }

    fn lex(&mut self) -> Tok {
        while matches!(self.at(0), Some(0x20 | 0x09 | 0x0a | 0x0d)) {
            self.i += 1;
        }
        let Some(c) = self.at(0) else {
            return Tok::End;
        };
        let simple = |p: &mut Parser, tok: Tok| {
            p.i += 1;
            tok
        };
        match c {
            0x5b => return simple(self, Tok::LBracket),
            0x5d => return simple(self, Tok::RBracket),
            0x7b => return simple(self, Tok::LBrace),
            0x7d => return simple(self, Tok::RBrace),
            0x28 | 0x29 | 0x2c | 0x2e | 0x3a | 0x3b | 0x3d => return simple(self, Tok::Punct(c)),
            0x74 if self.matches_word("true") => {
                self.i += 4;
                return Tok::True;
            }
            0x66 if self.matches_word("false") => {
                self.i += 5;
                return Tok::False;
            }
            0x6e if self.matches_word("null") => {
                self.i += 4;
                return Tok::Null;
            }
            0x22 => return self.lex_string(),
            0x27 => {
                return Tok::Error(err("Single quotes (') are not allowed in JSON"));
            }
            0x2d | 0x30..=0x39 => return self.lex_number(),
            _ => {}
        }
        if is_ident_start(c) {
            let start = self.i;
            while self.at(0).is_some_and(is_ident_part) {
                self.i += 1;
            }
            return Tok::Ident(String::from_utf16_lossy(&self.s[start..self.i]));
        }
        Tok::Error(err(&format!("Unrecognized token '{}'", unit_text(c))))
    }

    fn lex_number(&mut self) -> Tok {
        let start = self.i;
        if self.at(0) == Some(0x2d) {
            self.i += 1;
        }
        if !self.at(0).is_some_and(is_digit) {
            return Tok::Error(err("Invalid number"));
        }
        if self.at(0) == Some(0x30) {
            self.i += 1;
        } else {
            while self.at(0).is_some_and(is_digit) {
                self.i += 1;
            }
        }
        if self.at(0) == Some(0x2e) {
            self.i += 1;
            if !self.at(0).is_some_and(is_digit) {
                return Tok::Error(err("Invalid digits after decimal point"));
            }
            while self.at(0).is_some_and(is_digit) {
                self.i += 1;
            }
        }
        if matches!(self.at(0), Some(0x65 | 0x45)) {
            let before = self.i;
            self.i += 1;
            if matches!(self.at(0), Some(0x2b | 0x2d)) {
                self.i += 1;
            }
            if self.at(0).is_some_and(is_digit) {
                while self.at(0).is_some_and(is_digit) {
                    self.i += 1;
                }
            } else {
                // A bare `e` is not part of the number: it ends before it.
                self.i = before;
            }
        }
        let text = String::from_utf16_lossy(&self.s[start..self.i]);
        Tok::Num(text.parse::<f64>().unwrap_or(f64::NAN))
    }

    fn lex_string(&mut self) -> Tok {
        self.i += 1;
        let mut out: Vec<u16> = Vec::new();
        loop {
            let Some(c) = self.at(0) else {
                return Tok::Error(err("Unterminated string"));
            };
            self.i += 1;
            match c {
                0x22 => return Tok::Str(out),
                0x5c => {
                    let Some(e) = self.at(0) else {
                        return Tok::Error(err("Unterminated string"));
                    };
                    self.i += 1;
                    match e {
                        0x22 | 0x5c | 0x2f => out.push(e),
                        0x62 => out.push(0x08),
                        0x66 => out.push(0x0c),
                        0x6e => out.push(0x0a),
                        0x72 => out.push(0x0d),
                        0x74 => out.push(0x09),
                        0x75 => {
                            if self.i + 4 > self.s.len() {
                                return Tok::Error(err("\\u must be followed by 4 hex digits"));
                            }
                            let digits = &self.s[self.i..self.i + 4];
                            let value = digits.iter().try_fold(0u16, |acc, d| {
                                hex_value(*d).map(|v| acc * 16 + v)
                            });
                            match value {
                                Some(unit) => {
                                    out.push(unit);
                                    self.i += 4;
                                }
                                None => {
                                    let shown = String::from_utf16_lossy(digits);
                                    return Tok::Error(err(&format!(
                                        "\"\\u{shown}\" is not a valid unicode escape"
                                    )));
                                }
                            }
                        }
                        other => {
                            return Tok::Error(err(&format!(
                                "Invalid escape character {}",
                                unit_text(other)
                            )))
                        }
                    }
                }
                c if c < 0x20 => return Tok::Error(err("Unterminated string")),
                c => out.push(c),
            }
        }
    }

    fn value(&mut self) -> Result<Value, String> {
        match std::mem::replace(&mut self.cur, Tok::End) {
            Tok::LBracket => {
                self.enter()?;
                self.next();
                let v = self.array();
                self.depth -= 1;
                v
            }
            Tok::LBrace => {
                self.enter()?;
                self.next();
                let v = self.object();
                self.depth -= 1;
                v
            }
            Tok::Str(s) => {
                self.next();
                Ok(Value::String(self.text_of(&s)))
            }
            Tok::Num(n) => {
                self.next();
                Ok(js_number_value(n))
            }
            Tok::True => {
                self.next();
                Ok(Value::Bool(true))
            }
            Tok::False => {
                self.next();
                Ok(Value::Bool(false))
            }
            Tok::Null => {
                self.next();
                Ok(Value::Null)
            }
            Tok::End => Err(err("Unexpected EOF")),
            Tok::Ident(name) => Err(err(&format!("Unexpected identifier \"{name}\""))),
            Tok::Error(message) => Err(message),
            Tok::RBracket => Err(err("Unexpected token ']'")),
            Tok::RBrace => Err(err("Unexpected token '}'")),
            Tok::Punct(c) => Err(err(&format!("Unexpected token '{}'", unit_text(c)))),
        }
    }

    /// The message for a token that is not the one expected here: what the lexer could not read
    /// wins over the parser's own wording.
    fn mismatch(&self, generic: &str) -> String {
        match &self.cur {
            Tok::Error(message) => message.clone(),
            _ => err(generic),
        }
    }

    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("Maximum call stack size exceeded.".to_owned());
        }
        Ok(())
    }

    fn array(&mut self) -> Result<Value, String> {
        let mut items = Vec::new();
        if self.cur == Tok::RBracket {
            self.next();
            return Ok(Value::Array(items));
        }
        loop {
            items.push(self.value()?);
            match self.cur {
                Tok::Punct(0x2c) => {
                    self.next();
                    if self.cur == Tok::RBracket {
                        return Err(err("Unexpected comma at the end of array expression"));
                    }
                }
                Tok::RBracket => {
                    self.next();
                    return Ok(Value::Array(items));
                }
                _ => return Err(self.mismatch("Expected ']'")),
            }
        }
    }

    fn object(&mut self) -> Result<Value, String> {
        let mut map = Map::new();
        if self.cur == Tok::RBrace {
            self.next();
            return Ok(Value::Object(map));
        }
        let mut first = true;
        loop {
            if !matches!(self.cur, Tok::Str(_)) {
                return Err(self.mismatch(if first {
                    "Expected '}'"
                } else {
                    "Property name must be a string literal"
                }));
            }
            let Tok::Str(key) = std::mem::replace(&mut self.cur, Tok::End) else {
                unreachable!("checked just above")
            };
            self.next();
            if self.cur != Tok::Punct(0x3a) {
                return Err(self.mismatch("Expected ':' before value in object property definition"));
            }
            self.next();
            let value = self.value()?;
            let key = self.text_of(&key);
            map.insert(key, value);
            match self.cur {
                Tok::Punct(0x2c) => {
                    self.next();
                    first = false;
                }
                Tok::RBrace => {
                    self.next();
                    return Ok(Value::Object(in_js_order(map)));
                }
                _ => return Err(self.mismatch("Expected '}'")),
            }
        }
    }
}

/// What a JS number becomes when it is later written as JSON: whole numbers as integers,
/// anything that is not finite as `null`, `-0` as `0`.
fn js_number_value(n: f64) -> Value {
    if !n.is_finite() {
        return Value::Null;
    }
    if n.fract() == 0.0 && n.abs() < 9.0e18 {
        return Value::from(n as i64);
    }
    Number::from_f64(n).map_or(Value::Null, Value::Number)
}

/// `Object.keys` order of a parsed object: array-index keys first, ascending.
fn in_js_order(map: Map<String, Value>) -> Map<String, Value> {
    let ordered = js_ordered(&map);
    if ordered.iter().zip(map.keys()).all(|((a, _), b)| *a == b) {
        return map;
    }
    ordered.into_iter().map(|(k, v)| (k.clone(), v.clone())).collect()
}

/// `JSON.parse(text)`: the value, or the engine's message (`JSON Parse error: …`).
#[cfg(test)]
pub(super) fn parse(text: &str) -> Result<Value, String> {
    parse_exact(text).map(|(value, _)| value)
}

/// `parse`, and the first lone surrogate (as its code unit) that an escape put into a string, if
/// any. The value then holds U+FFFD there, so a caller that must not change what the file says
/// (two names that differ only in such a unit) has to refuse rather than use it.
pub(crate) fn parse_exact(text: &str) -> Result<(Value, Option<u16>), String> {
    let mut p = Parser {
        s: text.encode_utf16().collect(),
        i: 0,
        cur: Tok::End,
        depth: 0,
        lone_surrogate: None,
    };
    p.next();
    let value = p.value()?;
    if p.cur != Tok::End {
        return Err(p.mismatch("Unable to parse JSON string"));
    }
    Ok((value, p.lone_surrogate))
}

/// A value read back from the server, as `JSON.parse` of its body would hold it (object keys in
/// JS order, all the way down).
pub(super) fn js_normalize(v: &Value) -> Value {
    match v {
        Value::Array(a) => Value::Array(a.iter().map(js_normalize).collect()),
        Value::Object(m) => {
            let ordered: Map<String, Value> =
                m.iter().map(|(k, v)| (k.clone(), js_normalize(v))).collect();
            Value::Object(in_js_order(ordered))
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_lone_surrogate_escape_is_reported_and_a_pair_is_not() {
        let (v, lone) = parse_exact(r#"{"x\ud800":1,"x\ud801":2}"#).unwrap();
        assert_eq!(lone, Some(0xd800));
        // Both names became U+FFFD: one entry where JavaScript has two. That is why it is reported.
        assert_eq!(v.as_object().unwrap().len(), 1);
        assert_eq!(parse_exact(r#"["a\udc00"]"#).unwrap().1, Some(0xdc00));
        assert_eq!(parse_exact(r#"{"k":"\ud83d\ude00"}"#).unwrap().1, None);
        assert_eq!(parse_exact(r#"{"k":"😀 é"}"#).unwrap().1, None);
    }

    fn msg(text: &str) -> String {
        parse(text).expect_err("not valid JSON")
    }

    #[test]
    fn what_the_engine_says_about_the_usual_mistakes() {
        for (text, want) in [
            ("", "Unexpected EOF"),
            ("{", "Expected '}'"),
            ("[", "Unexpected EOF"),
            ("{\"a\"", "Expected ':' before value in object property definition"),
            ("{\"a\":1", "Expected '}'"),
            ("{\"a\":1,}", "Property name must be a string literal"),
            ("[1,]", "Unexpected comma at the end of array expression"),
            ("[1 2]", "Expected ']'"),
            ("{a:1}", "Expected '}'"),
            ("{'a':1}", "Single quotes (') are not allowed in JSON"),
            ("\"abc", "Unterminated string"),
            ("\"a\\x\"", "Invalid escape character x"),
            ("abc", "Unexpected identifier \"abc\""),
            ("a-b", "Unexpected identifier \"a\""),
            ("01", "Unable to parse JSON string"),
            ("1.", "Invalid digits after decimal point"),
            ("-", "Invalid number"),
            ("+1", "Unrecognized token '+'"),
            ("[.5]", "Unexpected token '.'"),
            ("nulll", "Unable to parse JSON string"),
            ("\"\\u12\"", "\\u must be followed by 4 hex digits"),
            ("\"\\u12G4\"", "\"\\u12G4\" is not a valid unicode escape"),
            ("\u{feff}{}", "Unrecognized token '\u{feff}'"),
            ("😀", "Unrecognized token '\u{fffd}'"),
        ] {
            assert_eq!(msg(text), format!("{PREFIX}{want}"), "for {text:?}");
        }
    }

    #[test]
    fn valid_documents_come_out_with_js_semantics() {
        assert_eq!(parse("[1, 2.5, -0, 1e3, true, null]").unwrap(), json!([1, 2.5, 0, 1000, true, null]));
        assert_eq!(parse("[1e999]").unwrap(), json!([null]));
        // A duplicate key keeps its first place and its last value.
        let v = parse("{\"a\":1,\"b\":2,\"a\":3}").unwrap();
        assert_eq!(v.to_string(), "{\"a\":3,\"b\":2}");
        // Array-index keys come first.
        let v = parse("{\"b\":1,\"10\":2,\"2\":3}").unwrap();
        assert_eq!(v.to_string(), "{\"2\":3,\"10\":2,\"b\":1}");
        assert_eq!(parse("\"\\ud83d\\ude00\"").unwrap(), json!("😀"));
        assert_eq!(parse(" \n\t\r[ ]\n").unwrap(), json!([]));
    }

    #[test]
    fn nesting_is_capped_rather_than_overflowing_the_stack() {
        let deep = format!("{}{}", "[".repeat(5000), "]".repeat(5000));
        assert_eq!(msg(&deep), "Maximum call stack size exceeded.");
        let fine = format!("{}{}", "[".repeat(900), "]".repeat(900));
        assert!(parse(&fine).is_ok());
    }

    /// Replays what Bun answered for a corpus of mutated documents (see the generator).
    #[test]
    fn matches_bun_on_the_recorded_corpus() {
        // `JSC_JSON_CORPUS=<file>` replays a larger recording of the generator instead.
        let recorded = std::env::var("JSC_JSON_CORPUS").ok().map_or_else(
            || include_str!("../../../../tests/fixtures/jsc-json-corpus.json").to_owned(),
            |path| std::fs::read_to_string(path).expect("corpus file"),
        );
        let corpus: Vec<(String, Option<String>)> = serde_json::from_str(&recorded)
            .expect("corpus is a list of [input, message-or-null]");
        assert!(corpus.len() > 500);
        for (input, expected) in corpus {
            match (parse(&input), expected) {
                (Ok(_), None) => {}
                (Err(got), Some(want)) => assert_eq!(got, want, "for {input:?}"),
                (got, want) => panic!("for {input:?}: got {got:?}, Bun said {want:?}"),
            }
        }
    }
}
