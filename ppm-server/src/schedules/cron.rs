//! Cron fire times, read the way the reference's croner 9 reads them (checked against
//! `tests/fixtures/cron-oracle.json`, which that library produced).
use chrono::{DateTime, Datelike, SecondsFormat, Timelike, Utc};
use croner::{parser::{CronParser, Seconds}, Cron};

/// Patterns croner-rust takes and the reference refuses or reads differently. A pattern the two
/// would not read alike is refused here: the reference stores `?` as the day it was saved on, reads
/// `5L` as a plain Friday and refuses `W`, `+` and spaces around the pattern. Listed as gaps in docs/p8-schedules.md.
fn unsupported(expr: &str) -> Option<&'static str> {
    if expr.is_empty() || expr != expr.trim() {
        return Some("a pattern has no spaces around it");
    }
    let fields: Vec<String> = expr.split_whitespace().map(|f| f.to_uppercase()).collect();
    let (dom, dow) = match fields.len() {
        5 => (2, 4),
        6 => (3, 5),
        _ => return None,
    };
    if fields.iter().any(|f| f.contains('+')) {
        return Some("'+' is not supported");
    }
    if fields[dom].contains('W') {
        return Some("'W' is not supported");
    }
    if fields[dom].contains('?') || fields[dow].contains('?') {
        return Some("'?' is not supported");
    }
    let b = fields[dow].as_bytes();
    if b.windows(2).any(|w| w[0].is_ascii_digit() && w[1] == b'L') {
        return Some("a weekday followed by 'L' is not supported; use #L");
    }
    None
}

pub fn parse(expr: &str) -> Result<Cron, String> {
    if let Some(why) = unsupported(expr) {
        return Err(why.into());
    }
    CronParser::builder()
        .seconds(Seconds::Optional)
        .build()
        .parse(&expr.split_whitespace().collect::<Vec<_>>().join(" "))
        .map_err(|e| e.to_string())
}

/// Number of whitespace separated cron fields.
pub fn field_count(expr: &str) -> usize {
    expr.split_whitespace().count()
}

fn iso(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// The first match after `from`, found the way the reference's croner 9 finds it: the pattern is
/// matched on local wall-clock fields from one second past `from`'s own, and the match is turned
/// back into an instant by minitz's two-guess `fromTZ`. Nothing checks the result against `from`, so
/// a wall time that comes round twice (clocks going back) can answer an instant before it, and which
/// of the two it names depends on the zone's sign (New York the first, London and Auckland the
/// second). That is the reference's behaviour, kept so the two servers store the same
/// `next_fire_at`. The pattern is matched by croner-rust on bare wall-clock fields (a zone with no
/// transitions) because croner-rust's own handling of transitions differs from the reference's.
fn after(cron: &Cron, tz: &Option<jiff::tz::TimeZone>, from: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let ts = jiff::Timestamp::from_second(from.timestamp()).ok()?;
    let local = match tz {
        Some(tz) => ts.to_zoned(tz.clone()).datetime(),
        None => ts.to_zoned(jiff::tz::TimeZone::system()).datetime(),
    };
    let wall = chrono::NaiveDate::from_ymd_opt(local.year().into(), local.month() as u32, local.day() as u32)?
        .and_hms_opt(local.hour() as u32, local.minute() as u32, local.second() as u32)?
        .and_utc();
    let wall = cron.find_next_occurrence(&wall, false).ok()?;
    let civil = jiff::civil::DateTime::new(
        wall.year() as i16, wall.month() as i8, wall.day() as i8,
        wall.hour() as i8, wall.minute() as i8, wall.second() as i8, 0,
    ).ok()?;
    let secs = match tz {
        Some(tz) => from_tz(tz, wall.timestamp()),
        // The machine's own zone is read by the JS engine's `new Date(y, m, d, ...)`: the earlier of
        // two, and a skipped time shifted forward.
        None => jiff::tz::TimeZone::system().to_ambiguous_zoned(civil).compatible().ok()?.timestamp().as_second(),
    };
    DateTime::from_timestamp(secs, 0)
}

/// minitz `fromTZ` (not throwing): the instant of a wall-clock time given as seconds read as UTC.
fn from_tz(tz: &jiff::tz::TimeZone, wall: i64) -> i64 {
    let offset = |at: i64| -> i64 {
        jiff::Timestamp::from_second(at).map(|t| tz.to_offset(t).seconds() as i64).unwrap_or(0)
    };
    let r = offset(wall);
    let guess = wall - r;
    let i = offset(guess);
    if i - r == 0 {
        return guess;
    }
    let second = wall - i;
    let l = offset(second);
    if l - i == 0 || l - i > 0 {
        second
    } else {
        guess
    }
}

/// Next fires after `from`, up to `count`; `zone` is an IANA name, or the machine's own when absent.
pub fn next_fires(expr: &str, zone: Option<&str>, from: DateTime<Utc>, count: usize) -> Result<Vec<DateTime<Utc>>, String> {
    let cron = parse(expr)?;
    let tz = match zone {
        Some(z) => Some(jiff::tz::TimeZone::get(z).map_err(|_| format!("Unknown time zone {z}"))?),
        None => None,
    };
    let mut out = Vec::new();
    // croner reads from whole seconds; the carried milliseconds would stay on every fire.
    let mut at = DateTime::from_timestamp(from.timestamp(), 0).unwrap_or(from);
    while out.len() < count {
        match after(&cron, &tz, at) {
            Some(n) => {
                out.push(n);
                at = n;
            }
            None => break,
        }
    }
    Ok(out)
}

/// `nextFireAt`: the first fire after `from` as an ISO string; `None` when the pattern never fires.
pub fn next_fire_at(expr: &str, zone: Option<&str>, from: DateTime<Utc>) -> Result<Option<String>, String> {
    Ok(next_fires(expr, zone, from, 1)?.first().map(|d| iso(*d)))
}

pub fn to_iso(at: DateTime<Utc>) -> String {
    iso(at)
}

/// Why `expr` cannot drive a schedule of `kind`, or `None` (`cronProblem`).
pub fn problem(expr: &str, kind: &str, zone: Option<&str>) -> Option<String> {
    let fields = field_count(expr);
    if kind != "script" && fields != 5 {
        return Some(format!("A {kind} schedule takes 5 cron fields: minute hour day month weekday"));
    }
    if kind == "script" && fields != 5 && fields != 6 {
        return Some("A script schedule takes 5 cron fields, or 6 with seconds first".into());
    }
    let runs = match next_fires(expr, zone, Utc::now(), 20) {
        Ok(r) => r,
        Err(e) => return Some(format!("Invalid cron expression: {e}")),
    };
    if runs.is_empty() {
        return Some("This cron expression never fires".into());
    }
    if runs.windows(2).any(|w| (w[1] - w[0]).num_milliseconds() < 5_000) {
        return Some("A schedule may fire at most every 5 seconds".into());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    /// The oracle recorded schedules without an explicit zone on a UTC host.
    #[test]
    fn matches_croner_oracle() {
        if std::env::var("TZ").as_deref() != Ok("UTC") {
            // Isolate the reference timezone without changing other tests' environment.
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "schedules::cron::tests::matches_croner_oracle"])
                .env("TZ", "UTC")
                .status().unwrap();
            assert!(status.success(), "cron oracle subprocess failed");
            return;
        }
        let cases: Vec<Value> = serde_json::from_str(include_str!("../../../tests/fixtures/cron-oracle.json")).unwrap();
        let mut bad = Vec::new();
        for c in &cases {
            let (expr, zone) = (c["expr"].as_str().unwrap(), c["zone"].as_str());
            let from = DateTime::parse_from_rfc3339(c["start"].as_str().unwrap()).unwrap().with_timezone(&Utc);
            let got = next_fires(expr, zone, from, 8);
            if ["0 0 ? * *", "0 0 * * 5L"].contains(&expr) {
                assert!(got.is_err(), "{expr:?} is a documented gap and must be refused");
                continue;
            }
            let want: Option<Vec<String>> = c["fires"].as_array().map(|a| a.iter().map(|v| v.as_str().unwrap().to_owned()).collect());
            let ok = match (&got, &want) {
                (Err(_), None) => true,
                (Ok(g), Some(w)) => &g.iter().map(|d| iso(*d)).collect::<Vec<_>>() == w,
                _ => false,
            };
            if !ok {
                if let Ok(path) = std::env::var("CRON_DIFF") {
                    use std::io::Write;
                    let g: Vec<String> = got.as_ref().map(|g| g.iter().map(|d| iso(*d)).collect()).unwrap_or_default();
                    let w = want.clone().unwrap_or_default();
                    let i = (0..8).find(|&i| g.get(i) != w.get(i)).unwrap_or(0);
                    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
                    writeln!(f, "{expr} | {zone:?} | {} | idx{i} want {:?} got {:?}", c["start"].as_str().unwrap(), w.get(i), g.get(i)).unwrap();
                }
                bad.push(format!("{expr:?} {zone:?} {} want {:?} got {:?}", c["start"], want, got.map(|g| g.iter().map(|d| iso(*d)).collect::<Vec<_>>())));
            }
        }
        let mut kinds = std::collections::BTreeMap::<String, usize>::new();
        for b in &bad { *kinds.entry(b.split(" want").next().unwrap().to_owned()).or_default() += 1; }
        assert!(bad.is_empty(), "{} of {} differ; by case {:#?}\nfirst: {:#?}", bad.len(), cases.len(), kinds, &bad[..bad.len().min(4)]);
    }
}
