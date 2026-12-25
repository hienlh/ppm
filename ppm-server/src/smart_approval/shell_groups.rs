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
/// Syntax the splitter is not sure of (an odd heredoc, `${ … }` holding blanks or quotes, `$'…'` with escapes, a
/// PowerShell here-string that runs `$( … )`): the command fails closed rather than be read further.
pub(crate) const MARK_UNREADABLE: &str = "\u{1}?";
/// A PowerShell script block `{ … }` standing where an argument would: unknown as a target, but a block run by `&`
/// is judged by its commands, not as an unknown program.
pub(crate) const BLOCK_WORD: &str = "${}";
pub(crate) const MAX_GROUP_DEPTH: usize = 16;

/// Whether a one-word command is one of the splitter's markers.
pub(crate) fn is_marker(words: &[String]) -> bool {
    words.len() == 1 && words[0].starts_with('\u{1}')
}

/// The index of the character that closes the group opened at `open` (`(` or `{`); `None` when it is never closed.
/// It reads the text by the same rules as the splitter: the dialect's quotes and escapes, `$( … )` and backticks inside
/// double quotes, bash's `$'…'`, heredocs and `#` comments, PowerShell's here-strings and `<# … #>` comments.
pub(crate) fn find_close(chars: &[char], open: usize, dialect: Dialect) -> Option<usize> {
    find_close_at(chars, open, dialect, 0)
}

/// Substitutions nested inside quotes deeper than this are not followed: the group then runs to the end of the text.
const MAX_SCAN_DEPTH: usize = 64;

fn find_close_at(chars: &[char], open: usize, dialect: Dialect, nesting: usize) -> Option<usize> {
    if nesting > MAX_SCAN_DEPTH {
        return None;
    }
    let (opener, closer) = match chars[open] {
        '(' => ('(', ')'),
        '{' => ('{', '}'),
        _ => return None,
    };
    let bash = dialect == Dialect::Bash;
    let ps = dialect == Dialect::PowerShell;
    let mut depth = 1usize;
    let mut heredocs: Vec<(String, bool)> = Vec::new();
    // Inside bash's `$[ … ]` or `${ … }`, `<<` is no heredoc.
    let mut expansion = 0usize;
    let mut word_start = true;
    // In a comment, quotes and `<<` are plain characters; brackets still count (a group closed early only leaves
    // more text to the splitter).
    let mut comment: Option<char> = None;
    let mut i = open + 1;
    while i < chars.len() {
        let ch = chars[i];
        if let Some(end) = comment {
            if (end == '\n' && ch == '\n') || (end == '>' && ch == '#' && chars.get(i + 1) == Some(&'>')) {
                comment = None;
            }
        } else {
            if escape_at(chars, i, dialect, None) {
                i += 2;
                word_start = false;
                continue;
            }
            if (bash || ps) && ch == '#' && word_start {
                comment = Some('\n');
                i += 1;
                continue;
            }
            if ps && word_start && ch == '<' && chars.get(i + 1) == Some(&'#') {
                comment = Some('>');
                i += 2;
                continue;
            }
            if bash && expansion == 0 {
                if let Some(start) = heredoc_at(chars, i) {
                    heredocs.push((start.delim, start.strip));
                    i = start.next;
                    continue;
                }
            }
            if bash && ch == '\n' && !heredocs.is_empty() {
                for (delim, strip) in std::mem::take(&mut heredocs) {
                    i = skip_heredoc(chars, i, &delim, strip).0;
                }
                continue;
            }
            if bash && ch == '$' && matches!(chars.get(i + 1), Some('[' | '{')) {
                expansion += 1;
                i += 2;
                word_start = false;
                continue;
            }
            if bash && matches!(ch, ']' | '}') && expansion > 0 {
                expansion -= 1;
            }
            if let Some(next) = skip_quoted(chars, i, dialect, nesting, word_start) {
                i = next;
                word_start = false;
                continue;
            }
        }
        if ch == opener {
            depth += 1;
        } else if ch == closer {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        word_start = ch.is_whitespace() || matches!(ch, ';' | '|' | '&' | '(' | ')' | '{' | '}');
        i += 1;
    }
    None
}

/// When a quoted run starts at `i` (`'…'`, `"…"` with its substitutions, bash's `` `…` `` and `$'…'`, PowerShell's
/// here-strings `@" … "@` / `@' … '@` at the start of a word), the index just after it (the end of the text when it
/// never closes).
pub(crate) fn skip_quoted(chars: &[char], i: usize, dialect: Dialect, nesting: usize, word_start: bool) -> Option<usize> {
    let ch = chars[i];
    let bash = dialect == Dialect::Bash;
    let ps = dialect == Dialect::PowerShell;
    if dialect == Dialect::Cmd {
        return (ch == '"').then(|| (i + 1..chars.len()).find(|&k| chars[k] == '"').map_or(chars.len(), |k| k + 1));
    }
    if ps && word_start && ch == '@' && matches!(chars.get(i + 1), Some('"' | '\'')) {
        if let Some(end) = here_string_end(chars, i) {
            return Some(end);
        }
    }
    if bash && ch == '$' && chars.get(i + 1) == Some(&'\'') {
        return Some(ansi_c_end(chars, i + 1));
    }
    if bash && ch == '`' {
        return Some(find_backtick_close(chars, i).map_or(chars.len(), |k| k + 1));
    }
    if ch == '\'' {
        return Some((i + 1..chars.len()).find(|&k| chars[k] == '\'').map_or(chars.len(), |k| k + 1));
    }
    if ch != '"' {
        return None;
    }
    let mut j = i + 1;
    while j < chars.len() {
        let c = chars[j];
        if (bash && c == '\\') || (ps && c == '`') {
            j += 2;
            continue;
        }
        if c == '$' && chars.get(j + 1) == Some(&'(') {
            j = find_close_at(chars, j + 1, dialect, nesting + 1).map_or(chars.len(), |k| k + 1);
            continue;
        }
        if bash && c == '`' {
            j = find_backtick_close(chars, j).map_or(chars.len(), |k| k + 1);
            continue;
        }
        if c == '"' {
            return Some(j + 1);
        }
        j += 1;
    }
    Some(chars.len())
}

/// The index of the newline that ends the line `i` is on (or the end).
pub(crate) fn line_end(chars: &[char], i: usize) -> usize {
    (i..chars.len()).find(|&k| chars[k] == '\n').unwrap_or(chars.len())
}

/// The index just after PowerShell's `<# … #>` comment starting at `i`.
pub(crate) fn block_comment_end(chars: &[char], i: usize) -> usize {
    (i + 2..chars.len()).find(|&k| chars[k] == '#' && chars.get(k + 1) == Some(&'>')).map_or(chars.len(), |k| k + 2)
}

/// The index just after bash's `$'…'` whose `'` is at `quote` (`\` escapes inside it).
pub(crate) fn ansi_c_end(chars: &[char], quote: usize) -> usize {
    let mut k = quote + 1;
    while k < chars.len() {
        match chars[k] {
            '\\' => k += 2,
            '\'' => return k + 1,
            _ => k += 1,
        }
    }
    chars.len()
}

/// PowerShell's here-string `@"` / `@'` at `i`, which must end its line: the index just after the `"@` / `'@` that
/// starts a later line (the end of the text when it never closes). `None` when `@"` does not end its line.
pub(crate) fn here_string_end(chars: &[char], i: usize) -> Option<usize> {
    let q = *chars.get(i + 1)?;
    // Only blanks may follow `@"` on its line: stop at the first other character, so this stays linear.
    let mut newline = i + 2;
    while newline < chars.len() && chars[newline] != '\n' && chars[newline].is_whitespace() {
        newline += 1;
    }
    if newline >= chars.len() || chars[newline] != '\n' {
        return None;
    }
    let mut start = newline + 1;
    while start < chars.len() {
        if chars[start] == q && chars.get(start + 1) == Some(&'@') {
            return Some(start + 2);
        }
        start = line_end(chars, start) + 1;
    }
    Some(chars.len())
}
/// Bash's `<<WORD`, `<<-WORD`, `<<'WORD'` or `<<"WORD"` at `i` (its first `<`): the delimiter, whether the body's
/// leading tabs are stripped, and the index after the delimiter word. Not `<<<` (a here-string).
/// Where a bash heredoc starts: its delimiter, whether the body's leading tabs are stripped, the index after the
/// delimiter word, whether the delimiter was quoted (the body is then literal), and whether it is a plain word
/// (`[A-Za-z0-9_]+`, no `$` or `\`): any other delimiter is not read.
pub(crate) struct HeredocStart {
    pub(crate) delim: String,
    pub(crate) strip: bool,
    pub(crate) next: usize,
    pub(crate) quoted: bool,
    pub(crate) plain: bool,
}

pub(crate) fn heredoc_at(chars: &[char], i: usize) -> Option<HeredocStart> {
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
    let mut quoted = false;
    let mut odd = false;
    while let Some(&c) = chars.get(j) {
        if c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')' | '<' | '>') {
            break;
        }
        if matches!(c, '$' | '\\' | '`') {
            odd = true;
        }
        if c == '\'' || c == '"' {
            quoted = true;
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
    let plain = !odd && !delim.is_empty() && delim.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    (!delim.is_empty()).then(|| HeredocStart { delim, strip, next: j.min(chars.len()), quoted, plain })
}

/// Where the heredoc body that starts after the newline at `newline` ends: the index of the newline after its
/// delimiter line (or the end), and whether that delimiter line was found.
pub(crate) fn skip_heredoc(chars: &[char], newline: usize, delim: &str, strip: bool) -> (usize, bool) {
    let mut start = newline + 1;
    while start < chars.len() {
        let end = (start..chars.len()).find(|&k| chars[k] == '\n').unwrap_or(chars.len());
        let line: String = chars[start..end].iter().collect();
        let line = line.trim_end_matches('\r');
        let line = if strip { line.trim_start_matches('\t') } else { line };
        if line == delim {
            return (end, true);
        }
        start = end + 1;
    }
    (chars.len(), false)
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
        let at = |s: &str| heredoc_at(&s.chars().collect::<Vec<_>>(), 0).map(|h| (h.delim, h.strip));
        assert_eq!(at("<<EOF x"), Some(("EOF".into(), false)));
        assert_eq!(at("<<-'END'"), Some(("END".into(), true)));
        assert_eq!(at("<< \"A B\""), Some(("A B".into(), false)));
        assert_eq!(at("<<< x"), None);
        let plain = |s: &str| heredoc_at(&s.chars().collect::<Vec<_>>(), 0).map(|h| (h.quoted, h.plain));
        assert_eq!(plain("<<EOF"), Some((false, true)));
        assert_eq!(plain("<<'EOF'"), Some((true, true)));
        assert_eq!(plain("<<$'EOF'"), Some((true, false)), "an ANSI-C delimiter is not read");
        assert_eq!(plain("<<EOF}"), Some((false, false)));
    }
}
