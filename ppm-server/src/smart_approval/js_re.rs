//! Pieces for writing the TS regexes of Smart approvals with JavaScript's non-`u` semantics.
//!
//! A JS regex without the `u` flag folds case per UTF-16 unit and never maps a non-ASCII character
//! onto an ASCII one, so `/slack/i` does not match `ſlack` and `[A-Za-z0-9]` under `/i` does not
//! hold the Kelvin sign; `\w`, `\d` and `\b` are ASCII; `\s` is ECMAScript whitespace (U+FEFF yes,
//! U+0085 no); `.` stops at `\n`, `\r`, U+2028 and U+2029. Rust's Unicode mode differs on every
//! one of these, so the ports write ASCII-only case-insensitive parts as `(?i-u)` (ASCII folding is
//! exactly non-`u` folding for an ASCII pattern) and spell `\s`, `\S` and `.` out with these.

/// ECMAScript `\s`, usable inside `(?-u)` because it switches Unicode back on for itself.
pub(crate) const WS: &str = r"(?u:[\t\n\x0B\x0C\r \xA0\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}])";
/// ECMAScript `\S`.
pub(crate) const NOT_WS: &str = r"(?u:[^\t\n\x0B\x0C\r \xA0\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}])";
/// The whitespace characters of [`WS`], for a negated class that adds characters of its own.
pub(crate) const WS_CHARS: &str = r"\t\n\x0B\x0C\r \xA0\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";
/// ECMAScript `.` without the `s` flag.
pub(crate) const DOT: &str = r"(?u:[^\n\r\x{2028}\x{2029}])";
