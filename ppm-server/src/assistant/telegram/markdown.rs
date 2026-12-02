//! Markdown an AI wrote, as the HTML subset Telegram accepts, and HTML cut into messages that are each valid on their
//! own (`telegram-html-format.ts`). Everything is escaped before a single tag is added, so text can never become markup.
//! Absolute file/folder paths primed in `path_links` become `<a href="…/files?path=…">` links in both inline code spans
//! and running prose (unprimed paths stay plain text or `<code>`).
use super::path_links;
use crate::notifications::escape_html;
use regex::{Captures, Regex};
use std::sync::LazyLock;

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap()
}
static FENCE_OPEN: LazyLock<Regex> = LazyLock::new(|| re(r"^\s{0,3}(`{3,}|~{3,})\s*([\w+#.-]*)[^\n]*$"));
static HEADING: LazyLock<Regex> = LazyLock::new(|| re(r"^\s{0,3}#{1,6}\s+(.+?)(?:\s+#+)?\s*$"));
static BULLET: LazyLock<Regex> = LazyLock::new(|| re(r"^(\s*)[-*+]\s+(.*)$"));
static TABLE_SEPARATOR: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*\|?\s*:?-+:?\s*(?:\|\s*:?-+:?\s*)*\|?\s*$"));
static CODE_SPAN: LazyLock<Regex> = LazyLock::new(|| re(r"`([^`\n]+)`"));
static MD_LINK: LazyLock<Regex> = LazyLock::new(|| re(r#"!?\[([^\]\n]+)\]\(\s*<?([^)\s>]+)>?(?:\s+"[^"]*")?\s*\)"#));
static BARE_URL: LazyLock<Regex> = LazyLock::new(|| re(r#"\bhttps?://[^\s<>()\x00]*[^\s<>().,;:!?'"\x00]"#));

pub fn markdown_to_telegram_html(md: &str) -> String {
    let source = md.replace("\r\n", "\n").replace('\r', "\n").replace('\0', "");
    let lines: Vec<&str> = source.split('\n').collect();
    let mut out: Vec<String> = vec![];
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if let Some(f) = FENCE_OPEN.captures(line) {
            let marker = f[1].to_owned();
            let mut body = vec![];
            i += 1;
            // An unclosed fence runs to the end, as Markdown renders it.
            while i < lines.len() && !is_fence_close(lines[i], &marker) {
                body.push(lines[i]);
                i += 1;
            }
            i += 1;
            out.push(code_block(&body.join("\n"), f.get(2).map_or("", |m| m.as_str())));
            continue;
        }
        if line.contains('|') && i + 1 < lines.len() && is_table_separator(lines[i + 1]) {
            let mut rows = vec![line];
            i += 2;
            while i < lines.len() && lines[i].contains('|') && !lines[i].trim().is_empty() {
                rows.push(lines[i]);
                i += 1;
            }
            out.push(table_block(&rows));
            continue;
        }
        out.push(format_line(line));
        i += 1;
    }
    out.join("\n")
}

fn is_fence_close(line: &str, marker: &str) -> bool {
    let t = line.trim();
    let first = marker.chars().next().unwrap();
    t.chars().count() >= marker.chars().count() && t.chars().all(|c| c == first)
}

fn is_table_separator(line: &str) -> bool {
    line.contains('|') && line.contains('-') && TABLE_SEPARATOR.is_match(line)
}

fn code_block(code: &str, lang: &str) -> String {
    let body = escape_html(code.trim_end());
    let safe: String = lang.chars().filter(|c| c.is_alphanumeric() || "_+#-".contains(*c)).collect();
    if safe.is_empty() { format!("<pre>{body}</pre>") } else { format!("<pre><code class=\"language-{safe}\">{body}</code></pre>") }
}

/// `^\s{0,3}([-*_])(?:\s*\1){2,}\s*$`
fn is_rule(line: &str) -> bool {
    let rest = line.trim_start_matches(|c: char| c.is_whitespace());
    let lead = line.chars().count() - rest.chars().count();
    if lead > 3 {
        return false;
    }
    let mut marks = rest.chars().filter(|c| !c.is_whitespace());
    let Some(first) = marks.next().filter(|c| "-*_".contains(*c)) else { return false };
    let mut n = 1;
    for c in marks {
        if c != first {
            return false;
        }
        n += 1;
    }
    n >= 3
}

fn format_line(line: &str) -> String {
    if let Some(h) = HEADING.captures(line) {
        // Bold inside bold adds nothing, so a heading's own markers are dropped.
        return format!("<b>{}</b>", format_inline(&h[1].replace("**", "").replace("__", "")));
    }
    if is_rule(line) {
        return "──────────".into();
    }
    if let Some(b) = BULLET.captures(line) {
        return format!("{}• {}", &b[1], format_inline(&b[2]));
    }
    format_inline(line)
}

fn plain_cell(cell: &str) -> String {
    static LINK: LazyLock<Regex> = LazyLock::new(|| re(r"!?\[([^\]\n]*)\]\(([^)\s]+)[^)]*\)"));
    let c = cell.replace("\\|", "|");
    let c = LINK.replace_all(&c, "$1").into_owned();
    c.replace("**", "").replace("__", "").replace("~~", "").replace('`', "").trim().to_owned()
}

fn split_row(line: &str) -> Vec<String> {
    let mut s = line.trim();
    s = s.strip_prefix('|').unwrap_or(s);
    if s.ends_with('|') && !s.ends_with("\\|") {
        s = &s[..s.len() - 1];
    }
    let (mut cells, mut cur, mut prev) = (vec![], String::new(), ' ');
    for c in s.chars() {
        if c == '|' && prev != '\\' {
            cells.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
        prev = c;
    }
    cells.push(cur);
    cells.iter().map(|c| plain_cell(c)).collect()
}

fn table_block(rows: &[&str]) -> String {
    let cells: Vec<Vec<String>> = rows.iter().map(|r| split_row(r)).collect();
    let columns = cells.iter().map(Vec::len).max().unwrap_or(0);
    let width = |s: &str| s.chars().count();
    let widths: Vec<usize> = (0..columns).map(|c| cells.iter().map(|r| r.get(c).map_or(0, |v| width(v))).max().unwrap_or(0).max(1)).collect();
    let render = |r: &Vec<String>| {
        widths
            .iter()
            .enumerate()
            .map(|(c, w)| {
                let v = r.get(c).map_or("", |s| s.as_str());
                format!("{v}{}", " ".repeat(w - width(v)))
            })
            .collect::<Vec<_>>()
            .join(" | ")
            .trim_end()
            .to_owned()
    };
    let mut lines = vec![render(&cells[0]), widths.iter().map(|w| "-".repeat(*w)).collect::<Vec<_>>().join("-|-")];
    lines.extend(cells[1..].iter().map(render));
    format!("<pre>{}</pre>", escape_html(&lines.join("\n")))
}

/// True when every tag in `html` is closed in the order it was opened.
fn is_balanced(html: &str) -> bool {
    static TAG: LazyLock<Regex> = LazyLock::new(|| re(r"<(/?)([a-z-]+)[^>]*>"));
    let mut stack: Vec<String> = vec![];
    for m in TAG.captures_iter(html) {
        if m[1].is_empty() {
            stack.push(m[2].to_owned());
        } else if stack.pop().as_deref() != Some(&m[2]) {
            return false;
        }
    }
    stack.is_empty()
}

/// One emphasis rule: `marker` around text that starts and ends on a non-space. `word_edge` rules (`__`, `_`) need a
/// non-word character outside both markers; `single` rules (`*`, `_`) forbid their own character inside and a
/// doubled one at the edges. Written by hand because Rust's regex has no look-around.
struct Rule {
    marker: &'static str,
    tag: &'static str,
    word_edge: bool,
    single: bool,
}

fn wrap(text: &str, rule: &Rule) -> String {
    let t: Vec<char> = text.chars().collect();
    let m: Vec<char> = rule.marker.chars().collect();
    let mc = m[0];
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut out = String::new();
    let mut p = 0;
    'scan: while p < t.len() {
        let starts = t[p..].starts_with(&m);
        let before_ok = p == 0 || {
            let b = t[p - 1];
            if rule.single { b != '*' && !word(b) } else if rule.word_edge { !word(b) } else { true }
        };
        let a = p + m.len();
        let first_ok = a < t.len() && !t[a].is_whitespace() && (!rule.single || t[a] != mc) && (!rule.single || mc != '_' || t[a] != '_');
        if starts && before_ok && first_ok {
            let mut e = a;
            while e < t.len() {
                let c = t[e];
                if c == '\n' || (rule.single && c == mc) {
                    break;
                }
                e += 1;
                // The inner text is t[a..e]; it must end on a non-space (and, for singles, not on a marker).
                if !t[e - 1].is_whitespace() && t[e..].starts_with(&m) {
                    let after = e + m.len();
                    let after_ok = after >= t.len() || if rule.single { t[after] != '*' && !word(t[after]) } else if rule.word_edge { !word(t[after]) } else { true };
                    if after_ok {
                        let inner: String = t[a..e].iter().collect();
                        let whole: String = t[p..after].iter().collect();
                        out.push_str(&if is_balanced(&inner) { format!("<{0}>{inner}</{0}>", rule.tag) } else { whole });
                        p = after;
                        continue 'scan;
                    }
                }
            }
        }
        out.push(t[p]);
        p += 1;
    }
    out
}

/// Checked paths in prose as links (a placeholder holds each), the rest left as it was.
fn link_checked_paths(text: &str, hold: &mut impl FnMut(String) -> String) -> String {
    let hits = path_links::find_paths_in_text(text);
    if hits.is_empty() {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0usize;
    for hit in hits {
        let Some(link) = path_links::telegram_path_link(&hit.path) else {
            continue;
        };
        out.push_str(&text[at..hit.start]);
        out.push_str(&hold(format!(
            "<a href=\"{}\">{}</a>",
            escape_html(&link),
            escape_html(&text[hit.start..hit.end])
        )));
        at = hit.end;
    }
    out.push_str(&text[at..]);
    out
}

/// One line of prose. Code spans, links, bare URLs and primed local paths are rendered first and parked behind
/// placeholders, so the emphasis rules below cannot reach into them (an `_` in a URL or path is not an italic marker).
fn format_inline(line: &str) -> String {
    let mut slots: Vec<String> = vec![];
    let mut hold = |html: String| {
        slots.push(html);
        format!("\0{}\0", slots.len() - 1)
    };
    let s = CODE_SPAN
        .replace_all(line, |c: &Captures| {
            let code = &c[1];
            // A checked path in a code span is a link instead: Telegram keeps no other entity inside code.
            let link = path_links::inline_code_path(code).and_then(|(p, _)| path_links::telegram_path_link(&p));
            hold(match link {
                Some(href) => format!("<a href=\"{}\">{}</a>", escape_html(&href), escape_html(code)),
                None => format!("<code>{}</code>", escape_html(code)),
            })
        })
        .into_owned();
    let s = MD_LINK
        .replace_all(&s, |c: &Captures| {
            let text = c[1].replace("**", "").replace("__", "").replace("~~", "");
            let text = text.trim();
            let url = &c[2];
            hold(if text == url || text.is_empty() { escape_html(url) } else { format!("{} ({})", escape_html(text), escape_html(url)) })
        })
        .into_owned();
    let s = BARE_URL.replace_all(&s, |c: &Captures| hold(escape_html(&c[0]))).into_owned();
    let s = link_checked_paths(&s, &mut hold);
    let mut s = escape_html(&s);
    for rule in [
        Rule { marker: "**", tag: "b", word_edge: false, single: false },
        Rule { marker: "__", tag: "b", word_edge: true, single: false },
        Rule { marker: "~~", tag: "s", word_edge: false, single: false },
        Rule { marker: "*", tag: "i", word_edge: false, single: true },
        Rule { marker: "_", tag: "i", word_edge: true, single: true },
    ] {
        s = wrap(&s, &rule);
    }
    static SLOT: LazyLock<Regex> = LazyLock::new(|| re(r"\x00(\d+)\x00"));
    SLOT.replace_all(&s, |c: &Captures| slots[c[1].parse::<usize>().unwrap()].clone()).into_owned()
}

#[derive(Clone)]
struct OpenTag {
    name: String,
    open: String,
}
fn closers(stack: &[OpenTag]) -> String {
    stack.iter().rev().map(|t| format!("</{}>", t.name)).collect()
}
fn openers(stack: &[OpenTag]) -> String {
    stack.iter().map(|t| t.open.as_str()).collect()
}
fn next_stack(stack: &[OpenTag], token: &str) -> Vec<OpenTag> {
    let mut s = stack.to_vec();
    if !token.starts_with('<') {
        return s;
    }
    if token.as_bytes().get(1) == Some(&b'/') {
        let name = token[2..token.len() - 1].trim().to_ascii_lowercase();
        if let Some(at) = s.iter().rposition(|t| t.name == name) {
            s.truncate(at);
        }
        return s;
    }
    static NAME: LazyLock<Regex> = LazyLock::new(|| re(r"^<([a-zA-Z][\w-]*)"));
    if let Some(n) = NAME.captures(token) {
        s.push(OpenTag { name: n[1].to_ascii_lowercase(), open: token.to_owned() });
    }
    s
}

fn u16len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Telegram HTML as plain text: what is resent when Telegram refuses the HTML.
pub fn strip_telegram_html(html: &str) -> String {
    super::client::strip_html(html)
}

/// Cut HTML into messages of at most `max` UTF-16 units. A cut never lands inside a tag or an entity; it prefers a
/// line break, then a space, past the first 30% of the message. Tags open at the cut are closed at the end of one
/// message and opened again at the start of the next. Messages with no visible text are dropped.
pub fn split_telegram_html(html: &str, max: usize) -> Vec<String> {
    let mut chunks: Vec<String> = vec![];
    let mut push = |c: String| {
        if !strip_telegram_html(&c).trim().is_empty() {
            chunks.push(c);
        }
    };
    if u16len(html) <= max {
        push(html.to_owned());
        return chunks;
    }
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| re(r"<[^>]*>|&#?\w+;|(?s:.)"));
    #[derive(Clone)]
    struct Cut {
        byte: usize,
        units: usize,
        stack: Vec<OpenTag>,
    }
    let (mut stack, mut cur, mut cur_units, mut body_start) = (Vec::<OpenTag>::new(), String::new(), 0usize, 0usize);
    let (mut last_line, mut last_space): (Option<Cut>, Option<Cut>) = (None, None);
    for m in TOKEN.find_iter(html) {
        let token = m.as_str();
        let after = next_stack(&stack, token);
        let tu = u16len(token);
        while cur_units > body_start && cur_units + tu + u16len(&closers(&after)) > max {
            let min_pos = body_start + (max as f64 * 0.3).floor() as usize;
            let cut = last_line.clone().filter(|c| c.units >= min_pos).or(last_space.clone().filter(|c| c.units >= min_pos));
            if let Some(c) = cut {
                push(format!("{}{}", &cur[..c.byte], closers(&c.stack)));
                let reopen = openers(&c.stack);
                cur = format!("{reopen}{}", &cur[c.byte..]);
                cur_units = u16len(&cur);
                body_start = u16len(&reopen);
            } else {
                push(format!("{cur}{}", closers(&stack)));
                cur = openers(&stack);
                cur_units = u16len(&cur);
                body_start = cur_units;
            }
            last_line = None;
            last_space = None;
        }
        cur.push_str(token);
        cur_units += tu;
        stack = after;
        if token == "\n" {
            last_line = Some(Cut { byte: cur.len(), units: cur_units, stack: stack.clone() });
        } else if token == " " {
            last_space = Some(Cut { byte: cur.len(), units: cur_units, stack: stack.clone() });
        }
    }
    push(format!("{cur}{}", closers(&stack)));
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prose_code_links_and_lists() {
        let md = "# Title **x**\n\nSome **bold**, *italic*, _also_, ~~gone~~ and `a<b` code.\n- item one\n  * nested **b**\n---\nsee [docs](https://x.io/a_b_c) or https://y.io/p_q_r.\n```rust\nlet a = 1 < 2;\n```\n";
        assert_eq!(
            markdown_to_telegram_html(md),
            "<b>Title x</b>\n\nSome <b>bold</b>, <i>italic</i>, <i>also</i>, <s>gone</s> and <code>a&lt;b</code> code.\n• item one\n  • nested <b>b</b>\n──────────\nsee docs (https://x.io/a_b_c) or https://y.io/p_q_r.\n<pre><code class=\"language-rust\">let a = 1 &lt; 2;</code></pre>\n"
        );
    }
    #[test]
    fn markup_in_text_never_becomes_markup_and_snake_case_is_not_italic() {
        assert_eq!(markdown_to_telegram_html("<b>hi</b> & snake_case_name and 2*3*4"), "&lt;b&gt;hi&lt;/b&gt; &amp; snake_case_name and 2*3*4");
        assert_eq!(markdown_to_telegram_html("**a <i>b** c</i>"), "<b>a &lt;i&gt;b</b> c&lt;/i&gt;");
    }
    #[test]
    fn a_table_becomes_an_aligned_pre() {
        let t = markdown_to_telegram_html("| a | **bb** |\n|---|---|\n| ccc | d |");
        assert_eq!(t, "<pre>a   | bb\n----|---\nccc | d</pre>");
    }
    #[test]
    fn long_html_is_cut_into_valid_messages() {
        let html = format!("<b>{}</b>", "word ".repeat(1000));
        let parts = split_telegram_html(&html, 4000);
        assert!(parts.len() >= 2);
        for p in &parts {
            assert!(u16len(p) <= 4000, "{}", u16len(p));
            assert!(p.starts_with("<b>") && p.ends_with("</b>"), "{p:?}");
        }
        let joined: String = parts.iter().map(|p| strip_telegram_html(p)).collect::<Vec<_>>().join("");
        assert_eq!(joined.split_whitespace().count(), 1000);
        assert_eq!(split_telegram_html("   ", 10), Vec::<String>::new());
        let multi = "é".repeat(5000);
        assert!(split_telegram_html(&multi, 4000).iter().all(|p| u16len(p) <= 4000));
    }

    #[test]
    fn primed_paths_become_links_in_prose_and_inline_code_while_unprimed_stay_plain() {
        let now = crate::notifications::now_ms();
        let file = "/tmp/ppm-md-test/file_name.rs";
        let spaced = "/tmp/ppm-md-test/my folder/a+b (1).txt";
        let ampersand = "/tmp/ppm-md-test/a&b.txt";
        let unprimed = "/tmp/ppm-md-test/not-primed.txt";
        let href1 = path_links::file_browser_link("http://localhost:8303", file);
        let href2 = path_links::file_browser_link("http://localhost:8303", spaced);
        let href_amp = path_links::file_browser_link("http://localhost:8303", ampersand);
        path_links::cache_set(file.into(), Some(href1.clone()), now);
        path_links::cache_set(spaced.into(), Some(href2.clone()), now);
        path_links::cache_set(ampersand.into(), Some(href_amp), now);

        let md = format!(
            "Check `{spaced}:12` and ({file}:42), skip `{ampersand}`, `{unprimed}` and {unprimed}."
        );
        let html = markdown_to_telegram_html(&md);
        assert_eq!(
            html,
            format!(
                "Check <a href=\"{}\">/tmp/ppm-md-test/my folder/a+b (1).txt:12</a> and (<a href=\"{}\">{file}:42</a>), skip <code>/tmp/ppm-md-test/a&amp;b.txt</code>, <code>{unprimed}</code> and {unprimed}.",
                escape_html(&href2),
                escape_html(&href1),
            )
        );
    }
}
