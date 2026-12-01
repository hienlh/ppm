//! The few JavaScript behaviours the Logs reader depends on: UTF-16 lengths and cuts, `toString(36)` / `parseInt(_, 36)`,
//! and `Date.parse` for the stamps a log line carries.
use chrono::{NaiveDate, NaiveTime};

pub fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The first `n` UTF-16 units of `text`; a cut through a surrogate pair drops the half (a Rust string cannot hold it).
pub fn js_slice(text: &str, n: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for c in text.chars() {
        let w = c.len_utf16();
        if units + w > n {
            break;
        }
        units += w;
        out.push(c);
    }
    out
}

/// `Math.round(x).toString(36)` for a whole number; `"NaN"` where JavaScript says so.
pub fn base36(value: f64) -> String {
    if value.is_nan() {
        return "NaN".into();
    }
    let negative = value < 0.0;
    let mut n = value.abs() as u128;
    if n == 0 {
        return "0".into();
    }
    let mut digits = Vec::new();
    while n > 0 {
        digits.push(std::char::from_digit((n % 36) as u32, 36).unwrap());
        n /= 36;
    }
    if negative {
        digits.push('-');
    }
    digits.iter().rev().collect()
}

/// `parseInt(text, 36)`: the leading run of base-36 digits, `None` (NaN) when there is none.
pub fn parse_base36_prefix(text: &str) -> Option<f64> {
    let mut value = 0f64;
    let mut any = false;
    for c in text.chars() {
        match c.to_digit(36) {
            Some(d) => {
                value = value * 36.0 + d as f64;
                any = true;
            }
            None => break,
        }
    }
    any.then_some(value)
}

/// `Date.parse` of `YYYY-MM-DDTHH:MM:SS[.fraction]Z`: epoch milliseconds, NaN for a date that does not exist. Digits beyond
/// the milliseconds are cut off.
pub fn parse_iso_ms(text: &str) -> f64 {
    let parsed = (|| {
        let (date, rest) = text.split_once('T')?;
        let time = rest.strip_suffix('Z')?;
        let mut d = date.split('-');
        let (y, mo, da): (i32, u32, u32) = (d.next()?.parse().ok()?, d.next()?.parse().ok()?, d.next()?.parse().ok()?);
        let (hms, frac) = match time.split_once('.') {
            Some((h, f)) => (h, f),
            None => (time, ""),
        };
        let mut t = hms.split(':');
        let (h, mi, s): (u32, u32, u32) = (t.next()?.parse().ok()?, t.next()?.parse().ok()?, t.next()?.parse().ok()?);
        let mut ms: u32 = 0;
        for (i, c) in frac.chars().take(3).enumerate() {
            ms += c.to_digit(10)? * 10u32.pow(2 - i as u32);
        }
        let when = NaiveDate::from_ymd_opt(y, mo, da)?.and_time(NaiveTime::from_hms_opt(h, mi, s)?);
        Some(when.and_utc().timestamp_millis() as f64 + ms as f64)
    })();
    parsed.unwrap_or(f64::NAN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_36_both_ways() {
        assert_eq!(base36(35.0), "z");
        assert_eq!(base36(36.0), "10");
        assert_eq!(base36(0.0), "0");
        assert_eq!(base36(f64::NAN), "NaN");
        assert_eq!(parse_base36_prefix("10zz!"), Some(47951.0));
        assert_eq!(parse_base36_prefix("!"), None);
    }

    #[test]
    fn dates_as_javascript_reads_them() {
        assert_eq!(parse_iso_ms("1970-01-01T00:00:01.500Z"), 1500.0);
        assert_eq!(parse_iso_ms("1970-01-01T00:00:01.5Z"), 1500.0);
        assert_eq!(parse_iso_ms("1970-01-01T00:00:01.123456789Z"), 1123.0);
        assert!(parse_iso_ms("2026-13-01T00:00:00Z").is_nan());
    }

    #[test]
    fn utf16_cuts() {
        assert_eq!(js_len("a😀"), 3);
        assert_eq!(js_slice("a😀b", 2), "a");
        assert_eq!(js_slice("a😀b", 3), "a😀");
    }
}
