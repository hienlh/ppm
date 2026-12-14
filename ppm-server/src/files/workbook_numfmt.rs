//! Excel number formats for the workbook preview: a number and its cell's format code to the text Excel
//! shows (`26.6` with `"£"#,##0.00` is `£26.60`). Date and time formats never reach here: calamine hands
//! those cells over as dates, and `workbook::date_text` renders them.

/// A number as its format shows it, and the colour a `[Red]`-style section gives it.
#[derive(Debug, PartialEq)]
pub(super) struct Shown {
    pub text: String,
    pub color: Option<&'static str>,
}

/// The longest format code Excel accepts; a longer one comes from no spreadsheet program and is
/// left as the plain number.
pub(super) const MAX_CODE_CHARS: usize = 255;
/// The longest text a format may show; a longer one is cut there.
pub(super) const MAX_SHOWN_BYTES: usize = 1024;

/// A format code parsed once, to be applied to every cell that carries it.
#[derive(Debug)]
pub(super) struct NumFmt {
    sections: Vec<Section>,
}

/// The parsed format, or `None` when it adds nothing to the plain number (`General`, an empty code),
/// is one this preview does not draw (fractions), or is longer than Excel allows.
pub(super) fn parse_format(code: &str) -> Option<NumFmt> {
    if code.is_empty() || code.eq_ignore_ascii_case("general") || code.chars().nth(MAX_CODE_CHARS).is_some() {
        return None;
    }
    let mut sections = Vec::with_capacity(4);
    for part in split_sections(code).iter().take(4) {
        sections.push(parse_section(part)?);
    }
    Some(NumFmt { sections })
}

impl NumFmt {
    /// The text `value` shows, or `None` when it is the plain number's own text.
    pub(super) fn format(&self, value: f64) -> Option<Shown> {
        if !value.is_finite() {
            return None;
        }
        let (section, magnitude, minus) = choose(&self.sections, value);
        if section.tokens.is_empty() {
            return Some(Shown { text: String::new(), color: section.color });
        }
        let text = render(section, magnitude)?;
        let mut text = if minus && text.bytes().any(|b| b.is_ascii_digit() && b != b'0') { format!("-{text}") } else { text };
        if !section.colored_or_literal && text == general(value) {
            return None;
        }
        if text.len() > MAX_SHOWN_BYTES {
            let mut cut = MAX_SHOWN_BYTES;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
        }
        Some(Shown { text, color: section.color })
    }
}

/// `parse_format(code)` applied to one value.
#[cfg(test)]
pub(super) fn format_number(value: f64, code: &str) -> Option<Shown> {
    parse_format(code)?.format(value)
}

/// Excel's `General` for a number: at most 15 significant digits, no trailing zeros.
pub(super) fn general(n: f64) -> String {
    format!("{n:.14e}").parse::<f64>().unwrap_or(n).to_string()
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Lit(String),
    /// `0`, `#` or `?`.
    Digit(u8),
    Point,
    Comma,
    Percent,
    /// `E+` (true) or `E-`.
    Exp(bool),
    General,
}

#[derive(Debug, Default)]
struct Section {
    tokens: Vec<Tok>,
    color: Option<&'static str>,
    condition: Option<(String, f64)>,
    /// Whether anything but digit placeholders shapes the text, so it may differ from `General`.
    colored_or_literal: bool,
}

/// The `;`-separated sections of a format code, ignoring `;` inside quotes, brackets and escapes.
fn split_sections(code: &str) -> Vec<&str> {
    let (mut out, mut start, mut quote, mut bracket, mut skip) = (Vec::new(), 0, false, false, false);
    for (i, c) in code.char_indices() {
        if skip {
            skip = false;
            continue;
        }
        match c {
            '"' if !bracket => quote = !quote,
            '\\' | '_' | '*' if !quote && !bracket => skip = true,
            '[' if !quote => bracket = true,
            ']' if !quote => bracket = false,
            ';' if !quote && !bracket => {
                out.push(&code[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&code[start..]);
    out
}

fn color_named(name: &str) -> Option<&'static str> {
    Some(match name {
        "black" => "#000000",
        "blue" => "#0000FF",
        "cyan" => "#00FFFF",
        "green" => "#00B050",
        "magenta" => "#FF00FF",
        "red" => "#FF0000",
        "white" => "#FFFFFF",
        "yellow" => "#FFFF00",
        _ => return None,
    })
}

/// One section's tokens, or `None` for a format this preview cannot draw (a fraction, a date part).
fn parse_section(part: &str) -> Option<Section> {
    let mut s = Section::default();
    let chars: Vec<char> = part.chars().collect();
    let mut i = 0;
    let (mut seen_digit, mut seen_point, mut seen_exp) = (false, false, false);
    let lit = |s: &mut Section, text: String| {
        s.colored_or_literal = true;
        if let Some(Tok::Lit(prev)) = s.tokens.last_mut() {
            prev.push_str(&text);
        } else {
            s.tokens.push(Tok::Lit(text));
        }
    };
    while i < chars.len() {
        let c = chars[i];
        match c {
            '"' => {
                let end = chars[i + 1..].iter().position(|&c| c == '"').map_or(chars.len(), |p| i + 1 + p);
                lit(&mut s, chars[i + 1..end].iter().collect());
                i = end + 1;
                continue;
            }
            '\\' => {
                if let Some(&next) = chars.get(i + 1) {
                    lit(&mut s, next.to_string());
                }
                i += 2;
                continue;
            }
            // `_x` leaves the width of x blank; `*x` repeats x to fill the cell, which a preview leaves out.
            '_' => {
                lit(&mut s, " ".into());
                i += 2;
                continue;
            }
            '*' => {
                i += 2;
                continue;
            }
            '[' => {
                let end = chars[i + 1..].iter().position(|&c| c == ']').map_or(chars.len(), |p| i + 1 + p);
                let inner: String = chars[i + 1..end].iter().collect();
                let lower = inner.to_ascii_lowercase();
                if let Some(color) = color_named(&lower) {
                    s.color = Some(color);
                    s.colored_or_literal = true;
                } else if let Some(currency) = inner.strip_prefix('$') {
                    let symbol = currency.split('-').next().unwrap_or("");
                    if !symbol.is_empty() {
                        lit(&mut s, symbol.to_owned());
                    }
                } else if let Some(op) = ["<=", ">=", "<>", "<", ">", "="].iter().find(|op| inner.starts_with(**op)) {
                    s.condition = Some(((*op).to_owned(), inner[op.len()..].trim().parse().ok()?));
                } else if lower.starts_with(['h', 'm', 's']) {
                    return None;
                }
                i = end + 1;
                continue;
            }
            '0' | '#' | '?' => {
                seen_digit = true;
                s.tokens.push(Tok::Digit(c as u8));
            }
            '.' if !seen_point && !seen_exp => {
                seen_point = true;
                s.tokens.push(Tok::Point);
            }
            ',' => s.tokens.push(Tok::Comma),
            '%' => {
                s.tokens.push(Tok::Percent);
                s.colored_or_literal = true;
            }
            'E' | 'e' if !seen_exp && seen_digit && matches!(chars.get(i + 1), Some('+' | '-')) => {
                seen_exp = true;
                s.tokens.push(Tok::Exp(chars[i + 1] == '+'));
                s.colored_or_literal = true;
                i += 2;
                continue;
            }
            'G' | 'g' if chars.len() >= i + 7 && chars[i..i + 7].iter().zip("general".chars()).all(|(a, b)| a.to_ascii_lowercase() == b) => {
                s.tokens.push(Tok::General);
                i += 7;
                continue;
            }
            '@' => s.tokens.push(Tok::General),
            '/' if seen_digit => return None,
            _ => lit(&mut s, c.to_string()),
        }
        i += 1;
    }
    Some(s)
}

fn holds(condition: &(String, f64), v: f64) -> bool {
    let (op, n) = (condition.0.as_str(), condition.1);
    match op {
        "<" => v < n,
        ">" => v > n,
        "<=" => v <= n,
        ">=" => v >= n,
        "<>" => v != n,
        _ => v == n,
    }
}

/// The section a value is drawn with, the magnitude to draw, and whether a minus sign goes in front.
fn choose(sections: &[Section], v: f64) -> (&Section, f64, bool) {
    if sections.iter().any(|s| s.condition.is_some()) {
        for (n, s) in sections.iter().enumerate().take(2) {
            if s.condition.as_ref().is_some_and(|c| holds(c, v)) {
                return (s, v.abs(), v < 0. && n == 0);
            }
        }
        let rest = sections.iter().skip(2).next().unwrap_or(&sections[sections.len() - 1]);
        return (rest, v.abs(), v < 0. && rest.condition.is_none() && sections.len() < 3);
    }
    match sections.len() {
        1 => (&sections[0], v.abs(), v < 0.),
        _ if v < 0. => (&sections[1], -v, false),
        n if v == 0. && n >= 3 => (&sections[2], 0., false),
        _ => (&sections[0], v, false),
    }
}

/// `v` (not negative) rounded half away from zero at `decimals` places, on its 15 significant digits as
/// Excel does: the integer digits without leading zeros (empty for 0) and exactly `decimals` digits after.
fn round_decimal(v: f64, decimals: usize) -> (String, String) {
    let sci = format!("{v:.14e}");
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let digits: Vec<u8> = mantissa.bytes().filter(u8::is_ascii_digit).map(|b| b - b'0').collect();
    let mut point = exp.parse::<i64>().unwrap_or(0) + 1;
    let keep = point + decimals as i64;
    let mut kept: Vec<u8> = if keep <= 0 { Vec::new() } else { digits.iter().take(keep as usize).copied().collect() };
    let next = if keep < 0 { 0 } else { digits.get(keep as usize).copied().unwrap_or(0) };
    if next >= 5 {
        let mut i = kept.len();
        loop {
            if i == 0 {
                kept.insert(0, 1);
                point += 1;
                break;
            }
            i -= 1;
            if kept[i] == 9 {
                kept[i] = 0;
            } else {
                kept[i] += 1;
                break;
            }
        }
    }
    let at = |i: i64| -> char {
        if i < 0 {
            '0'
        } else {
            (b'0' + kept.get(i as usize).copied().unwrap_or(0)) as char
        }
    };
    let int: String = (0..point.max(0)).map(at).collect();
    let int = int.trim_start_matches('0').to_owned();
    let frac: String = (point..point + decimals as i64).map(|i| at(i)).collect();
    (int, frac)
}

/// Commas between integer digits group thousands (dropped and flagged); commas right after the number's
/// last digit scale it by 1000 each (`0.0,,"M"`); any other comma is plain text.
fn resolve_commas(tokens: &[Tok]) -> (Vec<Tok>, bool, i32) {
    let mantissa_end = tokens.iter().position(|t| matches!(t, Tok::Exp(_))).unwrap_or(tokens.len());
    let int_end = tokens[..mantissa_end].iter().position(|t| *t == Tok::Point).unwrap_or(mantissa_end);
    let is_digit = |t: &Tok| matches!(t, Tok::Digit(_));
    let first_digit = tokens.iter().position(is_digit);
    let last_digit = tokens[..mantissa_end].iter().rposition(is_digit);
    // A comma groups when a digit of the integer part follows it, and scales when only commas
    // stand between it and the last digit; both found once, not rescanned per comma.
    let last_int_digit = tokens[..int_end].iter().rposition(is_digit);
    let scale_run_end = last_digit.map(|l| l + 1 + tokens[l + 1..].iter().take_while(|t| **t == Tok::Comma).count());
    let (mut out, mut group, mut scale) = (Vec::new(), false, 0);
    for (i, t) in tokens.iter().enumerate() {
        if *t != Tok::Comma {
            out.push(t.clone());
            continue;
        }
        match (first_digit, last_digit) {
            (Some(f), _) if i > f && i < int_end && last_int_digit.is_some_and(|d| d > i) => group = true,
            (_, Some(l)) if i > l && i < mantissa_end && scale_run_end.is_some_and(|e| i < e) => scale += 1,
            _ => out.push(Tok::Lit(",".into())),
        }
    }
    (out, group, scale)
}

fn render(section: &Section, v: f64) -> Option<String> {
    let (tokens, group, scale) = resolve_commas(&section.tokens);
    if tokens.iter().all(|t| !matches!(t, Tok::Digit(_))) {
        // Only text and `General`: the number as General, wherever the code puts it.
        let mut out = String::new();
        for t in &tokens {
            match t {
                Tok::Lit(s) => out.push_str(s),
                Tok::General => out.push_str(&general(v)),
                Tok::Percent => out.push('%'),
                Tok::Point => out.push('.'),
                _ => {}
            }
        }
        return Some(out);
    }
    let percents = tokens.iter().filter(|t| **t == Tok::Percent).count() as i32;
    let v = v * 100f64.powi(percents) / 1000f64.powi(scale);
    let exp_at = tokens.iter().position(|t| matches!(t, Tok::Exp(_)));
    let point_at = tokens.iter().position(|t| *t == Tok::Point);
    let mantissa_end = exp_at.unwrap_or(tokens.len());
    let int_end = point_at.unwrap_or(mantissa_end).min(mantissa_end);
    let int_slots: Vec<usize> = (0..int_end).filter(|&i| matches!(tokens[i], Tok::Digit(_))).collect();
    let frac_slots: Vec<usize> = (int_end..mantissa_end).filter(|&i| matches!(tokens[i], Tok::Digit(_))).collect();
    let exp_slots: Vec<usize> = (mantissa_end..tokens.len()).filter(|&i| matches!(tokens[i], Tok::Digit(_))).collect();

    let (int_digits, frac_digits, exponent) = if exp_at.is_some() {
        let ints = int_slots.len().max(1) as i32;
        let mut e = if v == 0. { 0 } else { v.log10().floor() as i32 };
        let engineering = ints > 1 && int_slots.iter().any(|&i| tokens[i] == Tok::Digit(b'#'));
        e = if engineering { e.div_euclid(ints) * ints } else { e - (ints - 1) };
        let (mut int, mut frac) = round_decimal(v / 10f64.powi(e), frac_slots.len());
        if !engineering && int.len() as i32 > ints {
            e += 1;
            (int, frac) = round_decimal(v / 10f64.powi(e), frac_slots.len());
        }
        (int, frac, Some(e))
    } else {
        let (int, frac) = round_decimal(v, frac_slots.len());
        (int, frac, None)
    };

    // Integer placeholders take digits from the right; the leftmost takes every digit left over.
    let mut slot_text: Vec<String> = vec![String::new(); tokens.len()];
    let digits: Vec<char> = int_digits.chars().collect();
    let mut left = digits.len();
    for (n, &slot) in int_slots.iter().enumerate().rev() {
        let Tok::Digit(kind) = tokens[slot] else { continue };
        slot_text[slot] = if n == 0 && left > 0 {
            let all: String = digits[..left].iter().collect();
            left = 0;
            all
        } else if left > 0 {
            left -= 1;
            digits[left].to_string()
        } else {
            match kind {
                b'0' => "0".into(),
                b'?' => " ".into(),
                _ => String::new(),
            }
        };
    }
    if group {
        let total = int_slots.iter().map(|&s| slot_text[s].chars().filter(char::is_ascii_digit).count()).sum::<usize>();
        let mut seen = 0;
        for &slot in &int_slots {
            let mut grouped = String::new();
            for ch in slot_text[slot].chars() {
                grouped.push(ch);
                if ch.is_ascii_digit() {
                    seen += 1;
                    if seen < total && (total - seen) % 3 == 0 {
                        grouped.push(',');
                    }
                }
            }
            slot_text[slot] = grouped;
        }
    }
    // Fraction placeholders take digits from the left; `#` and `?` drop trailing zeros.
    let frac: Vec<char> = frac_digits.chars().collect();
    let last_nonzero = frac.iter().rposition(|&c| c != '0');
    for (n, &slot) in frac_slots.iter().enumerate() {
        let Tok::Digit(kind) = tokens[slot] else { continue };
        slot_text[slot] = if last_nonzero.is_some_and(|l| n <= l) || kind == b'0' {
            frac[n].to_string()
        } else if kind == b'?' {
            " ".into()
        } else {
            String::new()
        };
    }
    if let (Some(e), Some(at)) = (exponent, exp_at) {
        let Tok::Exp(plus) = tokens[at] else { unreachable!() };
        let sign = if e < 0 { "-" } else if plus { "+" } else { "" };
        let body = format!("{:0width$}", e.unsigned_abs(), width = exp_slots.len().max(1));
        slot_text[at] = format!("E{sign}{body}");
        // The exponent's own placeholders are drawn by the `E` token.
        for &slot in &exp_slots {
            slot_text[slot] = String::new();
        }
    }
    let mut out = String::new();
    for (i, t) in tokens.iter().enumerate() {
        match t {
            Tok::Lit(s) => out.push_str(s),
            Tok::Point => out.push('.'),
            Tok::Percent => out.push('%'),
            Tok::General => out.push_str(&general(v)),
            Tok::Digit(_) | Tok::Exp(_) => out.push_str(&slot_text[i]),
            Tok::Comma => out.push(','),
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(v: f64, code: &str) -> String {
        format_number(v, code).map_or_else(|| general(v), |s| s.text)
    }

    #[test]
    fn currency_and_decimals() {
        assert_eq!(shown(26.6, "\"£\"#,##0.00"), "£26.60");
        assert_eq!(shown(1394.5, "\"£\"#,##0.00"), "£1,394.50");
        assert_eq!(shown(-1394.5, "\"£\"#,##0.00"), "-£1,394.50");
        assert_eq!(shown(1234567.891, "[$€-407]#,##0.00"), "€1,234,567.89");
        assert_eq!(shown(5.0, "[$$-409]#,##0.00"), "$5.00");
        assert_eq!(shown(0.0, "\"£\"#,##0.00"), "£0.00");
        assert_eq!(shown(2.675, "0.00"), "2.68");
        assert_eq!(shown(0.5, "#.##"), ".5");
        assert_eq!(shown(1.5, "0.0#"), "1.5");
        assert_eq!(shown(1.25, "0.0#"), "1.25");
        assert_eq!(shown(999.999, "#,##0.00"), "1,000.00");
        assert_eq!(shown(12.0, "000"), "012");
    }

    #[test]
    fn built_in_formats() {
        assert_eq!(shown(1234.5, "0"), "1235");
        assert_eq!(shown(1234.5, "#,##0"), "1,235");
        assert_eq!(shown(1234.5, "#,##0.00"), "1,234.50");
        assert_eq!(shown(0.256, "0%"), "26%");
        assert_eq!(shown(0.2567, "0.00%"), "25.67%");
        assert_eq!(shown(12345.678, "0.00E+00"), "1.23E+04");
        assert_eq!(shown(0.00012, "0.00E+00"), "1.20E-04");
        assert_eq!(shown(-1234.0, "#,##0 ;(#,##0)"), "(1,234)");
        assert_eq!(shown(1234.0, "#,##0 ;(#,##0)"), "1,234 ");
    }

    #[test]
    fn negative_sections_and_colors() {
        let red = format_number(-12.5, "#,##0.00;[Red]\\(#,##0.00\\)").unwrap();
        assert_eq!(red, Shown { text: "(12.50)".into(), color: Some("#FF0000") });
        let plain = format_number(12.5, "#,##0.00;[Red]\\(#,##0.00\\)").unwrap();
        assert_eq!(plain, Shown { text: "12.50".into(), color: None });
        assert_eq!(shown(-3.0, "[$€-407]#,##0.00;[Red]\\-[$€-407]#,##0.00"), "-€3.00");
        assert_eq!(shown(0.0, "0.00;-0.00;\"–\""), "–");
        assert_eq!(shown(-0.004, "0.00"), "0.00");
        assert_eq!(shown(-7.0, "0;"), "");
        assert_eq!(shown(5.0, ";;;"), "");
        // Accounting: blank space for `_(`, the fill `*` left out.
        assert_eq!(shown(1234.5, "_(\"$\"* #,##0.00_);_(\"$\"* \\(#,##0.00\\);_(\"$\"* \"-\"??_);_(@_)"), " $1,234.50 ");
        assert_eq!(shown(-1234.5, "_(\"$\"* #,##0.00_);_(\"$\"* \\(#,##0.00\\);_(\"$\"* \"-\"??_);_(@_)"), " $(1,234.50)");
        assert_eq!(shown(0.0, "_(* #,##0.00_);_(* \\(#,##0.00\\);_(* \"-\"??_);_(@_)"), " -   ");
    }

    #[test]
    fn scaling_conditions_and_general() {
        assert_eq!(shown(1_500_000.0, "#,##0.0,,\"M\""), "1.5M");
        assert_eq!(shown(1500.0, "0,\"K\""), "2K");
        assert_eq!(shown(150.0, "[>100]\"big \"0;[<=100]\"small \"0"), "big 150");
        assert_eq!(shown(50.0, "[>100]\"big \"0;[<=100]\"small \"0"), "small 50");
        assert_eq!(shown(2.5, "General\" kg\""), "2.5 kg");
        assert_eq!(format_number(26.6, "General"), None);
        assert_eq!(format_number(26.6, "0.0"), None, "nothing to add: the plain text is already right");
        assert_eq!(format_number(0.5, "# ?/?"), None, "fractions keep the plain number");
    }

    #[test]
    fn rounding_edges() {
        assert_eq!(round_decimal(0.0, 2), (String::new(), "00".into()));
        assert_eq!(round_decimal(0.004, 2), (String::new(), "00".into()));
        assert_eq!(round_decimal(0.005, 2), (String::new(), "01".into()));
        assert_eq!(round_decimal(0.0006, 2), (String::new(), "00".into()));
        assert_eq!(round_decimal(9.995, 2), ("10".into(), "00".into()));
        assert_eq!(round_decimal(0.95, 0), ("1".into(), String::new()));
        assert_eq!(round_decimal(1e20, 0), ("100000000000000000000".into(), String::new()));
    }

    #[test]
    fn a_code_longer_than_excel_allows_is_the_plain_number() {
        let at_limit = format!("\"{}\"0", "x".repeat(MAX_CODE_CHARS - 3));
        assert_eq!(at_limit.chars().count(), MAX_CODE_CHARS);
        assert!(shown(7.0, &at_limit).ends_with("x7"));
        let over = format!("\"{}\"0", "x".repeat(MAX_CODE_CHARS - 2));
        assert!(parse_format(&over).is_none());
        // A megabyte of literal text is refused before any of it is parsed.
        let huge = format!("\"{}\"0", "x".repeat(1 << 20));
        assert!(parse_format(&huge).is_none());
    }

    #[test]
    fn one_parse_serves_many_cells_and_the_text_stays_short() {
        let fmt = parse_format("#,##0.00,,\" M\";[Red]-#,##0.00,,\" M\"").unwrap();
        for n in 0..10_000 {
            let v = n as f64 * 1_000_000.0;
            assert_eq!(fmt.format(v).map(|s| s.text), Some(format!("{}.00 M", group(n))));
        }
        // The widest number under the longest code stays well under the cap.
        let wide = parse_format(&format!("{}\"{}\"", "#,##0", "y".repeat(240))).unwrap();
        assert!(wide.format(f64::MAX).unwrap().text.len() <= MAX_SHOWN_BYTES);
        // Many commas in one code are resolved in one pass.
        let commas = format!("0{}", ",".repeat(200));
        assert!(parse_format(&commas).is_some());
    }

    fn group(n: usize) -> String {
        let s = n.to_string();
        let mut out = String::new();
        for (i, ch) in s.chars().enumerate() {
            if i > 0 && (s.len() - i) % 3 == 0 {
                out.push(',');
            }
            out.push(ch);
        }
        out
    }
}
