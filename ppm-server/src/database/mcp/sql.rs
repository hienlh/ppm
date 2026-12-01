/// SQLite tokens needed by the approval card and line labels. SQLite itself
/// prepares each statement and authorizes its operations again at execution.
pub(super) struct Statement<'a> {
    pub text: &'a str,
    pub words: Vec<String>,
    pub first: usize,
    pub last: usize,
}
pub(super) fn split(input: &str) -> Vec<Statement<'_>> {
    let bytes = input.as_bytes();
    let mut statements = Vec::new();
    let mut at = 0;
    let mut start = 0;
    let mut line = 1;
    let mut first = None;
    let mut last = 1;
    let mut words = Vec::new();
    while at < bytes.len() {
        let b = bytes[at];
        if b == b';' {
            if let Some(first) = first.take() {
                statements.push(Statement {
                    text: input[start..at].trim(),
                    words: std::mem::take(&mut words),
                    first,
                    last,
                });
            }
            at += 1;
            start = at;
            continue;
        }
        let begin = at;
        if bytes[at..].starts_with(b"--") {
            while at < bytes.len() && bytes[at] != b'\n' {
                at += 1;
            }
        } else if bytes[at..].starts_with(b"/*") {
            at += 2;
            while at < bytes.len() && !bytes[at..].starts_with(b"*/") {
                at += 1;
            }
            at = (at + 2).min(bytes.len());
        } else if b.is_ascii_whitespace() {
            at += 1;
        } else {
            first.get_or_insert(line);
            if matches!(b, b'\'' | b'"' | b'`' | b'[') {
                let end = if b == b'[' { b']' } else { b };
                at += 1;
                while at < bytes.len() {
                    let c = bytes[at];
                    at += 1;
                    if c == end {
                        if end != b']' && bytes.get(at) == Some(&end) {
                            at += 1;
                        } else {
                            break;
                        }
                    }
                }
            } else if b.is_ascii_alphanumeric() || b == b'_' {
                at += 1;
                while at < bytes.len() && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_') {
                    at += 1;
                }
                words.push(input[begin..at].to_ascii_uppercase());
            } else {
                at += 1;
            }
            last = line + bytes[begin..at].iter().filter(|c| **c == b'\n').count();
        }
        line += bytes[begin..at].iter().filter(|c| **c == b'\n').count();
    }
    if let Some(first) = first {
        statements.push(Statement {
            text: input[start..].trim(),
            words,
            first,
            last,
        });
    }
    statements
}
