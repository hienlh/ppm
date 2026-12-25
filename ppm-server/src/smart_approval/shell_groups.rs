//! Groups inside a shell command (`( … )`, `$( … )`, `` `…` ``, PowerShell's `{ … }`, `@{ … }`, `@( … )`): where one
//! ends, and the markers the splitter puts around the commands inside one.
//!
//! The commands inside a group are judged like any other, and the group itself stands as one unknown word
//! ([`GROUP_WORD`]) in the command around it, so `Remove-Item build, @{}, C:\x` keeps `C:\x` as its target and
//! `Remove-Item @('C:\x')` has an unknown target. The markers tell the hard limits whether a `cd` inside the group
//! reaches the commands after it: a bash subshell's never does; PowerShell's blocks and subexpressions may.

use super::shell_words::Dialect;

/// The word a group leaves in the command around it. It holds `$`, so a delete target or program made of it is
/// unknown: never a name inside the project.
pub(crate) const GROUP_WORD: &str = "$()";
/// Opens a group whose folder changes do not reach the commands after it (a bash subshell, `$( … )`).
pub(crate) const MARK_OPEN_SUBSHELL: &str = "\u{1}(";
/// Opens a group whose folder changes may reach the commands after it (PowerShell's blocks and subexpressions).
pub(crate) const MARK_OPEN_INLINE: &str = "\u{1}{";
/// Closes the group the last open marker opened.
pub(crate) const MARK_CLOSE: &str = "\u{1})";
/// Groups nested deeper than [`MAX_GROUP_DEPTH`]: not split further, so the command fails closed.
pub(crate) const MARK_TOO_DEEP: &str = "\u{1}!";
pub(crate) const MAX_GROUP_DEPTH: usize = 16;

/// Whether a one-word command is one of the splitter's markers.
pub(crate) fn is_marker(words: &[String]) -> bool {
    words.len() == 1 && words[0].starts_with('\u{1}')
}

/// The index of the character that closes the group opened at `open` (`(` or `{`), honoring the dialect's quotes and
/// escapes and nested groups of the same kind; `None` when it is never closed.
pub(crate) fn find_close(chars: &[char], open: usize, dialect: Dialect) -> Option<usize> {
    let (opener, closer) = match chars[open] {
        '(' => ('(', ')'),
        '{' => ('{', '}'),
        _ => return None,
    };
    let mut depth = 1usize;
    let mut quote: Option<char> = None;
    let mut heredocs: Vec<(String, bool)> = Vec::new();
    let mut i = open + 1;
    while i < chars.len() {
        let ch = chars[i];
        if quote.is_none() && dialect == Dialect::Bash {
            if let Some((delim, strip, next)) = heredoc_at(chars, i) {
                heredocs.push((delim, strip));
                i = next;
                continue;
            }
            if ch == '\n' && !heredocs.is_empty() {
                for (delim, strip) in heredocs.drain(..) {
                    i = skip_heredoc(chars, i, &delim, strip);
                }
                continue;
            }
        }
        if let Some(q) = quote {
            if escape_at(chars, i, dialect, Some(q)) {
                i += 2;
                continue;
            }
            if ch == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if escape_at(chars, i, dialect, None) {
            i += 2;
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch == opener {
            depth += 1;
        } else if ch == closer {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// Bash's `<<WORD`, `<<-WORD`, `<<'WORD'` or `<<"WORD"` at `i` (its first `<`): the delimiter, whether the body's
/// leading tabs are stripped, and the index after the delimiter word. Not `<<<` (a here-string).
pub(crate) fn heredoc_at(chars: &[char], i: usize) -> Option<(String, bool, usize)> {
    if chars.get(i) != Some(&'<') || chars.get(i + 1) != Some(&'<') || chars.get(i + 2) == Some(&'<') {
        return None;
    }
    if i > 0 && chars[i - 1] == '<' {
        return None;
    }
    let mut j = i + 2;
    let strip = chars.get(j) == Some(&'-');
    if strip {
        j += 1;
    }
    while chars.get(j).is_some_and(|c| *c == ' ' || *c == '\t') {
        j += 1;
    }
    let mut delim = String::new();
    while let Some(&c) = chars.get(j) {
        if c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')' | '<' | '>') {
            break;
        }
        if c == '\'' || c == '"' {
            j += 1;
            while let Some(&d) = chars.get(j) {
                if d == c {
                    break;
                }
                delim.push(d);
                j += 1;
            }
            j += 1;
            continue;
        }
        if c == '\\' {
            j += 1;
        }
        if let Some(&d) = chars.get(j) {
            delim.push(d);
        }
        j += 1;
    }
    (!delim.is_empty()).then_some((delim, strip, j.min(chars.len())))
}

/// Where the heredoc body that starts after the newline at `newline` ends: the index of the newline after its
/// delimiter line (or the end). The body is text, never commands.
pub(crate) fn skip_heredoc(chars: &[char], newline: usize, delim: &str, strip: bool) -> usize {
    let mut start = newline + 1;
    while start < chars.len() {
        let end = (start..chars.len()).find(|&k| chars[k] == '\n').unwrap_or(chars.len());
        let line: String = chars[start..end].iter().collect();
        let line = line.trim_end_matches('\r');
        let line = if strip { line.trim_start_matches('\t') } else { line };
        if line == delim {
            return end;
        }
        start = end + 1;
    }
    chars.len()
}

/// The index of the backtick that closes bash's `` `…` `` opened at `open`; `None` when it is never closed.
pub(crate) fn find_backtick_close(chars: &[char], open: usize) -> Option<usize> {
    let mut i = open + 1;
    while i < chars.len() {
        if chars[i] == '\\' {
            i += 2;
            continue;
        }
        if chars[i] == '`' {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Whether `chars[i]` escapes the next character: bash's `\` (not inside `'…'`), PowerShell's backtick (not inside
/// `'…'`).
fn escape_at(chars: &[char], i: usize, dialect: Dialect, quote: Option<char>) -> bool {
    if i + 1 >= chars.len() || quote == Some('\'') {
        return false;
    }
    match dialect {
        Dialect::Bash => chars[i] == '\\',
        Dialect::PowerShell => chars[i] == '`',
        Dialect::Cmd => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(s: &str, open: usize, d: Dialect) -> Option<usize> {
        find_close(&s.chars().collect::<Vec<_>>(), open, d)
    }

    #[test]
    fn closes_skip_quotes_escapes_and_nested_groups() {
        assert_eq!(close("(a (b) c)", 0, Dialect::Bash), Some(8));
        assert_eq!(close("(a ')' c)", 0, Dialect::Bash), Some(8));
        assert_eq!(close(r"(a \) c)", 0, Dialect::Bash), Some(7));
        assert_eq!(close("{ '}' `} }", 0, Dialect::PowerShell), Some(9));
        assert_eq!(close("(never", 0, Dialect::Bash), None);
        assert_eq!(find_backtick_close(&"`a \\` b`".chars().collect::<Vec<_>>(), 0), Some(7));
        // A heredoc body is skipped: its apostrophe and `)` do not count.
        let s = "(cat <<'EOF'\ndon't ) stop\nEOF\n) tail";
        assert_eq!(close(s, 0, Dialect::Bash), s.find(") tail"));
    }

    #[test]
    fn heredoc_delimiters() {
        let at = |s: &str| heredoc_at(&s.chars().collect::<Vec<_>>(), 0).map(|(d, strip, _)| (d, strip));
        assert_eq!(at("<<EOF x"), Some(("EOF".into(), false)));
        assert_eq!(at("<<-'END'"), Some(("END".into(), true)));
        assert_eq!(at("<< \"A B\""), Some(("A B".into(), false)));
        assert_eq!(at("<<< x"), None);
    }
}
