//! Tiny fail-closed bash lexer for the Assistant's read-only command check.
//! Exact port of `services/assistant/readonly-shell/bash-command-lexer.ts` (pin `b22b8718`).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BashOp {
    Pipe,
    And,
    Or,
    Semi,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BashToken {
    Word { value: String, quoted: bool },
    Op(BashOp),
    Redirect(&'static str),
}

const ALLOWED_REDIRECTS: [&str; 4] = ["2>/dev/null", "2>&1", "&>/dev/null", ">/dev/null"];

fn is_blank(b: Option<u8>) -> bool {
    matches!(b, Some(b' ' | b'\t'))
}

fn ends_token(b: Option<u8>) -> bool {
    matches!(b, None | Some(b' ' | b'\t' | b'|' | b';' | b'&'))
}

fn is_bare(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(b, b'_' | b'.' | b'/' | b':' | b'=' | b'@' | b',' | b'+' | b'%' | b'-')
}

fn is_double_quote_special(b: u8) -> bool {
    matches!(b, b'$' | b'`' | b'\\' | b'!')
}

fn has_control(input: &str) -> bool {
    input.bytes().any(|b| b <= 0x1f || b == 0x7f)
}

/// The tokens of `input`, or `None` when any part lies outside the accepted grammar.
pub(crate) fn lex_bash(input: &str) -> Option<Vec<BashToken>> {
    if has_control(input) {
        return None;
    }
    let bytes = input.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if is_blank(Some(bytes[i])) {
            i += 1;
            continue;
        }
        if let Some(&redir) = ALLOWED_REDIRECTS.iter().find(|r| {
            input[i..].starts_with(**r) && ends_token(bytes.get(i + r.len()).copied())
        }) {
            tokens.push(BashToken::Redirect(redir));
            i += redir.len();
            continue;
        }
        match operator_at(bytes, i) {
            OpScan::Invalid => return None,
            OpScan::Some(op, len) => {
                tokens.push(BashToken::Op(op));
                i += len;
                continue;
            }
            OpScan::None => {}
        }
        let (value, quoted, end) = read_word(input, i)?;
        tokens.push(BashToken::Word { value, quoted });
        i = end;
    }
    segments_well_formed(&tokens).then_some(tokens)
}

enum OpScan {
    None,
    Some(BashOp, usize),
    Invalid,
}

fn operator_at(bytes: &[u8], i: usize) -> OpScan {
    let c = bytes[i];
    let next = bytes.get(i + 1).copied();
    match c {
        b'|' => match next {
            Some(b'|') => OpScan::Some(BashOp::Or, 2),
            Some(b'&') => OpScan::Invalid,
            _ => OpScan::Some(BashOp::Pipe, 1),
        },
        b'&' => match next {
            Some(b'&') => OpScan::Some(BashOp::And, 2),
            _ => OpScan::Invalid,
        },
        b';' => match next {
            Some(b';') => OpScan::Invalid,
            _ => OpScan::Some(BashOp::Semi, 1),
        },
        _ => OpScan::None,
    }
}

fn read_word(input: &str, start: usize) -> Option<(String, bool, usize)> {
    let bytes = input.as_bytes();
    let mut value = String::new();
    let mut quoted = false;
    let mut i = start;
    while !ends_token(bytes.get(i).copied()) {
        let c = bytes[i];
        if c == b'\'' || c == b'"' {
            let rel_close = bytes[i + 1..].iter().position(|&b| b == c)?;
            let close = i + 1 + rel_close;
            let content = &input[i + 1..close];
            if c == b'"' && content.bytes().any(is_double_quote_special) {
                return None;
            }
            value.push_str(content);
            quoted = true;
            i = close + 1;
            continue;
        }
        if c == b'~' {
            if !tilde_is_literal_or_home(bytes, start, i) {
                return None;
            }
            value.push('~');
            i += 1;
            continue;
        }
        if !is_bare(c) {
            return None;
        }
        value.push(c as char);
        i += 1;
    }
    if value.starts_with('~') && bytes[start] != b'~' {
        return None;
    }
    Some((value, quoted, i))
}

fn tilde_is_literal_or_home(bytes: &[u8], word_start: usize, i: usize) -> bool {
    if i == word_start {
        return bytes.get(i + 1) == Some(&b'/') || ends_token(bytes.get(i + 1).copied());
    }
    let prev = bytes[i - 1];
    prev != b'=' && prev != b':'
}

fn segments_well_formed(tokens: &[BashToken]) -> bool {
    let mut words = 0usize;
    for t in tokens {
        match t {
            BashToken::Op(_) => {
                if words == 0 {
                    return false;
                }
                words = 0;
            }
            BashToken::Word { .. } => words += 1,
            BashToken::Redirect(_) => {}
        }
    }
    words > 0
}
