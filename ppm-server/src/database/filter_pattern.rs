//! Validate the browser's case-insensitive ECMAScript database filter when a connection is saved.
pub(super) fn problem(pattern: &str) -> Option<String> {
    let flags = regress::Flags {
        icase: true,
        no_opt: true,
        ..Default::default()
    };
    let error = regress::Regex::from_unicode(pattern.encode_utf16().map(u32::from), flags)
        .err()?
        .to_string();
    let message = match error.as_str() {
        "Unbalanced parenthesis" if unmatched_close(pattern) => "unmatched parentheses",
        "Unbalanced parenthesis" => "missing )",
        "Unbalanced bracket" => "missing terminating ] for character class",
        "Invalid atom character" | "Quantifier not allowed here" | "Invalid braced quantifier" => {
            "nothing to repeat"
        }
        "Invalid quantifier" => "numbers out of order in {} quantifier",
        "Invalid character range"
        | "Range values reversed, start char code is greater than end char code." => {
            "range out of order in character class"
        }
        "Invalid group modifier" => "unrecognized character after (?",
        "Incomplete escape" | "Unterminated escape" => "\\ at end of pattern",
        "Duplicate capture group name" => "duplicate group specifier name",
        "Invalid token at named capture group identifier" => "invalid group specifier name",
        "Invalid named backreference syntax" => "invalid \\k<> named backreference",
        other => other,
    };
    Some(format!("Invalid regular expression: {message}"))
}

// The parser has one error for a stray ')' and an unterminated group. Bun distinguishes them.
fn unmatched_close(pattern: &str) -> bool {
    let mut chars = pattern.chars();
    let mut in_class = false;
    let mut depth = 0;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '[' => in_class = true,
            ']' => in_class = false,
            '(' if !in_class => depth += 1,
            ')' if !in_class && depth == 0 => return true,
            ')' if !in_class => depth -= 1,
            _ => (),
        }
    }
    false
}
