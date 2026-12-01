//! Finds and rewrites custom-property declarations of top-level `:root` / `html` rules in a
//! stylesheet, touching nothing else (TS `css-root-vars-patch.ts` and `css-root-selector.ts`).
//!
//! It is a scanner, not a CSS parser. Offsets are `char` indices into the text given, which is
//! all the logic needs: every character it looks for is one code unit, and JavaScript's `\s` is
//! reproduced by [`js_space`].
use super::inline_style::js_space;

#[derive(Debug, Clone)]
pub(super) struct RootVar {
    pub name: String,
    pub value_start: usize,
    pub value_end: usize,
    pub conditional: bool,
    pub at_rule: Option<String>,
    pub exclusive: bool,
    pub important: bool,
}

pub(super) struct Scan {
    pub declarations: Vec<RootVar>,
    /// False when the text ends inside a comment, string, block or rule prelude.
    pub ends_clean: bool,
}

const GROUPING_AT_RULES: [&str; 7] = ["media", "supports", "layer", "container", "document", "scope", "starting-style"];

fn js_trim(s: &str) -> &str {
    s.trim_matches(js_space)
}

/// Whether a selector targets the root: only a list entry that is exactly `:root` or `html`.
pub(super) fn root_selector_kind(selector: &str) -> (bool, bool) {
    let chars: Vec<char> = selector.chars().collect();
    // Comments become one space each.
    let mut plain = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
            if let Some(close) = (i + 2..chars.len().saturating_sub(1)).find(|&k| chars[k] == '*' && chars[k + 1] == '/') {
                plain.push(' ');
                i = close + 2;
                continue;
            }
        }
        plain.push(chars[i]);
        i += 1;
    }
    let mut parts: Vec<String> = Vec::new();
    let (mut depth, mut cur) = (0i32, String::new());
    for c in plain.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    parts.push(cur);
    let names: Vec<String> = parts
        .iter()
        .map(|p| {
            let mut out = String::new();
            let mut in_space = false;
            for c in js_trim(p).chars() {
                if js_space(c) {
                    if !in_space {
                        out.push(' ');
                    }
                    in_space = true;
                } else {
                    in_space = false;
                    out.push(c);
                }
            }
            out.to_lowercase()
        })
        .collect();
    let root = names.iter().any(|n| n == ":root" || n == "html");
    (root, root && names.len() == 1)
}

struct Scanner {
    css: Vec<char>,
    clean: bool,
    out: Vec<RootVar>,
}

#[derive(Clone)]
struct Ctx {
    at_rule: Option<String>,
    exclusive: bool,
}

fn closer(c: char) -> Option<char> {
    match c {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        _ => None,
    }
}
fn name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

impl Scanner {
    fn len(&self) -> usize {
        self.css.len()
    }
    fn at(&self, i: usize) -> Option<char> {
        self.css.get(i).copied()
    }
    fn starts(&self, i: usize, s: &str) -> bool {
        s.chars().enumerate().all(|(k, c)| self.at(i + k) == Some(c))
    }
    fn skip_comment(&mut self, i: usize) -> usize {
        let mut k = i + 2;
        while k + 1 < self.len() {
            if self.css[k] == '*' && self.css[k + 1] == '/' {
                return k + 2;
            }
            k += 1;
        }
        self.clean = false;
        self.len()
    }
    fn skip_string(&mut self, i: usize) -> usize {
        let quote = self.css[i];
        let mut j = i + 1;
        while j < self.len() {
            let c = self.css[j];
            if c == '\\' {
                j += 1;
            } else if c == quote {
                return j + 1;
            } else if c == '\n' {
                return j;
            }
            j += 1;
        }
        self.clean = false;
        self.len()
    }
    /// An unquoted `url(`: `/url\(\s*[^\s"')]/i` at `i`.
    fn unquoted_url(&self, i: usize) -> bool {
        if !(self.at(i).is_some_and(|c| c == 'u' || c == 'U')
            && self.at(i + 1).is_some_and(|c| c == 'r' || c == 'R')
            && self.at(i + 2).is_some_and(|c| c == 'l' || c == 'L')
            && self.at(i + 3) == Some('('))
        {
            return false;
        }
        let mut k = i + 4;
        while self.at(k).is_some_and(js_space) {
            k += 1;
        }
        self.at(k).is_some_and(|c| !js_space(c) && !matches!(c, '"' | '\'' | ')'))
    }
    /// Index of the first `stops` character outside comments, strings and nested brackets.
    fn scan_until(&mut self, from: usize, stops: &str) -> usize {
        let mut stack: Vec<char> = Vec::new();
        let mut i = from;
        let len = self.len();
        while i < len {
            let c = self.css[i];
            if c == '/' && self.at(i + 1) == Some('*') {
                i = self.skip_comment(i);
                continue;
            }
            if c == '"' || c == '\'' {
                i = self.skip_string(i);
                continue;
            }
            if c == '\\' {
                if i + 1 >= len {
                    self.clean = false;
                }
                i += 2;
                continue;
            }
            if stack.is_empty() && stops.contains(c) {
                return i;
            }
            if (c == 'u' || c == 'U') && self.unquoted_url(i) && !(i > 0 && (name_char(self.css[i - 1]))) {
                let Some(close) = (i + 4..len).find(|&k| self.css[k] == ')') else {
                    self.clean = false;
                    return len;
                };
                i = close + 1;
                continue;
            }
            if let Some(end) = closer(c) {
                stack.push(end);
            } else if stack.last() == Some(&c) {
                stack.pop();
            }
            i += 1;
        }
        if !stack.is_empty() {
            self.clean = false;
        }
        len
    }
    fn block_end(&mut self, open: usize) -> usize {
        let end = self.scan_until(open + 1, "}");
        if end >= self.len() {
            self.clean = false;
        }
        end
    }
    fn skip_space(&mut self, mut i: usize, end: usize) -> usize {
        while i < end {
            let c = self.css[i];
            if js_space(c) {
                i += 1;
            } else if self.starts(i, "/*") {
                i = self.skip_comment(i);
            } else if self.starts(i, "<!--") {
                i += 4;
            } else if self.starts(i, "-->") {
                i += 3;
            } else {
                break;
            }
        }
        i
    }

    fn declaration(&mut self, start: usize, end: usize, ctx: &Ctx) {
        // /^--[A-Za-z0-9_-]+/ over the first 200 characters.
        let limit = end.min(start + 200).min(self.len());
        if !(self.starts(start, "--") && start + 2 <= limit) {
            return;
        }
        let mut n = start + 2;
        while n < limit && name_char(self.css[n]) {
            n += 1;
        }
        if n == start + 2 {
            return;
        }
        let name: String = self.css[start..n].iter().collect();
        let colon = self.skip_space(n, end);
        if self.at(colon) != Some(':') {
            return;
        }
        let (mut first, mut last) = (None::<usize>, colon + 1);
        let mut k = colon + 1;
        while k < end {
            if self.starts(k, "/*") {
                k = self.skip_comment(k);
                continue;
            }
            if js_space(self.css[k]) {
                k += 1;
                continue;
            }
            if first.is_none() {
                first = Some(k);
            }
            k = if self.css[k] == '"' || self.css[k] == '\'' { self.skip_string(k) } else { k + 1 };
            last = k.min(end);
        }
        let value_start = first.unwrap_or(colon + 1);
        let mut value_end = if first.is_none() { colon + 1 } else { last };
        // /!\s*important$/i on the value text.
        let slice: Vec<char> = self.css[value_start.min(self.len())..value_end.min(self.len())].to_vec();
        let mut important = false;
        let word: Vec<char> = "important".chars().collect();
        if slice.len() >= word.len() && slice[slice.len() - word.len()..].iter().zip(&word).all(|(a, b)| a.to_ascii_lowercase() == *b) {
            let mut q = slice.len() - word.len();
            while q > 0 && js_space(slice[q - 1]) {
                q -= 1;
            }
            if q > 0 && slice[q - 1] == '!' {
                important = true;
                value_end -= slice.len() - (q - 1);
                while value_end > value_start && js_space(self.css[value_end - 1]) {
                    value_end -= 1;
                }
            }
        }
        self.out.push(RootVar {
            name,
            value_start,
            value_end,
            conditional: ctx.at_rule.is_some(),
            at_rule: ctx.at_rule.clone(),
            exclusive: ctx.exclusive,
            important,
        });
    }

    /// `/^--[A-Za-z0-9_-]+\s*:/` over the text.
    fn custom_property_head(&self, from: usize, to: usize) -> bool {
        if !self.starts(from, "--") {
            return false;
        }
        let mut k = from + 2;
        let first = k;
        while k < to && name_char(self.css[k]) {
            k += 1;
        }
        if k == first {
            return false;
        }
        while k < to && js_space(self.css[k]) {
            k += 1;
        }
        k < to && self.css[k] == ':'
    }

    fn declarations(&mut self, start: usize, end: usize, ctx: &Ctx) {
        let mut i = start;
        while i < end {
            i = self.skip_space(i, end);
            if self.at(i) == Some(';') {
                i += 1;
                continue;
            }
            if i >= end {
                break;
            }
            let mut stop = self.scan_until(i, ";{}").min(end);
            if self.at(stop) == Some('{') {
                let close = self.block_end(stop);
                // A custom property may hold a `{}` block as its value; anything else is a nested rule.
                if !self.custom_property_head(i, stop) {
                    i = close + 1;
                    continue;
                }
                stop = self.scan_until(close + 1, ";}").min(end);
            }
            self.declaration(i, stop, ctx);
            i = stop;
        }
    }

    fn rules(&mut self, start: usize, end: usize, at_rule: Option<String>) {
        let len = self.len();
        let mut i = start;
        while i < end {
            i = self.skip_space(i, end);
            if i >= end {
                break;
            }
            if matches!(self.at(i), Some('}') | Some(';')) {
                i += 1;
                continue;
            }
            let stop = self.scan_until(i, if self.at(i) == Some('@') { "{;" } else { "{" });
            if stop >= end {
                // A prelude with nothing after it: text appended now would join it.
                if stop >= len {
                    self.clean = false;
                }
                break;
            }
            if self.at(stop) == Some(';') {
                i = stop + 1;
                continue;
            }
            let close = self.block_end(stop);
            if self.at(i) == Some('@') {
                let mut k = i + 1;
                while k < stop && (self.css[k].is_ascii_alphabetic() || self.css[k] == '-') {
                    k += 1;
                }
                let name: String = self.css[i + 1..k].iter().collect::<String>().to_lowercase();
                if GROUPING_AT_RULES.contains(&name.as_str()) {
                    self.rules(stop + 1, close, Some(format!("@{name}")));
                }
            } else {
                let selector: String = self.css[i..stop].iter().collect();
                let (root, exclusive) = root_selector_kind(&selector);
                if root {
                    self.declarations(stop + 1, close, &Ctx { at_rule: at_rule.clone(), exclusive });
                }
            }
            i = close + 1;
        }
    }
}

pub(super) fn scan_root_vars(css: &str) -> Scan {
    let mut s = Scanner { css: css.chars().collect(), clean: true, out: Vec::new() };
    let len = s.len();
    s.rules(0, len, None);
    Scan { declarations: s.out, ends_clean: s.clean }
}

/// `css` with one declaration's value replaced; every other character kept.
pub(super) fn replace_value(css: &str, value_start: usize, value_end: usize, value: &str) -> String {
    let chars: Vec<char> = css.chars().collect();
    let mut out: String = chars[..value_start.min(chars.len())].iter().collect();
    out.push_str(value);
    out.extend(&chars[value_end.min(chars.len())..]);
    out
}

/// `css` with a new `:root { ... }` block after its last rule (before trailing whitespace), or
/// `None` when the text does not end cleanly.
pub(super) fn append_root_block(css: &str, values: &[(String, String)]) -> Option<String> {
    if values.is_empty() {
        return Some(css.to_owned());
    }
    if !scan_root_vars(css).ends_clean {
        return None;
    }
    let eol = if css.contains("\r\n") { "\r\n" } else { "\n" };
    let body: String = values.iter().map(|(n, v)| format!("  {n}: {v};{eol}")).collect();
    let block = format!(":root {{{eol}{body}}}");
    let chars: Vec<char> = css.chars().collect();
    let mut cut = chars.len();
    while cut > 0 && js_space(chars[cut - 1]) {
        cut -= 1;
    }
    let head: String = chars[..cut].iter().collect();
    let tail: String = chars[cut..].iter().collect();
    let sep = if head.is_empty() { String::new() } else { format!("{eol}{eol}") };
    let end = if tail.is_empty() { eol.to_owned() } else { tail };
    Some(format!("{head}{sep}{block}{end}"))
}
