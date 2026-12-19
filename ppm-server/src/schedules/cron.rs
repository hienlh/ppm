//! Cron fire times, read the way the reference's croner 9 reads them (checked against
//! `tests/fixtures/cron-oracle.json`, which that library produced).
use chrono::{DateTime, Datelike, SecondsFormat, Timelike, Utc};
use croner::{parser::{CronParser, Seconds}, Cron};

/// Patterns the reference refuses and croner-rust would take, or the reverse: a pattern the two
/// would not read alike is refused here. The reference refuses `W`, `+` and spaces around the
/// pattern; `?` and a weekday followed by `L` it accepts (see `normalize`).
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
    // `L` follows a weekday number (read as the weekday) or `#`; on its own it is not a number.
    let b = fields[dow].as_bytes();
    if b.iter().enumerate().any(|(i, c)| *c == b'L' && !(i > 0 && (b[i - 1].is_ascii_digit() || b[i - 1] == b'#'))) {
        return Some("dayOfWeek is not a number");
    }
    None
}

/// croner 9's reading of what it does before matching: a weekday number followed by `L` is the
/// plain weekday (`parseInt("5L")`), and a `?` stands for the matching field of the moment the
/// pattern is read, in the schedule's zone (the first `?` of each field; the day and weekday only
/// when that field is not `*`).
fn normalize(expr: &str, now: &jiff::civil::DateTime) -> String {
    let mut fields: Vec<String> = expr.split_whitespace().map(str::to_owned).collect();
    let offset = match fields.len() {
        5 => 0,
        6 => 1,
        _ => return expr.to_owned(),
    };
    let (dom, dow) = (2 + offset, 4 + offset);
    let dow_text: String = {
        let chars: Vec<char> = fields[dow].chars().collect();
        chars.iter().enumerate().filter(|(i, c)| !(**c == 'L' && *i > 0 && chars[i - 1].is_ascii_digit())).map(|(_, c)| *c).collect()
    };
    fields[dow] = dow_text;
    if expr.contains('?') {
        let weekday = now.weekday().to_sunday_zero_offset().to_string();
        let star_dom = fields[dom] == "*";
        let star_dow = fields[dow] == "*";
        let replace = |field: &str, value: String| field.replacen('?', &value, 1);
        if offset == 1 {
            fields[0] = replace(&fields[0], now.second().to_string());
        }
        fields[offset] = replace(&fields[offset], now.minute().to_string());
        fields[1 + offset] = replace(&fields[1 + offset], now.hour().to_string());
        if !star_dom {
            fields[dom] = replace(&fields[dom], now.day().to_string());
        }
        fields[3 + offset] = replace(&fields[3 + offset], now.month().to_string());
        if !star_dow {
            fields[dow] = replace(&fields[dow], weekday);
        }
    }
    fields.join(" ")
}

pub fn parse(expr: &str, now: &jiff::civil::DateTime) -> Result<Cron, String> {
    if let Some(why) = unsupported(expr) {
        return Err(why.into());
    }
    CronParser::builder()
        .seconds(Seconds::Optional)
        .build()
        .parse(&normalize(expr, now))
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
    let tz = match zone {
        Some(z) => Some(jiff::tz::TimeZone::get(z).map_err(|_| format!("Unknown time zone {z}"))?),
        None => None,
    };
    let now = jiff::Timestamp::now().to_zoned(tz.clone().unwrap_or_else(jiff::tz::TimeZone::system)).datetime();
    let cron = parse(expr, &now)?;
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

/// Seconds after its stored cron time a recurring schedule fires: 0 to 15, fixed for each schedule (taken from its
/// id). Every schedule set for :00 or :30 used to fire in the same millisecond, and their turns and ticks all wrote the
/// database at once; spread over a few seconds they no longer queue behind each other's writes.
///
/// The offset is the scheduler's alone: `next_fire_at` keeps the cron's own time wherever it is written, and the
/// scheduler takes a schedule as due only `fire_offset_secs` after it (`due_at`). The next fire is then counted from a
/// moment past that slot, so a slot cannot come due twice. A one-time session schedule (a reminder for a set moment)
/// keeps its exact time, and so does a cron with a seconds field (a script ticking every few seconds), whose period can
/// be shorter than the offset.
pub fn fire_offset_secs(schedule: &serde_json::Value) -> i64 {
    if schedule["kind"] == "session" && schedule["recurring"].as_i64() != Some(1) {
        return 0;
    }
    if field_count(schedule["cron_expr"].as_str().unwrap_or("")) != 5 {
        return 0;
    }
    let id = schedule["id"].as_i64().unwrap_or(0) as u64;
    // The top four bits of a multiplicative hash: neighbouring ids land far apart.
    (id.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 60) as i64
}

/// When the scheduler takes the schedule as due: its `next_fire_at` plus its offset (`fire_offset_secs`).
pub fn due_at(schedule: &serde_json::Value) -> Option<DateTime<Utc>> {
    let next = DateTime::parse_from_rfc3339(schedule["next_fire_at"].as_str()?).ok()?.with_timezone(&Utc);
    Some(next + chrono::Duration::seconds(fire_offset_secs(schedule)))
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

    #[test]
    fn a_recurring_schedule_is_due_a_fixed_few_seconds_after_its_cron_time() {
        let mut spread = std::collections::HashSet::new();
        for id in 1..=200 {
            let row = serde_json::json!({"id": id, "kind": "script", "cron_expr": "*/30 * * * *", "next_fire_at": "2026-12-18T19:30:00.000Z"});
            let offset = fire_offset_secs(&row);
            assert!((0..=15).contains(&offset));
            assert_eq!(offset, fire_offset_secs(&row), "the same schedule always gets the same offset");
            spread.insert(offset);
            let due = due_at(&row).unwrap();
            assert_eq!(due, DateTime::parse_from_rfc3339("2026-12-18T19:30:00Z").unwrap().with_timezone(&Utc) + chrono::Duration::seconds(offset));
            // Counted from the moment it came due, the next fire is the following slot, never the same one again.
            let next = next_fire_at("*/30 * * * *", Some("UTC"), due).unwrap().unwrap();
            assert_eq!(next, "2026-12-18T20:00:00.000Z");
        }
        assert!(spread.len() >= 12, "200 ids use most of the 16 offsets: {spread:?}");
    }

    #[test]
    fn a_reminder_and_a_seconds_cron_keep_their_exact_moment() {
        let reminder = serde_json::json!({"id": 7, "kind": "session", "recurring": 0, "cron_expr": "0 18 19 12 *", "next_fire_at": "2026-12-19T18:00:00.000Z"});
        assert_eq!(fire_offset_secs(&reminder), 0);
        assert_eq!(due_at(&reminder).unwrap().to_rfc3339(), "2026-12-19T18:00:00+00:00");
        let ticking = serde_json::json!({"id": 7, "kind": "script", "cron_expr": "*/15 * * * * *"});
        assert_eq!(fire_offset_secs(&ticking), 0);
        let recurring = serde_json::json!({"id": 7, "kind": "session", "recurring": 1, "cron_expr": "0 18 * * *"});
        assert_eq!(fire_offset_secs(&recurring), fire_offset_secs(&serde_json::json!({"id": 7, "kind": "script", "cron_expr": "0 18 * * *"})));
        assert!(due_at(&serde_json::json!({"id": 7})).is_none(), "no next fire, never due");
    }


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
            // `?` is the day it was read on: the recording's own day, not today's (own test below).
            if expr == "0 0 ? * *" {
                assert!(got.is_ok(), "{expr:?} must be read");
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

    #[test]
    fn a_question_mark_is_the_moment_it_is_read_and_a_weekday_l_is_the_weekday() {
        let from = DateTime::parse_from_rfc3339("2020-01-01T00:00:01Z").unwrap().with_timezone(&Utc);
        let today = Utc::now();
        for fire in next_fires("0 0 ? * *", Some("UTC"), from, 3).unwrap() {
            assert_eq!(fire.day(), today.day());
        }
        let weekday = today.weekday().num_days_from_sunday();
        for fire in next_fires("0 0 * * ?", Some("UTC"), from, 3).unwrap() {
            assert_eq!(fire.weekday().num_days_from_sunday(), weekday);
        }
        assert_eq!(next_fires("0 0 1 * 5L", Some("UTC"), from, 5).unwrap(), next_fires("0 0 1 * 5", Some("UTC"), from, 5).unwrap());
        assert!(next_fires("0 0 * * L", Some("UTC"), from, 1).is_err());
    }
}
