//! `ppm-sessions` schedule tools: `session_schedule_create`, `session_schedule_list`,
//! `session_schedule_delete`, `session_schedule_set_enabled`, `session_schedule_propose_script`,
//! and `session_schedule_claim`
//! (`collab-schedules.ts`, `collab-schedule-proposals.ts`, `collab-schedule-claim.ts`,
//! `collab-schedule-created-notice.ts`, `collab-schedule-notice-limit.ts`,
//! `shared/cron-in-words.ts`, pin `b22b8718`).
use super::approvals::{self, Outcome};
use crate::{
    api::{self, Failure},
    assistant::{
        family::project_of_folder,
        full_mode::TurnOrigin,
        project_scope::Listed,
        schedule_tools::unchanged_since,
    },
    mcp_http::text_result,
    notifications::{self, DetailStyle, Options, Payload},
    schedules::{self, proposals, session as sched_session, store, view},
    Server,
};
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};

pub(crate) const CREATE: &str = "session_schedule_create";
pub(crate) const LIST: &str = "session_schedule_list";
pub(crate) const DELETE: &str = "session_schedule_delete";
pub(crate) const SET_ENABLED: &str = "session_schedule_set_enabled";
pub(crate) const PROPOSE_SCRIPT: &str = "session_schedule_propose_script";
pub(crate) const CLAIM: &str = "session_schedule_claim";

pub(crate) const TOOLS: [&str; 6] = [CREATE, LIST, DELETE, SET_ENABLED, PROPOSE_SCRIPT, CLAIM];

pub(crate) fn is_tool(name: &str) -> bool {
    TOOLS.contains(&name)
}

pub(crate) fn any_enabled(ai: &Value) -> bool {
    TOOLS.iter().any(|name| super::enabled(ai, name))
}

const PROMPT_SUMMARY_MAX: usize = 120;
pub(crate) const AI_SCHEDULE_NOTICES_PER_HOUR: usize = 5;
pub(crate) const AI_SCHEDULE_NOTICE_WINDOW_MS: i64 = 60 * 60_000;
const MAX_SAFE_INT: i64 = 9_007_199_254_740_991;

// ---- 1-space pretty JSON + helpers ----

fn pretty_1(value: &Value) -> String {
    let mut buf = Vec::new();
    let fmt = serde_json::ser::PrettyFormatter::with_indent(b" ");
    value
        .serialize(&mut serde_json::Serializer::with_formatter(&mut buf, fmt))
        .expect("JSON serializes");
    String::from_utf8(buf).expect("JSON is UTF-8")
}

fn json_result(value: &Value, is_error: bool) -> Value {
    text_result(&pretty_1(value), is_error)
}

fn fail(message: &str) -> Value {
    text_result(message, true)
}

fn parse_id(raw: Option<&Value>) -> Option<i64> {
    match raw {
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                (1..=MAX_SAFE_INT).contains(&i).then_some(i)
            } else {
                n.as_f64()
                    .filter(|f| f.is_finite() && f.fract() == 0.0 && *f >= 1.0 && *f <= MAX_SAFE_INT as f64)
                    .map(|f| f as i64)
            }
        }
        Some(Value::String(s)) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => {
            s.parse::<i64>().ok().filter(|i| (1..=MAX_SAFE_INT).contains(i))
        }
        _ => None,
    }
}

fn slice_utf16(s: &str, max_units: usize) -> String {
    let mut units = 0usize;
    let mut out = String::new();
    for c in s.chars() {
        let len = c.len_utf16();
        if units + len > max_units {
            break;
        }
        out.push(c);
        units += len;
    }
    out
}

// ---- cron-in-words.ts ----

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn pad2(s: &str) -> String {
    if s.len() < 2 {
        format!("{:0>2}", s)
    } else {
        s.to_owned()
    }
}

fn weekday_text(field: &str) -> Option<String> {
    if field == "1-5" {
        return Some("weekdays".into());
    }
    if field == "0,6" || field == "6,0" {
        return Some("weekends".into());
    }
    let mut days = Vec::new();
    for part in field.split(',') {
        let bytes = part.as_bytes();
        if bytes.len() == 3 && bytes[0].is_ascii_digit() && bytes[1] == b'-' && bytes[2].is_ascii_digit() {
            let from = (bytes[0] - b'0') as usize;
            let to = (bytes[2] - b'0') as usize;
            if from > to || to > 7 {
                return None;
            }
            days.push(format!("{}–{}", WEEKDAYS[from % 7], WEEKDAYS[to % 7]));
        } else if bytes.len() == 1 && bytes[0].is_ascii_digit() {
            let d = (bytes[0] - b'0') as usize;
            if d > 7 {
                return None;
            }
            days.push(WEEKDAYS[d % 7].to_owned());
        } else {
            return None;
        }
    }
    Some(days.join(", "))
}

/// A step field (`*/N`) as N, or None; a step of 1 is every unit, the same as a star. Only a step
/// that divides its range (60 seconds or minutes, 24 hours) fires every N units: `*/45` minutes
/// fires at :00 and :45, then :00 again 15 minutes later, so it gets no words.
fn cron_step(field: &str, range: u64) -> Option<u64> {
    let n: u64 = field.strip_prefix("*/").filter(|s| is_digits(s))?.parse().ok()?;
    (n > 0 && n < range && range % n == 0).then_some(n)
}

fn every(n: u64, one: &str, many: &str) -> String {
    if n == 1 {
        format!("Every {one}")
    } else {
        format!("Every {n} {many}")
    }
}

/// The minute-and-above fields in words. `sec` is the seconds field of a 6-field cron when it is a
/// plain number other than 0, so a time reads 08:00:30 rather than losing its seconds; None for a
/// 5-field cron or second 0.
fn describe_fields(min: &str, hour: &str, dom: &str, mon: &str, dow: &str, sec: Option<&str>) -> Option<String> {
    let ss = sec.map(|s| format!(":{}", pad2(s))).unwrap_or_default();
    // "at second 30", read as a number the way the TS's `Number(sec)` does ("05" is 5).
    let at_second = |s: &str| format!("at second {}", s.parse::<u64>().unwrap_or(0));
    let rest = dom == "*" && mon == "*" && dow == "*";
    if hour == "*" && rest {
        if min == "*" {
            return Some(match sec {
                None => "Every minute".into(),
                Some(s) => format!("Every minute, {}", at_second(s)),
            });
        }
        if let Some(n) = cron_step(min, 60) {
            let words = every(n, "minute", "minutes");
            return Some(match sec {
                None => words,
                Some(s) => format!("{words}, {}", at_second(s)),
            });
        }
        if is_digits(min) {
            return Some(format!("Hourly at :{}{ss}", pad2(min)));
        }
        return None;
    }
    if let Some(n) = cron_step(hour, 24) {
        if rest && is_digits(min) {
            return Some(format!("{} at :{}{ss}", every(n, "hour", "hours"), pad2(min)));
        }
    }
    if !is_digits(min) || !is_digits(hour) {
        return None;
    }
    let at = format!("{}:{}{ss}", pad2(hour), pad2(min));
    if dom == "*" && mon == "*" {
        if dow == "*" {
            return Some(format!("Daily at {at}"));
        }
        let days = weekday_text(dow)?;
        let mut chars = days.chars();
        let cap = match chars.next() {
            Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
            None => String::new(),
        };
        return Some(format!("{cap} at {at}"));
    }
    if dow != "*" || !is_digits(dom) {
        return None;
    }
    if mon == "*" {
        return Some(format!("Monthly on day {dom} at {at}"));
    }
    let m = mon.parse::<usize>().ok().filter(|m| is_digits(mon) && (1..=12).contains(m))?;
    Some(format!("{} {dom} at {at}", MONTHS[m - 1]))
}

/// Exact port of `src/shared/cron-in-words.ts::describeCron`: a cron in words for the common
/// shapes ("Daily at 08:00", "Every 15 minutes"), the expression itself for anything else. Takes
/// the 5-field form and the 6-field one a script schedule may use, whose first field is the second.
pub(crate) fn describe_cron(expr: &str) -> String {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() == 5 {
        return describe_fields(fields[0], fields[1], fields[2], fields[3], fields[4], None)
            .unwrap_or_else(|| expr.to_owned());
    }
    if fields.len() != 6 {
        return expr.to_owned();
    }
    let (sec, min, hour, dom, mon, dow) = (fields[0], fields[1], fields[2], fields[3], fields[4], fields[5]);
    // Sub-minute: only "every second" and "every N seconds" read better than the expression.
    if min == "*" && hour == "*" && dom == "*" && mon == "*" && dow == "*" {
        if sec == "*" {
            return "Every second".into();
        }
        if let Some(n) = cron_step(sec, 60) {
            return every(n, "second", "seconds");
        }
    }
    let Some(s) = sec.parse::<u64>().ok().filter(|s| is_digits(sec) && *s <= 59) else {
        return expr.to_owned();
    };
    describe_fields(min, hour, dom, mon, dow, (s != 0).then_some(sec)).unwrap_or_else(|| expr.to_owned())
}

// ---- collab-schedule-created-notice.ts & collab-schedule-notice-limit.ts ----

fn weekday_short(wd: jiff::civil::Weekday) -> &'static str {
    match wd {
        jiff::civil::Weekday::Sunday => "Sun",
        jiff::civil::Weekday::Monday => "Mon",
        jiff::civil::Weekday::Tuesday => "Tue",
        jiff::civil::Weekday::Wednesday => "Wed",
        jiff::civil::Weekday::Thursday => "Thu",
        jiff::civil::Weekday::Friday => "Fri",
        jiff::civil::Weekday::Saturday => "Sat",
    }
}

/// `2026-11-17 Mon 09:00` in `zone`, matching `wallClock` in `collab-schedule-created-notice.ts`.
pub(crate) fn wall_clock(iso: &str, zone: &str) -> String {
    let Ok(dt) = chrono::DateTime::parse_from_rfc3339(iso) else {
        return iso.to_owned();
    };
    let Ok(ts) = jiff::Timestamp::from_second(dt.timestamp()) else {
        return iso.to_owned();
    };
    let tz = jiff::tz::TimeZone::get(zone).unwrap_or_else(|_| jiff::tz::TimeZone::system());
    let z = ts.to_zoned(tz);
    format!(
        "{:04}-{:02}-{:02} {} {:02}:{:02}",
        z.year(),
        z.month(),
        z.day(),
        weekday_short(z.weekday()),
        z.hour(),
        z.minute(),
    )
}

/// One-line prompt preview capped at 120 UTF-16 code units with an ellipsis.
pub(crate) fn prompt_summary(prompt: &str) -> String {
    let mut line = String::new();
    let mut in_space = false;
    for c in prompt.chars() {
        if c.is_whitespace() {
            if !in_space && !line.is_empty() {
                line.push(' ');
            }
            in_space = true;
        } else {
            line.push(c);
            in_space = false;
        }
    }
    let line = line.trim_end();
    if line.encode_utf16().count() <= PROMPT_SUMMARY_MAX {
        line.to_owned()
    } else {
        format!("{}…", slice_utf16(line, PROMPT_SUMMARY_MAX - 1).trim_end())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NoticeTurn {
    Notify,
    Muted { resumes_at: i64 },
    Drop,
}

#[derive(Default)]
struct ChatNotices {
    sent: Vec<i64>,
    muted_at: Option<i64>,
}

#[derive(Clone, Default)]
pub(crate) struct NoticeLimit(Arc<Mutex<HashMap<String, ChatNotices>>>);

impl NoticeLimit {
    pub(crate) fn take(&self, chat_id: &str, now_ms: i64) -> NoticeTurn {
        self.take_with(chat_id, now_ms, AI_SCHEDULE_NOTICES_PER_HOUR, AI_SCHEDULE_NOTICE_WINDOW_MS)
    }

    fn take_with(&self, chat_id: &str, now_ms: i64, max: usize, window_ms: i64) -> NoticeTurn {
        let since = now_ms - window_ms;
        let mut map = self.0.lock().unwrap();
        map.retain(|id, c| {
            c.sent.retain(|t| *t > since);
            id == chat_id || !c.sent.is_empty() || c.muted_at.is_some_and(|m| m > since)
        });
        let chat = map.entry(chat_id.to_owned()).or_default();
        if chat.muted_at.is_some_and(|m| m <= since) {
            chat.muted_at = None;
        }
        if chat.sent.len() < max {
            chat.sent.push(now_ms);
            return NoticeTurn::Notify;
        }
        if chat.muted_at.is_some() {
            return NoticeTurn::Drop;
        }
        chat.muted_at = Some(now_ms);
        let resumes_at = chat.sent.first().copied().unwrap_or(now_ms) + window_ms;
        NoticeTurn::Muted { resumes_at }
    }
}

fn stored_chat_title(db: &Connection, session_id: &str) -> String {
    if let Ok(ids) = view::chat_ids(db, session_id) {
        for id in ids {
            if let Ok(Some(title)) = db
                .query_row("SELECT title FROM session_titles WHERE session_id=?", [&id], |r| {
                    r.get::<_, String>(0)
                })
                .optional()
            {
                if !title.is_empty() {
                    return title;
                }
            }
        }
    }
    format!("Session {}", slice_utf16(session_id, 8))
}

fn notify_about_created(
    s: &Server,
    created: &Value,
    chat: &sched_session::Target,
    chat_title: &str,
    local_zone: &str,
) {
    let turn = s.schedule_notice_limit.take(&chat.session_id, notifications::now_ms());
    match turn {
        NoticeTurn::Drop => {}
        NoticeTurn::Muted { resumes_at } => {
            let resumes_iso = chrono::DateTime::from_timestamp_millis(resumes_at)
                .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
                .unwrap_or_default();
            let payload = Payload {
                title: format!("AI keeps scheduling prompts in {chat_title}"),
                body: format!(
                    "It created more than {AI_SCHEDULE_NOTICES_PER_HOUR} schedules within an hour in {chat_title} ({}). PPM will not notify about more of them before {} ({local_zone}); open the chat to see its schedules.",
                    chat.project_name,
                    wall_clock(&resumes_iso, local_zone),
                ),
                project: chat.project_name.clone(),
                session_id: chat.session_id.clone(),
                provider_id: Some(chat.provider.clone()),
                ..Default::default()
            };
            let opts = Options {
                own_key: Some(format!("session-schedules-muted-{}", chat.session_id)),
                ..Default::default()
            };
            let server = s.clone();
            tokio::spawn(async move {
                let _ = notifications::broadcast(&server, "schedule_created", payload, opts).await;
            });
        }
        NoticeTurn::Notify => {
            let id = created["id"].as_i64().unwrap_or(0);
            let zone = created["timezone"].as_str().unwrap_or(local_zone);
            let next = created["next_fire_at"].as_str().map(|iso| wall_clock(iso, zone));
            let cron = created["cron_expr"].as_str().unwrap_or("");
            let when = if created["recurring"].as_i64() == Some(1) {
                format!(
                    "{} ({zone}){}",
                    describe_cron(cron),
                    next.as_deref().map_or(String::new(), |n| format!(", next run {n}")),
                )
            } else if let Some(ref n) = next {
                format!("Runs once, at {n} ({zone})")
            } else {
                format!("Runs once, at the next match of {cron} ({zone})")
            };
            let payload = Payload {
                title: format!("AI scheduled a prompt: {}", created["name"].as_str().unwrap_or("")),
                body: format!("In {chat_title} ({}). {when}.", chat.project_name),
                detail: Some(prompt_summary(created["prompt"].as_str().unwrap_or(""))),
                detail_style: Some(DetailStyle::Quote),
                project: chat.project_name.clone(),
                session_id: chat.session_id.clone(),
                provider_id: Some(chat.provider.clone()),
                ..Default::default()
            };
            let home = s.home.clone();
            let db_id = s.db_id;
            let opts = Options {
                own_key: Some(format!("session-schedule-created-{id}")),
                still_unseen: Some(Box::new(move || {
                    crate::storage::open_known(&home, Some(db_id))
                        .ok()
                        .and_then(|db| store::get(&db, id).ok().flatten())
                        .is_some()
                })),
                ..Default::default()
            };
            let server = s.clone();
            tokio::spawn(async move {
                let _ = notifications::broadcast(&server, "schedule_created", payload, opts).await;
            });
        }
    }
}

// ---- descriptions & views ----

fn describe_own(s: &Value, local_zone: &str, held: bool) -> Map<String, Value> {
    let zone = s["timezone"].as_str().unwrap_or(local_zone);
    let repeats = s["recurring"].as_i64() == Some(1);
    let cron = s["cron_expr"].as_str().unwrap_or("");
    let mut m = Map::new();
    m.insert("id".into(), s["id"].clone());
    m.insert("name".into(), s["name"].clone());
    m.insert("prompt".into(), s["prompt"].clone());
    m.insert("cron".into(), s["cron_expr"].clone());
    m.insert("timeZone".into(), json!(zone));
    if s.get("timezone").is_none_or(Value::is_null) {
        m.insert("timeZoneIsMachineLocal".into(), json!(true));
    }
    m.insert("recurring".into(), json!(repeats));
    m.insert(
        "schedule".into(),
        json!(if repeats {
            format!("Every match of \"{cron}\" (minute hour day-of-month month day-of-week) in {zone}, until deleted.")
        } else {
            format!("Once, at the next match of \"{cron}\" in {zone}; then it deletes itself.")
        }),
    );
    m.insert("enabled".into(), json!(s["enabled"].as_i64() == Some(1)));
    let next_fire = s["next_fire_at"]
        .as_str()
        .map(|iso| json!({"at": iso, "local": wall_clock(iso, zone)}))
        .unwrap_or(Value::Null);
    m.insert("nextFire".into(), next_fire);
    if let Some(pending) = s["pending_since"].as_str().filter(|p| !p.is_empty()) {
        m.insert("waitingSince".into(), json!(pending));
        m.insert(
            "waiting".into(),
            json!(if held {
                "It came due and is held after Stop: the user stopped a turn in this chat, so it goes once this chat's next turn ends or its next fire comes due."
            } else {
                "It came due and is delivered once this chat is idle."
            }),
        );
    }
    if let Some(reason) = s["paused_reason"].as_str().filter(|p| !p.is_empty()) {
        m.insert("pausedReason".into(), json!(reason));
    }
    if let Some(task_id) = s["task_id"].as_str().filter(|t| !t.is_empty()) {
        m.insert("taskId".into(), json!(task_id));
        m.insert(
            "taskNote".into(),
            json!("It belongs to that task and is deleted when the task is closed."),
        );
    }
    m
}

/// Whether the schedule fires: its switch is on and PPM has not paused it. A schedule PPM paused itself keeps its switch on,
/// so it is not running, and turning it on is what resumes it.
fn is_running(schedule: &Value) -> bool {
    schedule["enabled"].as_i64() == Some(1) && schedule["paused_reason"].as_str().is_none_or(str::is_empty)
}

fn describe_project_schedule(s: &Value, local_zone: &str) -> Value {
    let zone = s["timezone"].as_str().unwrap_or(local_zone);
    let enabled = s["enabled"].as_i64() == Some(1);
    let mut m = Map::new();
    m.insert("id".into(), s["id"].clone());
    m.insert("name".into(), s["name"].clone());
    m.insert("kind".into(), s["kind"].clone());
    m.insert("mode".into(), s["mode"].clone());
    if s["mode"] == "tick" {
        m.insert("cron".into(), s["cron_expr"].clone());
        m.insert("timeZone".into(), json!(zone));
    }
    m.insert("enabled".into(), json!(enabled));
    let next_fire = if enabled {
        s["next_fire_at"]
            .as_str()
            .map(|iso| json!({"at": iso, "local": wall_clock(iso, zone)}))
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    m.insert("nextFire".into(), next_fire);
    if let Some(desc) = s["description"].as_str().filter(|d| !d.is_empty()) {
        m.insert("description".into(), json!(slice_utf16(desc, 300)));
    }
    let owner = s
        .get("created_by_session_id")
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or(Value::Null);
    m.insert("owner".into(), owner);
    Value::Object(m)
}

fn proposal_view(s: &Value) -> Value {
    json!({
        "id": s["id"],
        "name": s["name"],
        "kind": s["kind"],
        "mode": s["mode"],
        "cron": s["cron_expr"],
        "timeZone": s["timezone"],
        "folder": s["project_path"],
        "enabled": s["enabled"].as_i64() == Some(1),
        "nextFire": s["next_fire_at"],
    })
}

fn not_allowed(reason: &str, message: &str, what: &str) -> Value {
    json_result(
        &json!({
            "done": false,
            "outcome": reason,
            "note": format!("{message} {what}"),
        }),
        true,
    )
}

fn session_refusal_text(e: sched_session::Error) -> String {
    match e {
        sched_session::Error::Edit(problems) => format!("Not saved: {}.", problems.join("; ")),
        sched_session::Error::Refused { message, .. } => format!("Not saved: {message}"),
    }
}

/// Resolves the token's chat plus its original `chat_sessions.id` (the key `s.chats` holds its handle under).
fn resolve_chat(
    db: &Connection,
    token_session: &str,
) -> Result<(sched_session::Target, String), String> {
    let target = sched_session::resolve_target(db, token_session)?;
    let orig = super::original(db, &target.project_name, token_session)
        .ok()
        .flatten()
        .unwrap_or_else(|| target.session_id.clone());
    Ok((target, orig))
}

fn session_schedules_of(db: &Connection, session_id: &str) -> rusqlite::Result<Vec<Value>> {
    let mut by_id: BTreeMap<i64, Value> = BTreeMap::new();
    for id in view::chat_ids(db, session_id)? {
        for row in store::query(
            db,
            "SELECT * FROM schedules WHERE kind='session' AND target_session_id=? ORDER BY id",
            [&id],
        )? {
            by_id.insert(row["id"].as_i64().unwrap_or(0), row);
        }
    }
    Ok(by_id.into_values().collect())
}

// ---- entry point ----

pub(crate) async fn call(
    s: Server,
    token_session: String,
    tool: &str,
    raw_args: Value,
) -> Result<Value, Failure> {
    let args = raw_args.as_object().cloned().unwrap_or_default();
    match tool {
        PROPOSE_SCRIPT => propose_script(s, token_session, args).await,
        SET_ENABLED => set_enabled(s, token_session, args).await,
        CREATE => create(s, token_session, args).await,
        LIST => list(s, token_session).await,
        DELETE => delete(s, token_session, args).await,
        CLAIM => claim(s, token_session, args).await,
        other => Ok(fail(&format!("{other} is not served here."))),
    }
}

async fn create(s: Server, token_session: String, args: Map<String, Value>) -> Result<Value, Failure> {
    let local_zone = proposals::machine_zone();
    let res = api::db(s.clone(), move |db| {
        let (chat, _orig) = match resolve_chat(db, &token_session) {
            Ok(c) => c,
            Err(reason) => return Ok(Err(format!("This chat cannot have scheduled prompts: {reason}"))),
        };
        let mut body = Map::new();
        body.insert("target_session_id".into(), json!(chat.session_id));
        body.insert("created_by_session_id".into(), json!(chat.session_id));
        if let Some(v) = args.get("cron") {
            body.insert("cron_expr".into(), v.clone());
        }
        if let Some(v) = args.get("prompt") {
            body.insert("prompt".into(), v.clone());
        }
        if let Some(v) = args.get("recurring") {
            body.insert("recurring".into(), v.clone());
        }
        if let Some(v) = args.get("timezone") {
            body.insert("timezone".into(), v.clone());
        }
        if let Some(v) = args.get("name") {
            body.insert("name".into(), v.clone());
        }
        if let Some(v) = args.get("task") {
            body.insert("task".into(), v.clone());
        }
        let id = match sched_session::create(db, &body) {
            Ok(id) => id,
            Err(e) => return Ok(Err(session_refusal_text(e))),
        };
        let created = store::get(db, id)?.unwrap();
        let title = stored_chat_title(db, &chat.session_id);
        let class = crate::accounts::chat_work_kind::class_of_session(db, &chat.session_id);
        let reserve_set = crate::accounts::codex_reserve::any_account_has_one(db);
        Ok(Ok((created, chat, title, class, reserve_set)))
    })
    .await?;

    let (created, chat, title, class, reserve_set) = match res {
        Ok(v) => v,
        Err(msg) => return Ok(fail(&msg)),
    };
    schedules::announce(&s);
    s.schedules.rearm();
    notify_about_created(&s, &created, &chat, &title, &local_zone);

    let mut out = Map::new();
    out.insert("created".into(), json!(true));
    for (k, v) in describe_own(&created, &local_zone, false) {
        out.insert(k, v);
    }
    out.insert(
        "note".into(),
        json!("PPM stores this schedule: it survives restarts of PPM and of this chat. At each fire the prompt arrives in this chat as a message, once the chat is idle. Delete it with session_schedule_delete and this id."),
    );
    if let Some(notice) = codex_wake_notice(&chat.provider, class, reserve_set, created["cron_expr"].as_str().unwrap_or("")) {
        out.insert("codexNotice".into(), json!(notice));
    }
    Ok(json_result(&Value::Object(out), false))
}

async fn list(s: Server, token_session: String) -> Result<Value, Failure> {
    let local_zone = proposals::machine_zone();
    let held_set = s.schedules.live().held;
    let res = api::db(s.clone(), move |db| {
        let (chat, _orig) = match resolve_chat(db, &token_session) {
            Ok(c) => c,
            Err(reason) => return Ok(Err(format!("This chat cannot have scheduled prompts: {reason}"))),
        };
        let own = session_schedules_of(db, &chat.session_id)?;
        let all = store::query(db, "SELECT * FROM schedules ORDER BY id", [])?;
        let proj = [Listed {
            name: chat.project_name.clone(),
            path: chat.project_path.clone(),
        }];
        let project_schedules: Vec<Value> = all
            .into_iter()
            .filter(|row| {
                row["kind"] != "session"
                    && project_of_folder(row["project_path"].as_str().unwrap_or(""), &proj).is_some()
            })
            .map(|row| describe_project_schedule(&row, &local_zone))
            .collect();
        let schedules_list: Vec<Value> = own
            .iter()
            .map(|row| {
                let held = row["target_session_id"]
                    .as_str()
                    .is_some_and(|t| held_set.contains(t));
                Value::Object(describe_own(row, &local_zone, held))
            })
            .collect();
        Ok(Ok(json!({
            "schedules": schedules_list,
            "count": own.len(),
            "max": sched_session::MAX_PER_CHAT,
            "projectSchedules": project_schedules,
        })))
    })
    .await?;

    Ok(match res {
        Ok(v) => json_result(&v, false),
        Err(msg) => fail(&msg),
    })
}

async fn delete(s: Server, token_session: String, args: Map<String, Value>) -> Result<Value, Failure> {
    let res = api::db(s.clone(), move |db| {
        let (chat, _orig) = match resolve_chat(db, &token_session) {
            Ok(c) => c,
            Err(reason) => return Ok(Err(format!("This chat cannot have scheduled prompts: {reason}"))),
        };
        let Some(id) = parse_id(args.get("id")) else {
            return Ok(Err("`id` must be a schedule id from session_schedule_list.".into()));
        };
        let schedule = store::get(db, id)?;
        let aliases = view::chat_ids(db, &chat.session_id)?;
        let own = schedule.as_ref().is_some_and(|row| {
            row["kind"] == "session"
                && row["target_session_id"]
                    .as_str()
                    .is_some_and(|t| aliases.iter().any(|a| a == t))
        });
        let Some(schedule) = schedule.filter(|_| own) else {
            return Ok(Err(format!(
                "This chat has no schedule with id {id}; see session_schedule_list."
            )));
        };
        db.execute("DELETE FROM schedules WHERE id=?", [id])?;
        Ok(Ok((id, schedule["name"].as_str().unwrap_or("").to_owned())))
    })
    .await?;

    let (id, name) = match res {
        Ok(v) => v,
        Err(msg) => return Ok(fail(&msg)),
    };
    schedules::announce(&s);
    s.schedules.rearm();
    Ok(json_result(
        &json!({
            "deleted": true,
            "id": id,
            "name": name,
            "note": "It will not fire again.",
        }),
        false,
    ))
}

async fn claim(s: Server, token_session: String, args: Map<String, Value>) -> Result<Value, Failure> {
    let res = api::db(s.clone(), move |db| {
        let (chat, _orig) = match resolve_chat(db, &token_session) {
            Ok(c) => c,
            Err(reason) => return Ok(Err(format!("This chat cannot have scheduled prompts: {reason}"))),
        };
        let Some(id) = parse_id(args.get("id")) else {
            return Ok(Err("`id` must be a schedule id from session_schedule_list.".into()));
        };
        let proj = [Listed {
            name: chat.project_name.clone(),
            path: chat.project_path.clone(),
        }];
        let Some(schedule) = store::get(db, id)?.filter(|row| {
            row["kind"] != "session"
                && project_of_folder(row["project_path"].as_str().unwrap_or(""), &proj).is_some()
        }) else {
            return Ok(Err(format!(
                "This project has no script or prompt schedule with id {id}; see projectSchedules in session_schedule_list."
            )));
        };
        let name = schedule["name"].as_str().unwrap_or("").to_owned();
        if schedule["created_by_session_id"].as_str() == Some(chat.session_id.as_str()) {
            return Ok(Ok((false, id, name, "This chat already owns it.")));
        }
        if let Some(other) = schedule["created_by_session_id"].as_str().filter(|o| !o.is_empty()) {
            return Ok(Err(format!(
                "Another chat ({other}) owns schedule {id}. Only the user can move it, in Settings → Schedules."
            )));
        }
        let changed = db.execute(
            "UPDATE schedules SET created_by_session_id=?1, updated_at=datetime('now') WHERE id=?2 AND kind IN ('script','prompt') AND created_by_session_id IS NULL",
            rusqlite::params![&chat.session_id, id],
        )?;
        if changed == 0 {
            if let Some(now) = store::get(db, id)? {
                if let Some(other) = now["created_by_session_id"].as_str().filter(|o| !o.is_empty()) {
                    return Ok(Err(format!(
                        "Not claimed: Another chat ({other}) already owns this schedule. Only the user can move it, in Settings → Schedules."
                    )));
                }
            }
            return Ok(Err("Not claimed: Schedule not found".into()));
        }
        Ok(Ok((
            true,
            id,
            name,
            "This chat's footer chip lists it now. Nothing else about the schedule changed.",
        )))
    })
    .await?;

    let (changed, id, name, note) = match res {
        Ok(v) => v,
        Err(msg) => return Ok(fail(&msg)),
    };
    if changed {
        schedules::announce(&s);
    }
    Ok(json_result(
        &json!({
            "claimed": true,
            "id": id,
            "name": name,
            "note": note,
        }),
        false,
    ))
}

async fn propose_script(
    s: Server,
    token_session: String,
    args: Map<String, Value>,
) -> Result<Value, Failure> {
    let setup = api::db(s.clone(), move |db| {
        let (chat, orig) = match resolve_chat(db, &token_session) {
            Ok(c) => c,
            Err(reason) => return Ok(Err(format!("This chat cannot manage schedules: {reason}"))),
        };
        let provider_id = view::default_provider(db);
        Ok(Ok((chat, orig, provider_id)))
    })
    .await?;

    let (chat, orig_session, provider_id) = match setup {
        Ok(v) => v,
        Err(msg) => return Ok(fail(&msg)),
    };

    let roots = [chat.project_path.clone()];
    let proposal = match proposals::parse_script_proposal(
        &args,
        proposals::ProposalProject {
            name: chat.project_name.clone(),
            path: chat.project_path.clone(),
        },
        &roots,
        None,
        &s.home,
        &s.vault.scrubber,
    ) {
        Ok(p) => p,
        Err(e) => return Ok(fail(&e)),
    };
    // A turn PPM started with nobody in it asks nobody: not even a card left for later.
    let unattended = s.chats.any_turn_origin(&orig_session).is_some_and(TurnOrigin::is_unattended)
        || s.chats.any_turn_origin(&chat.session_id).is_some_and(TurnOrigin::is_unattended);
    if unattended {
        return Ok(json_result(
            &json!({"done": false, "outcome": "unattended", "note": crate::assistant::full_mode::UNATTENDED_REFUSAL}),
            true,
        ));
    }

    let chat_ids = proposals::named_chat_ids(&proposal.script, &proposal.inputs, &proposal.input_values);
    let deps = proposals::live_card_deps_for(&s, chat_ids).await;
    let summary = proposals::script_proposal_summary(&proposal, &provider_id, &deps);
    let card = json!({
        "kind": "schedule",
        "action": "create_script",
        "summary": summary,
    });
    // A script schedule's card is allowed only in PPM, where the whole script is shown, so the call never waits on it:
    // it is kept as a deferred card and the tool answers "pending" at once. Waiting held the chat's turn — and every
    // message sent to it — for up to an hour while a user on Telegram could not allow it from there.
    let deferred = super::deferred_live::propose_script(
        &s,
        &chat.session_id,
        &chat.project_name,
        &chat.project_path,
        &chat.provider,
        card,
        &proposal,
        &provider_id,
    );
    let (id, existing, expires_at) = match deferred {
        super::deferred::Proposed::Made { id, existing, expires_at } => (id, existing, expires_at),
        super::deferred::Proposed::Refused(why) => return Ok(fail(&why)),
    };
    plog!(Info, "scheduler", "", "chat {} proposed script schedule \"{}\" in project \"{}\"; card {id} waits in PPM{}", chat.session_id, proposal.name, chat.project_name, if existing { " (already waiting)" } else { "" });
    Ok(json_result(
        &json!({
            "pending": true,
            "card": id,
            "expiresAt": crate::design_crud::jsdate::iso(expires_at),
            "note": format!("{}Nothing is created yet. The card waits in PPM, the only place it can be allowed (the whole script is shown there; Telegram can only point to it). Do not wait for it and do not propose it again: carry on with your work. PPM tells you in a message when the user allows or denies it, or after a day with no answer.",
                if existing { "This proposal already waits for the user; no second card was made. " } else { "" }),
        }),
        false,
    ))
}

async fn set_enabled(
    s: Server,
    token_session: String,
    args: Map<String, Value>,
) -> Result<Value, Failure> {
    let id = match parse_id(args.get("id")) {
        Some(id) => id,
        None => {
            // Check chat target first, matching TS `scheduleProposalToolCall` order.
            let check = api::db(s.clone(), move |db| Ok(resolve_chat(db, &token_session).err())).await?;
            if let Some(reason) = check {
                return Ok(fail(&format!("This chat cannot manage schedules: {reason}")));
            }
            return Ok(fail("`id` must be a schedule id from session_schedule_list."));
        }
    };
    let setup = api::db(s.clone(), move |db| {
        let (chat, orig) = match resolve_chat(db, &token_session) {
            Ok(c) => c,
            Err(reason) => return Ok(Err(format!("This chat cannot manage schedules: {reason}"))),
        };
        let Some(enabled) = args.get("enabled").and_then(Value::as_bool) else {
            return Ok(Err("`enabled` must be true (turn it on) or false (pause it).".into()));
        };
        let Some(seen) = store::get(db, id)? else {
            return Ok(Err(format!(
                "This chat has no schedule with id {id} it may change; see session_schedule_list."
            )));
        };
        let own_reminder = if seen["kind"] == "session" {
            let aliases = view::chat_ids(db, &chat.session_id)?;
            if seen["target_session_id"]
                .as_str()
                .is_some_and(|t| aliases.iter().any(|a| a == t))
            {
                true
            } else {
                return Ok(Err(format!(
                    "This chat has no schedule with id {id} it may change; see session_schedule_list."
                )));
            }
        } else {
            let proj = [Listed {
                name: chat.project_name.clone(),
                path: chat.project_path.clone(),
            }];
            if project_of_folder(seen["project_path"].as_str().unwrap_or(""), &proj).is_none() {
                return Ok(Err(format!(
                    "This chat has no schedule with id {id} it may change; see session_schedule_list."
                )));
            }
            false
        };
        if is_running(&seen) == enabled {
            return Ok(Err(format!(
                "Schedule {id} is already {}; nothing to do.",
                if enabled { "on" } else { "paused" }
            )));
        }
        Ok(Ok((chat, orig, enabled, seen, own_reminder)))
    })
    .await?;

    let (chat, orig_session, enabled, seen, own_reminder) = match setup {
        Ok(v) => v,
        Err(msg) => return Ok(fail(&msg)),
    };

    let unattended = s.chats.any_turn_origin(&orig_session).is_some_and(TurnOrigin::is_unattended)
        || s.chats.any_turn_origin(&chat.session_id).is_some_and(TurnOrigin::is_unattended);
    let asked = !own_reminder && (enabled || unattended);
    if asked {
        let deps = proposals::live_card_deps_for(&s, vec![]).await;
        let summary = proposals::schedule_toggle_summary(&seen, enabled, &chat.project_name, &deps);
        let card = json!({
            "kind": "schedule",
            "action": if enabled { "enable" } else { "disable" },
            "summary": summary,
        });
        match approvals::request(&s, &chat.project_name, &orig_session, card, false).await {
            Outcome::Allowed(_) => {}
            Outcome::Refused { reason, message } => {
                return Ok(not_allowed(reason, &message, "The schedule was not changed."));
            }
        }
        let now = api::db(s.clone(), move |db| Ok(store::get(db, id)?)).await?;
        if now.as_ref().is_none_or(|cur| !unchanged_since(&seen, cur)) {
            return Ok(json_result(
                &json!({
                    "done": false,
                    "outcome": "stale",
                    "note": format!("Schedule {id} changed (or went) while the card waited. Nothing was done; read it again with session_schedule_list."),
                }),
                true,
            ));
        }
    }

    let home = s.home.clone();
    let saved = api::db(s.clone(), move |db| {
        Ok(proposals::set_schedule_enabled(db, &home, &seen, enabled))
    })
    .await?;

    let saved = match saved {
        Ok(row) => row,
        Err(e) => return Ok(fail(&e)),
    };
    schedules::announce(&s);
    s.schedules.rearm();

    let saved_id = saved["id"].as_i64().unwrap_or(id);
    let saved_name = saved["name"].as_str().unwrap_or("");
    let saved_kind = saved["kind"].as_str().unwrap_or("prompt");
    let saved_mode = saved["mode"].as_str().unwrap_or("tick");
    let what = format!(
        "schedule #{saved_id} \"{saved_name}\" ({saved_kind}{}) in project \"{}\"",
        if saved_mode == "always-on" { ", always on" } else { "" },
        chat.project_name,
    );
    let resume = if own_reminder {
        "until it is turned on again"
    } else {
        "until it is turned on again, which the user approves on a card"
    };
    let mut out = Map::new();
    out.insert("updated".into(), json!(true));
    out.insert(
        if enabled { "turnedOn" } else { "paused" }.into(),
        json!({
            "id": saved_id,
            "name": saved_name,
            "kind": saved_kind,
            "project": chat.project_name,
        }),
    );
    out.insert("schedule".into(), proposal_view(&saved));
    out.insert(
        "note".into(),
        json!(if enabled {
            format!("Turned on {what}. It runs again from its next fire.")
        } else {
            format!(
                "Paused {what}{}. Tell the user. It will not run {resume}.",
                if asked { "" } else { " without asking: pausing needs no card" },
            )
        }),
    );
    Ok(json_result(&Value::Object(out), false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::telegram::deciding_input::deciding_input;

    const SCRIPT: &str = "export default async function main(ctx) {\n  ctx.log('hi');\n}\n";

    #[test]
    fn a_schedule_ppm_paused_is_not_running_even_with_its_switch_on() {
        assert!(is_running(&json!({"enabled": 1, "paused_reason": null})));
        assert!(!is_running(&json!({"enabled": 0, "paused_reason": null})));
        assert!(!is_running(&json!({"enabled": 1, "paused_reason": "Its turn failed: the provider crashed. Schedules in this chat failed 4 times in a row."})));
        assert!(is_running(&json!({"enabled": 1, "paused_reason": ""})));
    }

    fn parse_text(v: &Value) -> Value {
        serde_json::from_str(v["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    #[test]
    fn describe_cron_matches_ts_cron_in_words() {
        assert_eq!(describe_cron("* * * * *"), "Every minute");
        assert_eq!(describe_cron("*/15 * * * *"), "Every 15 minutes");
        assert_eq!(describe_cron("5 * * * *"), "Hourly at :05");
        assert_eq!(describe_cron("0 8 * * *"), "Daily at 08:00");
        assert_eq!(describe_cron("30 9 * * 1-5"), "Weekdays at 09:30");
        assert_eq!(describe_cron("0 10 * * 0,6"), "Weekends at 10:00");
        assert_eq!(describe_cron("0 9 * * 1,3,5"), "Mon, Wed, Fri at 09:00");
        assert_eq!(describe_cron("0 9 * * 1-3"), "Mon–Wed at 09:00");
        assert_eq!(describe_cron("0 9 1 * *"), "Monthly on day 1 at 09:00");
        assert_eq!(describe_cron("30 14 28 2 *"), "Feb 28 at 14:30");
    }

    /// The table of `tests/unit/shared/cron-in-words.test.ts`, so both sides word a schedule alike.
    #[test]
    fn describe_cron_five_fields_matches_ts_table() {
        for (expr, words) in [
            ("* * * * *", "Every minute"),
            ("*/1 * * * *", "Every minute"),
            ("*/15 * * * *", "Every 15 minutes"),
            ("5 * * * *", "Hourly at :05"),
            ("0 */2 * * *", "Every 2 hours at :00"),
            ("0 8 * * *", "Daily at 08:00"),
            ("30 9 * * 1-5", "Weekdays at 09:30"),
            ("0 10 * * 0,6", "Weekends at 10:00"),
            ("0 9 * * 1,3", "Mon, Wed at 09:00"),
            ("0 7 1 * *", "Monthly on day 1 at 07:00"),
            ("0 8 15 11 *", "Nov 15 at 08:00"),
        ] {
            assert_eq!(describe_cron(expr), words, "{expr}");
        }
        for expr in ["0 8-17/2 * * *", "0,30 * * * *", "*/0 * * * *", "0 8 * * 1-9"] {
            assert_eq!(describe_cron(expr), expr);
        }
        // A step that does not divide its range does not fire evenly, so it gets no words.
        for expr in ["*/45 * * * *", "*/7 * * * *", "0 */5 * * *", "*/60 * * * *"] {
            assert_eq!(describe_cron(expr), expr);
        }
    }

    #[test]
    fn describe_cron_six_fields_reads_the_seconds_first() {
        for (expr, words) in [
            ("0 */3 * * * *", "Every 3 minutes"),
            ("0 * * * * *", "Every minute"),
            ("* * * * * *", "Every second"),
            ("*/10 * * * * *", "Every 10 seconds"),
            ("*/1 * * * * *", "Every second"),
            ("30 * * * * *", "Every minute, at second 30"),
            ("15 */5 * * * *", "Every 5 minutes, at second 15"),
            ("0 5 * * * *", "Hourly at :05"),
            ("30 5 * * * *", "Hourly at :05:30"),
            ("0 0 */6 * * *", "Every 6 hours at :00"),
            ("0 0 8 * * *", "Daily at 08:00"),
            ("30 0 8 * * *", "Daily at 08:00:30"),
            ("0 30 9 * * 1-5", "Weekdays at 09:30"),
            ("0 0 7 1 * *", "Monthly on day 1 at 07:00"),
        ] {
            assert_eq!(describe_cron(expr), words, "{expr}");
        }
        for expr in ["*/5 0 * * * *", "0,30 * * * * *", "60 * * * * *", "0 0 8-17/2 * * *", "*/7 * * * * *", "0 */45 * * * *"] {
            assert_eq!(describe_cron(expr), expr);
        }
        assert_eq!(describe_cron("  0 */3 * * * *  "), "Every 3 minutes");
        assert_eq!(describe_cron("0 0 8 * * * 2027"), "0 0 8 * * * 2027");
        assert_eq!(describe_cron("@daily"), "@daily");
    }

    #[test]
    fn notice_limit_caps_per_hour_and_sends_single_muted_notice() {
        let lim = NoticeLimit::default();
        let t0 = 1_700_000_000_000i64;
        for i in 0..AI_SCHEDULE_NOTICES_PER_HOUR {
            assert_eq!(lim.take("c1", t0 + i as i64 * 1000), NoticeTurn::Notify);
        }
        assert_eq!(
            lim.take("c1", t0 + 10_000),
            NoticeTurn::Muted { resumes_at: t0 + AI_SCHEDULE_NOTICE_WINDOW_MS }
        );
        assert_eq!(lim.take("c1", t0 + 20_000), NoticeTurn::Drop);
        // After window rolls past first notice, resumes notifying.
        assert_eq!(lim.take("c1", t0 + AI_SCHEDULE_NOTICE_WINDOW_MS + 1), NoticeTurn::Notify);
    }

    #[tokio::test]
    async fn session_schedule_create_list_delete_claim_and_toggle_work_with_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let proj_a = dir.path().join("proj-a");
        let proj_b = dir.path().join("proj-b");
        std::fs::create_dir_all(&proj_a).unwrap();
        std::fs::create_dir_all(&proj_b).unwrap();
        let path_a = proj_a.to_string_lossy().into_owned();
        let path_b = proj_b.to_string_lossy().into_owned();

        let s = crate::test_server(dir.path());
        let chat_a = "11111111-1111-4111-8111-111111111111";
        let chat_a2 = "22222222-2222-4222-8222-222222222222";
        let chat_b = "33333333-3333-4333-8333-333333333333";

        let (script_a_id, script_b_id) = api::db(s.clone(), {
            let path_a = path_a.clone();
            let path_b = path_b.clone();
            move |db| {
                db.execute("INSERT INTO projects(name,path,sort_order) VALUES('proj-a',?1,0)", [&path_a])?;
                db.execute("INSERT INTO projects(name,path,sort_order) VALUES('proj-b',?1,1)", [&path_b])?;
                for (cid, proj) in [(chat_a, "proj-a"), (chat_a2, "proj-a"), (chat_b, "proj-b")] {
                    db.execute(
                        "INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,?2,'Chat','2026-12-03T00:00:00Z')",
                        rusqlite::params![cid, proj],
                    )?;
                }
                db.execute(
                    "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,permission_mode,timeout_ms,enabled,kind,mode,script,description)
                     VALUES('Watch A','0 */5 * * * *','claude',?1,'','default',60000,1,'script','tick',?2,'Watches A')",
                    rusqlite::params![&path_a, SCRIPT],
                )?;
                let id_a = db.last_insert_rowid();
                db.execute(
                    "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,permission_mode,timeout_ms,enabled,kind,mode,script)
                     VALUES('Watch B','0 */5 * * * *','claude',?1,'','default',60000,1,'script','tick',?2)",
                    rusqlite::params![&path_b, SCRIPT],
                )?;
                let id_b = db.last_insert_rowid();
                Ok((id_a, id_b))
            }
        })
        .await
        .unwrap();

        // 1. Create own session schedule, list sees own + proj-a projectSchedules (never proj-b).
        let created = call(
            s.clone(),
            chat_a.into(),
            CREATE,
            json!({"cron":"0 9 * * 1-5","prompt":"Check PRs","timezone":"UTC","name":"Morning check"}),
        )
        .await
        .unwrap();
        assert_ne!(created["isError"], true, "{created}");
        let created_json = parse_text(&created);
        assert_eq!(created_json["created"], true);
        let own_id = created_json["id"].as_i64().unwrap();

        let listed = call(s.clone(), chat_a.into(), LIST, json!({})).await.unwrap();
        let list_json = parse_text(&listed);
        assert_eq!(list_json["count"], 1);
        assert_eq!(list_json["schedules"][0]["id"], own_id);
        let proj_scheds = list_json["projectSchedules"].as_array().unwrap();
        assert_eq!(proj_scheds.len(), 1);
        assert_eq!(proj_scheds[0]["id"], script_a_id);
        assert_eq!(proj_scheds[0]["owner"], Value::Null);

        // 2. Claim unowned proj-a script works; another chat cannot steal it; proj-b reads as missing.
        let claimed = call(s.clone(), chat_a.into(), CLAIM, json!({"id": script_a_id})).await.unwrap();
        assert_ne!(claimed["isError"], true);
        assert_eq!(parse_text(&claimed)["claimed"], true);

        let stolen = call(s.clone(), chat_a2.into(), CLAIM, json!({"id": script_a_id})).await.unwrap();
        assert_eq!(stolen["isError"], true);
        assert!(stolen["content"][0]["text"].as_str().unwrap().contains("Another chat"));

        let cross_claim = call(s.clone(), chat_a.into(), CLAIM, json!({"id": script_b_id})).await.unwrap();
        assert_eq!(cross_claim["isError"], true);
        assert!(cross_claim["content"][0]["text"].as_str().unwrap().contains("This project has no script or prompt schedule"));

        // 3. Pause proj-a script without a card; proj-b script out of reach; turning on asks a card!
        let paused = call(
            s.clone(),
            chat_a.into(),
            SET_ENABLED,
            json!({"id": script_a_id, "enabled": false}),
        )
        .await
        .unwrap();
        assert_ne!(paused["isError"], true, "{paused}");
        let paused_json = parse_text(&paused);
        assert_eq!(paused_json["updated"], true);
        assert_eq!(paused_json["paused"]["id"], script_a_id);
        assert!(paused_json["note"].as_str().unwrap().contains("without asking: pausing needs no card"));

        let cross_pause = call(
            s.clone(),
            chat_a.into(),
            SET_ENABLED,
            json!({"id": script_b_id, "enabled": false}),
        )
        .await
        .unwrap();
        assert_eq!(cross_pause["isError"], true);
        assert!(cross_pause["content"][0]["text"].as_str().unwrap().contains("no schedule with id"));

        // Turning proj-a script back on needs a card -> no-chat when chat is not open in PPM.
        let enable_no_chat = call(
            s.clone(),
            chat_a.into(),
            SET_ENABLED,
            json!({"id": script_a_id, "enabled": true}),
        )
        .await
        .unwrap();
        assert_eq!(enable_no_chat["isError"], true);
        assert_eq!(parse_text(&enable_no_chat)["outcome"], "no-chat");

        // Own reminder toggles unasked both ways, and can be deleted only by its owning chat.
        let own_off = call(s.clone(), chat_a.into(), SET_ENABLED, json!({"id": own_id, "enabled": false})).await.unwrap();
        assert_ne!(own_off["isError"], true);
        let own_on = call(s.clone(), chat_a.into(), SET_ENABLED, json!({"id": own_id, "enabled": true})).await.unwrap();
        assert_ne!(own_on["isError"], true);

        let other_del = call(s.clone(), chat_a2.into(), DELETE, json!({"id": own_id})).await.unwrap();
        assert_eq!(other_del["isError"], true);
        let own_del = call(s.clone(), chat_a.into(), DELETE, json!({"id": own_id})).await.unwrap();
        assert_ne!(own_del["isError"], true);
        assert_eq!(parse_text(&own_del)["deleted"], true);

        // 4. Proposing a script outside project folder is refused before asking.
        let outside_file = proj_b.join("bad.ppm-schedule.json");
        std::fs::write(
            &outside_file,
            r#"{"kind":"script","name":"Bad","cron":"0 * * * *","script":"export default async function(){}"}"#,
        )
        .unwrap();
        let outside = call(
            s.clone(),
            chat_a.into(),
            PROPOSE_SCRIPT,
            json!({"file": outside_file.to_string_lossy()}),
        )
        .await
        .unwrap();
        assert_eq!(outside["isError"], true);
        assert!(outside["content"][0]["text"].as_str().unwrap().contains("this chat's project folder"));

        // 5. A valid script never holds the call: it answers `pending` at once with a deferred card that only PPM can
        // allow. Proposing the very same thing again answers the same card; Deny tells the chat and creates nothing.
        let (mut commands, _chat_state) = s.chats.insert_test_handle(&s, "proj-a", proj_a.clone(), chat_a, "idle");
        let inline = json!({"name": "Proposed watch", "cron": "0 */5 * * * *", "script": SCRIPT});
        let pending = call(s.clone(), chat_a.into(), PROPOSE_SCRIPT, inline.clone()).await.unwrap();
        assert_ne!(pending["isError"], true, "{pending}");
        let pending_json = parse_text(&pending);
        assert_eq!(pending_json["pending"], true);
        let card_id = pending_json["card"].as_str().unwrap().to_owned();
        assert!(super::super::deferred::is_deferred_id(&card_id), "{card_id}");
        assert!(pending_json["note"].as_str().unwrap().contains("Do not wait for it"));
        assert!(s.collab_approvals.pending_id_for(chat_a).is_none(), "no card holds the call");
        let env = super::super::deferred_live::LiveEnv::arc(&s);
        let card = s.deferred.waiting(env.as_ref(), &card_id).expect("the card waits");
        assert_eq!(card["input"]["kind"], "schedule");
        assert_eq!(card["input"]["action"], "create_script");
        assert_eq!(card["input"]["summary"]["reviewInPpm"], proposals::SCRIPT_REVIEW_IN_PPM);
        assert!(!deciding_input(&json!({"tool":"ppm:session_collab","input":card["input"]})).complete);
        let again = parse_text(&call(s.clone(), chat_a.into(), PROPOSE_SCRIPT, inline).await.unwrap());
        assert_eq!(again["card"], card_id.as_str());
        assert!(again["note"].as_str().unwrap().starts_with("This proposal already waits"));
        let denied = super::super::deferred_live::answer(&s, &card_id, &json!({"answer": "deny"})).await.unwrap().0["data"].clone();
        assert_eq!(denied["status"], "denied");
        assert!(s.deferred.waiting(env.as_ref(), &card_id).is_none());
        let told = commands.try_recv().expect("the chat is told the card was denied");
        assert!(told["content"].as_str().unwrap().contains("Proposed watch"), "{told}");
        assert_eq!(told["_unattendedTurn"], true);
        assert_eq!(told["_systemTurn"], true);
        let count = |s: Server| async move {
            api::db(s, |db| Ok(db.query_row("SELECT COUNT(*) FROM schedules", [], |r| r.get::<_, i64>(0))?)).await.unwrap()
        };
        let before = count(s.clone()).await;
        // A second press finds it decided.
        let late = super::super::deferred_live::answer(&s, &card_id, &json!({"answer": "allow_once"})).await;
        assert_eq!(late.unwrap_err().0, axum::http::StatusCode::CONFLICT);
        assert_eq!(count(s.clone()).await, before);

        // 6. Proposing from a project file and allowing in PPM creates the schedule owned by chat_a, and the chat hears it.
        let tpl = proj_a.join("watch.ppm-schedule.json");
        std::fs::write(
            &tpl,
            r#"{"ppmScheduleTemplate":1,"kind":"script","mode":"tick","name":"File watch","cron":"0 */5 * * * *","script":"export default async function main(ctx){ctx.log(1);}"}"#,
        )
        .unwrap();
        let tpl_path = tpl.to_string_lossy().into_owned();
        let pending = parse_text(&call(s.clone(), chat_a.into(), PROPOSE_SCRIPT, json!({"file": tpl_path})).await.unwrap());
        let card_id = pending["card"].as_str().unwrap().to_owned();
        let allowed = super::super::deferred_live::answer(&s, &card_id, &json!({"answer": "allow_once"})).await.unwrap().0["data"].clone();
        assert_eq!(allowed["status"], "allowed", "{allowed}");
        assert_eq!(count(s.clone()).await, before + 1);
        let (name, created_by) = api::db(s.clone(), |db| {
            Ok(db.query_row("SELECT name, created_by_session_id FROM schedules ORDER BY id DESC LIMIT 1", [], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })?)
        })
        .await
        .unwrap();
        assert_eq!(name, "File watch");
        assert_eq!(created_by.as_deref(), Some(chat_a));
        let told = commands.try_recv().expect("the chat is told the schedule was created");
        assert!(told["content"].as_str().unwrap().contains("It was created as schedule #"), "{told}");

        // 7. Changing the file while the card waits stops creation (`stale`), and the chat is told so.
        let tpl_path = tpl.to_string_lossy().into_owned();
        let pending = parse_text(&call(s.clone(), chat_a.into(), PROPOSE_SCRIPT, json!({"file": tpl_path})).await.unwrap());
        let card_id = pending["card"].as_str().unwrap().to_owned();
        std::fs::write(
            &tpl,
            r#"{"ppmScheduleTemplate":1,"kind":"script","mode":"tick","name":"File watch","cron":"0 */5 * * * *","script":"export default async function main(ctx){ctx.log(2);}"}"#,
        )
        .unwrap();
        let stale = super::super::deferred_live::answer(&s, &card_id, &json!({"answer": "allow_once"})).await.unwrap().0["data"].clone();
        assert_eq!(stale["status"], "stale", "{stale}");
        assert_eq!(count(s.clone()).await, before + 1);
        let told = commands.try_recv().expect("the chat is told the card went stale");
        assert!(told["content"].as_str().unwrap().contains("no longer matches what the card showed"), "{told}");
    }
}

/// How often a plain minute-step cron fires, in minutes (`0` for a seconds step); `None` for anything that is not a
/// short repeat: a fixed time, a step of hours, a day or month pattern.
pub(crate) fn short_period_minutes(cron: &str) -> Option<u64> {
    let f: Vec<&str> = cron.split_whitespace().collect();
    let (sec, rest) = match f.len() {
        6 => (Some(f[0]), &f[1..]),
        5 => (None, &f[..]),
        _ => return None,
    };
    if rest[1] != "*" || rest[2..].iter().any(|x| *x != "*") {
        return None;
    }
    if let Some(sec) = sec {
        if (sec == "*" || cron_step(sec, 60).is_some()) && rest[0] == "*" {
            return Some(0);
        }
    }
    if rest[0] == "*" {
        return Some(1);
    }
    cron_step(rest[0], 60)
}

/// What a schedule that wakes a chat often costs when the chat runs on Codex for ordinary work: every wake is a whole
/// turn that rereads the chat's context from the Codex week. A chat a person opened is left alone, and so is every
/// chat while no Codex account has a reserve (`reserve_set`): the week is then not being kept for anything.
pub(crate) fn codex_wake_notice(provider: &str, class: crate::accounts::codex_reserve::WorkClass, reserve_set: bool, cron: &str) -> Option<String> {
    use crate::accounts::codex_reserve::WorkClass;
    if !reserve_set || provider != "codex" || class != WorkClass::Ordinary { // provider-lint: allow(the notice is about the Codex reserve; no other provider has one)
        return None;
    }
    let minutes = short_period_minutes(cron).filter(|m| *m < 30)?;
    let every = if minutes == 0 { "every few seconds".to_owned() } else if minutes == 1 { "every minute".to_owned() } else { format!("every {minutes} minutes") };
    Some(format!("This chat runs on Codex and this schedule wakes it {every}. Each wake is a whole turn that rereads the chat's context from the Codex week, and the week is shared with work only Codex can do. Poll from a Claude chat (a Haiku one is cheapest) and wake this chat only when there is something to do."))
}

#[cfg(test)]
mod wake_notice_tests {
    use super::*;
    use crate::accounts::codex_reserve::WorkClass;

    #[test]
    fn a_plain_minute_step_is_a_short_period_and_nothing_else_is() {
        assert_eq!(short_period_minutes("*/5 * * * *"), Some(5));
        assert_eq!(short_period_minutes("* * * * *"), Some(1));
        assert_eq!(short_period_minutes("*/30 * * * *"), Some(30));
        assert_eq!(short_period_minutes("0 */5 * * * *"), Some(5), "six fields: the first is seconds");
        assert_eq!(short_period_minutes("*/10 * * * * *"), Some(0), "every ten seconds");
        assert_eq!(short_period_minutes("0 0 * * * *"), None, "hourly");
        assert_eq!(short_period_minutes("0 9 * * 1"), None);
        assert_eq!(short_period_minutes("*/5 9 * * *"), None, "only during an hour: not a steady cycle");
        assert_eq!(short_period_minutes("not a cron"), None);
    }

    #[test]
    fn only_a_busy_schedule_on_an_ordinary_codex_chat_is_noticed() {
        let ordinary = WorkClass::Ordinary;
        assert!(codex_wake_notice("codex", ordinary, true, "*/5 * * * *").unwrap().contains("every 5 minutes"));
        assert!(codex_wake_notice("codex", ordinary, true, "* * * * *").unwrap().contains("every minute"));
        assert!(codex_wake_notice("codex", ordinary, true, "*/30 * * * *").is_none(), "every half hour is not busy");
        assert!(codex_wake_notice("codex", ordinary, true, "0 9 * * *").is_none());
        assert!(codex_wake_notice("claude", ordinary, true, "*/5 * * * *").is_none());
        assert!(codex_wake_notice("codex", WorkClass::Reserved, true, "*/5 * * * *").is_none());
        assert!(codex_wake_notice("codex", WorkClass::UserOwned, true, "*/5 * * * *").is_none());
    }

    #[test]
    fn with_no_reserve_set_anywhere_nothing_is_noticed() {
        assert!(codex_wake_notice("codex", WorkClass::Ordinary, false, "*/5 * * * *").is_none());
        assert!(codex_wake_notice("codex", WorkClass::Ordinary, false, "* * * * *").is_none());
    }
}
